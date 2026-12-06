use elo_ctx::recall::{recall, render_text, Query};
use elo_ctx::store::Store;

fn add(store: &Store, id: &str, body: &str) {
    store
        .conn
        .execute(
            "INSERT INTO items (id,kind,scope,title,body,origin,created_at,updated_at) \
             VALUES (?1,'note','global','',?2,'agent',0,0)",
            [id, body],
        )
        .unwrap();
}

fn search(store: &Store, text: &str, limit: usize) -> Vec<(String, bool)> {
    recall(
        store,
        &Query {
            text: text.into(),
            limit,
            ..Query::default()
        },
        0,
    )
    .unwrap()
    .into_iter()
    .map(|h| (h.id, h.partial))
    .collect()
}

#[test]
fn every_word_matches_come_first_then_partial_ones_fill_the_limit() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(dir.path()).unwrap();
    add(&store, "both", "graduated with a degree in business");
    add(&store, "degree", "a degree degree degree of difficulty");
    add(&store, "none", "the weather was sunny");
    assert_eq!(
        search(&store, "degree graduated", 10),
        [("both".into(), false), ("degree".into(), true)]
    );
    // A strict match that already fills the limit leaves no room for partial ones.
    assert_eq!(
        search(&store, "degree graduated", 1),
        [("both".into(), false)]
    );
}

#[test]
fn natural_language_questions_find_items_without_every_word() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(dir.path()).unwrap();
    add(
        &store,
        "answer",
        "I graduated with a degree in Business Administration",
    );
    add(&store, "other", "Planning a trip to the mountains");
    let found = search(&store, "What degree did I graduate with?", 10);
    assert_eq!(found.first(), Some(&("answer".into(), true)));
    assert!(!found.iter().any(|(id, _)| id == "other"));
}

#[test]
fn a_single_word_query_never_has_partial_hits_and_text_marks_partial_lines() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(dir.path()).unwrap();
    add(&store, "a", "alpha beta");
    add(&store, "b", "alpha");
    assert!(search(&store, "alpha", 10).iter().all(|(_, p)| !p));
    let hits = recall(
        &store,
        &Query {
            text: "beta gamma".into(),
            ..Query::default()
        },
        0,
    )
    .unwrap();
    let text = render_text(&hits, false);
    assert!(text.lines().all(|l| l.ends_with("(some words)")), "{text}");
    assert_eq!(hits.len(), 1);
}

#[test]
fn question_words_never_bring_partial_hits() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(dir.path()).unwrap();
    add(&store, "chat", "whatsapp message sent to the buyer");
    add(&store, "release", "release notes come from the changelog");
    let found = search(&store, "what did we decide about the release", 10);
    assert_eq!(found, [("release".into(), true)]);
    assert!(search(&store, "what did we do", 10).is_empty());
}

#[test]
fn one_relevant_word_left_after_question_words_still_fills() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(dir.path()).unwrap();
    add(&store, "metal", "cobalt prices went up");
    for q in ["what is cobalt", "what about cobalt", "o que é cobalt"] {
        assert_eq!(search(&store, q, 10), [("metal".into(), true)], "{q}");
    }
    assert!(search(&store, "cobalt", 10)
        .iter()
        .all(|(_, partial)| !partial));
}

#[test]
fn partial_matches_keep_identifier_equivalence_both_ways() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(dir.path()).unwrap();
    add(&store, "words", "payment retry policy");
    add(&store, "snake", "the parse_user_id helper");
    assert_eq!(
        search(&store, "paymentRetry missing", 10),
        [("words".into(), true)]
    );
    assert_eq!(
        search(&store, "parseUserId missing", 10),
        [("snake".into(), true)]
    );
}

#[test]
fn question_words_match_with_or_without_accents() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(dir.path()).unwrap();
    add(&store, "state", "estado do sistema e estabilidade");
    add(&store, "server", "o servidor caiu ontem");
    for q in [
        "onde está o servidor",
        "onde esta o servidor",
        "tambem o servidor",
        "também o servidor",
    ] {
        assert_eq!(search(&store, q, 10), [("server".into(), true)], "{q}");
    }
}

#[test]
fn contraction_pieces_never_bring_partial_hits() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(dir.path()).unwrap();
    add(&store, "metal", "cobalt prices went up");
    add(&store, "socket", "s = socket()");
    add(&store, "pieces", "isn t ll ve");
    for q in [
        "what's cobalt",
        "what\u{2019}s cobalt",
        "isn't cobalt",
        "cobalt's price",
        "they've seen cobalt",
    ] {
        let found = search(&store, q, 10);
        assert!(found.iter().all(|(id, _)| id == "metal"), "{q}: {found:?}");
        assert!(found.iter().any(|(id, _)| id == "metal"), "{q}");
    }
}

#[test]
fn contraction_only_questions_have_no_partial_hits() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(dir.path()).unwrap();
    add(&store, "possessive", "the user's settings and it's fine");
    add(&store, "budget", "monthly budget is 300");
    for q in ["What's that?", "Who's there?", "don't", "they'll"] {
        assert!(search(&store, q, 10).is_empty(), "{q}");
    }
    assert_eq!(
        search(&store, "What's my budget?", 10),
        [("budget".into(), true)]
    );
}

#[test]
fn modal_words_never_bring_partial_hits_by_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(dir.path()).unwrap();
    add(&store, "body", "shoulder pain after the run");
    add(&store, "metal", "cobalt prices went up");
    add(&store, "month", "mayday drill in maybe two weeks");
    for q in ["should we?", "might she?", "may I?", "must he?"] {
        assert!(search(&store, q, 10).is_empty(), "{q}");
    }
    assert_eq!(
        search(&store, "should we choose cobalt?", 10),
        [("metal".into(), true)]
    );
}

#[test]
fn negated_auxiliaries_drop_whole_and_their_stems_stay_words() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(dir.path()).unwrap();
    add(&store, "award", "Alice won the award");
    add(&store, "metal", "cobalt prices went up");
    add(&store, "stems", "isn don wouldn hadn");
    assert_eq!(search(&store, "who won?", 10), [("award".into(), true)]);
    for q in [
        "won't cobalt",
        "isn't cobalt",
        "don\u{2019}t cobalt",
        "cobalt wouldn't!",
        "cobalt,isn't",
        "won't,cobalt",
        "(don't)cobalt",
    ] {
        assert_eq!(search(&store, q, 10), [("metal".into(), true)], "{q}");
    }
    assert!(search(&store, "isn't it?", 10).is_empty());
}

#[test]
fn decomposed_accents_split_no_filler_word() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::create(dir.path()).unwrap();
    add(&store, "metal", "cobalt prices went up");
    add(&store, "avail", "também disponível");
    for q in [
        "também cobalt",
        "tambe\u{301}m cobalt",
        "tambe\u{301}m isn't cobalt",
    ] {
        assert_eq!(search(&store, q, 10), [("metal".into(), true)], "{q}");
    }
}
