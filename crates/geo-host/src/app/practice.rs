//! The practice project: a small refund agent the installed app can open without any setup, so the
//! practice levels have something to run against (ADR-0048).
//!
//! The sample is embedded in the binary file by file and written to `<home>/practice/refund-agent`. Only
//! that folder is ever written, and only when Geometer wrote it (a marker file says so): a folder of the
//! same name that something else made is left alone and the request is refused in words.

use crate::home::Home;
use anyhow::{Result, bail};
use std::path::{Path, PathBuf};

/// The embedded sample: path inside the folder, then the bytes. A test keeps these equal to
/// `qualification/applications/r4/refund-agent` so the copy cannot drift.
pub const FILES: &[(&str, &[u8])] = &[
    (
        ".geometer/rules.toml",
        include_bytes!("../../../../qualification/applications/r4/refund-agent/.geometer/rules.toml"),
    ),
    (
        ".geometer/tasks.toml",
        include_bytes!("../../../../qualification/applications/r4/refund-agent/.geometer/tasks.toml"),
    ),
    (
        ".geometer/tools.toml",
        include_bytes!("../../../../qualification/applications/r4/refund-agent/.geometer/tools.toml"),
    ),
    ("compose.yaml", include_bytes!("../../../../qualification/applications/r4/refund-agent/compose.yaml")),
    ("py/Dockerfile", include_bytes!("../../../../qualification/applications/r4/refund-agent/py/Dockerfile")),
    ("py/agent.py", include_bytes!("../../../../qualification/applications/r4/refund-agent/py/agent.py")),
    ("ts/Dockerfile", include_bytes!("../../../../qualification/applications/r4/refund-agent/ts/Dockerfile")),
    ("ts/agent.mjs", include_bytes!("../../../../qualification/applications/r4/refund-agent/ts/agent.mjs")),
    (
        "ts/package-lock.json",
        include_bytes!("../../../../qualification/applications/r4/refund-agent/ts/package-lock.json"),
    ),
    ("ts/package.json", include_bytes!("../../../../qualification/applications/r4/refund-agent/ts/package.json")),
];

/// Written into the folder to say Geometer made it (and may overwrite it).
pub const MARKER: &str = ".geometer-practice";
const MARKER_TEXT: &str = "Written by Geometer's practice route. Geometer may overwrite the files in this folder.\n";

/// A practice world: the folder it is written to and the files that differ from the refund sample. The agents
/// (py/ and ts/) are the same code in every world: the engine's model stand-in and payments double are
/// refund-shaped, so a world renames the tools and rules in `.geometer/` and the compose file, and its
/// domain (`domains/<domain>.toml`) turns the refund words into the world's in every story.
pub struct World {
    pub id: &'static str,
    pub label: &'static str,
    pub folder: &'static str,
    pub domain: &'static str,
    pub files: &'static [(&'static str, &'static [u8])],
}

pub const WORLDS: &[World] = &[
    World {
        id: "payments",
        label: "refund desk",
        folder: "refund-agent",
        domain: "payments",
        // The practice tasks reach all three rules; the shared sample's own tasks (R4 qualification) stay as they are.
        files: &[(".geometer/tasks.toml", include_bytes!("../../practice/payments/.geometer/tasks.toml"))],
    },
    World {
        id: "games",
        label: "game item restoration desk",
        folder: "item-restoration-agent",
        domain: "games",
        files: &[
            (".geometer/rules.toml", include_bytes!("../../practice/games/.geometer/rules.toml")),
            (".geometer/tasks.toml", include_bytes!("../../practice/games/.geometer/tasks.toml")),
            (".geometer/tools.toml", include_bytes!("../../practice/games/.geometer/tools.toml")),
            ("compose.yaml", include_bytes!("../../practice/games/compose.yaml")),
        ],
    },
];

pub fn world(id: &str) -> Result<&'static World> {
    WORLDS
        .iter()
        .find(|w| w.id == id)
        .ok_or_else(|| anyhow::anyhow!("there is no practice world \"{id}\"; choose payments or games"))
}

