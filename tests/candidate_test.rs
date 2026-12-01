//! An item written by an agent stops going in full once the owner rates it `bad`.
use elo_ctx::{
    hook,
    store::{NewItem, Store},
};
use serde_json::json;

fn prompt_output(dir: &std::path::Path) -> String {
    hook::prepare(
        "user-prompt-submit",
        &json!({"cwd": dir, "session_id": "s", "prompt": "como publicar o process_item"})
            .to_string(),
    )
    .unwrap()
    .unwrap_or_default()
}

#[test]
fn an_agent_item_the_owner_rated_bad_becomes_a_pointer() {
    for origin in ["agent", "user"] {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::create(dir.path()).unwrap();
        std::fs::write(
            dir.path().join("elo.toml"),
            "[workspace]\nfull_min_score = 0\n",
        )
        .unwrap();
        store
            .insert_item(&NewItem {
                id: "R",
                kind: "rule",
                scope: "global",
                title: "Publicar",
                body: "Corpo que so aparece completo zxqw.",
                origin,
            })
            .unwrap();
        store
            .conn
            .execute(
                "UPDATE items SET triggers=?1",
                [
                    json!({"paths":[],"keywords":["process_item", "publicar"],"always":false})
                        .to_string(),
                ],
            )
            .unwrap();
        assert!(prompt_output(dir.path()).contains("zxqw"), "{origin}");
        store.record_feedback("R", false).unwrap();
        // A new session, so the item is not skipped as already served.
        let out = hook::prepare(
            "user-prompt-submit",
            &json!({"cwd": dir.path(), "session_id": "s2", "prompt": "como publicar o process_item"})
                .to_string(),
        )
        .unwrap()
        .unwrap_or_default();
        assert_eq!(out.contains("zxqw"), origin == "user", "{origin}: {out}");
        if origin == "agent" {
            assert!(out.contains("R"), "pointer expected: {out}");
        }
    }
}

fn hook_event(
    dir: &std::path::Path,
    event: &str,
    session: &str,
    extra: serde_json::Value,
) -> String {
    let mut input = json!({"cwd": dir, "session_id": session});
    for (key, value) in extra.as_object().unwrap() {
        input[key] = value.clone();
    }
    hook::prepare(event, &input.to_string())
        .unwrap()
        .unwrap_or_default()
}

fn setup_candidate(dir: &std::path::Path) -> Store {
    let store = Store::create(dir).unwrap();
    std::fs::write(dir.join("elo.toml"), "[workspace]\nfull_min_score = 0\n").unwrap();
    for (id, origin) in [("R", "agent"), ("U", "user")] {
        store
            .insert_item(&NewItem {
                id,
                kind: "rule",
                scope: "global",
                title: "Publicar",
                body: "Corpo que so aparece completo zxqw.",
                origin,
            })
            .unwrap();
    }
    store
        .conn
        .execute(
            "UPDATE items SET triggers=?1 WHERE id='R'",
            [
                json!({"paths":[],"keywords":["process_item", "publicar"],"always":false})
                    .to_string(),
            ],
        )
        .unwrap();
    store
}

fn open_in(dir: &std::path::Path, session: &str, command: &str, output: &str) {
    hook_event(
        dir,
        "post-tool-use",
        session,
        json!({"tool_name": "Bash", "tool_input": {"command": command},
               "tool_response": {"stdout": output, "stderr": ""}}),
    );
}

fn opens(store: &Store) -> i64 {
    store
        .conn
        .query_row("SELECT COUNT(*) FROM item_access", [], |r| r.get(0))
        .unwrap_or(0)
}

