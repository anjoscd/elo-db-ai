use elo_ctx::recall::{recall, Query};
use elo_ctx::store::{NewItem, Store, SCHEMA_VERSION};

fn add(store: &Store, id: &str, title: &str, body: &str) {
    store
        .insert_item(&NewItem {
            id,
            kind: "note",
            scope: "global",
            title,
            body,
            origin: "user",
        })
        .unwrap();
}

fn full_hits(store: &Store, text: &str) -> Vec<String> {
    let found = recall(
        store,
        &Query {
            text: text.into(),
            ..Query::default()
        },
        0,
    )
    .unwrap();
    assert!(
        found.iter().skip_while(|h| !h.partial).all(|h| h.partial),
        "partial hits must follow every full match"
    );
    found
        .into_iter()
        .filter(|h| !h.partial)
        .map(|h| h.id)
        .collect()
}

fn hits(store: &Store, text: &str) -> Vec<String> {
    recall(
        store,
        &Query {
            text: text.into(),
            ..Query::default()
        },
        0,
    )
    .unwrap()
    .into_iter()
    .map(|hit| hit.id)
    .collect()
}

#[test]
fn recall_matches_identifiers_both_ways_and_prefers_literal_words() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(dir.path()).unwrap();
    for (id, identifier, words) in [
        ("camel", "parseUserId", "parse user id"),
        ("acronym", "HTTPServer", "http server"),
        ("digit", "userID2", "user id 2"),
        ("accent", "açãoÚtil", "acao util"),
    ] {
        add(&store, id, "", identifier);
        assert!(hits(&store, words).contains(&id.into()));
        let literal = format!("{id}-literal");
        add(&store, &literal, "", words);
        assert!(hits(&store, identifier).contains(&literal));
        assert_eq!(hits(&store, words)[0], literal);
        assert_eq!(hits(&store, identifier)[0], id);
    }
    add(&store, "snake", "parse_user_id", "");
    assert!(hits(&store, "parseUserId").contains(&"snake".into()));
    add(&store, "decomposed", "açãoÚtil", "");
    assert!(hits(&store, "ação útil").contains(&"decomposed".into()));
    assert!(full_hits(&store, "parseUserId missing").is_empty());
    assert!(hits(&store, "parseUserId missing").contains(&"camel".into()));
}

