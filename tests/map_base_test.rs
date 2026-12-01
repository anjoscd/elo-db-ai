use std::fs;
use std::path::Path;

use elo_ctx::map::{query_contains, query_file, raw_calls, sync, sync_file, Kind};

fn write(dir: &Path, rel: &str, body: &str) {
    let path = dir.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, body).unwrap();
}

#[test]
fn deno_serve_handler_entity_and_raw_call() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "server.ts",
        "Deno.serve(async (req) => {\n  foo();\n  return new Response(\"ok\");\n});\n",
    );
    let report = sync(dir.path(), None).unwrap();
    assert_eq!(report.indexed, 1);
    assert_eq!(report.unchanged, 0);
    let hits = query_contains(dir.path(), "Deno.serve#handler").unwrap();
    assert!(hits
        .hits
        .iter()
        .any(|e| e.name == "Deno.serve#handler@L1" && e.kind == Kind::Callback && e.line == 1));
    let calls = raw_calls(dir.path(), "Deno.serve#handler").unwrap();
    assert!(calls.iter().any(|(name, _)| name == "foo"));
}

#[test]
fn react_component_and_effect_callback() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "src/Botao.tsx",
        "export function Botao() {\n  useEffect(() => {\n    carregar();\n  });\n  return <button>ok</button>;\n}\n",
    );
    sync(dir.path(), None).unwrap();
    let entities = query_file(dir.path(), "src/Botao.tsx").unwrap();
    assert!(entities
        .hits
        .iter()
        .any(|e| e.name == "Botao" && e.kind == Kind::Component));
    assert!(entities
        .hits
        .iter()
        .any(|e| e.name == "useEffect#1@L2" && e.kind == Kind::Callback));
    let inner = raw_calls(dir.path(), "useEffect#1").unwrap();
    assert!(inner.iter().any(|(name, _)| name == "carregar"));
    let outer = raw_calls(dir.path(), "Botao").unwrap();
    assert!(outer.iter().any(|(name, _)| name == "useEffect"));
}

#[test]
fn sync_is_incremental() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "a.ts", "export function a() { return 1; }\n");
    write(dir.path(), "b.ts", "export function b() { return 2; }\n");
    let first = sync(dir.path(), None).unwrap();
    assert_eq!(first.indexed, 2);
    let second = sync(dir.path(), None).unwrap();
    assert_eq!(second.indexed, 0);
    assert_eq!(second.unchanged, 2);
    write(dir.path(), "b.ts", "export function b() { return 3; }\n");
    let third = sync(dir.path(), None).unwrap();
    assert_eq!(third.indexed, 1);
    assert_eq!(third.unchanged, 1);
    fs::remove_file(dir.path().join("a.ts")).unwrap();
    let fourth = sync(dir.path(), None).unwrap();
    assert_eq!(fourth.removed, 1);
    assert_eq!(fourth.unchanged, 1);
    assert!(query_file(dir.path(), "a.ts").unwrap().hits.is_empty());
}

