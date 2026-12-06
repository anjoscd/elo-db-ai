mod support;

use elo_ctx::store::Store;
use serde_json::Value;
use support::{command, ok, workspace};

#[test]
fn synthetic_counts_and_since() {
    let dir = workspace();
    let store = Store::open(dir.path()).unwrap();
    store
        .conn
        .execute_batch(
            "\
        INSERT INTO injected_events VALUES ('s',1,100,100),('s',2,0,200),('s',3,60,300);
        INSERT INTO injections VALUES
          ('s',1,'always','full','law','global',100,'prompt'),
          ('s',1,'paths','full','law','global',100,'path'),
          ('s',1,'keyword','pointer','law','global',100,'prompt'),
          ('s',3,'keyword','pointer','law','global',300,'prompt');
        INSERT INTO auto_usage VALUES ('s',1,'always','law','global',400);
        UPDATE items SET updated_at=0;
    ",
        )
        .unwrap();
    store
        .conn
        .execute_batch(elo_ctx::usage::ACCESS_SQL)
        .unwrap();
    // An empty, readable log: no excerpts went out, so the summary component is zero.
    std::fs::create_dir_all(dir.path().join(".elo/shadow")).unwrap();
    std::fs::write(dir.path().join(".elo/shadow/log.jsonl"), "").unwrap();
    let g = store.gain(100, &dir.path().join(".elo")).unwrap();
    assert_eq!(
        (g.requests_seen, g.requests_with_content, g.abstentions),
        (3, 2, 1)
    );
    assert_eq!(g.injected_bytes, 160);
    assert_eq!(g.average_bytes, Some(80.0));
    assert_eq!(g.approximate_tokens, 40.0);
    assert_eq!(
        (g.full_items, g.pointers_offered, g.pointer_session_items),
        (2, 2, 1)
    );
    assert_eq!(g.pointers_opened, Some(0));
    assert_eq!(g.auto_used, 1);
    assert_eq!(g.usage_rate, Some(0.25));
    assert_eq!((g.laws, g.laws_prompt, g.laws_path), (2, 1, 1));
    assert_eq!(
        g.pointer_saved_bytes,
        Some(2 * "Check the schema.".len() as u64)
    );
    assert_eq!(g.summarized_saved_bytes, Some(0));
    assert_eq!(g.saved_bytes, Some(2 * "Check the schema.".len() as i64));
    assert!(g.text().lines().count() <= 15);
    let v: Value =
        serde_json::from_str(&ok(dir.path(), &["gain", "--since", "200", "--json"])).unwrap();
    assert_eq!(v["requests_seen"], 2);
    assert_eq!(v["injected_bytes"], 60);
    assert_eq!(v["auto_used"], 0);
    store
        .conn
        .execute("INSERT INTO item_access VALUES ('s','keyword',400)", [])
        .unwrap();
    let g = store.gain(100, &dir.path().join(".elo")).unwrap();
    assert_eq!(g.pointers_opened, Some(1));
    assert_eq!(g.pointer_saved_bytes, Some(0));
}

#[test]
fn unknown_history_is_not_a_saving() {
    let dir = workspace();
    let store = Store::open(dir.path()).unwrap();
    store
        .conn
        .execute_batch(
            "INSERT INTO injected_events VALUES ('s',1,10,100);
        INSERT INTO injections VALUES ('s',1,'keyword','pointer','law','global',100,'prompt');",
        )
        .unwrap();
    let data = dir.path().join(".elo");
    assert_eq!(store.gain(0, &data).unwrap().pointer_saved_bytes, None);
    store
        .conn
        .execute_batch(elo_ctx::usage::ACCESS_SQL)
        .unwrap();
    let g = store.gain(0, &data).unwrap();
    assert_eq!((g.pointer_saved_bytes, g.pointer_unmeasured), (Some(0), 1));
    store
        .conn
        .execute("UPDATE items SET updated_at=0", [])
        .unwrap();
    std::fs::create_dir_all(data.join("shadow")).unwrap();
    std::fs::write(
        data.join("shadow/log.jsonl"),
        "bad line\n{\"session_id\":\"s\",\"event_seq\":1,\"rendered\":\"0123456789\"}\n",
    )
    .unwrap();
    let g = store.gain(0, &data).unwrap();
    assert_eq!(g.summarized_saved_bytes, Some(0));
    assert_eq!(g.saved_bytes, Some("Check the schema.".len() as i64));
    let marker = "… (full: elo context global)";
    store
        .conn
        .execute(
            "UPDATE injected_events SET used_bytes=?1",
            [marker.len() as i64],
        )
        .unwrap();
    std::fs::write(
        data.join("shadow/log.jsonl"),
        serde_json::json!({"session_id":"s", "event_seq":1, "rendered":marker}).to_string(),
    )
    .unwrap();
    // A marker without a matching full delivery saves nothing countable.
    assert_eq!(
        store.gain(0, &data).unwrap().summarized_saved_bytes,
        Some(0)
    );
    store
        .conn
        .execute("DELETE FROM items WHERE id='keyword'", [])
        .unwrap();
    let g = store.gain(0, &data).unwrap();
    assert_eq!((g.pointer_saved_bytes, g.pointer_unmeasured), (Some(0), 1));
}

