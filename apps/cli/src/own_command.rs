//! The words that start this `geo` again, for lines such as "Next, run: geo studio".
//!
//! `geo` comes in two ways: the one-line installer, which needs no Node, and npm, where a person can also run it once with `npx` and then has no
//! `geo` command. A line that names the wrong way does not work, so the line depends on where this program is.

use std::path::{Path, PathBuf};

/// The command that starts this `geo` again: `geo`, the path that the person typed when it is not on the PATH, or `npx -y @geometer/cli`.
pub fn own_command() -> String {
    let Ok(exe) = std::env::current_exe().map(|e| e.canonicalize().unwrap_or(e)) else { return "geo".into() };
    let typed = std::env::args().next().filter(|a| a.contains('/')).unwrap_or_else(|| exe.display().to_string());
    command_for(&exe, geo_on_path(&std::env::var_os("PATH").unwrap_or_default()).as_deref(), &typed)
}

/// The file behind the `geo` that a terminal finds. `npx` puts its own folder `node_modules/.bin` on the PATH while a command runs, and that
/// folder is gone from the PATH afterwards, so it does not count.
fn geo_on_path(path: &std::ffi::OsStr) -> Option<PathBuf> {
    let found = std::env::split_paths(path)
        .filter(|d| !d.ends_with("node_modules/.bin"))
        .map(|d| d.join("geo"))
        .find(|p| p.is_file())?;
    Some(found.canonicalize().unwrap_or(found))
}

fn command_for(exe: &Path, on_path: Option<&Path>, typed: &str) -> String {
    // With npm, `geo` on the PATH is the launcher <folder>/@geometer/cli/bin/geo.js, and this program is somewhere else under <folder>.
    let launcher_of = |p: &Path| {
        p.ends_with("@geometer/cli/bin/geo.js") && p.ancestors().nth(4).is_some_and(|folder| exe.starts_with(folder))
    };
    if on_path.is_some_and(|p| p == exe || launcher_of(p)) {
        "geo".into()
    } else if exe.components().any(|c| c.as_os_str() == "node_modules") {
        "npx -y @geometer/cli".into()
    } else {
        crate::mcp::shell_quote(typed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TYPED: &str = "/home/a/.local/bin/geo";

    fn said(exe: &str, on_path: Option<&str>) -> String {
        command_for(Path::new(exe), on_path.map(Path::new), TYPED)
    }

    #[test]
    fn the_command_is_one_that_works_for_each_way_to_install() {
        // The one-line installer, before and after its folder is on the PATH.
        let installed = "/home/a/.local/lib/geometer/0.2.3/bin/geo";
        assert_eq!(said(installed, Some(installed)), "geo");
        assert_eq!(said(installed, None), TYPED);
        assert_eq!(command_for(Path::new("/home/a b/geo"), None, "/home/a b/geo"), "'/home/a b/geo'");
        // An older `geo` on the PATH can lack the command that the line names.
        assert_eq!(said(installed, Some("/home/a/.local/lib/geometer/0.1.0/bin/geo")), TYPED);
        // npm install -g: `geo` starts the launcher of the same install.
        let global = "/opt/lib/node_modules/@geometer/cli/node_modules/@geometer/cli-linux-x64/bin/geo";
        assert_eq!(said(global, Some("/opt/lib/node_modules/@geometer/cli/bin/geo.js")), "geo");
        // npx: no `geo` stays on the PATH, or it is another install.
        let once = "/home/a/.npm/_npx/f00/node_modules/@geometer/cli-linux-x64/bin/geo";
        assert_eq!(said(once, None), "npx -y @geometer/cli");
        assert_eq!(said(once, Some("/opt/lib/node_modules/@geometer/cli/bin/geo.js")), "npx -y @geometer/cli");
        assert_eq!(said(once, Some(installed)), "npx -y @geometer/cli");
    }

    #[test]
    fn the_folder_that_npx_adds_to_the_path_does_not_count() {
        let t = tempfile::tempdir().unwrap();
        let (npx, own) = (t.path().join("node_modules/.bin"), t.path().join("bin"));
        for d in [&npx, &own] {
            std::fs::create_dir_all(d).unwrap();
            std::fs::write(d.join("geo"), "").unwrap();
        }
        assert_eq!(geo_on_path(npx.as_os_str()), None);
        let both = std::env::join_paths([&npx, &own]).unwrap();
        assert_eq!(geo_on_path(&both), Some(own.join("geo").canonicalize().unwrap()));
    }
}
