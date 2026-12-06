use elo_ctx::store::Store;
use elo_ctx::write::{add_at, forget_at, supersede_at, NewEntry};
use std::process::{Command, Output};
use tempfile::TempDir;

const NOW: i64 = 1_800_000_000;

fn setup(ids: &[&str]) -> (TempDir, Store) {
    let dir = TempDir::new().unwrap();
    let mut store = Store::create(dir.path()).unwrap();
    for id in ids {
        add_at(
            &mut store,
            &NewEntry {
                kind: "note".into(),
                scope: "global".into(),
                title: (*id).into(),
                body: "body".into(),
                triggers: vec![],
                importance: 0.5,
                supersedes: None,
                expires_at: None,
                id: Some((*id).into()),
                as_user: false,
            },
            NOW,
        )
        .unwrap();
    }
    for pair in ids.windows(2) {
        supersede_at(&mut store, pair[0], pair[1], NOW).unwrap();
    }
    (dir, store)
}

fn run(dir: &TempDir, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_elo"))
        .current_dir(dir.path())
        .args(args)
        .output()
        .unwrap()
}

fn status(store: &Store, id: &str) -> String {
    store
        .conn
        .query_row("SELECT status FROM items WHERE id = ?1", [id], |r| r.get(0))
        .unwrap()
}

fn chain(dir: &TempDir, id: &str, expected: &[&str]) {
    let output = run(dir, &["forget", "--chain", id]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    let mut lines: Vec<_> = text.lines().collect();
    assert_eq!(
        lines.pop().unwrap(),
        format!("{} items archived (tombstones kept)", expected.len())
    );
    assert_eq!(lines, expected);
}

#[test]
fn archived_predecessor_allows_simple_forget() {
    let (_dir, mut store) = setup(&["a", "b"]);
    forget_at(&mut store, "a", NOW).unwrap();
    forget_at(&mut store, "b", NOW).unwrap();
    assert_eq!(status(&store, "b"), "archived");
}

#[test]
fn live_predecessor_refuses_with_chain_hint() {
    let (_dir, mut store) = setup(&["a", "b"]);
    let err = forget_at(&mut store, "b", NOW).unwrap_err();
    assert!(err
        .to_string()
        .contains("use `elo forget --chain b` to archive the whole chain"));
    assert_eq!(status(&store, "a"), "superseded");
    assert_eq!(status(&store, "b"), "active");
}

#[test]
fn chain_archives_two_and_is_repeatable() {
    let (dir, store) = setup(&["a", "b"]);
    chain(&dir, "b", &["a", "b"]);
    for id in ["a", "b"] {
        assert_eq!(status(&store, id), "archived");
    }
    chain(&dir, "b", &[]);
}

#[test]
fn chain_archives_three_without_touching_successor() {
    let (dir, store) = setup(&["a", "b", "c", "d"]);
    chain(&dir, "c", &["a", "b", "c"]);
    for id in ["a", "b", "c"] {
        assert_eq!(status(&store, id), "archived");
    }
    assert_eq!(status(&store, "d"), "active");
    let link: String = store
        .conn
        .query_row("SELECT superseded_by FROM items WHERE id = 'c'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(link, "d");
}

#[test]
fn chain_crosses_archived_items_and_handles_cycles() {
    let (dir, store) = setup(&["a", "b", "c"]);
    store
        .conn
        .execute(
            "UPDATE items SET status = 'archived' WHERE id IN ('b', 'c')",
            [],
        )
        .unwrap();
    store
        .conn
        .execute("UPDATE items SET superseded_by = 'a' WHERE id = 'c'", [])
        .unwrap();
    chain(&dir, "c", &["a"]);
    assert_eq!(status(&store, "a"), "archived");
}

#[test]
fn missing_chain_target_is_an_error() {
    let (dir, store) = setup(&["a"]);
    let output = run(&dir, &["forget", "--chain", "missing"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unknown item id: missing"));
    assert_eq!(status(&store, "a"), "active");
}

#[test]
fn chain_failure_rolls_back_all_archives() {
    let (dir, store) = setup(&["a", "b"]);
    store.conn.execute_batch("CREATE TRIGGER reject_archive BEFORE UPDATE OF status ON items WHEN NEW.id = 'b' AND NEW.status = 'archived' BEGIN SELECT RAISE(ABORT, 'archive rejected'); END;").unwrap();
    let output = run(&dir, &["forget", "--chain", "b"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("archive rejected"));
    assert_eq!(status(&store, "a"), "superseded");
    assert_eq!(status(&store, "b"), "active");
}

#[test]
fn expired_predecessor_still_blocks_simple_forget() {
    let (_dir, mut store) = setup(&["a", "b"]);
    store
        .conn
        .execute("UPDATE items SET status = 'expired' WHERE id = 'a'", [])
        .unwrap();
    assert!(forget_at(&mut store, "b", NOW).is_err());
    assert_eq!(status(&store, "b"), "active");
}

#[test]
fn chain_includes_branches_preserves_archived_timestamps_and_sweeps_expiry() {
    let (_dir, mut store) = setup(&["a", "b", "c", "d"]);
    store
        .conn
        .execute_batch(
            "UPDATE items SET superseded_by = 'c' WHERE id = 'a';
        UPDATE items SET superseded_by = NULL, status = 'archived' WHERE id = 'c';
        UPDATE items SET expires_at = 1 WHERE id = 'd';",
        )
        .unwrap();
    let ids = elo_ctx::write::forget_chain_at(&mut store, "c", NOW + 10).unwrap();
    assert_eq!(ids, ["a", "b"]);
    for id in ["a", "b", "c"] {
        assert_eq!(status(&store, id), "archived");
        let updated: i64 = store
            .conn
            .query_row("SELECT updated_at FROM items WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(updated, if id == "c" { NOW } else { NOW + 10 });
    }
    assert_eq!(status(&store, "d"), "expired");
}
