//! 0.3.16: time expressions, word forms and coverage of the question's words in `elo recall`.
use elo_ctx::recall::{recall, Hit, Query};
use elo_ctx::store::Store;

const DAY: i64 = 86_400;
/// 2026-12-06 12:00 UTC, a Sunday.
const NOW: i64 = 1_796_558_400;

fn add(store: &Store, id: &str, title: &str, body: &str, created: i64) {
    store
        .conn
        .execute(
            "INSERT INTO items (id,kind,scope,title,body,origin,created_at,updated_at) \
             VALUES (?1,'note','global',?2,?3,'agent',?4,?4)",
            rusqlite::params![id, title, body, created],
        )
        .unwrap();
}

fn hits(store: &Store, text: &str) -> Vec<Hit> {
    recall(
        store,
        &Query {
            text: text.into(),
            limit: 10,
            ..Query::default()
        },
        NOW,
    )
    .unwrap()
}

fn ids(store: &Store, text: &str) -> Vec<String> {
    hits(store, text).into_iter().map(|h| h.id).collect()
}

fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(dir.path()).unwrap();
    (dir, store)
}

#[test]
fn a_named_time_prefers_items_recorded_then() {
    let (_dir, store) = store();
    add(
        &store,
        "week-ago",
        "",
        "decision about the hook budget",
        NOW - 7 * DAY,
    );
    add(
        &store,
        "yesterday",
        "",
        "decision about the hook budget",
        NOW - DAY,
    );
    assert_eq!(ids(&store, "hook budget decision")[0], "yesterday");
    assert_eq!(
        ids(&store, "hook budget decision a week ago")[0],
        "week-ago"
    );
    // Sunday 06/12: last week is Monday 23/11 to Sunday 29/11, which holds 29/11.
    assert_eq!(
        ids(&store, "decisão do hook budget semana passada")[0],
        "week-ago"
    );
}

#[test]
fn time_words_in_a_recent_item_do_not_win_the_every_word_match() {
    let (_dir, store) = store();
    // Recorded today, but its text says "a week ago".
    add(
        &store,
        "says-week-ago",
        "",
        "hook budget decision from a week ago",
        NOW,
    );
    add(
        &store,
        "week-ago",
        "",
        "hook budget decision",
        NOW - 7 * DAY,
    );
    let found = hits(&store, "hook budget decision a week ago");
    assert_eq!(found[0].id, "week-ago");
    assert!(!found[0].partial, "the time words are not required words");
}

#[test]
fn a_query_with_only_a_time_lists_that_window_even_when_old_items_hold_the_word() {
    let (_dir, store) = store();
    add(
        &store,
        "old",
        "",
        "what we fixed yesterday: the cache",
        NOW - 200 * DAY,
    );
    add(
        &store,
        "recent",
        "",
        "corrected the deploy script",
        NOW - DAY,
    );
    let found = hits(&store, "yesterday");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, "recent");
    assert!(found[0].by_date);
    assert_eq!(ids(&store, "o que mudou ontem?"), ["recent"]);
    // Without a time and without any word, the query is still refused.
    assert!(recall(
        &store,
        &Query {
            text: "?!".into(),
            ..Query::default()
        },
        NOW
    )
    .is_err());
}

#[test]
fn inflected_words_find_their_other_forms_as_whole_words() {
    let (_dir, store) = store();
    add(&store, "doctor", "", "I saw the doctor about my knee", NOW);
    add(&store, "camp", "", "we went to camp by the lake", NOW);
    add(&store, "study", "", "a study about sleep", NOW);
    add(
        &store,
        "notebook",
        "",
        "bought a notebook and a student desk",
        NOW,
    );
    assert!(ids(&store, "How many doctors did I see?").contains(&"doctor".to_string()));
    assert!(ids(&store, "camping trips").contains(&"camp".to_string()));
    assert!(ids(&store, "studies").contains(&"study".to_string()));
    // Forms are whole words, never open prefixes: "notes" is not "notebook", "studies" is
    // not "student".
    assert!(!ids(&store, "notes").contains(&"notebook".to_string()));
    assert!(!ids(&store, "studies").contains(&"notebook".to_string()));
}