#[test]
fn empty_and_relative_window() {
    let dir = workspace();
    assert!(ok(dir.path(), &["gain"]).contains("no data"));
    let v: Value = serde_json::from_str(&ok(dir.path(), &["gain", "--json"])).unwrap();
    assert_eq!(v["requests_seen"], 0);
    assert_eq!(v["average_bytes"], Value::Null);
    assert_eq!(v["usage_rate"], Value::Null);
    let now = elo_ctx::store::now_seconds();
    assert!((now - 7 * 86400 - v["since"].as_i64().unwrap()).abs() <= 2);
    assert!(
        command(dir.path(), &["gain", "--since", "oops"])
            .status
            .code()
            .unwrap()
            != 0
    );
    assert!(
        command(dir.path(), &["gain", "--since", "999999999999999999d"])
            .status
            .code()
            .unwrap()
            != 0
    );
    assert!(elo_ctx::gain::parse_since("-1d").is_err());
    assert_eq!(elo_ctx::gain::parse_since("123").unwrap(), 123);
    let store = Store::open(dir.path()).unwrap();
    store
        .conn
        .execute("INSERT INTO injected_events VALUES ('s',1,10,1)", [])
        .unwrap();
    assert!(ok(dir.path(), &["gain", "--since", "1d"]).contains("no data"));
    assert!(!ok(dir.path(), &["gain", "--since", "1"]).contains("no data"));
}

#[test]
fn pointer_savings_count_bytes_and_exclude_full_deliveries() {
    let dir = workspace();
    let store = Store::open(dir.path()).unwrap();
    store
        .conn
        .execute_batch(elo_ctx::usage::ACCESS_SQL)
        .unwrap();
    store
        .conn
        .execute_batch(
            "UPDATE items SET body='ação',updated_at=0;
        INSERT INTO injected_events VALUES ('s',1,10,100);
        INSERT INTO injections VALUES ('s',1,'keyword','pointer','law','global',100,'prompt');",
        )
        .unwrap();
    let data = dir.path().join(".elo");
    assert_eq!(store.gain(100, &data).unwrap().pointer_saved_bytes, Some(6));
    store
        .conn
        .execute_batch(
            "INSERT INTO injections VALUES ('s',0,'keyword','full','law','global',50,'prompt');",
        )
        .unwrap();
    assert_eq!(store.gain(100, &data).unwrap().pointer_saved_bytes, Some(0));
}

