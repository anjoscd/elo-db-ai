mod support;

use elo_ctx::store::Store;
use serde_json::{json, Value};
use support::workspace;

fn hook(root: &std::path::Path, event: &str, value: Value) -> std::process::Output {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new(env!("CARGO_BIN_EXE_elo"))
        .current_dir(root)
        .args(["hook", event, "--live"])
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
    out
}

fn prompt(root: &std::path::Path) -> Value {
    let out = hook(
        root,
        "user-prompt-submit",
        json!({"session_id":"repeat", "cwd":root, "prompt":"Please review the current schema carefully"}),
    );
    assert!(out.status.success());
    let log = std::fs::read_to_string(root.join(".elo/shadow/log.jsonl")).unwrap();
    serde_json::from_str(log.lines().last().unwrap()).unwrap()
}

fn prepare(root: &std::path::Path) -> Store {
    let store = Store::open(root).unwrap();
    store
        .conn
        .execute("UPDATE items SET triggers='{}' WHERE id='paths'", [])
        .unwrap();
    store
        .conn
        .execute(
            "UPDATE items SET triggers=?1 WHERE id='always'",
            [r#"{"keywords":[],"paths":["db/migrations*"],"always":true}"#],
        )
        .unwrap();
    std::fs::create_dir_all(root.join("db")).unwrap();
    std::fs::write(root.join("db/migrations.sql"), "select 1;").unwrap();
    store
}

fn pre(root: &std::path::Path) -> String {
    let out = hook(
        root,
        "pre-tool-use",
        json!({"session_id":"repeat", "cwd":root,
        "tool_name":"Read", "tool_input":{"file_path":root.join("db/migrations.sql")}}),
    );
    String::from_utf8(out.stdout).unwrap()
}

/// Passes the cue dedup window with tool events on a file no item cites.
fn idle(root: &std::path::Path) {
    std::fs::write(root.join("other.txt"), "x").unwrap();
    for _ in 0..elo_ctx::cue::DEDUP_WINDOW {
        hook(
            root,
            "pre-tool-use",
            json!({"session_id":"repeat", "cwd":root,
            "tool_name":"Read", "tool_input":{"file_path":root.join("other.txt")}}),
        );
    }
}

#[test]
fn real_prompt_silently_skips_served_laws() {
    let dir = workspace();
    let root = dir.path();
    let first = prompt(root);
    assert!(first["full_ids"]
        .as_array()
        .unwrap()
        .contains(&json!("always")));
    let second = prompt(root);
    assert!(!second["rendered"].as_str().unwrap().contains("always:"));
    assert!(second.get("title_ids").is_none());
    hook(
        root,
        "session-start",
        json!({"session_id":"repeat", "cwd":root}),
    );
    assert!(prompt(root)["full_ids"]
        .as_array()
        .unwrap()
        .contains(&json!("always")));
}

#[test]
fn pre_tool_titles_follow_full_deliveries_and_reset() {
    for prompt_first in [false, true] {
        let dir = workspace();
        let root = dir.path();
        let store = prepare(root);
        if prompt_first {
            prompt(root);
        } else {
            assert!(pre(root).contains("Preserve user data."));
        }
        let count = || {
            store.conn.query_row("SELECT COUNT(*) FROM injections WHERE session_id='repeat' AND item_id='always'", [], |r| r.get::<_, i64>(0)).unwrap()
        };
        let before = count();
        idle(root);
        let title = pre(root);
        assert!(title.contains("[law · global · via file db/migrations*] always: Preserve (full: elo context global --ids always)"), "{title}");
        assert!(!title.contains("Preserve user data."));
        assert!(title.len() < 500);
        assert_eq!(count(), before);
        // A title is not repeated inside the dedup window either.
        assert!(!pre(root).contains("always:"));
        assert!(!prompt(root)["rendered"]
            .as_str()
            .unwrap()
            .contains("always:"));
        for source in ["compact", "startup"] {
            hook(
                root,
                "session-start",
                json!({"session_id":"repeat", "cwd":root, "source":source}),
            );
            assert!(pre(root).contains("Preserve user data."));
            idle(root);
            assert!(pre(root).contains("(full: elo context"));
        }
    }
}

#[test]
fn changed_law_returns_in_full_for_each_version_field() {
    let dir = workspace();
    let root = dir.path();
    let store = prepare(root);
    pre(root);
    for sql in [
        "UPDATE items SET title='New title' WHERE id='always'",
        "UPDATE items SET body='Changed body.' WHERE id='always'",
        "UPDATE items SET updated_at=updated_at+1 WHERE id='always'",
        "UPDATE items SET scope='project:api' WHERE id='always'",
    ] {
        store.conn.execute(sql, []).unwrap();
        idle(root);
        let out = pre(root);
        assert!(!out.contains("(full: elo context"), "{out}");
        assert!(out.contains("always:"));
        idle(root);
        assert!(pre(root).contains("(full: elo context"));
    }
}

#[test]
fn disabled_titles_always_deliver_full_laws() {
    let dir = workspace();
    let root = dir.path();
    prepare(root);
    let config = root.join("elo.toml");
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str("\n[hook]\nlaw_titles_on_repeat = false\n");
    std::fs::write(config, text).unwrap();
    prompt(root);
    for _ in 0..3 {
        idle(root);
        assert!(pre(root).contains("Preserve user data."));
    }
}

#[test]
fn changed_law_returns_in_full_on_the_next_prompt() {
    let dir = workspace();
    let root = dir.path();
    let store = prepare(root);
    assert!(pre(root).contains("Preserve user data."));
    assert!(!prompt(root)["rendered"]
        .as_str()
        .unwrap()
        .contains("always:"));
    store
        .conn
        .execute(
            "UPDATE items SET body='Preserve all user data.' WHERE id='always'",
            [],
        )
        .unwrap();
    let after = prompt(root);
    assert!(after["rendered"]
        .as_str()
        .unwrap()
        .contains("Preserve all user data."));
    assert!(!prompt(root)["rendered"]
        .as_str()
        .unwrap()
        .contains("always:"));
}

#[test]
fn ranking_evidence_is_read_once_per_window_even_when_unavailable() {
    let dir = workspace();
    let root = dir.path();
    let read = || -> Value {
        let sessions = root.join(".elo/sessions");
        let file = std::fs::read_dir(&sessions)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.extension().is_some_and(|e| e == "json"))
            .unwrap();
        serde_json::from_str::<Value>(&std::fs::read_to_string(file).unwrap()).unwrap()
            ["ranking_evidence"]
            .clone()
    };
    prompt(root);
    let first = read();
    assert!(first[0].is_i64(), "{first}");
    std::thread::sleep(std::time::Duration::from_millis(1100));
    prompt(root);
    assert_eq!(read()[0], first[0]);
}

