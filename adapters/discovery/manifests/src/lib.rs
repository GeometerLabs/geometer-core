//! Read-only manifest discovery (architecture §5, plan R2).
//!
//! Builds a `ProjectGraph` from build manifests, lockfiles, toolchain
//! declarations and test configuration. It never executes repository code:
//! the only external command is `git ls-files` (with `core.fsmonitor`
//! disabled, so a repository's git configuration cannot run commands) to
//! enumerate the source snapshot. Every module, toolchain and target carries
//! the facts it was derived from, with file/line and confidence. Competing
//! candidates become ambiguities; missing capabilities become gaps.

mod ecosystems;
pub mod mcp_wrap;
mod util;

use geo_contracts::*;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub use util::{snapshot_files, snapshot_revision};

pub const ANALYZER: &str = concat!("geo-discover/", env!("CARGO_PKG_VERSION"));

/// Directories never descended into while looking for manifests.
pub const SKIP_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "vendor",
    "target",
    "build",
    "dist",
    "out",
    ".venv",
    "venv",
    "__pycache__",
    ".tox",
    ".gradle",
    ".idea",
    ".geometer",
    "coverage",
    ".next",
    ".nuxt",
    "bower_components",
    ".mypy_cache",
    ".pytest_cache",
];

pub const MAX_DEPTH: usize = 8;
pub const MAX_FILES: usize = 50_000;

/// A user decision remembered by the host (resolves an ambiguity).
#[derive(Debug, Clone, Default)]
pub struct Decisions {
    /// (module id, subject) -> chosen value
    pub choices: BTreeMap<(String, String), String>,
}

pub(crate) struct Ctx<'a> {
    pub root: &'a Path,
    pub files: &'a [PathBuf],
    pub decisions: &'a Decisions,
    pub modules: Vec<Module>,
    pub targets: Vec<Target>,
    pub ambiguities: Vec<Ambiguity>,
    pub gaps: Vec<Gap>,
    /// Directories already claimed by a module (e.g. workspace members).
    pub claimed: Vec<PathBuf>,
}

impl<'a> Ctx<'a> {
    pub fn fact(kind: &str, detail: impl Into<String>, path: &str, line: Option<u32>, confidence: Confidence) -> Fact {
        Fact {
            kind: kind.into(),
            detail: detail.into(),
            span: SourceSpan { path: path.into(), line },
            analyzer: ANALYZER.into(),
            confidence,
        }
    }

    pub fn id(s: &str) -> Id {
        let clean: String =
            s.chars().map(|c| if c.is_ascii_alphanumeric() || "._:/@+-".contains(c) { c } else { '-' }).collect();
        let clean = clean.trim_start_matches(|c: char| !c.is_ascii_alphanumeric()).to_string();
        Id::new(if clean.is_empty() { "root".to_string() } else { clean.chars().take(200).collect() }).unwrap()
    }

    pub fn module_id(eco: Ecosystem, rel: &str) -> Id {
        Self::id(&format!("{}:{}", eco.as_str(), if rel.is_empty() { "." } else { rel }))
    }

    pub fn rel(&self, p: &Path) -> String {
        let r = p.strip_prefix(self.root).unwrap_or(p).to_string_lossy().replace('\\', "/");
        if r.is_empty() { ".".into() } else { r }
    }

    /// Files (relative) directly inside `dir` (relative, "." for root).
    pub fn has(&self, dir: &str, name: &str) -> bool {
        self.root.join(dir).join(name).is_file()
    }

    pub fn decision(&self, module: &Id, subject: &str) -> Option<&String> {
        self.decisions.choices.get(&(module.to_string(), subject.to_string()))
    }

    pub fn gap(
        &mut self,
        module: &Id,
        capability: Capability,
        subject: &str,
        reason: impl Into<String>,
        needs_human: bool,
    ) {
        let n = self.gaps.len() + 1;
        self.gaps.push(Gap {
            id: Self::id(&format!("gap-{n}")),
            capability,
            subject: format!("{module}: {subject}"),
            reason: reason.into(),
            needs_human,
        });
    }

    pub fn ambiguity(&mut self, module: &Id, subject: &str, choices: Vec<String>, reason: impl Into<String>) {
        let n = self.ambiguities.len() + 1;
        self.ambiguities.push(Ambiguity {
            id: Self::id(&format!("ambiguity-{n}")),
            module: module.clone(),
            subject: subject.into(),
            choices,
            reason: reason.into(),
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn target(
        &mut self,
        module: &Id,
        kind: TargetKind,
        tool: &str,
        command: Vec<String>,
        cwd: &str,
        reports: Vec<String>,
        needs: Vec<String>,
        facts: Vec<Fact>,
    ) {
        let id = Self::id(&format!("{module}#{}", kind.as_str()));
        let id = if self.targets.iter().any(|t| t.id == id) {
            Self::id(&format!("{module}#{}-{}", kind.as_str(), self.targets.len()))
        } else {
            id
        };
        self.targets.push(Target {
            id,
            module: module.clone(),
            kind,
            tool: tool.into(),
            command,
            cwd: cwd.into(),
            reports,
            needs,
            facts,
        });
    }
}

/// Discover the project graph for `root`.
pub fn discover(root: &Path, decisions: &Decisions) -> anyhow::Result<ProjectGraph> {
    let root = root.canonicalize()?;
    let files = snapshot_files(&root)?;
    let revision = snapshot_revision(&root, &files)?;
    let manifests = util::manifest_files(&root)?;
    let mut ctx = Ctx {
        root: &root,
        files: &files,
        decisions,
        modules: vec![],
        targets: vec![],
        ambiguities: vec![],
        gaps: vec![],
        claimed: vec![],
    };
    ecosystems::explicit(&mut ctx)?;
    ecosystems::javascript(&mut ctx, &manifests)?;
    ecosystems::python(&mut ctx, &manifests)?;
    ecosystems::go(&mut ctx, &manifests)?;
    ecosystems::jvm(&mut ctx, &manifests)?;
    ecosystems::rust(&mut ctx, &manifests)?;
    ecosystems::dotnet(&mut ctx, &manifests)?;
    ecosystems::native(&mut ctx, &manifests)?;
    ecosystems::other_dynamic(&mut ctx, &manifests)?;
    if ctx.modules.is_empty() {
        let m = Ctx::id("generic:.");
        ctx.gap(
            &m,
            Capability::Discover,
            "project",
            "no recognized build manifest; declare targets in geometer.toml ([[target]] kind/command/image)",
            true,
        );
    }
    let Ctx { modules, targets, ambiguities, gaps, .. } = ctx;
    Ok(ProjectGraph { revision, analyzer: ANALYZER.into(), modules, targets, ambiguities, gaps })
}