#[test]
fn summarized_bodies_count_body_minus_what_was_sent() {
    let dir = workspace();
    let store = Store::open(dir.path()).unwrap();
    let opening = "This opening sentence has enough bytes to stand alone as a summary.";
    let body = format!("{opening} {}", "hidden detail ".repeat(50));
    store
        .conn
        .execute(
            "UPDATE items SET body=?1, kind='rule', updated_at=0 WHERE id='keyword'",
            [&body],
        )
        .unwrap();
    let tail = "… (full: elo context global --ids keyword)";
    let rendered = format!("[global · via keyword] keyword: {opening}{tail}\n");
    store
        .conn
        .execute_batch(&format!(
            "INSERT INTO injected_events VALUES ('s',1,{},100);
             INSERT INTO injections VALUES ('s',1,'keyword','full','rule','global',100,'prompt');",
            rendered.len()
        ))
        .unwrap();
    let data = dir.path().join(".elo");
    std::fs::create_dir_all(data.join("shadow")).unwrap();
    let record = serde_json::json!({"session_id":"s","event_seq":1,"rendered":rendered,"full_ids":["keyword"]});
    std::fs::write(data.join("shadow/log.jsonl"), format!("{record}\n")).unwrap();
    let g = store.gain(0, &data).unwrap();
    assert_eq!(g.summarized_items, 1);
    assert_eq!(
        g.summarized_saved_bytes,
        Some((body.len() - opening.len() - tail.len()) as u64)
    );
    // A body edited after the delivery is not counted.
    store
        .conn
        .execute("UPDATE items SET updated_at=500 WHERE id='keyword'", [])
        .unwrap();
    let g = store.gain(0, &data).unwrap();
    assert_eq!((g.summarized_items, g.summarized_unmeasured), (0, 1));
    assert_eq!(g.summarized_saved_bytes, Some(0));
}

#[test]
fn summary_savings_follow_the_last_record_the_line_format_and_escaping() {
    let dir = workspace();
    let store = Store::open(dir.path()).unwrap();
    let opening = "This opening <elo sentence has enough bytes to stand alone as a summary.";
    let body = format!("{opening} {}", "hidden detail ".repeat(50));
    store
        .conn
        .execute(
            "UPDATE items SET body=?1, kind='rule', updated_at=0 WHERE id='keyword'",
            [&body],
        )
        .unwrap();
    let tail = "… (full: elo context global --ids keyword)";
    let escaped = elo_ctx::bench::selector::escape_for_tests(opening);
    let summarized = format!("[global · via keyword] keyword: {escaped}{tail}\n");
    store
        .conn
        .execute_batch(
            "INSERT INTO injected_events VALUES ('s',1,10,100);
             INSERT INTO injections VALUES ('s',1,'keyword','full','rule','global',100,'prompt');",
        )
        .unwrap();
    let data = dir.path().join(".elo");
    std::fs::create_dir_all(data.join("shadow")).unwrap();
    let record = |rendered: &str| {
        serde_json::json!({"session_id":"s","event_seq":1,"rendered":rendered,"full_ids":["keyword"]})
            .to_string()
    };
    std::fs::write(data.join("shadow/log.jsonl"), record(&summarized) + "\n").unwrap();
    let g = store.gain(0, &data).unwrap();
    assert_eq!(
        g.summarized_saved_bytes,
        Some((body.len() - escaped.len() - tail.len()) as u64)
    );
    // A later record of the same event without an excerpt replaces it.
    let whole = format!("[global · via keyword] keyword: {body}\n");
    std::fs::write(
        data.join("shadow/log.jsonl"),
        format!("{}\n{}\n", record(&summarized), record(&whole)),
    )
    .unwrap();
    assert_eq!(store.gain(0, &data).unwrap().summarized_items, 0);
    // A body that only quotes the marker was sent whole.
    let quoting = format!("[global · via keyword] keyword: see {tail} for more {body}\n");
    std::fs::write(data.join("shadow/log.jsonl"), record(&quoting) + "\n").unwrap();
    assert_eq!(store.gain(0, &data).unwrap().summarized_items, 0);
    // Nor one whose body itself ends with the marker.
    let ending = format!("[global · via keyword] keyword: {body}{tail}\n");
    std::fs::write(data.join("shadow/log.jsonl"), record(&ending) + "\n").unwrap();
    assert_eq!(store.gain(0, &data).unwrap().summarized_items, 0);
}

