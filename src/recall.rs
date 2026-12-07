//! `elo recall` (SPEC §6.1, §9): full text search over the store with FTS5.
//! Ranking mixes BM25, recency and importance; without `--history` only items that are
//! effectively active are shown.
use serde::Serialize;
use unicode_normalization::UnicodeNormalization;

use crate::store::{now_seconds, Store, StoreError};

const W_BM25: f64 = 0.6;
const W_RECENCY: f64 = 0.2;
const W_IMPORTANCE: f64 = 0.2;
const HALF_LIFE_DAYS: f64 = 90.0;
/// With a time expression in the query, closeness to that window is added to the score.
const W_TIME: f64 = 0.3;
/// Share of the text score given to coverage of the question's words (the rest is BM25).
const W_COVERAGE: f64 = 0.35;
/// A query that is only a time lists the items at least this close to its window.
const WINDOW_MIN_CLOSENESS: f64 = 0.5;
const SNIPPET_WORDS: usize = 12;

#[derive(Debug, Clone, Default)]
pub struct Query {
    pub text: String,
    pub history: bool,
    pub scope: Option<String>,
    pub kind: Option<String>,
    pub limit: usize,
    /// The calendar for time expressions (UTC by default; `recall_now` uses the local one).
    pub zone: crate::when::Zone,
}

