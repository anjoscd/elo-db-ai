//! A file edited while rust-analyzer runs: its index matches neither version, so no
//! link applies, and the links of the run before must go too; so must they when
//! rust-analyzer stops working. Its own test binary,
//! since it puts a wrapper first on PATH. Skipped when no working rust-analyzer is
//! installed.
#![cfg(unix)]
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use elo_ctx::map::{query_calls, scip, sync_with, SyncOptions};

fn write(dir: &Path, rel: &str, body: &str) {
    let path = dir.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

const LIB: &str = "pub mod a;\n\npub fn top() {\n    let f = a::make();\n    f.go();\n}\n";
const A: &str = "pub struct Foo;\n\npub fn make() -> Foo {\n    Foo\n}\n\nimpl Foo {\n    pub fn go(&self) {}\n}\n";

fn callers_of_go(root: &Path) -> usize {
    query_calls(root, "go").unwrap().resolved.len()
}

#[test]
fn an_edit_during_the_run_drops_the_old_links_until_the_next_run() {
    let Some(real) = scip::available() else {
        eprintln!("rust-analyzer not installed: skipped");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[package]\nname = \"scip-edited\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n",
    );
    write(root, "src/lib.rs", LIB);
    write(root, "src/a.rs", A);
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
    assert_eq!(callers_of_go(root), 1);

    // a wrapper that runs the real one, then edits a file of the project, once
    let tools = tempfile::tempdir().unwrap();
    let mark = tools.path().join("edited-once");
    let wrapper = tools.path().join("rust-analyzer");
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nif [ \"$1\" = scip ] && [ ! -e '{mark}' ]; then\n  touch '{mark}'\n  '{real}' \"$@\"; s=$?\n  echo edited >> \"$2/notes.txt\"\n  exit $s\nfi\nexec '{real}' \"$@\"\n",
            mark = mark.display(),
            real = real.display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs = vec![tools.path().to_path_buf()];
    dirs.extend(std::env::split_paths(&path));
    // the only test of this binary, so no other thread reads PATH meanwhile
    std::env::set_var("PATH", std::env::join_paths(dirs).unwrap());

    // a file rust-analyzer may read changes, so it runs again, and is edited meanwhile
    write(root, "notes.txt", "start\n");
    let edited = sync_with(
        root,
        None,
        SyncOptions {
            scip: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!((edited.scip_ran, edited.scip_failed), (1, 1));
    assert!(mark.exists(), "the wrapper ran");
    assert_eq!(
        callers_of_go(root),
        0,
        "the old link stayed after an edited run"
    );

    // nothing is edited this time: the link comes back
    let next = sync_with(
        root,
        None,
        SyncOptions {
            scip: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!((next.scip_ran, next.scip_failed), (1, 0));
    assert_eq!(callers_of_go(root), 1);

    // rust-analyzer stops working and a file it reads changes: nothing can check the
    // old link any more, so it goes
    fs::write(&wrapper, "#!/bin/sh\nexit 1\n").unwrap();
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("PATH", tools.path());
    write(root, "notes.txt", "changed\n");
    let missing = sync_with(
        root,
        None,
        SyncOptions {
            scip: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(missing.scip_missing);
    assert_eq!(missing.scip_ran, 0);
    assert_eq!(callers_of_go(root), 0, "a link nothing can check stayed");

    // rust-analyzer works again: the very next sync runs it (no hour of waiting)
    std::env::set_var("PATH", &path);
    let back = sync_with(
        root,
        None,
        SyncOptions {
            scip: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!((back.scip_ran, back.scip_missing), (1, false));
    assert_eq!(callers_of_go(root), 1);

    // Someone else rewrites Cargo.lock while it runs: which lock the index used is
    // unknown, so it runs once more (the lock now stays) and then links.
    // (the project has no lock yet: the wrapper's write makes one appear, which
    // counts as a change too)
    let lock_mark = tools.path().join("lock-once");
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nif [ \"$1\" = scip ] && [ ! -e '{mark}' ]; then\n  touch '{mark}'\n  '{real}' \"$@\"; s=$?\n  printf '# written meanwhile\\n' >> \"$2/Cargo.lock\"\n  exit $s\nfi\nexec '{real}' \"$@\"\n",
            mark = lock_mark.display(),
            real = real.display(),
        ),
    )
    .unwrap();
    let mut dirs = vec![tools.path().to_path_buf()];
    dirs.extend(std::env::split_paths(&path));
    std::env::set_var("PATH", std::env::join_paths(dirs).unwrap());
    write(root, "notes.txt", "lock\n");
    let relocked = sync_with(
        root,
        None,
        SyncOptions {
            scip: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(lock_mark.exists(), "the wrapper ran");
    assert_eq!((relocked.scip_ran, relocked.scip_failed), (2, 0));
    assert_eq!(callers_of_go(root), 1);
}
