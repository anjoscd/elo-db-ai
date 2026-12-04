//! Rust calls linked by rust-analyzer (SCIP) after tree-sitter. Skipped when no working
//! rust-analyzer is installed.
use std::fs;
use std::path::Path;

use elo_ctx::map::{query_calls, scip, sync, sync_file, sync_with, SyncOptions};

fn write(dir: &Path, rel: &str, body: &str) {
    let path = dir.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

const LIB: &str = "pub mod a;\n\npub fn top() {\n    let f = a::make();\n    f.go();\n    let n = 1u8;\n    n.count_ones();\n}\n";
const A: &str = "pub struct Foo;\n\npub fn make() -> Foo {\n    Foo\n}\n\nimpl Foo {\n    pub fn go(&self) {}\n}\n";

fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "Cargo.toml",
        "[package]\nname = \"scip-case\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n",
    );
    write(dir.path(), "src/lib.rs", LIB);
    write(dir.path(), "src/a.rs", A);
    dir
}

fn callers_of_go(root: &Path) -> Vec<(String, u32)> {
    query_calls(root, "go")
        .unwrap()
        .resolved
        .into_iter()
        .map(|hit| (hit.file, hit.line))
        .collect()
}

#[test]
fn rust_analyzer_links_what_tree_sitter_left_and_reuses_its_cache() {
    if scip::available().is_none() {
        eprintln!("rust-analyzer not installed: skipped");
        return;
    }
    let dir = project();
    let root = dir.path();
    let plain = sync(root, None).unwrap();
    assert_eq!(plain.scip_ran, 0);
    assert!(
        callers_of_go(root).is_empty(),
        "tree-sitter alone does not know the type of `f`"
    );

    let first = sync_with(
        root,
        None,
        SyncOptions {
            scip: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!((first.scip_ran, first.scip_failed), (1, 0));
    assert_eq!(callers_of_go(root), vec![("src/lib.rs".to_string(), 5)]);

    // Nothing changed: the cached index is reused, rust-analyzer does not run again.
    let again = sync_with(
        root,
        None,
        SyncOptions {
            scip: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!((again.scip_ran, again.scip_linked), (0, 0));
    assert_eq!(callers_of_go(root).len(), 1);

    // --scip-fresh runs it even so (what the fingerprint cannot see may have changed)
    let fresh = sync_with(
        root,
        None,
        SyncOptions {
            scip: true,
            scip_fresh: true,
        },
    )
    .unwrap();
    assert_eq!((fresh.scip_ran, fresh.scip_failed), (1, 0));
    assert_eq!(callers_of_go(root).len(), 1);

    // a result older than a day is not trusted any more
    let db = rusqlite::Connection::open(root.join(".elo/map.db")).unwrap();
    let key = "scip:";
    let text: String = db
        .query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
            row.get(0)
        })
        .unwrap();
    let mut cache: serde_json::Value = serde_json::from_str(&text).unwrap();
    let at = cache["at"].as_i64().unwrap();
    cache["at"] = serde_json::json!(at - 2 * 24 * 3600);
    db.execute(
        "UPDATE meta SET value = ?1 WHERE key = ?2",
        [cache.to_string(), key.to_string()],
    )
    .unwrap();
    drop(db);
    let stale = sync_with(
        root,
        None,
        SyncOptions {
            scip: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        stale.scip_ran, 1,
        "a cached result older than a day was reused"
    );

    // A hook edit re-resolves the file with tree-sitter only; the next sync runs
    // rust-analyzer again (the sources changed) and the call shifts one line down.
    write(root, "src/lib.rs", &format!("// moved\n{LIB}"));
    sync_file(root, Path::new("src/lib.rs")).unwrap();
    assert!(callers_of_go(root).is_empty());
    let after = sync_with(
        root,
        None,
        SyncOptions {
            scip: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(after.scip_ran, 1);
    assert_eq!(callers_of_go(root), vec![("src/lib.rs".to_string(), 6)]);
}

#[test]
fn a_partial_sync_never_applies_lines_from_a_file_the_map_has_not_read() {
    if scip::available().is_none() {
        eprintln!("rust-analyzer not installed: skipped");
        return;
    }
    let dir = project();
    let root = dir.path();
    write(root, "src/lib.rs", &format!("pub mod sub;\n{LIB}"));
    write(root, "src/sub/mod.rs", "pub fn s() {}\n");
    sync_with(
        root,
        None,
        SyncOptions {
            scip: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(callers_of_go(root), vec![("src/lib.rs".to_string(), 6)]);

    // lib.rs changes on disk, but only src/sub is synced: rust-analyzer reads the new
    // lib.rs, the map keeps the old one, so nothing of lib.rs is applied
    write(
        root,
        "src/lib.rs",
        &format!("pub mod sub;\n// moved\n{LIB}"),
    );
    write(root, "src/sub/mod.rs", "pub fn s() {}\npub fn t() {}\n");
    let partial = sync_with(
        root,
        Some(Path::new("src/sub")),
        SyncOptions {
            scip: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(partial.scip_ran, 1);
    // (the structural change re-resolved lib.rs with tree-sitter, so its old edge may
    // be gone; what must never appear is the new line on the old version)
    assert!(callers_of_go(root).iter().all(|(_, line)| *line == 6));

    let full = sync_with(
        root,
        None,
        SyncOptions {
            scip: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        full.scip_ran, 0,
        "the disk did not change: the index is reused"
    );
    assert_eq!(callers_of_go(root), vec![("src/lib.rs".to_string(), 7)]);
}

#[test]
fn links_of_a_project_whose_manifest_went_do_not_survive() {
    if scip::available().is_none() {
        eprintln!("rust-analyzer not installed: skipped");
        return;
    }
    let dir = project();
    let root = dir.path();
    let options = SyncOptions {
        scip: true,
        ..Default::default()
    };
    sync_with(root, None, options).unwrap();
    assert_eq!(callers_of_go(root).len(), 1);
    // no Cargo project any more: nothing checks that link, so it goes
    fs::remove_file(root.join("Cargo.toml")).unwrap();
    let after = sync_with(root, None, options).unwrap();
    assert_eq!(after.scip_ran, 0);
    assert!(callers_of_go(root).is_empty(), "an orphaned link stayed");
}

#[test]
fn without_a_cargo_project_rust_analyzer_never_runs() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "loose.rs", "fn a() { b(); }\nfn b() {}\n");
    let report = sync_with(
        dir.path(),
        None,
        SyncOptions {
            scip: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!((report.scip_ran, report.scip_missing), (0, false));
}