#[test]
fn multiline_excerpts_count_and_history_ignores_todays_config_and_opens_cancel() {
    let dir = workspace();
    let store = Store::open(dir.path()).unwrap();
    let body = format!(
        "Short.\nThe second sentence is long enough to explain the rule. {}",
        "hidden ".repeat(80)
    );
    store
        .conn
        .execute(
            "UPDATE items SET body=?1, kind='rule', updated_at=0 WHERE id='keyword'",
            [&body],
        )
        .unwrap();
    let excerpt = "Short.\n  The second sentence is long enough to explain the rule.";
    let tail = "… (full: elo context global --ids keyword)";
    let rendered =
        format!("[global · via keyword] keyword: {excerpt}{tail}\n+1 more → elo context\n");
    store
        .conn
        .execute_batch(
            "INSERT INTO injected_events VALUES ('s',1,10,100);
             INSERT INTO injections VALUES ('s',1,'keyword','full','rule','global',100,'prompt');",
        )
        .unwrap();
    let data = dir.path().join(".elo");
    std::fs::create_dir_all(data.join("shadow")).unwrap();
    let record = serde_json::json!({"session_id":"s","event_seq":1,"rendered":rendered,"full_ids":["keyword"]});
    std::fs::write(data.join("shadow/log.jsonl"), format!("{record}\n")).unwrap();
    // Summaries turned off after the delivery do not erase it.
    std::fs::write(dir.path().join("elo.toml"), "[hook]\nfull_max_bytes = 0\n").unwrap();
    let g = store.gain(0, &data).unwrap();
    assert_eq!(g.summarized_items, 1);
    assert_eq!(
        g.summarized_saved_bytes,
        Some((body.len() - excerpt.len() - tail.len()) as u64)
    );
    // Opening the whole body later in the session spent the saving.
    store
        .conn
        .execute_batch(elo_ctx::usage::ACCESS_SQL)
        .unwrap();
    store
        .conn
        .execute("INSERT INTO item_access VALUES ('s','keyword',200)", [])
        .unwrap();
    assert_eq!(store.gain(0, &data).unwrap().summarized_items, 0);
}

#[test]
fn an_open_before_the_delivery_does_not_cancel_its_saving() {
    let dir = workspace();
    let store = Store::open(dir.path()).unwrap();
    let opening = "This opening sentence has enough bytes to stand alone as a summary.";
    let body = format!("{opening} {}", "hidden detail ".repeat(50));
    store
        .conn
        .execute(
            "UPDATE items SET body=?1, kind='rule', updated_at=0 WHERE id='keyword'",
            [&body],
        )
        .unwrap();
    let tail = "… (full: elo context global --ids keyword)";
    let rendered = format!("[global · via keyword] keyword: {opening}{tail}\n");
    store
        .conn
        .execute_batch(
            "INSERT INTO injected_events VALUES ('s',1,10,100);
             INSERT INTO injections VALUES ('s',1,'keyword','full','rule','global',100,'prompt');",
        )
        .unwrap();
    store
        .conn
        .execute_batch(elo_ctx::usage::ACCESS_SQL)
        .unwrap();
    store
        .conn
        .execute("INSERT INTO item_access VALUES ('s','keyword',50)", [])
        .unwrap();
    let data = dir.path().join(".elo");
    std::fs::create_dir_all(data.join("shadow")).unwrap();
    let record = serde_json::json!({"session_id":"s","event_seq":1,"rendered":rendered,"full_ids":["keyword"]});
    std::fs::write(data.join("shadow/log.jsonl"), format!("{record}\n")).unwrap();
    assert_eq!(store.gain(0, &data).unwrap().summarized_items, 1);
}

#[test]
fn a_body_that_is_itself_an_excerpt_line_is_not_counted() {
    let dir = workspace();
    let store = Store::open(dir.path()).unwrap();
    // A first sentence of 60+ bytes ending in `;` followed by the marker: the whole body
    // equals what its own excerpt would look like.
    let opening = "This opening clause is long enough to be a summary on its own;";
    let tail = "… (full: elo context global --ids keyword)";
    let body = format!("{opening}{tail}");
    store
        .conn
        .execute(
            "UPDATE items SET body=?1, kind='rule', updated_at=0 WHERE id='keyword'",
            [&body],
        )
        .unwrap();
    let rendered = format!("[global · via keyword] keyword: {body}\n");
    store
        .conn
        .execute_batch(
            "INSERT INTO injected_events VALUES ('s',1,10,100);
             INSERT INTO injections VALUES ('s',1,'keyword','full','rule','global',100,'prompt');",
        )
        .unwrap();
    let data = dir.path().join(".elo");
    std::fs::create_dir_all(data.join("shadow")).unwrap();
    let record = serde_json::json!({"session_id":"s","event_seq":1,"rendered":rendered,"full_ids":["keyword"]});
    std::fs::write(data.join("shadow/log.jsonl"), format!("{record}\n")).unwrap();
    let g = store.gain(0, &data).unwrap();
    assert_eq!(g.summarized_items, 0);
    assert_eq!(g.summarized_unmeasured, 0);
}

