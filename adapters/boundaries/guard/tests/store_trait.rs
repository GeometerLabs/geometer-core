//! ADR-0052 slice 7: the engine talks to a `GuardStore` trait object, and no `rusqlite` type appears outside
//! `store/sqlite.rs`, so another database can implement the trait without touching the engine.

mod harness;
use geo_guard::store::GuardStore;
use harness::*;
use std::sync::Arc;

fn rs_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            rs_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

#[test]
fn nothing_outside_the_sqlite_store_names_rusqlite() {
    let src = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = vec![];
    rs_files(&src, &mut files);
    assert!(files.len() > 15);
    let mut offenders = vec![];
    for f in files {
        if f.ends_with("store/sqlite.rs") {
            continue;
        }
        let text = std::fs::read_to_string(&f).unwrap();
        if text.contains("rusqlite") {
            offenders.push(f.display().to_string());
        }
    }
    assert!(offenders.is_empty(), "rusqlite named outside store/sqlite.rs: {offenders:?}");
    // The engine itself only knows the trait for everything but opening the SQLite file in `Guard::new`.
    let engine = std::fs::read_to_string(src.join("engine.rs")).unwrap();
    assert!(engine.contains("Arc<dyn GuardStore>"));
    assert_eq!(engine.matches("SqliteStore").count(), 1, "the engine opens SqliteStore once, in Guard::new");
}

#[test]
fn a_running_guard_holds_its_store_as_a_trait_object() {
    let d = double();
    let g = start(Opts::new("enforce", &d, bundle(BundleOpts::default())));
    let store: &Arc<dyn GuardStore> = &g.guard.store;
    assert!(store.active().unwrap().is_some());
    if pg::enabled() {
        assert!(store.sqlite().is_none());
        assert_eq!(store.schema_version().unwrap(), geo_guard::store::pg::schema_version());
    } else {
        assert!(store.sqlite().is_some(), "backup needs the SQLite file");
        assert_eq!(store.schema_version().unwrap(), geo_guard::store::SCHEMA_VERSION);
    }
}