#[test]
fn one_word_queries_keep_the_full_text_weight() {
    let (_dir, store) = store();
    // The better text match is older; with one content word coverage is off, and text
    // relevance must still beat recency as in 0.3.15.
    add(
        &store,
        "strong",
        "authentication",
        "authentication flow for authentication",
        NOW - 90 * DAY,
    );
    add(
        &store,
        "weak",
        "",
        "a long note that mentions authentication once among many other words about \
         deploys, budgets, hooks, reviews, tests, releases and schedules",
        NOW,
    );
    assert_eq!(ids(&store, "authentication")[0], "strong");
}

#[test]
fn compound_names_count_their_parts_for_coverage() {
    let (_dir, store) = store();
    add(&store, "snake", "", "cache_key budget is set per hook", NOW);
    add(
        &store,
        "budget",
        "",
        "budget budget budget for the hook",
        NOW,
    );
    assert_eq!(ids(&store, "cacheKey budget")[0], "snake");
}

#[test]
fn verbs_that_only_ask_what_happened_list_the_window() {
    let (_dir, store) = store();
    add(
        &store,
        "old",
        "",
        "the deploy changed and what happened",
        NOW - 200 * DAY,
    );
    add(
        &store,
        "recent",
        "",
        "corrected the deploy script",
        NOW - DAY,
    );
    assert_eq!(ids(&store, "what changed yesterday?"), ["recent"]);
    assert_eq!(ids(&store, "o que aconteceu ontem"), ["recent"]);
    // A subject word keeps the text search.
    assert_eq!(ids(&store, "deploy changed yesterday")[0], "recent");
}

#[test]
fn contractions_lead_in_words_and_since_keep_their_meaning() {
    let (_dir, store) = store();
    add(
        &store,
        "old",
        "",
        "the change detection did not run",
        NOW - 200 * DAY,
    );
    add(
        &store,
        "recent",
        "",
        "corrected the deploy script",
        NOW - DAY,
    );
    add(&store, "budget", "", "hook budget decision", NOW - 9 * DAY);
    // A negated auxiliary next to a time is still a function word.
    assert_eq!(ids(&store, "what didn't happen yesterday?"), ["recent"]);
    // "change" is a noun here: it stays a subject word.
    assert_eq!(ids(&store, "change detection yesterday")[0], "old");
    // "in the" only leads into the time: the budget note is a full match.
    let found = hits(&store, "hook budget in the last week");
    assert_eq!(found[0].id, "budget");
    assert!(!found[0].partial);
}

#[test]
fn review_round_three_cases() {
    let (_dir, store) = store();
    add(
        &store,
        "old",
        "",
        "what happened to the cache",
        NOW - 200 * DAY,
    );
    add(
        &store,
        "recent",
        "",
        "corrected the deploy script",
        NOW - DAY,
    );
    // "happen" only asks what happened: the window is listed, not the old item.
    let found = hits(&store, "what didn't happen yesterday?");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, "recent");
    assert!(found[0].by_date);
    // The second "last" is the time; the first one is a subject word that stays.
    add(
        &store,
        "errors",
        "",
        "last errors of the parser",
        NOW - 9 * DAY,
    );
    let found = hits(&store, "last errors last week");
    assert_eq!(found[0].id, "errors");
    assert!(!found[0].partial);
    // A possessive time word is still the time, not a required word.
    add(
        &store,
        "standup",
        "",
        "deploy notes for the standup",
        NOW - DAY,
    );
    let found = hits(&store, "yesterday's standup");
    assert_eq!(found[0].id, "standup");
    assert!(!found[0].partial);
    assert_eq!(ids(&store, "o que eu fiz ontem?"), ["recent", "standup"]);
}

#[test]
fn uppercase_possessive_time_words_leave_the_strict_match() {
    let (_dir, store) = store();
    add(
        &store,
        "standup",
        "",
        "deploy notes for the standup",
        NOW - DAY,
    );
    for text in ["YESTERDAY'S standup", "Yesterday\u{2019}S standup"] {
        let found = hits(&store, text);
        assert_eq!(found[0].id, "standup", "{text}");
        assert!(!found[0].partial, "{text}");
    }
}
