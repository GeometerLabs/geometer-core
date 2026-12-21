//! The GitHub Actions workflow that runs kept checks, from the one source file the user docs also include
//! (`docs/user/snippets/github-actions.yml`). The CLI prints it (`geo ci --snippet github`) and the workspace
//! offers it after a check is kept.

pub const GITHUB_ACTIONS: &str = include_str!("../../../docs/user/snippets/github-actions.yml");

/// Where the workflow file goes in a project.
pub const GITHUB_PATH: &str = ".github/workflows/geometer.yml";

/// What to say after a check is kept.
pub fn kept_hint() -> String {
    format!("To run kept checks in CI, add: {GITHUB_PATH} (copy from `geo ci --snippet github`)")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snippet_is_the_docs_example() {
        assert!(GITHUB_ACTIONS.starts_with("name: geometer\n"));
        assert!(GITHUB_ACTIONS.contains("ghcr.io/geometerlabs/geo:"));
        assert!(kept_hint().contains(".github/workflows/geometer.yml"));
    }
}
