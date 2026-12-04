//! A relative PATH entry names the rust-analyzer it finds as an absolute path, since
//! it later runs from the project's folder. Its own test binary, since it changes the
//! current folder and PATH. Skipped when no working rust-analyzer is installed.
#![cfg(unix)]
use std::fs;
use std::os::unix::fs::PermissionsExt;

use elo_ctx::map::scip;

#[test]
fn a_relative_path_entry_gives_an_absolute_binary() {
    let Some(real) = scip::available() else {
        eprintln!("rust-analyzer not installed: skipped");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(dir.path()).unwrap();
    fs::create_dir_all(base.join("tools")).unwrap();
    let wrapper = base.join("tools/rust-analyzer");
    fs::write(
        &wrapper,
        format!("#!/bin/sh\nexec '{}' \"$@\"\n", real.display()),
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_current_dir(&base).unwrap();
    // only the relative entry, and no home to fall back to
    std::env::set_var("PATH", "tools");
    std::env::set_var("HOME", base.join("nohome"));
    let found = scip::available().expect("the relative entry is found");
    assert!(found.is_absolute(), "{found:?}");
    assert_eq!(found, wrapper);
}
