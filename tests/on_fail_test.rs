//! 0.3.17: items tied to `on:fail` come when a command or test fails, once per session.
mod support;

use elo_ctx::store::Store;
use serde_json::{json, Value};
use support::workspace;

fn hook(root: &std::path::Path, event: &str, value: Value) -> String {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new(env!("CARGO_BIN_EXE_elo"))
        .current_dir(root)
        .args(["hook", event, "--live", "--format", "claude"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(value.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn bash(root: &std::path::Path, event: &str, output: &str) -> String {
    hook(
        root,
        event,
        json!({"session_id":"fail", "cwd":root, "tool_name":"Bash",
               "tool_input":{"command":"cargo test"},
               "tool_response":{"stdout":output, "stderr":""}}),
    )
}

#[test]
fn a_failed_test_brings_the_on_fail_items_once() {
    let dir = workspace();
    let root = dir.path();
    let store = Store::open(root).unwrap();
    store
        .conn
        .execute(
            "UPDATE items SET triggers=?1 WHERE id='keyword'",
            [r#"{"keywords":["on:fail"],"paths":[],"always":false}"#],
        )
        .unwrap();
    drop(store);
    // A passing run brings nothing.
    assert!(
        !bash(root, "post-tool-use", "test result: ok. 3 passed; 0 failed")
            .contains("Check the schema")
    );
    let out = bash(
        root,
        "post-tool-use",
        "test result: FAILED. 2 passed; 1 failed",
    );
    assert!(
        out.contains("[law · global · on failure] keyword: Check the schema."),
        "{out}"
    );
    // Once per session.
    assert!(!bash(root, "post-tool-use-failure", "").contains("Check the schema"));
    // "on:fail" is not a word of the prompt.
    let out = hook(
        root,
        "user-prompt-submit",
        json!({"session_id":"other", "cwd":root, "prompt":"what to do on fail?"}),
    );
    assert!(!out.contains("Check the schema"), "{out}");
}

#[test]
fn the_failure_event_alone_is_enough() {
    let dir = workspace();
    let root = dir.path();
    Store::open(root)
        .unwrap()
        .conn
        .execute(
            "UPDATE items SET triggers=?1 WHERE id='keyword'",
            [r#"{"keywords":["on:fail"],"paths":[],"always":false}"#],
        )
        .unwrap();
    let out = bash(root, "post-tool-use-failure", "exit 1");
    assert!(out.contains("Check the schema."), "{out}");
}

fn ok(root: &std::path::Path, args: &[&str]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_elo"))
        .current_dir(root)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn an_intention_is_delivered_once_when_its_file_is_touched_then_expires() {
    let dir = workspace();
    let root = dir.path();
    std::fs::create_dir_all(root.join("db")).unwrap();
    std::fs::write(root.join("db/schema.sql"), "select 1;").unwrap();
    let out = ok(
        root,
        &[
            "add",
            "note",
            "--scope",
            "global",
            "--title",
            "Remind",
            "--body",
            "Bump the schema version.",
            "--triggers",
            "on:once",
            "--paths",
            "db/schema.sql",
            "--id",
            "intent",
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let touch = |session: &str| {
        hook(
            root,
            "pre-tool-use",
            json!({"session_id":session, "cwd":root, "tool_name":"Edit",
                   "tool_input":{"file_path":root.join("db/schema.sql")}}),
        )
    };
    assert!(touch("a").contains("Bump the schema version."));
    // Fulfilled: another session touching the file gets nothing.
    assert!(!touch("b").contains("Bump the schema version."));
}

#[test]
fn a_dated_item_goes_out_from_its_day_and_unknown_events_are_refused() {
    let dir = workspace();
    let root = dir.path();
    let add = |id: &str, trigger: &str| {
        ok(
            root,
            &[
                "add",
                "law",
                "--scope",
                "global",
                "--title",
                id,
                "--body",
                &format!("Body of {id}."),
                "--triggers",
                trigger,
                "--id",
                id,
                "--as-user",
            ],
        )
    };
    assert!(add("past", "on:2020-01-01").status.success());
    assert!(add("future", "on:2999-01-01").status.success());
    let out = hook(
        root,
        "user-prompt-submit",
        json!({"session_id":"d", "cwd":root, "prompt":"anything at all here"}),
    );
    assert!(out.contains("Body of past."), "{out}");
    assert!(!out.contains("Body of future."), "{out}");
    let bad = add("bad", "on:tuesday");
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("unknown event"));
    let law = ok(
        root,
        &[
            "add",
            "law",
            "--scope",
            "global",
            "--title",
            "L",
            "--body",
            "B.",
            "--triggers",
            "on:once",
            "--as-user",
        ],
    );
    assert!(!law.status.success());
}

#[test]
fn reading_failure_text_is_not_a_failure_and_other_projects_stay_out() {
    let dir = workspace();
    let root = dir.path();
    Store::open(root)
        .unwrap()
        .conn
        .execute(
            "UPDATE items SET triggers=?1 WHERE id='keyword'",
            [r#"{"keywords":["on:fail"],"paths":[],"always":false}"#],
        )
        .unwrap();
    let cat = hook(
        root,
        "post-tool-use",
        json!({"session_id":"r", "cwd":root, "tool_name":"Bash",
               "tool_input":{"command":"cat notes.md"},
               "tool_response":{"stdout":"test result: FAILED. 1 failed", "stderr":""}}),
    );
    assert!(!cat.contains("Check the schema"), "{cat}");
    // An item of a project the agent is not in does not come on a failure.
    Store::open(root)
        .unwrap()
        .conn
        .execute(
            "UPDATE items SET scope='project:other' WHERE id='keyword'",
            [],
        )
        .unwrap();
    let out = bash(root, "post-tool-use-failure", "exit 1");
    assert!(!out.contains("Check the schema"), "{out}");
}

#[test]
fn a_dated_note_goes_out_and_an_intention_goes_out_whole() {
    let dir = workspace();
    let root = dir.path();
    std::fs::create_dir_all(root.join("db")).unwrap();
    std::fs::write(root.join("db/schema.sql"), "select 1;").unwrap();
    let long = "Bump the schema version. ".repeat(40);
    let add = |id: &str, extra: &[&str]| {
        // A dated note is short: a long always item goes out as a pointer (index_over_bytes).
        let body = if id == "dated" {
            "dated: Bump the schema version.".to_string()
        } else {
            format!("{id}: {}", long.trim_end())
        };
        let mut args = vec![
            "add",
            "note",
            "--scope",
            "global",
            "--title",
            id,
            "--body",
            &body,
            "--id",
            id,
            "--as-user",
        ];
        args.extend_from_slice(extra);
        let out = ok(root, &args);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    add("dated", &["--triggers", "on:2020-01-01"]);
    add(
        "intent",
        &["--triggers", "on:once", "--paths", "db/schema.sql"],
    );
    let out = hook(
        root,
        "user-prompt-submit",
        json!({"session_id":"n", "cwd":root, "prompt":"anything at all here"}),
    );
    assert!(out.contains("dated: Bump"), "{out}");
    let out = hook(
        root,
        "pre-tool-use",
        json!({"session_id":"n", "cwd":root, "tool_name":"Edit",
               "tool_input":{"file_path":root.join("db/schema.sql")}}),
    );
    assert!(
        out.contains(&format!("intent: {}", long.trim_end())),
        "{out}"
    );
}