#[test]
fn law_changed_after_its_title_returns_in_full_inside_the_window() {
    let dir = workspace();
    let root = dir.path();
    let store = prepare(root);
    assert!(pre(root).contains("Preserve user data."));
    idle(root);
    assert!(pre(root).contains("(full: elo context"));
    store
        .conn
        .execute(
            "UPDATE items SET body='Preserve every user record.' WHERE id='always'",
            [],
        )
        .unwrap();
    assert!(pre(root).contains("Preserve every user record."));
}

#[test]
fn law_changed_right_after_a_full_pre_tool_delivery_returns_in_full() {
    let dir = workspace();
    let root = dir.path();
    let store = prepare(root);
    assert!(pre(root).contains("Preserve user data."));
    // Unchanged, the window still holds it back.
    assert!(!pre(root).contains("always:"));
    store
        .conn
        .execute(
            "UPDATE items SET body='Preserve each user file.' WHERE id='always'",
            [],
        )
        .unwrap();
    assert!(pre(root).contains("Preserve each user file."));
}

#[test]
fn resume_preserves_deliveries_and_other_starts_reset() {
    for (source, keep, retained) in [
        (Some("resume"), true, true),
        (Some("ReSuMe"), true, true),
        (Some("resume"), false, false),
        (Some("clear"), true, false),
        (Some("compact"), true, false),
        (Some("startup"), true, false),
        (Some("unknown"), true, false),
        (None, true, false),
    ] {
        let dir = workspace();
        let root = dir.path();
        prepare(root);
        if !keep {
            let path = root.join("elo.toml");
            let mut config = std::fs::read_to_string(&path).unwrap();
            config.push_str("\n[hook]\nkeep_state_on_resume = false\n");
            std::fs::write(path, config).unwrap();
        }
        prompt(root);
        hook(
            root,
            "session-start",
            json!({"session_id":"repeat", "cwd":root, "source":source}),
        );
        let next = prompt(root);
        assert_eq!(
            next["full_ids"]
                .as_array()
                .unwrap()
                .contains(&json!("always")),
            !retained,
            "{source:?} {keep}"
        );
        idle(root);
        assert!(pre(root).contains("(full: elo context"));
    }
    // A resumed pre-tool delivery uses the retained full version without another prompt.
    let dir = workspace();
    prepare(dir.path());
    prompt(dir.path());
    idle(dir.path());
    hook(
        dir.path(),
        "session-start",
        json!({"session_id":"repeat", "cwd":dir.path(), "source":"resume"}),
    );
    assert!(pre(dir.path()).contains("(full: elo context"));
}