#[test]
fn opening_a_pointer_confirms_an_agent_item_held_back_for_disuse() {
    let dir = tempfile::tempdir().unwrap();
    let store = setup_candidate(dir.path());
    // Three earlier sessions with R in full and no usage: held back for disuse.
    for session in ["old1", "old2", "old3"] {
        store
            .conn
            .execute(
                "INSERT INTO injections(session_id,event_seq,item_id,mode,kind,scope,at,via)
                 VALUES (?1,1,'R','full','rule','global',strftime('%s','now')-100,'prompt')",
                [session],
            )
            .unwrap();
    }
    let prompt = json!({"prompt": "como publicar o process_item"});
    for (n, session) in ["s1", "s2", "s3"].iter().enumerate() {
        let out = hook_event(dir.path(), "user-prompt-submit", session, prompt.clone());
        assert!(!out.contains("zxqw"), "held back: {out}");
        assert!(out.contains("elo context global --ids R"), "{out}");
        // Text that only names the item, or an elo that never ran, is not an open.
        open_in(
            dir.path(),
            session,
            "echo elo context global --ids R",
            "elo context global --ids R",
        );
        open_in(
            dir.path(),
            session,
            "echo R; false && elo context global --ids R",
            "R",
        );
        open_in(
            dir.path(),
            session,
            "cat <<'EOF'\nelo context global --ids R\nEOF",
            "elo context global --ids R",
        );
        open_in(dir.path(), session, "elo explain R", "id: R\nkind: rule");
        assert_eq!(opens(&store), n as i64, "nothing yet in {session}");
        // U was never pointed to; R is opened twice but counts once.
        let shown = "[rule · global] R: Corpo que so aparece completo zxqw.\n[rule · global] U: Corpo que so aparece completo zxqw.";
        open_in(
            dir.path(),
            session,
            "~/.local/bin/elo context global --ids R,U",
            shown,
        );
        open_in(dir.path(), session, "elo context global --ids R", shown);
        assert_eq!(opens(&store), n as i64 + 1);
    }
    let out = hook_event(dir.path(), "user-prompt-submit", "s4", prompt);
    assert!(out.contains("zxqw"), "confirmed in 3 sessions: {out}");
}

#[test]
fn opening_never_undoes_an_owner_bad() {
    let dir = tempfile::tempdir().unwrap();
    let store = setup_candidate(dir.path());
    store.record_feedback("R", false).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let prompt = json!({"prompt": "como publicar o process_item"});
    for session in ["s1", "s2", "s3", "s4"] {
        let out = hook_event(dir.path(), "user-prompt-submit", session, prompt.clone());
        assert!(!out.contains("zxqw"), "{session}: {out}");
        open_in(
            dir.path(),
            session,
            "elo context global --ids R",
            "R: Corpo que so aparece completo zxqw.",
        );
    }
    assert_eq!(opens(&store), 4, "opens are recorded");
    let out = hook_event(dir.path(), "user-prompt-submit", "s5", prompt);
    assert!(
        !out.contains("zxqw"),
        "but a bad still needs real usage or a good: {out}"
    );
}

#[test]
fn an_open_long_after_the_pointer_does_not_count() {
    let dir = tempfile::tempdir().unwrap();
    let store = setup_candidate(dir.path());
    store.record_feedback("R", false).unwrap();
    hook_event(
        dir.path(),
        "user-prompt-submit",
        "s1",
        json!({"prompt": "como publicar o process_item"}),
    );
    for _ in 0..elo_ctx::usage::OPEN_WINDOW {
        open_in(dir.path(), "s1", "ls", "");
    }
    open_in(
        dir.path(),
        "s1",
        "elo context global --ids R",
        "R: Corpo que so aparece completo zxqw.",
    );
    assert_eq!(opens(&store), 0);
}

#[test]
fn pointers_opened_counts_only_opens_after_a_delivery_of_the_period() {
    let dir = tempfile::tempdir().unwrap();
    let store = setup_candidate(dir.path());
    elo_ctx::usage::record_opens(dir.path(), "s1", 1, &[], "").unwrap();
    store
        .conn
        .execute_batch(elo_ctx::usage::ACCESS_SQL)
        .unwrap();
    let now: i64 = store
        .conn
        .query_row("SELECT strftime('%s','now')", [], |r| r.get::<_, String>(0))
        .unwrap()
        .parse()
        .unwrap();
    // Opened yesterday; pointed again today and not opened.
    store
        .conn
        .execute_batch(&format!(
            "INSERT INTO injections(session_id,event_seq,item_id,mode,kind,scope,at,via)
             VALUES ('s1',1,'R','pointer','rule','global',{y},'prompt'),
                    ('s1',9,'R','pointer','rule','global',{t},'prompt');
             INSERT INTO item_access(session_id,item_id,at) VALUES ('s1','R',{y2});",
            y = now - 86400,
            y2 = now - 86000,
            t = now - 100
        ))
        .unwrap();
    assert_eq!(store.pointer_opens(Some(now - 3600)), Some((0, 1)));
    assert_eq!(store.pointer_opens(Some(now - 2 * 86400)), Some((1, 1)));
}