#[test]
fn sync_skips_worktree_copies_and_hidden_folders() {
    let dir = tempfile::tempdir().unwrap();
    let wt = "gitdir: /repo/app/.git/worktrees/x\n";
    write(
        dir.path(),
        "app/a.ts",
        "export function realOne() { return 1; }\n",
    );
    // A repository of its own (.git folder) and a submodule are code to index.
    write(dir.path(), "lib/.git/HEAD", "ref: refs/heads/main\n");
    write(
        dir.path(),
        "lib/b.ts",
        "export function libOne() { return 2; }\n",
    );
    write(
        dir.path(),
        "shared/.git",
        "gitdir: ../.git/modules/shared\n",
    );
    write(
        dir.path(),
        "shared/s.ts",
        "export function subOne() { return 3; }\n",
    );
    // So is a known hidden config folder.
    write(
        dir.path(),
        ".storybook/main.ts",
        "export function storyOne() { return 4; }\n",
    );
    // A linked worktree and other hidden folders are copies.
    write(dir.path(), "app-wt/.git", wt);
    write(
        dir.path(),
        "app-wt/a.ts",
        "export function copyOne() { return 1; }\n",
    );
    write(
        dir.path(),
        ".copies/task/sub/a.ts",
        "export function hiddenOne() { return 1; }\n",
    );
    let report = sync(dir.path(), None).unwrap();
    assert_eq!(report.indexed, 4, "{report:?}");
    let found = |name: &str| !query_contains(dir.path(), name).unwrap().hits.is_empty();
    for name in ["realOne", "libOne", "subOne", "storyOne"] {
        assert!(found(name), "{name}");
    }
    assert!(!found("copyOne") && !found("hiddenOne"));
    // The hook's one-file update skips the same folders, at any depth.
    write(
        dir.path(),
        "app-wt/c.ts",
        "export function editedCopy() { return 1; }\n",
    );
    assert!(sync_file(dir.path(), Path::new("app-wt/c.ts")).is_err());
    write(
        dir.path(),
        ".copies/task/sub/d.ts",
        "export function editedHidden() { return 1; }\n",
    );
    assert!(sync_file(dir.path(), Path::new(".copies/task/sub/d.ts")).is_err());
    write(
        dir.path(),
        "app/c.ts",
        "export function editedReal() { return 1; }\n",
    );
    sync_file(dir.path(), Path::new("app/c.ts")).unwrap();
    assert!(found("editedReal"));
    // Asked for explicitly, a worktree is indexed, survives a full sync and stays fresh.
    sync(dir.path(), Some(Path::new("app-wt"))).unwrap();
    assert!(found("copyOne") && found("editedCopy"));
    sync(dir.path(), None).unwrap();
    assert!(found("copyOne"), "kept by the next full sync");
    write(
        dir.path(),
        "app-wt/e.ts",
        "export function laterCopy() { return 1; }\n",
    );
    sync_file(dir.path(), Path::new("app-wt/e.ts")).unwrap();
    assert!(found("laterCopy"));
}

#[test]
fn a_root_that_is_itself_a_worktree_is_indexed() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), ".git", "gitdir: /repo/main/.git/worktrees/me\n");
    write(
        dir.path(),
        "src/a.ts",
        "export function rootOne() { return 1; }\n",
    );
    assert_eq!(sync(dir.path(), None).unwrap().indexed, 1);
    write(
        dir.path(),
        "src/b.ts",
        "export function rootTwo() { return 2; }\n",
    );
    sync_file(dir.path(), Path::new("src/b.ts")).unwrap();
    assert!(!query_contains(dir.path(), "rootTwo")
        .unwrap()
        .hits
        .is_empty());
}

#[test]
fn worktree_detection_and_explicit_roots_keep_their_edges() {
    let dir = tempfile::tempdir().unwrap();
    let found = |name: &str| !query_contains(dir.path(), name).unwrap().hits.is_empty();
    // A submodule of a project that is itself a worktree, and a parent folder named
    // "worktrees", are not worktree copies.
    write(
        dir.path(),
        "sub/.git",
        "gitdir: /r/main/.git/worktrees/me/modules/sub\n",
    );
    write(
        dir.path(),
        "sub/a.ts",
        "export function inSub() { return 1; }\n",
    );
    write(
        dir.path(),
        "dep/.git",
        "gitdir: /Users/x/worktrees/app/.git/modules/dep\n",
    );
    write(
        dir.path(),
        "dep/a.ts",
        "export function inDep() { return 1; }\n",
    );
    write(
        dir.path(),
        "pkg/wt/.git",
        "gitdir: /r/main/.git/worktrees/wt\n",
    );
    write(
        dir.path(),
        "pkg/wt/a.ts",
        "export function inWt() { return 1; }\n",
    );
    sync(dir.path(), None).unwrap();
    assert!(found("inSub") && found("inDep") && !found("inWt"));
    // Asked for explicitly: a partial sync of its parent keeps it.
    sync(dir.path(), Some(Path::new("pkg/wt"))).unwrap();
    sync(dir.path(), Some(Path::new("pkg"))).unwrap();
    assert!(found("inWt"), "kept by a partial sync that covers it");
    // Folders the map skips stay skipped below an explicit root.
    write(
        dir.path(),
        "pkg/wt/node_modules/m/i.ts",
        "export function inModules() { return 1; }\n",
    );
    assert!(sync_file(dir.path(), Path::new("pkg/wt/node_modules/m/i.ts")).is_err());
    write(
        dir.path(),
        "pkg/wt/src/b.ts",
        "export function inWtSrc() { return 1; }\n",
    );
    sync_file(dir.path(), Path::new("pkg/wt/src/b.ts")).unwrap();
    assert!(found("inWtSrc") && !found("inModules"));
}