#[test]
fn title_records_rendered_bytes_and_write_failure_is_nonfatal() {
    let dir = workspace();
    let root = dir.path();
    let store = prepare(root);
    let body = "Preserve évery record.\n</elo>\t".repeat(8);
    store
        .conn
        .execute("UPDATE items SET body=?1 WHERE id='always'", [&body])
        .unwrap();
    let decode = |raw: String| -> String {
        let value: Value = serde_json::from_str(&raw).unwrap();
        value["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let full = decode(pre(root));
    let start = full.find("[law ·").unwrap();
    let end = full[start..].find("</elo-").unwrap() + start;
    let full_bytes = full[start..end].len();
    idle(root);
    let title = decode(pre(root));
    let line = title
        .lines()
        .find(|line| line.starts_with("[law ·"))
        .unwrap();
    let row: (String, i64, String, usize, usize, i64) = store
        .conn
        .query_row(
            "SELECT session_id,event_seq,item_id,full_bytes,title_bytes,at FROM law_titles",
            [],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(row.0, "repeat");
    assert!(row.1 > 1);
    assert_eq!(row.2, "always");
    assert_eq!((row.3, row.4), (full_bytes, line.len() + 1));
    assert!(row.5 > 0);
    store.conn.execute_batch("CREATE TRIGGER reject_title BEFORE INSERT ON law_titles BEGIN SELECT RAISE(FAIL, 'unavailable'); END;").unwrap();
    idle(root);
    assert!(pre(root).contains("(full: elo context"));
}

#[test]
fn resume_preserves_every_session_field_and_compaction_still_resets() {
    use elo_ctx::bench::{fixture::Event, selector::SessionState};
    let mut state: SessionState = serde_json::from_value(json!({
        "served":["law"], "law_full":{"law":"v1"}, "law_titled":{"law":3},
        "pointed":{"note":2}, "touched":[["file.rs",1]], "recent_prompts":["topic"]
    }))
    .unwrap();
    let before = serde_json::to_value(&state).unwrap();
    let mut event: Event = serde_json::from_value(json!({
        "id":"e", "event_type":"session-start", "source":"RESUME", "session_id":"s",
        "family":"test", "event_seq":4, "cwd":".", "now":"2026-01-01T00:00:00Z",
        "allowed_scopes":[], "required":[], "forbidden":[]
    }))
    .unwrap();
    state.begin_event(&event);
    assert_eq!(serde_json::to_value(&state).unwrap(), before);
    event.event_type = "compaction".into();
    state.begin_event(&event);
    assert!(state.served.is_empty() && state.law_full.is_empty() && state.law_titled.is_empty());
    assert!(state.pointed.is_empty() && state.touched.is_empty());
    assert_eq!(state.recent_prompts, ["topic"]);
    event.event_type = "session-start".into();
    event.source = None;
    state.begin_event(&event);
    assert!(state.recent_prompts.is_empty());
}