#[derive(Debug, Clone, Serialize)]
pub struct Hit {
    pub id: String,
    pub kind: String,
    pub scope: String,
    pub date: String,
    pub status: String,
    pub superseded_by: Option<String>,
    pub score: f64,
    pub text: String,
    /// True when the item holds only some of the query words (filled after the full matches).
    pub partial: bool,
    /// True when the item was listed only for being recorded in the time the query names.
    pub by_date: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum RecallError {
    #[error("the query has no searchable words")]
    EmptyQuery,
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("sqlite error: {0}")]
    Sql(#[from] rusqlite::Error),
}

/// Builds a safe FTS5 expression: every word is quoted (no operator injection), words of
/// four or more characters match by prefix. FTS5's tokenizer folds accents on both sides.
fn match_expression(text: &str) -> Option<String> {
    let words: Vec<String> = query_words(text)
        .iter()
        .map(|w| word_expression(w))
        .collect();
    (!words.is_empty()).then(|| words.join(" AND "))
}

fn query_words(text: &str) -> Vec<String> {
    let normalized: String = text.nfc().collect();
    normalized
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

/// Other forms of an English inflected word, lowercase and without accents, matched as whole
/// words (never as an open prefix, so "notes" finds "note" but not "notebook"):
/// "doctors" -> "doctor", "cats" -> "cat", "studies" -> "study", "boxes" -> "box",
/// "visited" -> "visit", "visits", "changed" -> "change", "camping" -> "camp", "running" -> "run".
fn stem_forms(word: &str) -> Vec<String> {
    let w = fold(word);
    if w.ends_with("ss") || w.ends_with("us") || w.ends_with("is") || w == "news" {
        return Vec::new();
    }
    let cut = |suffix: &str, min: usize| {
        w.strip_suffix(suffix)
            .filter(|s| s.chars().count() >= min)
            .map(str::to_string)
    };
    if let Some(s) = cut("ies", 3) {
        return vec![format!("{s}y")];
    }
    for suffix in ["sses", "xes", "ches", "shes"] {
        if w.ends_with(suffix) {
            // "branches" -> "branch", "caches" -> "cache": both readings, as whole words.
            return cut("es", 3).into_iter().chain(cut("s", 4)).collect();
        }
    }
    // "eyed" -> "eye", "tied" -> "tie": a four-letter "-ed" after a vowel or "y" only took
    // the "d" ("shed" and "seed" are words of their own).
    if w.chars().count() == 4
        && w.ends_with("ed")
        && w.chars().nth(1).is_some_and(|c| "aiouy".contains(c))
    {
        let s = &w[..w.len() - 1];
        return vec![s.to_string(), format!("{s}s")];
    }
    // "-eed" lost an "e" only in a few verbs ("freed" -> "free"); "breed", "speed",
    // "proceed" are words of their own.
    const EED: &[&str] = &[
        "freed",
        "treed",
        "kneed",
        "fleed",
        "agreed",
        "disagreed",
        "decreed",
        "refereed",
        "guaranteed",
    ];
    if w.ends_with("eed") {
        if EED.contains(&w.as_str()) {
            // Only the "d" went: "agreed" -> "agree", "agrees".
            let s = &w[..w.len() - 1];
            return vec![s.to_string(), format!("{s}s")];
        }
        return Vec::new();
    }
    if let Some(s) = cut("ing", 3).or_else(|| cut("ed", 3)) {
        let chars: Vec<char> = s.chars().collect();
        let vowel = |c: char| "aeiou".contains(c);
        // A three-letter consonant-vowel-consonant cut lost a silent "e" ("coming" -> "come",
        // "hoping" -> "hope"), unless it ends in w, x or y ("fixing" -> "fix"); other short
        // cuts are the word ("added" -> "add", "seeing" -> "see", "asked" -> "ask").
        // "y" counts as a vowel in the middle ("typing" -> "type", "hyped" -> "hype").
        let silent_e = matches!(chars[..], [a, b, c] if !vowel(a) && (vowel(b) || b == 'y') && !vowel(c) && !"wxy".contains(c));
        // The plural of a stem: "fix" -> "fixes", "ask" -> "asks".
        let plural = |w: &str| {
            if w.ends_with(['s', 'x', 'z']) || w.ends_with("sh") || w.ends_with("ch") {
                format!("{w}es")
            } else {
                format!("{w}s")
            }
        };
        let mut forms = if chars.len() >= 4 {
            vec![s.clone(), plural(&s), format!("{s}e")]
        } else if silent_e {
            let e = format!("{s}e");
            vec![e.clone(), plural(&e)]
        } else {
            vec![s.clone(), plural(&s)]
        };
        // "running" -> "run", "planned" -> "plan".
        if let [.., a, b] = chars[..] {
            if a == b && !"aeiouls".contains(a) && chars.len() >= 4 {
                forms.push(chars[..chars.len() - 1].iter().collect());
            }
        }
        return forms;
    }
    cut("s", 3).into_iter().collect()
}

/// One query word: its original spelling, its other forms, OR all its identifier parts.
fn word_expression(w: &str) -> String {
    let forms = stem_forms(w);
    let original = if forms.is_empty() {
        quoted_word(w)
    } else {
        let others: Vec<String> = forms.iter().map(|f| format!("\"{f}\"")).collect();
        format!("({} OR {})", quoted_word(w), others.join(" OR "))
    };
    let parts = crate::identifiers::parts(w);
    if parts.len() > 1 {
        let expanded = parts
            .iter()
            .map(|p| quoted_word(p))
            .collect::<Vec<_>>()
            .join(" AND ");
        format!("({original} OR ({expanded}))")
    } else {
        original
    }
}

/// Question and function words, and the pieces English contractions split into ("what's" ->
/// "what", "s"; negated auxiliaries such as "won't" are dropped whole before splitting): they
/// never bring a partial hit on their own (with prefix matching, "what" would also match
/// "whatsapp"). The every-word match is unchanged.
const FILLER: &[&str] = &[
    "a", "about", "after", "all", "also", "am", "an", "and", "any", "are", "as", "at", "be",
    "been", "before", "but", "by", "can", "could", "did", "do", "does", "for", "from", "had",
    "has", "have", "how", "i", "if", "in", "into", "is", "it", "its", "me", "my", "of", "on", "or",
    "our", "so", "some", "than", "that", "the", "their", "them", "then", "there", "these", "they",
    "this", "to", "us", "was", "we", "were", "what", "when", "where", "which", "while", "who",
    "whom", "why", "will", "with", "would", "you", "your", "agora", "ainda", "aqui", "ao", "aos",
    "com", "como", "da", "das", "de", "dos", "e", "ela", "ele", "em", "era", "essa", "esse",
    "esta", "este", "eu", "foi", "isso", "isto", "ja", "já", "mais", "mas", "meu", "minha", "na",
    "nas", "nao", "não", "no", "nos", "nós", "o", "onde", "os", "ou", "para", "pela", "pelo",
    "por", "porque", "pra", "qual", "quais", "quando", "que", "quem", "se", "sem", "ser", "seu",
    "sua", "também", "tem", "um", "uma", "vamos", "s", "t", "d", "ll", "m", "re", "ve", "should",
    "shall", "may", "might", "must", "being", "he", "she", "his", "her", "him", "hers", "not",
    "those", "here", "just", "very",
];

/// Lowercase without accents, as the FTS5 tokenizer folds them.
fn fold(word: &str) -> String {
    word.nfd()
        .filter(|c| !unicode_normalization::char::is_combining_mark(*c))
        .collect::<String>()
        .to_lowercase()
}

fn is_filler(word: &str) -> bool {
    let folded = fold(word);
    FILLER.iter().any(|f| fold(f) == folded)
}

/// The query's words that carry content: lowercase, without accents, without function words
/// or negated auxiliaries, each once, with their identifier parts.
fn content_words(text: &str) -> Vec<Term> {
    let normalized: String = text.nfc().collect();
    let kept: Vec<String> = normalized
        .split(|c: char| !(c.is_alphanumeric() || c == '\'' || c == '\u{2019}'))
        .map(|t| t.replace('\u{2019}', "'"))
        .filter(|t| !t.trim_matches('\'').to_lowercase().ends_with("n't"))
        .collect();
    let mut seen = std::collections::BTreeSet::new();
    query_words(&kept.join(" "))
        .iter()
        .filter(|w| !is_filler(&fold(w)))
        .filter(|w| seen.insert(fold(w)))
        .map(|w| {
            let parts = crate::identifiers::parts(w);
            Term {
                word: fold(w),
                parts: if parts.len() > 1 {
                    parts.iter().map(|p| fold(p)).collect()
                } else {
                    Vec::new()
                },
            }
        })
        .collect()
}

/// The same quoted words joined by OR: used only to fill the results the strict
/// (every word) expression leaves empty, so natural-language questions still find items.
fn any_word_expression(text: &str) -> Option<String> {
    let all = query_words(text);
    if all.len() < 2 {
        return None;
    }
    // A negated auxiliary ("isn't", "won't", "don’t") is a function word as a whole: drop it
    // before splitting, so its stem never stands alone ("won" in "who won?" stays a word).
    let normalized: String = text.nfc().collect();
    let kept: Vec<String> = normalized
        .split(|c: char| !(c.is_alphanumeric() || c == '\'' || c == '\u{2019}'))
        .map(|t| t.replace('\u{2019}', "'"))
        .filter(|t| !t.trim_matches('\'').to_lowercase().ends_with("n't"))
        .collect();
    let words: Vec<String> = query_words(&kept.join(" "))
        .iter()
        .filter(|w| !is_filler(&w.to_lowercase()))
        .map(|w| word_expression(w))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    (!words.is_empty()).then(|| words.join(" OR "))
}

fn quoted_word(word: &str) -> String {
    if word.chars().count() >= 4 {
        format!("\"{word}\"*")
    } else {
        format!("\"{word}\"")
    }
}

fn snippet(body: &str) -> String {
    let clean: String = body
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let words: Vec<&str> = clean.split_whitespace().collect();
    let mut out = words
        .iter()
        .take(SNIPPET_WORDS)
        .copied()
        .collect::<Vec<_>>()
        .join(" ");
    if words.len() > SNIPPET_WORDS {
        out.push('…');
    }
    out
}

/// A query word that carries content, lowercase and without accents, with its identifier
/// parts when it is a compound name (`cacheKey` -> `cache`, `key`).
#[derive(Debug, Clone)]
struct Term {
    word: String,
    parts: Vec<String>,
}

/// A word to look for in an item: by prefix (four or more letters) or exactly, or by one of
/// its other forms.
struct Matcher {
    word: String,
    prefix: bool,
    forms: Vec<String>,
}

impl Matcher {
    fn new(word: &str) -> Self {
        Self {
            word: word.to_string(),
            prefix: word.chars().count() >= 4,
            forms: stem_forms(word),
        }
    }

    /// Whether the set of stored words holds this term: a lookup, unless it is an open prefix.
    fn held(&self, words: &std::collections::HashSet<String>) -> bool {
        words.contains(&self.word)
            || self.forms.iter().any(|f| words.contains(f))
            || (self.prefix && words.iter().any(|w| w.starts_with(&self.word)))
    }
}

/// For each term, its whole-word matcher and the matchers of its identifier parts.
fn matchers(terms: &[Term]) -> Vec<(Matcher, Vec<Matcher>)> {
    terms
        .iter()
        .map(|t| {
            (
                Matcher::new(&t.word),
                t.parts.iter().map(|p| Matcher::new(p)).collect(),
            )
        })
        .collect()
}

/// Which terms `text` holds: by its whole spelling or by all its identifier parts.
fn held_terms(text: &str, matchers: &[(Matcher, Vec<Matcher>)]) -> Vec<bool> {
    let words = stored_words(text);
    matchers
        .iter()
        .map(|(whole, parts)| {
            whole.held(&words) || (!parts.is_empty() && parts.iter().all(|p| p.held(&words)))
        })
        .collect()
}

/// An item found by one search: the hit, BM25 relevance, importance, creation and update
/// times, and the words it holds (only when coverage is computed).
struct Found {
    hit: Hit,
    relevance: f64,
    importance: f64,
    created: i64,
    updated: i64,
    /// Which of the query's terms the item holds (empty when coverage is off).
    held: Vec<bool>,
}

/// Searches at the instant `now` (unix seconds). Items holding every word come first, as
/// before; when they do not fill the limit, items holding some of the words follow, ranked
/// by text relevance among themselves. A named time adds closeness to that window.
pub fn recall(store: &Store, query: &Query, now: i64) -> Result<Vec<Hit>, RecallError> {
    let window = crate::when::parse(&query.text, now, query.zone);
    let limit = if query.limit == 0 { 10 } else { query.limit };
    let in_window = |w: &crate::when::Window| -> Result<Vec<Hit>, RecallError> {
        let mut hits = ranked(store, query, None, now, Some(w), &[])?;
        hits.retain(|h| h.score >= WINDOW_MIN_CLOSENESS);
        hits.truncate(limit);
        for hit in &mut hits {
            hit.by_date = true;
        }
        Ok(hits)
    };
    // The time words leave the every-word match and the coverage (an old item that says
    // "a week ago" is not about last week) but stay in the some-words fill, since people
    // write "last week" in what they record too.
    // Next to a time, verbs that only ask what happened ("changed", "mudou") say nothing
    // about the subject and leave the strict match and the coverage too.
    let strict_text = match &window {
        Some(w) => without_words(&without_words(&query.text, &w.ignored), &w.words)
            .split(' ')
            .filter(|x| !TIME_QUESTION_WORDS.contains(&fold(x).as_str()))
            .collect::<Vec<_>>()
            .join(" "),
        None => without_words(
            &query.text,
            &crate::when::ignored_words(&query.text, now, query.zone),
        ),
    };
    let terms = content_words(&strict_text);
    if let Some(w) = &window {
        // Only a time ("what changed yesterday?"): the items recorded in that window.
        if terms.is_empty() {
            return in_window(w);
        }
    }
    let Some(expression) = match_expression(&strict_text) else {
        return match &window {
            Some(w) => in_window(w),
            None => Err(RecallError::EmptyQuery),
        };
    };
    // Every item of the every-word match holds every term, so coverage cannot tell them
    // apart there: it is not computed (no reading of every candidate's text).
    let mut hits = ranked(store, query, Some(&expression), now, window.as_ref(), &[])?;
    hits.truncate(limit);
    // The some-words fill keeps the time words but not the verbs that only ask what happened.
    let fill_text = match &window {
        Some(_) => query
            .text
            .split(|c: char| c.is_whitespace())
            .filter(|x| {
                !TIME_QUESTION_WORDS
                    .contains(&fold(x.trim_matches(|c: char| !c.is_alphanumeric())).as_str())
            })
            .collect::<Vec<_>>()
            .join(" "),
        None => query.text.clone(),
    };
    if hits.len() < limit {
        if let Some(any) = any_word_expression(&fill_text) {
            let seen: std::collections::BTreeSet<String> =
                hits.iter().map(|h| h.id.clone()).collect();
            let rest = ranked(store, query, Some(&any), now, window.as_ref(), &terms)?
                .into_iter()
                .filter(|h| !seen.contains(&h.id))
                .map(|mut h| {
                    h.partial = true;
                    h
                });
            let room = limit - hits.len();
            hits.extend(rest.take(room));
        }
    }
    // The words found nothing, but the query still names a time: list that window.
    match &window {
        Some(w) if hits.is_empty() => in_window(w),
        _ => Ok(hits),
    }
}

/// Verbs that, next to a time, only ask what happened then (compared without accents).
/// Nouns and adjectives such as "new" or "change" stay: they may be part of the subject
/// ("New York", "change detection").
const TIME_QUESTION_WORDS: &[&str] = &[
    "happen",
    "happened",
    "changed",
    "done",
    "worked",
    "aconteceu",
    "acontecido",
    "mudou",
    "mudaram",
    "fizemos",
    "feito",
    "fez",
    "fiz",
    "fizeram",
    "trabalhamos",
];

/// `text` without the words of its time expression: the run where they appear together
/// ("last errors last week" keeps "last errors"), else each word removed once.
pub(crate) fn without_words(text: &str, words: &[String]) -> String {
    // Separate stretches (an empty word between them) leave the text one at a time.
    if words.iter().any(String::is_empty) {
        return words
            .split(|w| w.is_empty())
            .fold(text.to_string(), |text, stretch| {
                without_words(&text, stretch)
            });
    }
    // Split as `content_words` does, keeping apostrophes, so "didn't" stays one word.
    let normalized: String = text.nfc().collect();
    let all: Vec<&str> = normalized
        .split(|c: char| !(c.is_alphanumeric() || c == '\'' || c == '\u{2019}'))
        .filter(|w| !w.is_empty())
        .collect();
    // "yesterday's deploy", "'today'": the time word without its quotes or possessive.
    let key = |w: &str| {
        let w = fold(w.trim_matches(['\'', '\u{2019}']));
        w.strip_suffix("'s")
            .or_else(|| w.strip_suffix("\u{2019}s"))
            .map(str::to_string)
            .unwrap_or(w)
    };
    let folded: Vec<String> = all.iter().map(|w| key(w)).collect();
    if !words.is_empty() {
        if let Some(at) = folded.windows(words.len()).position(|run| run == words) {
            let mut kept = all[..at].to_vec();
            kept.extend_from_slice(&all[at + words.len()..]);
            return kept.join(" ");
        }
    }
    let mut left: Vec<&String> = words.iter().collect();
    all.into_iter()
        .filter(|w| match left.iter().position(|x| **x == key(w)) {
            Some(i) => {
                left.remove(i);
                false
            }
            None => true,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Share of the query's content words (weighted by rarity among the matches) that each item
/// holds: an item with three different words of the question beats one repeating a single
/// word. `None` below two content words, where it cannot tell items apart.
fn coverage_scores(found: &[Found], terms: &[Term]) -> Option<Vec<f64>> {
    if terms.len() < 2 || found.is_empty() {
        return None;
    }
    let n = found.len() as f64;
    let weights: Vec<f64> = (0..terms.len())
        .map(|t| {
            let df = found
                .iter()
                .filter(|f| f.held.get(t) == Some(&true))
                .count() as f64;
            (1.0 + n / (df + 0.5)).ln()
        })
        .collect();
    // Every item holding the same terms (as in the every-word match): coverage tells
    // nothing apart and must not dilute BM25.
    if found.iter().all(|f| f.held == found[0].held) {
        return None;
    }
    let total: f64 = weights.iter().sum();
    Some(
        found
            .iter()
            .map(|f| {
                let got: f64 = weights
                    .iter()
                    .zip(&f.held)
                    .filter(|(_, x)| **x)
                    .map(|(w, _)| w)
                    .sum();
                if total > 0.0 {
                    got / total
                } else {
                    0.0
                }
            })
            .collect(),
    )
}

/// The words of a text as stored for coverage: each word and, for compound names, its parts.
fn stored_words(text: &str) -> std::collections::HashSet<String> {
    let mut out = std::collections::HashSet::new();
    for w in query_words(text) {
        let parts = crate::identifiers::parts(&w);
        if parts.len() > 1 {
            out.extend(parts.iter().map(|p| fold(p)));
        }
        out.insert(fold(&w));
    }
    out
}

fn recency(now: i64, at: i64) -> f64 {
    let age_days = now.saturating_sub(at).max(0) as f64 / 86_400.0;
    0.5_f64.powf(age_days / HALF_LIFE_DAYS)
}

/// Items matching `expression` (with `None`, the items recorded near `window`, for a query
/// that is only a time), scored by text relevance, coverage, recency, importance and
/// closeness of their creation to `window`.
fn ranked(
    store: &Store,
    query: &Query,
    expression: Option<&str>,
    now: i64,
    window: Option<&crate::when::Window>,
    terms: &[Term],
) -> Result<Vec<Hit>, RecallError> {
    let mut sql = match (expression, window) {
        (Some(_), _) => String::from(
            "SELECT i.id, i.kind, i.scope, i.body, i.importance, i.created_at, i.updated_at, \
             i.expires_at, i.status, i.superseded_by, bm25(items_fts, 2.0, 1.0, 0.5), i.title \
             FROM items_fts JOIN items i ON i.rowid = items_fts.rowid WHERE items_fts MATCH ?1",
        ),
        (None, Some(w)) => {
            // Only items close enough to be listed are read.
            let (from, to) = w.reach(WINDOW_MIN_CLOSENESS);
            format!(
                "SELECT i.id, i.kind, i.scope, i.body, i.importance, i.created_at, \
                 i.updated_at, i.expires_at, i.status, i.superseded_by, 0.0, i.title \
                 FROM items i WHERE ?1 = ?1 AND i.created_at BETWEEN {from} AND {to}{}",
                if query.history {
                    ""
                } else {
                    " AND i.status = 'active' AND i.superseded_by IS NULL"
                }
            )
        }
        (None, None) => return Ok(Vec::new()),
    };
    let mut params: Vec<&str> = vec![expression.unwrap_or("")];
    if let Some(scope) = &query.scope {
        sql.push_str(" AND i.scope = ?2");
        params.push(scope);
    }
    if let Some(kind) = &query.kind {
        sql.push_str(&format!(" AND i.kind = ?{}", params.len() + 1));
        params.push(kind);
    }
    let mut statement = store.conn.prepare(&sql)?;
    let rows = statement.query_map(rusqlite::params_from_iter(params), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, f64>(4)?,
            r.get::<_, i64>(5)?,
            r.get::<_, i64>(6)?,
            r.get::<_, Option<i64>>(7)?,
            r.get::<_, String>(8)?,
            r.get::<_, Option<String>>(9)?,
            r.get::<_, f64>(10)?,
            r.get::<_, String>(11)?,
        ))
    })?;
    let matchers = matchers(terms);
    let mut found: Vec<Found> = Vec::new();
    for row in rows {
        let (
            id,
            kind,
            scope,
            body,
            importance,
            created,
            updated,
            expires,
            status,
            sup,
            bm25,
            title,
        ) = row?;
        // Effective status (SPEC §6.1): a stored `active` past its expiry reads as `expired`.
        let status = if status == "active" && expires.is_some_and(|e| now >= e) {
            "expired".to_string()
        } else {
            status
        };
        if !query.history && (status != "active" || sup.is_some()) {
            continue;
        }
        found.push(Found {
            hit: Hit {
                id,
                kind,
                scope,
                // The date on the same calendar as the time expressions.
                date: query
                    .zone
                    .today(created)
                    .map(|d| d.format("%Y-%m-%d").to_string())
                    .unwrap_or_default(),
                status,
                superseded_by: sup,
                score: 0.0,
                text: snippet(&body),
                partial: false,
                by_date: false,
            },
            relevance: -bm25,
            importance,
            created,
            updated,
            held: if terms.len() < 2 {
                Vec::new()
            } else {
                held_terms(&format!("{title} {body}"), &matchers)
            },
        });
    }
    let best = found.iter().map(|f| f.relevance).fold(0.0_f64, f64::max);
    let coverage = coverage_scores(&found, terms);
    for (n, f) in found.iter_mut().enumerate() {
        let bm25_score = if best > 0.0 { f.relevance / best } else { 0.5 };
        // Below two content words coverage cannot tell items apart: BM25 keeps its full weight.
        let text_score = match &coverage {
            Some(c) => (1.0 - W_COVERAGE) * bm25_score + W_COVERAGE * c[n],
            None => bm25_score,
        };
        let rest = W_RECENCY * recency(now, f.updated) + W_IMPORTANCE * f.importance;
        f.hit.score = match window {
            // A query that is only a time ranks by closeness alone.
            Some(w) if expression.is_none() => w.closeness(f.created),
            Some(w) => W_BM25 * text_score + W_TIME * w.closeness(f.created) + rest,
            None => W_BM25 * text_score + rest,
        };
    }
    // Ties (every item inside a time window scores 1.0) go to the newest, then the most
    // important.
    found.sort_by(|a, b| {
        b.hit
            .score
            .total_cmp(&a.hit.score)
            .then_with(|| b.created.cmp(&a.created))
            .then_with(|| b.importance.total_cmp(&a.importance))
            .then_with(|| a.hit.id.cmp(&b.hit.id))
    });
    Ok(found.into_iter().map(|f| f.hit).collect())
}

/// One line per hit: id, kind, scope, date, first words (and the status in history mode).
pub fn render_text(hits: &[Hit], history: bool) -> String {
    let mut out = String::new();
    for hit in hits {
        let mut line = format!("{}  {}  {}  {}", hit.id, hit.kind, hit.scope, hit.date);
        if history {
            line.push_str(&format!("  [{}", hit.status));
            if let Some(next) = &hit.superseded_by {
                line.push_str(&format!(" → {next}"));
            }
            line.push(']');
        }
        line.push_str("  ");
        line.push_str(&hit.text);
        if hit.partial {
            line.push_str("  (some words)");
        }
        if hit.by_date {
            line.push_str("  (by date)");
        }
        out.push_str(&line);
        out.push('\n');
    }
    out
}

pub fn render_json(hits: &[Hit]) -> String {
    serde_json::to_string(hits).unwrap_or_else(|_| "[]".into())
}

/// `recall` at the current time, on the machine's local calendar.
pub fn recall_now(store: &Store, query: &Query) -> Result<Vec<Hit>, RecallError> {
    let mut query = query.clone();
    query.zone = crate::when::Zone::Local;
    recall(store, &query, now_seconds())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str) -> Found {
        Found {
            hit: Hit {
                id: text.into(),
                kind: "note".into(),
                scope: "global".into(),
                date: String::new(),
                status: "active".into(),
                superseded_by: None,
                score: 0.0,
                text: String::new(),
                partial: false,
                by_date: false,
            },
            relevance: 1.0,
            importance: 0.5,
            created: 0,
            updated: 0,
            held: Vec::new(),
        }
    }

    #[test]
    fn short_stems_keep_only_their_real_readings() {
        assert_eq!(stem_forms("coming"), ["come", "comes"]);
        assert_eq!(stem_forms("hoped"), ["hope", "hopes"]);
        assert_eq!(stem_forms("seeing"), ["see", "sees"]);
        assert_eq!(stem_forms("fixing"), ["fix", "fixes"]);
        assert_eq!(stem_forms("mixing"), ["mix", "mixes"]);
        assert_eq!(stem_forms("added"), ["add", "adds"]);
        assert_eq!(stem_forms("making"), ["make", "makes"]);
        assert_eq!(stem_forms("freed"), ["free", "frees"]);
        assert!(stem_forms("breed").is_empty() && stem_forms("speed").is_empty());
        assert_eq!(stem_forms("agreed"), ["agree", "agrees"]);
        assert!(stem_forms("guaranteed").contains(&"guarantee".to_string()));
        assert!(stem_forms("proceed").is_empty());
        assert_eq!(stem_forms("eyed"), ["eye", "eyes"]);
        assert_eq!(stem_forms("dyed"), ["dye", "dyes"]);
        assert_eq!(stem_forms("tied"), ["tie", "ties"]);
        assert_eq!(stem_forms("typing"), ["type", "types"]);
        assert!(stem_forms("shed").is_empty() && stem_forms("seed").is_empty());
        assert!(stem_forms("asked").contains(&"ask".to_string()));
        assert!(stem_forms("running").contains(&"run".to_string()));
        assert!(stem_forms("news").is_empty());
        assert_eq!(stem_forms("keys"), ["key"]);
    }

    fn with_terms<const N: usize>(items: [Found; N], terms: &[Term]) -> [Found; N] {
        let m = matchers(terms);
        items.map(|mut f| {
            f.held = held_terms(&f.hit.id, &m);
            f
        })
    }

    #[test]
    fn coverage_counts_distinct_words_weighted_by_rarity() {
        let items = [
            found("garden garden garden garden"),
            found("garden tomatoes"),
            found("garden basil"),
        ];
        let terms = content_words("garden tomatoes");
        let items = with_terms(items, &terms);
        let c = coverage_scores(&items, &terms).unwrap();
        // Repeating one word never beats holding two different ones.
        assert!(c[1] > c[0]);
        assert!((c[1] - 1.0).abs() < 1e-9);
        // "tomatoes" is rarer among the matches than "garden": it weighs more.
        assert!(c[0] < 0.5);
        assert_eq!(c[0], c[2]);
    }

    #[test]
    fn coverage_is_off_below_two_content_words() {
        let items = [found("garden"), found("garden garden")];
        let terms = content_words("garden tomatoes");
        let same = with_terms([found("garden tomatoes"), found("tomatoes garden")], &terms);
        assert!(
            coverage_scores(&same, &terms).is_none(),
            "uniform coverage is off"
        );
        assert!(coverage_scores(&items, &content_words("what about the garden?")).is_none());
    }

    #[test]
    fn coverage_uses_word_forms_and_identifier_parts() {
        let terms = content_words("doctors visited");
        let items = with_terms([found("doctor visit"), found("cache_key budget")], &terms);
        let c = coverage_scores(&items, &terms).unwrap();
        assert!((c[0] - 1.0).abs() < 1e-9);
        let terms = content_words("cacheKey budget");
        let items = with_terms([found("doctor visit"), found("cache_key budget")], &terms);
        let c = coverage_scores(&items, &terms).unwrap();
        assert!((c[1] - 1.0).abs() < 1e-9);
        // "running" holds for "run"; "cats" for "cat"; "notes" never for "notebook".
        let terms = content_words("caches branches");
        let items = with_terms([found("cache branch")], &terms);
        assert_eq!(items[0].held, [true, true]);
        let terms = content_words("running cats notes");
        let items = with_terms([found("run cat"), found("notebook")], &terms);
        assert_eq!(items[0].held, [true, true, false]);
        assert_eq!(items[1].held, [false, false, false]);
    }
}