#[test]
fn the_hook_never_waits_for_a_busy_map() {
    let dir = tempfile::tempdir().unwrap();
    let found = |name: &str| !query_contains(dir.path(), name).unwrap().hits.is_empty();
    write(
        dir.path(),
        "pkg/wt/.git",
        "gitdir: /r/main/.git/worktrees/wt\n",
    );
    write(
        dir.path(),
        "pkg/wt/a.ts",
        "export function inWt() { return 1; }\n",
    );
    sync(dir.path(), Some(Path::new("pkg/wt"))).unwrap();
    assert!(found("inWt"));
    // A busy map: the skipped-folder check gives up at once instead of waiting.
    write(
        dir.path(),
        ".hidden/x.ts",
        "export function inHidden() { return 1; }\n",
    );
    let db = dir.path().join(".elo/map.db");
    let lock = rusqlite::Connection::open(&db).unwrap();
    lock.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let start = std::time::Instant::now();
    assert!(sync_file(dir.path(), Path::new(".hidden/x.ts")).is_err());
    assert!(
        start.elapsed() < std::time::Duration::from_secs(1),
        "{:?}",
        start.elapsed()
    );
    lock.execute_batch("ROLLBACK").unwrap();
    drop(lock);
}

#[test]
fn a_file_in_place_of_an_explicit_root_is_not_a_root() {
    let dir = tempfile::tempdir().unwrap();
    let found = |name: &str| !query_contains(dir.path(), name).unwrap().hits.is_empty();
    write(
        dir.path(),
        "dist/app.ts/a.ts",
        "export function inRoot() { return 1; }\n",
    );
    sync(dir.path(), Some(Path::new("dist/app.ts"))).unwrap();
    assert!(found("inRoot"));
    fs::remove_dir_all(dir.path().join("dist/app.ts")).unwrap();
    write(
        dir.path(),
        "dist/app.ts",
        "export function inDist() { return 1; }\n",
    );
    assert!(sync_file(dir.path(), Path::new("dist/app.ts")).is_err());
    assert!(!found("inDist"));
}

#[cfg(unix)]
#[test]
fn a_link_on_the_way_to_an_explicit_root_is_not_followed() {
    let dir = tempfile::tempdir().unwrap();
    let found = |name: &str| !query_contains(dir.path(), name).unwrap().hits.is_empty();
    write(
        dir.path(),
        "pkg/wt/.git",
        "gitdir: /r/main/.git/worktrees/wt\n",
    );
    write(
        dir.path(),
        "pkg/wt/a.ts",
        "export function inWt() { return 1; }\n",
    );
    sync(dir.path(), Some(Path::new("pkg/wt"))).unwrap();
    assert!(found("inWt"));
    // The link target is a hidden folder, which the map skips: only following the link
    // would index it.
    let other = dir.path().join(".other");
    write(
        dir.path(),
        ".other/wt/b.ts",
        "export function viaLink() { return 1; }\n",
    );
    fs::rename(dir.path().join("pkg"), dir.path().join("pkg-old")).unwrap();
    std::os::unix::fs::symlink(&other, dir.path().join("pkg")).unwrap();
    sync(dir.path(), None).unwrap();
    assert!(!found("viaLink"), "the link pkg -> other is not walked");
}