#[test]
fn an_opened_excerpt_saved_nothing_even_if_the_item_changed_later() {
    let dir = workspace();
    let store = Store::open(dir.path()).unwrap();
    let opening = "This opening sentence has enough bytes to stand alone as a summary.";
    let body = format!("{opening} {}", "hidden detail ".repeat(50));
    // Changed at 500, after the delivery at 100, and opened at 600.
    store
        .conn
        .execute(
            "UPDATE items SET body=?1, kind='rule', updated_at=500 WHERE id='keyword'",
            [&body],
        )
        .unwrap();
    let tail = "… (full: elo context global --ids keyword)";
    let rendered = format!("[global · via keyword] keyword: {opening}{tail}\n");
    store
        .conn
        .execute_batch(
            "INSERT INTO injected_events VALUES ('s',1,10,100);
             INSERT INTO injections VALUES ('s',1,'keyword','full','rule','global',100,'prompt');",
        )
        .unwrap();
    store
        .conn
        .execute_batch(elo_ctx::usage::ACCESS_SQL)
        .unwrap();
    store
        .conn
        .execute("INSERT INTO item_access VALUES ('s','keyword',600)", [])
        .unwrap();
    let data = dir.path().join(".elo");
    std::fs::create_dir_all(data.join("shadow")).unwrap();
    let record = serde_json::json!({"session_id":"s","event_seq":1,"rendered":rendered,"full_ids":["keyword"]});
    std::fs::write(data.join("shadow/log.jsonl"), format!("{record}\n")).unwrap();
    let g = store.gain(0, &data).unwrap();
    assert_eq!(g.summarized_items, 0);
    assert_eq!(g.summarized_unmeasured, 0);
    assert_eq!(g.summarized_saved_bytes, Some(0));
}

#[test]
fn a_store_older_than_v6_asks_for_migration() {
    let dir = workspace();
    let store = Store::open(dir.path()).unwrap();
    store
        .conn
        .execute("UPDATE meta SET value='5' WHERE key='schema_version'", [])
        .unwrap();
    let err = store.gain(0, &dir.path().join(".elo")).unwrap_err();
    assert!(err.to_string().contains("needs migration"), "{err}");
}

#[test]
fn a_whole_body_ending_in_its_own_ids_is_not_an_unmeasured_excerpt() {
    let dir = workspace();
    let store = Store::open(dir.path()).unwrap();
    // Sent whole (no excerpt marker), then changed: not a summary at all.
    let body = "Run elo context global --ids keyword)";
    store
        .conn
        .execute(
            "UPDATE items SET body=?1, kind='rule', updated_at=500 WHERE id='keyword'",
            [body],
        )
        .unwrap();
    let rendered = format!(
        "[global · via keyword] other: short… (full: elo context global --ids other)\n[global · via keyword] keyword: {body}\n"
    );
    store
        .conn
        .execute_batch(
            "INSERT INTO injected_events VALUES ('s',1,10,100);
             INSERT INTO injections VALUES ('s',1,'keyword','full','rule','global',100,'prompt');",
        )
        .unwrap();
    let data = dir.path().join(".elo");
    std::fs::create_dir_all(data.join("shadow")).unwrap();
    let record = serde_json::json!({"session_id":"s","event_seq":1,"rendered":rendered,"full_ids":["keyword"]});
    std::fs::write(data.join("shadow/log.jsonl"), format!("{record}\n")).unwrap();
    let g = store.gain(0, &data).unwrap();
    assert_eq!(g.summarized_unmeasured, 0);
}

