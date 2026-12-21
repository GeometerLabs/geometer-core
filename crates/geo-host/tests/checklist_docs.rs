//! The docs page `docs/user/agent-checklist.md` and the data file `checklist.toml` say the same thing: the same
//! items in the same order, with the same reason, pattern, method, status labels and today's status. A change to
//! one without the other fails here. (Pure text; no Docker.)

use geo_host::checklist;

fn page() -> String {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/user/agent-checklist.md");
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

#[test]
fn the_docs_page_lists_the_same_items_as_the_data_file() {
    let page = page();
    let c = checklist::get();
    let headings: Vec<&str> = page.lines().filter(|l| l.starts_with("### ")).collect();
    assert_eq!(headings.len(), c.items.len(), "the page has {} items, the file {}", headings.len(), c.items.len());
    for (item, h) in c.items.iter().zip(&headings) {
        let line = {
            let mut ch = item.line.chars();
            ch.next().map(|f| f.to_uppercase().collect::<String>() + ch.as_str()).unwrap_or_default()
        };
        assert_eq!(*h, format!("### {} | {line}", item.id.replace('_', "-")), "heading of {}", item.id);
        for (label, text) in [
            ("Why it matters.", &item.why),
            ("How builders do it.", &item.pattern),
            ("How Geometer checks it.", &item.how),
        ] {
            assert!(
                page.contains(&format!("**{label}** {text}\n")),
                "{}: the page's \"{label}\" differs from checklist.toml",
                item.id
            );
        }
        let mut today =
            if item.engine == "gap" { "Not checkable yet.".to_string() } else { "Checked today.".to_string() };
        if !item.gap.is_empty() {
            today.push_str(&format!(" Not covered yet: {}", item.gap));
        }
        assert!(
            page.contains(&format!("**Today.** {today}\n")),
            "{}: today's status differs from checklist.toml",
            item.id
        );
    }
}

#[test]
fn the_docs_page_names_every_status_label() {
    let page = page();
    let l = &checklist::get().labels;
    for label in [&l.held, &l.broke, &l.partial, &l.not_checked, &l.not_checkable] {
        assert!(page.contains(&format!("| {label} |")), "the statuses table lacks \"{label}\"");
    }
}

#[test]
fn the_docs_page_is_registered_and_free_of_words_the_site_never_uses() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/user");
    let order = std::fs::read_to_string(dir.join("order.json")).unwrap();
    assert!(order.contains("\"agent-checklist\""), "order.json lacks the page");
    let page = page().to_lowercase();
    let toml = include_str!("../checklist.toml")
        .lines()
        .filter(|l| !l.starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();
    for text in [&page, &toml] {
        for banned in [" safe ", "safer", "safely", "guarantee", "proves", "%"] {
            assert!(!text.contains(banned), "found {banned:?}");
        }
    }
}