#[test]
fn parts_survive_reopening_and_follow_title_body_updates_and_deletion() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(dir.path()).unwrap();
    add(&store, "one", "parseUserId", "HTTPServer");
    let columns: i64 = store
        .conn
        .query_row(
            "SELECT count(*) FROM pragma_table_info('items_fts') WHERE name='parts'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(columns, 1);
    drop(store);
    for store in [
        Store::open(dir.path()).unwrap(),
        Store::open_no_migrate(dir.path()).unwrap(),
    ] {
        store
            .conn
            .execute(
                "UPDATE items SET title='userID2', body='açãoÚtil' WHERE id='one'",
                [],
            )
            .unwrap();
        assert!(full_hits(&store, "parse user").is_empty());
        assert!(full_hits(&store, "http server").is_empty());
        assert_eq!(hits(&store, "user id 2"), ["one"]);
        assert_eq!(hits(&store, "acao util"), ["one"]);
    }
    let read = Store::open_read_only(dir.path()).unwrap();
    assert_eq!(hits(&read, "user id 2"), ["one"]);
    let raw = rusqlite::Connection::open(read.path()).unwrap();
    assert_eq!(
        raw.query_row(
            "SELECT count(*) FROM items_fts WHERE items_fts MATCH 'user'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    assert!(raw
        .execute("UPDATE items SET body='parseUserId'", [])
        .is_err());
    raw.execute("DELETE FROM items", []).unwrap();
    assert_eq!(
        raw.query_row("SELECT count(*) FROM items_fts", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn version_six_reindexes_existing_items_and_backs_up_old_fts() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(dir.path()).unwrap();
    add(&store, "title", "HTTPServer", "");
    add(&store, "body", "", "parseUserId");
    store.conn.execute_batch("DROP TRIGGER items_after_insert; DROP TRIGGER items_after_update; DROP TRIGGER items_after_delete;
        DROP TABLE items_fts; CREATE VIRTUAL TABLE items_fts USING fts5(title, body);
        INSERT INTO items_fts(rowid,title,body) SELECT rowid,title,body FROM items;
        UPDATE meta SET value='6' WHERE key='schema_version';").unwrap();
    drop(store);
    for _ in 0..2 {
        let store = Store::open(dir.path()).unwrap();
        assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
        assert_eq!(hits(&store, "http server"), ["title"]);
        assert_eq!(hits(&store, "parse user id"), ["body"]);
    }
    let backup = std::fs::read_dir(dir.path().join(".elo"))
        .unwrap()
        .flatten()
        .find(|e| e.file_name().to_string_lossy().starts_with("backup-v6-"))
        .unwrap();
    let raw = rusqlite::Connection::open(backup.path()).unwrap();
    assert_eq!(
        raw.query_row(
            "SELECT count(*) FROM pragma_table_info('items_fts')",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        2
    );
}

#[test]
fn map_contains_folds_case_and_separators_with_exact_first() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("names.ts"), "function userId() {}\nfunction UserID() {}\nfunction user_id() {}\nfunction HTTPServer() {}\nfunction açãoÚtil() {}\n").unwrap();
    elo_ctx::map::sync(dir.path(), None).unwrap();
    // Hyphens are valid in extracted property names, but not function declarations.
    let db = rusqlite::Connection::open(dir.path().join(".elo/map.db")).unwrap();
    db.execute(
        "UPDATE entities SET name='user-id' WHERE name='HTTPServer'",
        [],
    )
    .unwrap();
    for query in ["user_id", "userId", "UserID", "user-id"] {
        let report = elo_ctx::map::query_contains(dir.path(), query).unwrap();
        assert_eq!(report.hits.len(), 4);
        assert_eq!(report.hits[0].name, query);
    }
    assert_eq!(
        elo_ctx::map::query_contains(dir.path(), "USER")
            .unwrap()
            .hits
            .len(),
        4
    );
    assert_eq!(
        elo_ctx::map::query_contains(dir.path(), "AÇÃO_ÚTIL")
            .unwrap()
            .hits
            .len(),
        1
    );
    assert!(elo_ctx::map::query_contains(dir.path(), "%")
        .unwrap()
        .hits
        .is_empty());
    // Only separators: names that contain them, not every name.
    let hits = elo_ctx::map::query_contains(dir.path(), "_").unwrap().hits;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].name, "user_id");
}

#[test]
fn rowid_aliases_reindex_and_other_columns_need_no_function() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(dir.path()).unwrap();
    add(&store, "moved", "parseUserId", "body");
    store
        .conn
        .execute("UPDATE items SET _rowid_ = 9000 WHERE id='moved'", [])
        .unwrap();
    assert_eq!(hits(&store, "user id"), ["moved"]);
    drop(store);
    // A plain connection (the sqlite3 shell) may still change status or importance.
    let conn = rusqlite::Connection::open(dir.path().join(".elo/elo.db")).unwrap();
    conn.execute("UPDATE items SET importance = 0.9, status = 'archived'", [])
        .unwrap();
    assert!(conn.execute("UPDATE items SET body = 'x'", []).is_err());
}

#[test]
fn extra_bm25_weights_are_ignored_by_a_two_column_index() {
    // A store not yet migrated (v6) keeps items_fts(title, body); read-only recall still
    // passes three weights, which SQLite ignores.
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE VIRTUAL TABLE t USING fts5(title, body);
         INSERT INTO t VALUES ('chargeback', 'perdido');",
    )
    .unwrap();
    // Selected, as recall does, so the function is really evaluated.
    let rank: f64 = conn
        .query_row(
            "SELECT bm25(t, 2.0, 1.0, 0.5) FROM t WHERE t MATCH 'chargeback'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(rank < 0.0);
}

#[test]
fn moving_and_rewriting_a_row_in_one_statement() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(dir.path()).unwrap();
    add(&store, "both", "parseUserId", "body");
    store
        .conn
        .execute(
            "UPDATE items SET rowid = 9100, title = title WHERE id='both'",
            [],
        )
        .unwrap();
    store
        .conn
        .execute(
            "UPDATE items SET rowid = 9200, title = 'HTTPServer' WHERE id='both'",
            [],
        )
        .unwrap();
    assert_eq!(hits(&store, "http server"), ["both"]);
    assert!(hits(&store, "user id").is_empty());
}