#[test]
fn a_law_is_never_a_summary_saving() {
    let dir = workspace();
    let store = Store::open(dir.path()).unwrap();
    let opening = "This opening sentence has enough bytes to stand alone as a summary.";
    let body = format!("{opening} {}", "hidden detail ".repeat(50));
    store
        .conn
        .execute(
            "UPDATE items SET body=?1, kind='law', updated_at=0 WHERE id='keyword'",
            [&body],
        )
        .unwrap();
    let tail = "… (full: elo context global --ids keyword)";
    let rendered = format!("[law · global · via keyword] keyword: {opening}{tail}\n");
    store
        .conn
        .execute_batch(
            "INSERT INTO injected_events VALUES ('s',1,10,100);
             INSERT INTO injections VALUES ('s',1,'keyword','full','law','global',100,'prompt');",
        )
        .unwrap();
    let data = dir.path().join(".elo");
    std::fs::create_dir_all(data.join("shadow")).unwrap();
    let record = serde_json::json!({"session_id":"s","event_seq":1,"rendered":rendered,"full_ids":["keyword"]});
    std::fs::write(data.join("shadow/log.jsonl"), format!("{record}\n")).unwrap();
    let g = store.gain(0, &data).unwrap();
    assert_eq!(g.summarized_items, 0);
    assert_eq!(g.summarized_unmeasured, 0);
}

#[test]
fn a_law_changed_after_delivery_is_not_an_unmeasured_excerpt() {
    let dir = workspace();
    let store = Store::open(dir.path()).unwrap();
    // Delivered whole as a law, later turned into a rule and edited.
    let body = "Keep it… (full: elo context global --ids keyword)";
    store
        .conn
        .execute(
            "UPDATE items SET body=?1, kind='rule', updated_at=500 WHERE id='keyword'",
            [body],
        )
        .unwrap();
    let rendered = format!("[law · global · via keyword] keyword: {body}\n");
    store
        .conn
        .execute_batch(
            "INSERT INTO injected_events VALUES ('s',1,10,100);
             INSERT INTO injections VALUES ('s',1,'keyword','full','law','global',100,'prompt');",
        )
        .unwrap();
    let data = dir.path().join(".elo");
    std::fs::create_dir_all(data.join("shadow")).unwrap();
    let record = serde_json::json!({"session_id":"s","event_seq":1,"rendered":rendered,"full_ids":["keyword"]});
    std::fs::write(data.join("shadow/log.jsonl"), format!("{record}\n")).unwrap();
    let g = store.gain(0, &data).unwrap();
    assert_eq!(g.summarized_unmeasured, 0);
    assert_eq!(g.summarized_items, 0);
}

#[test]
fn without_a_readable_log_summaries_are_not_measured() {
    let dir = workspace();
    let store = Store::open(dir.path()).unwrap();
    let data = dir.path().join(".elo");
    let _ = std::fs::remove_file(data.join("shadow/log.jsonl"));
    let g = store.gain(0, &data).unwrap();
    assert_eq!(g.summarized_saved_bytes, None);
    assert_eq!(g.saved_bytes, None);
}

#[test]
fn a_log_that_fails_while_reading_is_not_measured() {
    let dir = workspace();
    let store = Store::open(dir.path()).unwrap();
    let data = dir.path().join(".elo");
    std::fs::create_dir_all(data.join("shadow")).unwrap();
    let _ = std::fs::remove_file(data.join("shadow/log.jsonl"));
    // Invalid UTF-8 in the middle of the log.
    std::fs::write(data.join("shadow/log.jsonl"), b"{}\n\xff\xfe\n{}\n").unwrap();
    let g = store.gain(0, &data).unwrap();
    assert_eq!(g.summarized_saved_bytes, None);
    assert_eq!((g.summarized_items, g.summarized_unmeasured), (0, 0));
    // A directory under the log's name opens but cannot be read.
    std::fs::remove_file(data.join("shadow/log.jsonl")).unwrap();
    std::fs::create_dir(data.join("shadow/log.jsonl")).unwrap();
    assert_eq!(store.gain(0, &data).unwrap().summarized_saved_bytes, None);
}