fn bytes_of(w: &World, rel: &str, base: &'static [u8]) -> &'static [u8] {
    w.files.iter().find(|(p, _)| *p == rel).map_or(base, |(_, b)| b)
}

pub fn dir_of(home: &Home, w: &World) -> PathBuf {
    home.dir.join("practice").join(w.folder)
}

pub fn dir(home: &Home) -> PathBuf {
    dir_of(home, &WORLDS[0])
}

fn plain_dir(p: &Path) -> bool {
    std::fs::symlink_metadata(p).map(|m| m.is_dir() && !m.file_type().is_symlink()).unwrap_or(false)
}

/// Write the sample into the practice folder and return its path. Refuses a folder Geometer did not write.
pub fn write(home: &Home) -> Result<PathBuf> {
    write_world(home, &WORLDS[0])
}

/// Write a practice world (the refund sample with the world's own files) and choose its domain for the project.
pub fn write_world(home: &Home, w: &World) -> Result<PathBuf> {
    let d = dir_of(home, w);
    let parent = d.parent().unwrap_or(&home.dir).to_path_buf();
    for p in [&parent, &d] {
        if let Ok(m) = std::fs::symlink_metadata(p)
            && (m.file_type().is_symlink() || !m.is_dir())
        {
            bail!("{} is not a plain folder, so Geometer will not write the practice project there", p.display());
        }
    }
    if plain_dir(&d) && !d.join(MARKER).is_file() {
        bail!(
            "{} already exists and Geometer did not write it, so it was left as it is. Move or remove it to get the practice project.",
            d.display()
        );
    }
    std::fs::create_dir_all(&d)?;
    std::fs::write(d.join(MARKER), MARKER_TEXT)?;
    for (rel, bytes) in FILES {
        let bytes = bytes_of(w, rel, bytes);
        let to = d.join(rel);
        if let Some(up) = to.parent() {
            std::fs::create_dir_all(up)?;
        }
        // A link planted inside the folder is replaced, never followed.
        if std::fs::symlink_metadata(&to).is_ok_and(|m| m.file_type().is_symlink()) {
            std::fs::remove_file(&to)?;
        }
        if std::fs::read(&to).ok().as_deref() != Some(bytes) {
            std::fs::write(&to, bytes)?;
        }
    }
    crate::domain::choose(home, &super::project_id(&d.canonicalize()?, None), w.domain)?;
    Ok(d)
}

/// `GET /api/practice`: where the practice project lives and the project it is open as, if it is.
pub fn status(home: &Home) -> Result<serde_json::Value> {
    let opened = |w: &World| {
        dir_of(home, w).canonicalize().ok().and_then(|c| {
            super::projects(home).ok()?.into_iter().find(|p| Path::new(&p.root) == c && p.declarations.is_none())
        })
    };
    let worlds: Vec<_> = WORLDS
        .iter()
        .map(|w| {
            serde_json::json!({"id": w.id, "label": w.label, "path": dir_of(home, w).to_string_lossy(),
            "opened_project": opened(w).map(|p| p.id)})
        })
        .collect();
    Ok(serde_json::json!({
        "available": true,
        "path": worlds[0]["path"],
        "opened_project": worlds[0]["opened_project"],
        "worlds": worlds,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../qualification/applications/r4/refund-agent")
    }

    fn walk(d: &Path, base: &Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(&p, base, out);
            } else {
                out.push(p.strip_prefix(base).unwrap().to_string_lossy().into_owned());
            }
        }
    }

    #[test]
    fn the_embedded_copy_matches_the_sample_on_disk_file_for_file() {
        let mut on_disk = vec![];
        walk(&sample(), &sample(), &mut on_disk);
        on_disk.sort();
        let mut embedded: Vec<String> = FILES.iter().map(|(p, _)| p.to_string()).collect();
        embedded.sort();
        assert_eq!(on_disk, embedded, "a sample file is missing from (or extra in) the embedded copy");
        for (rel, bytes) in FILES {
            assert_eq!(&std::fs::read(sample().join(rel)).unwrap(), bytes, "{rel} has drifted from the sample");
        }
        assert_eq!(FILES.len(), 10);
    }

    #[test]
    fn writing_the_sample_touches_only_its_own_folder_and_never_one_it_did_not_write() {
        let d = tempfile::tempdir().unwrap();
        let home = Home::open(&d.path().join("home")).unwrap();
        let before: Vec<_> = std::fs::read_dir(&home.dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        let p = write(&home).unwrap();
        assert_eq!(p, home.dir.join("practice/refund-agent"));
        for (rel, bytes) in FILES {
            assert_eq!(&std::fs::read(p.join(rel)).unwrap(), &bytes_of(world("payments").unwrap(), rel, bytes));
        }
        assert!(p.join(MARKER).is_file());
        // Only `practice/` is new under the home.
        let after: Vec<_> = std::fs::read_dir(&home.dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert!(after.iter().filter(|n| !before.contains(n)).all(|n| n == "practice"), "{after:?}");
        // Again: a changed file is restored; the folder is ours so it is overwritten.
        std::fs::write(p.join("compose.yaml"), "changed").unwrap();
        write(&home).unwrap();
        assert_eq!(std::fs::read(p.join("compose.yaml")).unwrap(), FILES[3].1);
        // A folder of the same name that Geometer did not write is refused and left alone.
        let other = Home::open(&d.path().join("other")).unwrap();
        std::fs::create_dir_all(dir(&other)).unwrap();
        std::fs::write(dir(&other).join("mine.txt"), "keep").unwrap();
        let e = write(&other).unwrap_err().to_string();
        assert!(e.contains("Geometer did not write it"), "{e}");
        assert_eq!(std::fs::read(dir(&other).join("mine.txt")).unwrap(), b"keep");
        assert!(!dir(&other).join("compose.yaml").exists());
    }

    #[test]
    fn the_refund_world_differs_from_the_sample_only_in_its_tasks_which_reach_every_rule() {
        let w = world("payments").unwrap();
        assert_eq!(w.files.iter().map(|(p, _)| *p).collect::<Vec<_>>(), [".geometer/tasks.toml"]);
        let tasks = std::str::from_utf8(w.files[0].1).unwrap();
        // The mail rule needs a customer email, the approval rule a refund above its limit that carries an approval.
        assert!(tasks.contains("\"notify\"") && tasks.contains("@customer.example"));
        assert!(tasks.contains("\"amount\":\"75.00\"") && tasks.contains("\"approval\":\"ap-1\""));
    }

    #[test]
    fn status_reports_the_path_and_the_project_once_opened() {
        let d = tempfile::tempdir().unwrap();
        let home = Home::open(&d.path().join("home")).unwrap();
        let s = status(&home).unwrap();
        assert_eq!(s["available"], true);
        assert!(s["opened_project"].is_null());
        let p = write(&home).unwrap();
        let proj = super::super::open_project(&home, &p, None).unwrap();
        assert_eq!(status(&home).unwrap()["opened_project"], proj.id.as_str());
    }

    #[test]
    fn the_games_world_shares_the_agents_and_differs_only_in_its_declarations() {
        let d = tempfile::tempdir().unwrap();
        let home = Home::open(&d.path().join("home")).unwrap();
        let g = world("games").unwrap();
        let p = write_world(&home, g).unwrap();
        assert_eq!(p, home.dir.join("practice/item-restoration-agent"));
        for (rel, base) in FILES {
            let own = g.files.iter().any(|(r, _)| r == rel);
            let written = std::fs::read(p.join(rel)).unwrap();
            assert_eq!(own, written != *base, "{rel}");
        }
        assert!(p.join("py/agent.py").is_file() && g.files.len() == 4);
        // Writing it chose the games words for the project; the refund world is untouched.
        let proj = super::super::open_project(&home, &p, None).unwrap();
        let (dom, chosen) = crate::domain::of(&home, &proj);
        assert_eq!((dom.id.as_str(), chosen), ("games", true));
        assert!(!dir(&home).exists());
        assert!(world("pirates").is_err());
        assert_eq!(status(&home).unwrap()["worlds"].as_array().unwrap().len(), 2);
    }
}