#[test]
fn a_later_excerpt_line_of_the_same_id_still_counts() {
    let dir = workspace();
    let store = Store::open(dir.path()).unwrap();
    let opening = "This opening sentence has enough bytes to stand alone as a summary.";
    let body = format!("{opening} {}", "hidden detail ".repeat(50));
    store
        .conn
        .execute(
            "UPDATE items SET body=?1, kind='rule', updated_at=0 WHERE id='keyword'",
            [&body],
        )
        .unwrap();
    let tail = "… (full: elo context global --ids keyword)";
    // An earlier line with the same header that is not the excerpt.
    let rendered = format!(
        "[global · pointer] keyword: see later\n[global · via keyword] keyword: {opening}{tail}\n"
    );
    store
        .conn
        .execute_batch(
            "INSERT INTO injected_events VALUES ('s',1,10,100);
             INSERT INTO injections VALUES ('s',1,'keyword','full','rule','global',100,'prompt');",
        )
        .unwrap();
    let data = dir.path().join(".elo");
    std::fs::create_dir_all(data.join("shadow")).unwrap();
    let record = serde_json::json!({"session_id":"s","event_seq":1,"rendered":rendered,"full_ids":["keyword"]});
    std::fs::write(data.join("shadow/log.jsonl"), format!("{record}\n")).unwrap();
    assert_eq!(store.gain(0, &data).unwrap().summarized_items, 1);
}

#[test]
fn unmeasured_summaries_show_no_item_count() {
    let dir = workspace();
    let store = Store::open(dir.path()).unwrap();
    let data = dir.path().join(".elo");
    let _ = std::fs::remove_file(data.join("shadow/log.jsonl"));
    let text = store.gain(0, &data).unwrap().text();
    assert!(text.contains("summarized bodies: not measured"), "{text}");
    assert!(!text.contains("not measured in"), "{text}");
}

#[test]
fn a_marked_line_that_is_not_the_excerpt_does_not_hide_the_real_one() {
    let dir = workspace();
    let store = Store::open(dir.path()).unwrap();
    let opening = "This opening sentence has enough bytes to stand alone as a summary.";
    let body = format!("{opening} {}", "hidden detail ".repeat(50));
    store
        .conn
        .execute(
            "UPDATE items SET body=?1, kind='rule', updated_at=0 WHERE id='keyword'",
            [&body],
        )
        .unwrap();
    let tail = "… (full: elo context global --ids keyword)";
    let rendered = format!(
        "[global · via keyword] keyword: Consulte{tail}\n[global · via keyword] keyword: {opening}{tail}\n"
    );
    store
        .conn
        .execute_batch(
            "INSERT INTO injected_events VALUES ('s',1,10,100);
             INSERT INTO injections VALUES ('s',1,'keyword','full','rule','global',100,'prompt');",
        )
        .unwrap();
    let data = dir.path().join(".elo");
    std::fs::create_dir_all(data.join("shadow")).unwrap();
    let record = serde_json::json!({"session_id":"s","event_seq":1,"rendered":rendered,"full_ids":["keyword"]});
    std::fs::write(data.join("shadow/log.jsonl"), format!("{record}\n")).unwrap();
    assert_eq!(store.gain(0, &data).unwrap().summarized_items, 1);
}

#[test]
fn title_savings_text_json_and_since() {
    let dir = workspace();
    let store = Store::open(dir.path()).unwrap();
    store.conn.execute_batch("INSERT INTO law_titles VALUES ('s',1,'a',200,50,100),('s',2,'b',300,80,200),('s',3,'c',10,20,200);").unwrap();
    std::fs::create_dir_all(dir.path().join(".elo/shadow")).unwrap();
    std::fs::write(dir.path().join(".elo/shadow/log.jsonl"), "").unwrap();
    let g = store.gain(0, &dir.path().join(".elo")).unwrap();
    assert_eq!(g.law_title_items, 3);
    assert_eq!(g.law_title_saved_bytes, 360);
    assert_eq!(g.saved_bytes, Some(360));
    let text = ok(dir.path(), &["gain", "--since", "200"]);
    assert!(text.contains("Saved bytes: 210"), "{text}");
    assert!(
        text.contains("law titles: 210 bytes in 2 deliveries"),
        "{text}"
    );
    let v: Value =
        serde_json::from_str(&ok(dir.path(), &["gain", "--since", "200", "--json"])).unwrap();
    assert_eq!(v["law_title_items"], 2);
    assert_eq!(v["law_title_saved_bytes"], 210);
    assert_eq!(v["saved_bytes"], 210);
    assert_eq!(
        store
            .gain(201, &dir.path().join(".elo"))
            .unwrap()
            .law_title_items,
        0
    );
}
