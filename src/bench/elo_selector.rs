//! E1: ELO's scoped selector (SPEC §3–§4), first version.
//! Scope gate first (projects, links, eligibility), then score, laws, quotas, pointers.
use std::collections::{BTreeMap, BTreeSet};

use chrono::DateTime;

use super::fixture::{Event, Fixture, Item, Kind, Origin, Status};
use super::selector::{render, render_content, Selection, Selector, SessionState};
use super::unicode::normalize;

pub struct E1;

/// How many recent events keep a touched file's project active (SPEC §3.1, `touch_window`).
const TOUCH_WINDOW: u64 = 20;
/// Real mode only: total pointer cap per event across all categories.
const MAX_POINTERS: usize = 3;
/// Real mode only: globals promoted by a specific match per event.
const MAX_PROMOTED_GLOBALS: usize = 2;
/// Real mode only: minimum normalised idf (over every non-note item) for one keyword that
/// reads like a name to make a match specific. Tuned on real prompts: product names sit
/// at 0.69-0.89 in a store of about 480 items, a word in eleven items at 0.60.
const SPECIFIC_NAME_MIN_IDF: f64 = 0.65;

#[cfg(test)]
thread_local! {
    static FALLBACK_RENDER_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
const HALF_LIFE_DAYS: f64 = 90.0;
const W_PROXIMITY: f64 = 0.4;
const W_RECENCY: f64 = 0.1;
const W_IMPORTANCE: f64 = 0.2;
const W_MATCH: f64 = 0.3;
/// Cross-project keyword pointers are intentionally capped below otherwise
/// equally-matched eligible items, so they never crowd out the project's own rules.
const CROSS_MATCH_PENALTY: f64 = 0.7;

/// Cap on note/decision pointers: past five, index lines crowd out the answer.
const MAX_NOTE_POINTERS: usize = 5;
/// Prompt text with code removed (SPEC §3.1: words in code never trigger):
/// indented lines, fenced blocks (a run of 3+ backticks or tildes, anywhere, up to the
/// next run of the same length, across lines) and inline spans (1–2 backticks, same line).
fn prose(prompt: &str) -> String {
    normalize(&without_code(prompt))
}

/// Folded prompt text outside code, for counting the user's words.
pub fn prose_text(prompt: &str) -> String {
    prose(prompt)
}

/// Same as `prose`, keeping the original case.
fn without_code(prompt: &str) -> String {
    let unindented: Vec<&str> = prompt
        .lines()
        .filter(|l| !(l.starts_with("    ") || l.starts_with('\t')))
        .collect();
    let chars: Vec<char> = unindented.join("\n").chars().collect();
    let mut out = String::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c != '`' && c != '~' {
            out.push(c);
            i += 1;
            continue;
        }
        let mut run = 0;
        while i + run < chars.len() && chars[i + run] == c {
            run += 1;
        }
        let fenced = run >= 3;
        if c == '~' && !fenced {
            out.push_str(&chars[i..i + run].iter().collect::<String>());
            i += run;
            continue;
        }
        let mut j = i + run;
        let mut close = None;
        while j < chars.len() {
            if chars[j] == '\n' && !fenced {
                break;
            }
            if chars[j] == c {
                let mut r = 0;
                while j + r < chars.len() && chars[j + r] == c {
                    r += 1;
                }
                if r == run {
                    close = Some(j + r);
                    break;
                }
                j += r;
            } else {
                j += 1;
            }
        }
        match (close, fenced) {
            (Some(end), _) => {
                out.push(' ');
                i = end;
            }
            // An unclosed fence hides everything after it; an unmatched inline tick is literal.
            (None, true) => break,
            (None, false) => {
                out.extend(&chars[i..i + run]);
                i += run;
            }
        }
    }
    out
}

/// Remove image metadata before matching prose or project aliases.
fn without_images(prompt: &str) -> String {
    let mut out = String::new();
    let mut rest = prompt;
    while let Some(start) = rest.find("[Image") {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        if let Some(end) = rest.find(']') {
            let marker = &rest[..=end];
            let numbered = marker
                .strip_prefix("[Image #")
                .and_then(|s| s.strip_suffix(']'))
                .is_some_and(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()));
            if marker.starts_with("[Image: source: ") || numbered {
                out.push(' ');
                rest = &rest[end + 1..];
                continue;
            }
        }
        out.push('[');
        rest = &rest[1..];
    }
    out.push_str(rest);
    out
}

fn word_count(text: &str) -> usize {
    text.split(|c: char| !c.is_alphabetic())
        .filter(|word| word.chars().count() >= 3)
        .count()
}

fn has_word(text: &str, word: &str) -> bool {
    let word = normalize(word);
    if word.is_empty() {
        return false;
    }
    let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    text.match_indices(&word).any(|(start, m)| {
        !text[..start].chars().next_back().is_some_and(is_word)
            && !text[start + m.len()..].chars().next().is_some_and(is_word)
    })
}

fn under(path: &str, root: &str) -> bool {
    if !safe_relative(path) || !safe_relative(root) {
        return false;
    }
    normalized_path(path).starts_with(normalized_path(root))
}

fn normalized_path(value: &str) -> std::path::PathBuf {
    std::path::Path::new(value)
        .components()
        .filter(|c| *c != std::path::Component::CurDir)
        .collect()
}

/// A workspace-relative path with no absolute prefix and no `..` component.
fn safe_relative(path: &str) -> bool {
    let p = std::path::Path::new(path);
    !path.is_empty()
        && !p.is_absolute()
        && p.components().all(|c| {
            matches!(
                c,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        })
}

pub(crate) fn path_matches(pattern: &str, path: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => path.starts_with(prefix),
        None => pattern == path,
    }
}

struct Scope {
    primary: Option<String>,
    projects: BTreeSet<String>,
    links: BTreeSet<String>,
}

/// The deepest configured project whose root holds `cwd`.
pub(crate) fn primary_project(
    projects: &[super::super::config::Project],
    cwd: &str,
) -> Option<String> {
    let root_of = |p: &super::super::config::Project| p.root.to_string_lossy().to_string();
    projects
        .iter()
        .filter(|p| under(cwd, &root_of(p)))
        .max_by_key(|p| normalized_path(&root_of(p)).components().count())
        .map(|p| p.name.clone())
}

fn resolve(fx: &Fixture, ev: &Event, touched: &[String], text: &str) -> Scope {
    let root_of = |p: &super::super::config::Project| p.root.to_string_lossy().to_string();
    let primary = primary_project(&fx.config.projects, &ev.cwd);
    let mut projects: BTreeSet<String> = primary.iter().cloned().collect();
    let descendants = fx
        .config
        .projects
        .iter()
        .filter(|p| {
            let root = root_of(p);
            under(&root, &ev.cwd) && normalized_path(&root) != normalized_path(&ev.cwd)
        })
        .count();
    let parent_scope = !normalized_path(&ev.cwd).as_os_str().is_empty()
        && descendants <= fx.config.workspace.parent_scope_max
        && fx.config.workspace.parent_scope_max > 0;
    for p in &fx.config.projects {
        let root = root_of(p);
        let contains = parent_scope && under(&root, &ev.cwd);
        if contains || touched.iter().any(|t| under(t, &root)) {
            projects.insert(p.name.clone());
        }
        let named = std::iter::once(&p.name).chain(&p.aliases);
        if named.into_iter().any(|a| has_word(text, a)) {
            projects.insert(p.name.clone());
        }
    }
    let workspace = fx.code_root.clone();
    let mut links = BTreeSet::new();
    for link in &fx.config.links {
        let active_members = link
            .projects
            .iter()
            .filter(|p| projects.contains(*p))
            .count();
        let members: Vec<String> = fx
            .config
            .projects
            .iter()
            .filter(|p| link.projects.contains(&p.name))
            .map(root_of)
            .collect();
        let signal = touched.iter().filter(|t| safe_relative(t)).any(|t| {
            members.iter().any(|r| under(t, r))
                && std::fs::read_to_string(workspace.join(t))
                    .map(|code| link.code_signals.iter().any(|s| code.contains(s.as_str())))
                    .unwrap_or(false)
        });
        let keyword = active_members >= 1 && link.keywords.iter().any(|k| has_word(text, k));
        if active_members >= 2 || signal || keyword {
            links.insert(link.name.clone());
        }
    }
    Scope {
        primary,
        projects,
        links,
    }
}

fn eligible(scope: &Scope, item: &Item) -> bool {
    match item.scope.split_once(':') {
        None => item.scope == "global",
        Some(("project", name)) => scope.projects.contains(name),
        Some(("link", name)) => scope.links.contains(name),
        Some(_) => false,
    }
}

fn is_current(item: &Item, now: &str) -> bool {
    if item.status != Status::Active {
        return false;
    }
    match (&item.expires_at, DateTime::parse_from_rfc3339(now)) {
        (Some(exp), Ok(now)) => DateTime::parse_from_rfc3339(exp).is_ok_and(|e| e > now),
        (Some(_), Err(_)) => false,
        (None, _) => true,
    }
}

fn layer(item: &Item) -> usize {
    if item.scope.starts_with("project:") {
        0
    } else if item.scope.starts_with("link:") {
        1
    } else {
        2
    }
}

fn is_note(item: &Item) -> bool {
    matches!(item.kind, Kind::Note | Kind::Decision)
}

/// Count distinct keywords of `item` that appear in `text`.
fn keyword_matches(item: &Item, text: &str) -> usize {
    item.triggers
        .keywords
        .iter()
        .filter(|k| !crate::cue::is_event_keyword(k))
        .map(|k| normalize(k))
        .filter(|k| !k.is_empty() && has_word(text, k))
        .collect::<std::collections::BTreeSet<_>>()
        .len()
}

/// Function words never make a match specific, even when an item lists them as triggers.
const FUNCTION_WORDS: &[&str] = &[
    "a", "agora", "ainda", "aqui", "as", "com", "como", "da", "das", "de", "do", "dos", "e", "ela",
    "ele", "em", "essa", "esse", "esta", "este", "isso", "isto", "ja", "mais", "mas", "na", "nao",
    "no", "o", "onde", "os", "ou", "para", "pela", "pelo", "por", "porque", "pra", "quando", "que",
    "se", "sem", "sim", "so", "tambem", "tudo", "um", "uma", "and", "for", "the", "this", "that",
    "with", "why",
];

fn is_function_word(word: &str) -> bool {
    FUNCTION_WORDS.contains(&word)
}

/// Like `keyword_matches`, but function words do not count.
fn content_keyword_matches(item: &Item, text: &str) -> usize {
    item.triggers
        .keywords
        .iter()
        .map(|k| normalize(k))
        .filter(|k| !k.is_empty() && !is_function_word(k) && has_word(text, k))
        .collect::<BTreeSet<_>>()
        .len()
}

/// Of the `wanted` normalised words, those written capitalised mid-sentence at least as
/// often as in lower case across item titles and bodies: product, tool and service names
/// ("Zorvex", "Strava"), not common words that only sometimes open a phrase ("Chave",
/// "Motor"). Only the wanted words are counted, so the hook pays for a scan only when a
/// prompt has a rare single keyword.
fn name_words<'a>(
    items: impl Iterator<Item = &'a Item>,
    wanted: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut counts: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    if wanted.is_empty() {
        return BTreeSet::new();
    }
    // Folding keeps the character count for accents; checking it first skips most words.
    let lengths: BTreeSet<usize> = wanted.iter().map(|w| w.chars().count()).collect();
    for item in items {
        // Code is left out: type names such as `Config` are not product names.
        for text in [without_code(&item.title), without_code(&item.body)] {
            let mut sentence_start = true;
            let mut word = String::new();
            for c in text.chars().chain(std::iter::once(' ')) {
                if c.is_alphanumeric() {
                    word.push(c);
                    continue;
                }
                if !word.is_empty() {
                    let folded = if lengths.contains(&word.chars().count()) {
                        Some(normalize(&word)).filter(|w| wanted.contains(w))
                    } else {
                        None
                    };
                    if let Some(folded) = folded {
                        let entry = counts.entry(folded).or_default();
                        if !word.chars().next().is_some_and(char::is_uppercase) {
                            entry.1 += 1;
                        } else if !sentence_start {
                            entry.0 += 1;
                        }
                    }
                    sentence_start = false;
                    word.clear();
                }
                if matches!(
                    c,
                    '.' | '!' | '?' | ':' | '\n' | '*' | '#' | '(' | '"' | '`'
                ) {
                    sentence_start = true;
                }
            }
        }
    }
    counts
        .into_iter()
        .filter(|(_, (upper, lower))| *upper > 0 && upper >= lower)
        .map(|(word, _)| word)
        .collect()
}

/// A keyword reads like a name: it has a digit or a hyphen, or it is capitalised
/// mid-sentence at least as often as in lower case across the store (see `name_words`).
fn name_like_keyword(keyword: &str, names: &BTreeSet<String>) -> bool {
    let k = normalize(keyword);
    if k.is_empty() || is_function_word(&k) || k.contains(char::is_whitespace) {
        return false;
    }
    k.chars()
        .any(|c| c.is_ascii_digit() || c == '-' || c == '_')
        || names.contains(&k)
}

/// Real-mode pointers are delivered at most once until session state is reset.
fn is_repeated_pointer(item: &Item, ev: &Event, state: &SessionState) -> bool {
    ev.allowed_scopes.is_empty() && state.pointed.contains_key(&item.id)
}

/// Score for pointer candidates that did not go through the normal scoring pipeline
/// (mainly cross-project keyword pointers). It uses the same [0, 1] scale as `scored`
/// but deliberately keeps cross-project matches below an equally-matched eligible item.
fn fallback_score(
    item: &Item,
    cross_matches: usize,
    now: Option<DateTime<chrono::FixedOffset>>,
) -> f64 {
    let recency = match (now, DateTime::parse_from_rfc3339(&item.updated_at)) {
        (Some(now), Ok(upd)) => {
            let days = (now - upd).num_seconds().max(0) as f64 / 86_400.0;
            0.5_f64.powf(days / HALF_LIFE_DAYS)
        }
        _ => 0.5,
    };
    let proximity = 0.2; // cross-project / out-of-focus behaves like global
    let importance = item.importance.clamp(0.0, 1.0);
    let match_strength = if cross_matches > 0 {
        // Two matched keywords count as a full keyword match; cross-project is still
        // capped below an eligible item with the same raw features.
        (cross_matches as f64 / 2.0).min(1.0) * W_MATCH * CROSS_MATCH_PENALTY
    } else {
        0.0
    };
    W_PROXIMITY * proximity + W_RECENCY * recency + W_IMPORTANCE * importance + match_strength
}

/// An item written by an agent goes in full only while it is on trial or once it is
/// confirmed; a failed trial or an owner `bad` holds it back to a pointer. A touched
/// trigger path still delivers it in full (callers check that first).
fn held_back_candidate(fx: &Fixture, item: &Item) -> bool {
    item.origin == Origin::Agent
        && item.kind != Kind::Law
        && item
            .candidacy
            .held_back(fx.config.workspace.candidate_sessions)
}

/// Real-mode final pointer policy: remove served items and session repeats,
/// then keep at most `MAX_POINTERS` highest-scored candidates. Benchmark mode is left untouched.
fn finalize_pointers(
    fx: &Fixture,
    selection: &mut Selection,
    scored: &[(f64, &Item)],
    cross: &[(&Item, usize)],
    ev: &Event,
    state: &SessionState,
) {
    if !ev.allowed_scopes.is_empty() {
        return;
    }
    let score_of: BTreeMap<&str, f64> = scored.iter().map(|(s, i)| (i.id.as_str(), *s)).collect();
    let cross_score_of: BTreeMap<&str, usize> = cross
        .iter()
        .map(|(item, matches)| (item.id.as_str(), *matches))
        .collect();
    // Build a lookup only for candidates we may need, not the whole workspace.
    let mut candidate_items: BTreeMap<&str, &Item> = scored
        .iter()
        .map(|(_, i)| (i.id.as_str(), *i))
        .chain(cross.iter().map(|(i, _)| (i.id.as_str(), *i)))
        .collect();
    // Fallback for ids that did not go through the scored/cross pipeline (e.g. image-only
    // fallback rules). We only scan the store for the handful of missing ids.
    for id in &selection.pointer_ids {
        if !candidate_items.contains_key(id.as_str()) {
            if let Some(item) = fx.items.iter().find(|i| i.id == *id) {
                candidate_items.insert(item.id.as_str(), item);
            }
        }
    }
    let now = DateTime::parse_from_rfc3339(&ev.now).ok();
    let mut candidates: Vec<(String, f64, usize)> = Vec::new();
    for (order, id) in selection.pointer_ids.drain(..).enumerate() {
        // Already delivered in full this session: do not point again.
        if state.served.contains(&id) {
            continue;
        }
        let item = match candidate_items.get(id.as_str()) {
            Some(item) => *item,
            None => {
                // Unknown pointer ids (should not happen) are dropped rather than kept.
                continue;
            }
        };
        // A pointer is emitted only once per session.
        if is_repeated_pointer(item, ev, state) {
            continue;
        }
        let score = score_of.get(id.as_str()).copied().unwrap_or_else(|| {
            let matches = cross_score_of.get(id.as_str()).copied().unwrap_or(0);
            fallback_score(item, matches, now)
                + if fx.config.ranking.enabled() {
                    item.ranking.total()
                } else {
                    0.0
                }
        });
        // Ranking penalties can push a score below zero: zero still means no filter.
        if fx.config.hook.pointer_min_score == 0.0 || score >= fx.config.hook.pointer_min_score {
            candidates.push((id, score, order));
        }
    }
    // Highest score first; ties keep the original order (stable by input index).
    candidates.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.2.cmp(&b.2)));
    let kept = candidates
        .iter()
        .take(MAX_POINTERS)
        .map(|(id, _, _)| id.clone())
        .collect::<Vec<_>>();
    let dropped = candidates.len().saturating_sub(kept.len());
    selection.pointer_ids = kept;
    selection.omitted_pointers = dropped;
}

/// Laws delivered in full at once from which the first ones are recalled at the end: a long
/// delivery buries what opens it, and the end is read last.
const LAW_REMINDER_MIN: usize = 4;

/// The titles of the first two full laws, once at least [`LAW_REMINDER_MIN`] go out.
fn law_reminder(fx: &Fixture, full_ids: &[String]) -> Option<String> {
    let laws: Vec<&Item> = full_ids
        .iter()
        .filter_map(|id| fx.items.iter().find(|i| &i.id == id && i.kind == Kind::Law))
        .collect();
    if laws.len() < LAW_REMINDER_MIN {
        return None;
    }
    let titles: Vec<String> = laws
        .iter()
        .take(2)
        .map(|law| {
            let title = if law.title.trim().is_empty() {
                law.id.as_str()
            } else {
                law.title.trim()
            };
            title.chars().take(80).collect()
        })
        .collect();
    Some(format!("Above all: {}", titles.join("; ")))
}

/// Drop the lowest-ranked pointers until the final rendered output fits the budget.
/// `used_bytes` is recalculated with `render`, so it always reflects the final state.
fn trim_pointers_to_budget(fx: &Fixture, ev: &Event, selection: &mut Selection) {
    let budget = fx.config.workspace.budget_bytes as usize;
    selection.used_bytes = render(fx, ev, selection).len();
    // Trim only in real mode. Benchmark mode must keep the legacy output byte-for-byte.
    if !ev.allowed_scopes.is_empty() {
        return;
    }
    while selection.used_bytes > budget && !selection.pointer_ids.is_empty() {
        selection.pointer_ids.pop();
        selection.omitted_pointers += 1;
        selection.used_bytes = render(fx, ev, selection).len();
    }
    // Then the law reminder, then the held-law entries, give way.
    if selection.used_bytes > budget && selection.law_reminder.take().is_some() {
        selection.used_bytes = render(fx, ev, selection).len();
    }
    while selection.used_bytes > budget && selection.held_laws.pop().is_some() {
        selection.used_bytes = render(fx, ev, selection).len();
    }
    if selection.used_bytes > budget {
        // The omission notice itself does not fit; prefer silence to a truncated envelope.
        selection.omitted_pointers = 0;
        selection.used_bytes = render(fx, ev, selection).len();
    }
}

// Fit notes under both ceilings first; append a notice only if it still fits.
fn limit_notes(
    fx: &Fixture,
    ev: &Event,
    text: &str,
    selection: &mut Selection,
    eligible: &BTreeSet<String>,
) {
    let items: BTreeMap<_, _> = fx.items.iter().map(|i| (i.id.as_str(), i)).collect();
    let belongs = |id: &String| items.get(id.as_str()).is_some_and(|i| is_note(i));
    let candidates: Vec<_> = selection
        .full_ids
        .iter()
        .filter(|id| belongs(id))
        .map(|id| (id.clone(), true))
        .chain(
            selection
                .pointer_ids
                .iter()
                .filter(|id| belongs(id))
                .map(|id| (id.clone(), false)),
        )
        .collect();
    selection.full_ids.retain(|id| !belongs(id));
    selection.pointer_ids.retain(|id| !belongs(id));
    let base = selection.clone();
    let mut kept = Selection::default();
    let with_notice = |notes: &mut Selection| {
        let omitted: Vec<_> = candidates
            .iter()
            .filter(|(id, _)| !notes.full_ids.contains(id) && !notes.pointer_ids.contains(id))
            .collect();
        notes.omitted_notes.clear();
        if !omitted.is_empty() && !ev.allowed_scopes.is_empty() {
            let keyword = omitted
                .iter()
                .flat_map(|(id, _)| &items[id.as_str()].triggers.keywords)
                .map(|k| normalize(k))
                .find(|k| has_word(text, k))
                .unwrap_or_else(|| "notas".into());
            notes.omitted_notes.push((omitted.len(), keyword));
        }
    };
    let combined = |notes: &Selection| {
        let mut all = base.clone();
        all.full_ids.extend(notes.full_ids.clone());
        all.pointer_ids.extend(notes.pointer_ids.clone());
        all.omitted_notes = notes.omitted_notes.clone();
        all
    };
    let fits = |notes: &Selection| {
        (fx.config.workspace.notes_budget_bytes == 0
            || render_content(fx, notes, ev.allowed_scopes.is_empty()).len() as u64
                <= fx.config.workspace.notes_budget_bytes)
            && render(fx, ev, &combined(notes)).len() as u64 <= fx.config.workspace.budget_bytes
    };
    let mut demoted: BTreeSet<String> = BTreeSet::new();
    for (id, full) in &candidates {
        // An oversized full note gets a second chance as a pointer.
        for as_full in [true, false]
            .into_iter()
            .filter(|as_full| !as_full || *full)
        {
            let mut next = kept.clone();
            if as_full {
                next.full_ids.push(id.clone());
            } else {
                next.pointer_ids.push(id.clone());
            }
            if fits(&next) {
                if *full && !as_full {
                    demoted.insert(id.clone());
                }
                kept = next;
                break;
            }
        }
    }
    // A full note demoted for size frees its slot: promote the next eligible
    // pointer that fits, keeping full_notes_max and both byte ceilings.
    let max = fx.config.workspace.full_notes_max;
    for (id, _) in &candidates {
        if max > 0 && kept.full_ids.len() >= max {
            break;
        }
        // A note demoted for size never competes for the slot it freed.
        if !eligible.contains(id) || !kept.pointer_ids.contains(id) || demoted.contains(id) {
            continue;
        }
        let mut next = kept.clone();
        next.pointer_ids.retain(|p| p != id);
        next.full_ids.push(id.clone());
        if fits(&next) {
            kept = next;
        }
    }
    with_notice(&mut kept);
    if !fits(&kept) {
        kept.omitted_notes.clear();
    }
    *selection = combined(&kept);
}

/// Keeps at most `MAX_NOTE_POINTERS` note/decision pointers: the highest scored ones
/// (ties: most recent `updated_at`, then id). Rule and law pointers keep their order.
fn limit_note_pointers(fx: &Fixture, scored: &[(f64, &Item)], selection: &mut Selection) {
    let items: BTreeMap<&str, &Item> = fx.items.iter().map(|i| (i.id.as_str(), i)).collect();
    let is_note_id = |id: &str| items.get(id).is_some_and(|i| is_note(i));
    if selection
        .pointer_ids
        .iter()
        .filter(|id| is_note_id(id.as_str()))
        .count()
        <= MAX_NOTE_POINTERS
    {
        return;
    }
    let score_of: BTreeMap<&str, f64> = scored.iter().map(|(s, i)| (i.id.as_str(), *s)).collect();
    let mut note_pointers: Vec<&String> = selection
        .pointer_ids
        .iter()
        .filter(|id| is_note_id(id.as_str()))
        .collect();
    note_pointers.sort_by(|a, b| {
        let sa = score_of.get(a.as_str()).copied().unwrap_or(f64::MIN);
        let sb = score_of.get(b.as_str()).copied().unwrap_or(f64::MIN);
        let ua = DateTime::parse_from_rfc3339(&items[a.as_str()].updated_at).ok();
        let ub = DateTime::parse_from_rfc3339(&items[b.as_str()].updated_at).ok();
        sb.total_cmp(&sa)
            .then_with(|| ub.cmp(&ua))
            .then_with(|| a.cmp(b))
    });
    let keep: BTreeSet<String> = note_pointers
        .into_iter()
        .take(MAX_NOTE_POINTERS)
        .cloned()
        .collect();
    selection
        .pointer_ids
        .retain(|id| !is_note_id(id.as_str()) || keep.contains(id.as_str()));
}

impl Selector for E1 {
    fn name(&self) -> &str {
        "E1"
    }

    fn select(&self, fx: &Fixture, ev: &Event, state: &mut SessionState) -> Selection {
        let real_prompt = ev.allowed_scopes.is_empty() && ev.event_type == "user-prompt-submit";
        let prompt = ev.prompt.as_deref().unwrap_or("");
        let text = prose(&if real_prompt {
            without_images(prompt)
        } else {
            prompt.into()
        });
        let words = word_count(&text);
        let matching_text = if real_prompt && ev.prompt.is_some() && words > 0 && words < 5 {
            format!("{text}\n{}", state.recent_prompts.join("\n"))
        } else {
            text.clone()
        };
        let mut matched = false;
        let touched: Vec<String> = state
            .touched
            .iter()
            .filter(|(_, seq)| ev.event_seq.saturating_sub(*seq) < TOUCH_WINDOW)
            .map(|(p, _)| p.clone())
            .collect();
        let scope = resolve(fx, ev, &touched, &text);

        // Keep note volume out of rule scoring, so adding notes cannot change
        // the law/rule baseline. Generic rule keywords still weigh less.
        let mut df: BTreeMap<String, usize> = BTreeMap::new();
        for item in fx.items.iter().filter(|i| !is_note(i)) {
            for k in &item.triggers.keywords {
                *df.entry(normalize(k)).or_default() += 1;
            }
        }
        let n = fx.items.iter().filter(|i| !is_note(i)).count().max(1) as f64;
        let max_idf = (n + 1.0).ln();
        let idf = |k: &str| {
            let d = *df.get(&normalize(k)).unwrap_or(&0) as f64;
            ((n + 1.0) / (d + 1.0)).ln() / max_idf
        };
        // Rarity for the specific match counts decisions too (the scoring idf above leaves
        // them out to keep the rule baseline); only notes are left out.
        let mut specific_df: BTreeMap<String, usize> = BTreeMap::new();
        for item in fx.items.iter().filter(|i| i.kind != Kind::Note) {
            for k in &item.triggers.keywords {
                *specific_df.entry(normalize(k)).or_default() += 1;
            }
        }
        let specific_n = fx
            .items
            .iter()
            .filter(|i| i.kind != Kind::Note)
            .count()
            .max(1) as f64;
        let specific_idf = |k: &str| {
            let d = *specific_df.get(&normalize(k)).unwrap_or(&0) as f64;
            ((specific_n + 1.0) / (d + 1.0)).ln() / (specific_n + 1.0).ln()
        };
        let now = DateTime::parse_from_rfc3339(&ev.now).ok();
        // The name test only runs for single, rare, plain keywords present in the prompt.
        let rare_single = |k: &str| {
            let k = normalize(k);
            !k.is_empty()
                && !is_function_word(&k)
                && !k.contains(char::is_whitespace)
                && has_word(&text, &k)
                && specific_idf(&k) >= SPECIFIC_NAME_MIN_IDF
        };
        let wanted: BTreeSet<String> = if ev.allowed_scopes.is_empty() {
            fx.items
                .iter()
                .filter(|i| i.kind != Kind::Note && i.kind != Kind::Law)
                .flat_map(|i| &i.triggers.keywords)
                .filter(|k| rare_single(k))
                .map(|k| normalize(k))
                .collect()
        } else {
            BTreeSet::new()
        };
        let names = name_words(fx.items.iter(), &wanted);

        // Globals promoted by a specific match: (promoted score, plain score, id).
        let mut boosted: Vec<(f64, f64, String)> = Vec::new();
        let mut indexed = BTreeSet::new();
        // Each law with whether it is forced (always, or a touched file), its strength and
        // whether one generic word is all that brought it.
        let mut laws: Vec<(&Item, bool, f64, bool)> = Vec::new();
        let generic_words: BTreeSet<String> = fx
            .config
            .hook
            .generic_words
            .iter()
            .map(|w| normalize(w))
            .collect();
        let mut scored: Vec<(f64, &Item)> = Vec::new();
        // Each cross-project pointer candidate stores the item and how many of its keywords matched.
        let mut cross_project_pointers: Vec<(&Item, usize)> = Vec::new();
        for item in fx.items.iter().filter(|i| is_current(i, &ev.now)) {
            let kw: Vec<&String> = item
                .triggers
                .keywords
                .iter()
                .filter(|k| !crate::cue::is_event_keyword(k))
                .filter(|k| {
                    has_word(
                        if item.kind == Kind::Law {
                            &text
                        } else {
                            &matching_text
                        },
                        k,
                    )
                })
                .collect();
            let path_hit = item
                .triggers
                .paths
                .iter()
                .any(|p| touched.iter().any(|t| path_matches(p, t)));
            // An `on:YYYY-MM-DD` keyword makes the item go out like an always item from
            // that day on (a dated note too).
            let due = now.is_some_and(|n| crate::cue::due(item, n.date_naive()));
            if ev.allowed_scopes.is_empty() && item.kind == Kind::Note && !path_hit && !due {
                continue;
            }
            let always = (item.triggers.always || due)
                && !crate::stats::demoted(item, fx.config.workspace.demote_bad_min);
            let project_scope_allowed = eligible(&scope, item);
            let project_keyword = item.scope.starts_with("project:")
                && !kw.is_empty()
                && (ev.allowed_scopes.is_empty() || ev.allowed_scopes.contains(&item.scope));
            if !project_scope_allowed && !project_keyword {
                continue;
            }
            matched |= !kw.is_empty() || path_hit;
            if kw.is_empty() && !path_hit && !always {
                continue;
            }
            // project:X items triggered by keyword while the item is NOT eligible by scope are
            // shown as short pointers, never in full text. path_hit keeps them full (the agent is
            // touching a file in that project). In benchmark mode (allowed_scopes non-empty) the
            // legacy behaviour is preserved so benchmarks keep measuring the same policy.
            let is_project_scope = item.scope.starts_with("project:");
            let real_mode = ev.allowed_scopes.is_empty();
            if is_project_scope && !project_scope_allowed && !path_hit && real_mode {
                cross_project_pointers.push((item, kw.len()));
                continue;
            }
            if item.kind == Kind::Law {
                // A keyword shared by many items says little about this law: each matched
                // keyword weighs 1 / (1 + ln(fan)), fan being how many items carry it.
                let strength: f64 = kw
                    .iter()
                    .map(|k| {
                        let fan = (*df.get(&normalize(k)).unwrap_or(&1)).max(1) as f64;
                        1.0 / (1.0 + fan.ln())
                    })
                    .sum();
                // The same word written twice (case, accents) is still one word.
                let words: BTreeSet<String> = kw.iter().map(|k| normalize(k)).collect();
                let generic = words.len() == 1 && words.is_subset(&generic_words);
                laws.push((item, path_hit || always, strength, generic));
                continue;
            }
            if real_mode
                && !path_hit
                && (item
                    .usage_window
                    .demoted(item.kind, fx.config.workspace.demote_unused_min)
                    || held_back_candidate(fx, item))
            {
                indexed.insert(item.id.clone());
            }
            // A single keyword is specific only when it is rare among items AND reads like a
            // name (capitalised mid-sentence somewhere in the store, or with a digit or a
            // hyphen): common words such as "motor" or "porque" are rare as triggers but not
            // in prompts.
            let specific = real_mode
                && (content_keyword_matches(item, &text) >= 2
                    || item.triggers.keywords.iter().any(|k| {
                        has_word(&text, k)
                            && specific_idf(k) >= SPECIFIC_NAME_MIN_IDF
                            // A name the user types all the time does not pull a global
                            // item into every conversation; project items keep it.
                            && !(item.scope == "global"
                                && fx.prompt_words.is_common(&normalize(k)))
                            && name_like_keyword(k, &names)
                    }));
            let boost = item.scope == "global" && specific && !path_hit;
            if is_note(item)
                && !path_hit
                && !due
                && keyword_matches(item, &text) < 2
                && !(real_mode && specific)
            {
                // History alone and non-specific keywords cannot promote notes or decisions.
                indexed.insert(item.id.clone());
            }
            if kw.is_empty()
                && !path_hit
                && always
                // An intention goes out whole once, never as a pointer forever.
                && !crate::cue::once(item)
                && fx.config.workspace.index_over_bytes > 0
                && item.body.len() as u64 > fx.config.workspace.index_over_bytes
            {
                indexed.insert(item.id.clone());
            }
            let proximity = if path_hit {
                1.0
            } else if boost {
                0.5
            } else {
                match item.scope.split_once(':') {
                    Some(("project", p)) if scope.primary.as_deref() == Some(p) => 0.6,
                    Some(("project", _)) => 0.5,
                    Some(("link", _)) => 0.4,
                    _ => 0.2,
                }
            };
            let recency = match (now, DateTime::parse_from_rfc3339(&item.updated_at)) {
                (Some(now), Ok(upd)) => {
                    let days = (now - upd).num_seconds().max(0) as f64 / 86_400.0;
                    0.5_f64.powf(days / HALF_LIFE_DAYS)
                }
                _ => 0.5,
            };
            let strength = if path_hit || always {
                1.0
            } else {
                kw.iter().map(|k| idf(k)).fold(0.0, f64::max)
            };
            let strength = if real_prompt
                && !kw.is_empty()
                && !kw.iter().any(|k| has_word(&text, k))
                && !path_hit
                && !always
            {
                strength * 0.5
            } else {
                strength
            };
            let rest = W_RECENCY * recency
                + W_IMPORTANCE * item.importance.clamp(0.0, 1.0)
                + W_MATCH * strength;
            let score = W_PROXIMITY * proximity + rest;
            if boost {
                boosted.push((score, W_PROXIMITY * 0.2 + rest, item.id.clone()));
            }
            if score >= fx.config.workspace.min_score {
                scored.push((score, item));
            }
        }

        // At most two promoted globals per event, chosen before any layer packs them, so an
        // extra global never takes a slot and is then dropped. The rest keep their plain score.
        boosted.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.2.cmp(&b.2)));
        for (_, plain, id) in boosted.iter().skip(MAX_PROMOTED_GLOBALS) {
            if *plain < fx.config.workspace.min_score {
                scored.retain(|(_, item)| item.id != *id);
            } else if let Some(entry) = scored.iter_mut().find(|(_, item)| item.id == *id) {
                entry.0 = *plain;
            }
        }

        // Keep the original ranking for the abstention gate and its telemetry.
        let mut raw_scored = scored.clone();
        raw_scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.id.cmp(&b.1.id)));
        for (score, item) in &mut scored {
            if ev.allowed_scopes.is_empty() && fx.config.ranking.enabled() {
                *score += item.ranking.total();
            }
            let path_hit = item
                .triggers
                .paths
                .iter()
                .any(|p| touched.iter().any(|t| path_matches(p, t)));
            if !path_hit && *score < fx.config.workspace.full_min_score {
                indexed.insert(item.id.clone());
            }
        }

        let budget = usize::try_from(fx.config.workspace.budget_bytes).unwrap_or(usize::MAX);
        let mut full: Vec<String> = Vec::new();
        let fits = |ids: &[String], ptr: &[String]| {
            Selection::new(fx, ev, ids.to_vec(), ptr.to_vec()).used_bytes <= budget
        };
        // Served laws stay silent in real prompts until compaction or session-start.
        // Real mode: forced laws first, then the strongest match, so the critical ones open the
        // delivery; past `max_full_laws` keyword-only laws are held back as one pointer line.
        // Benchmark mode keeps the legacy id order and no limit.
        let real_mode = ev.allowed_scopes.is_empty();
        if real_mode {
            laws.sort_by(|a, b| {
                b.1.cmp(&a.1)
                    .then_with(|| b.2.total_cmp(&a.2))
                    .then_with(|| b.0.importance.total_cmp(&a.0.importance))
                    .then_with(|| a.0.id.cmp(&b.0.id))
            });
        } else {
            laws.sort_by(|a, b| a.0.id.cmp(&b.0.id));
        }
        let max_full_laws = fx.config.hook.max_full_laws;
        let mut keyword_laws = 0;
        let mut held_laws: Vec<String> = Vec::new();
        let mut generic_laws: Vec<String> = Vec::new();
        let mut law_reminders: Vec<String> = Vec::new();
        // Keyword laws delivered in full, in order: the last ones give way to the held line.
        let mut keyword_full: Vec<String> = Vec::new();
        for (law, forced, _, generic) in laws {
            // In real mode a law is skipped only while it is the version delivered in full; a
            // missing version (a session saved by an older release) counts as changed.
            let unchanged = !ev.allowed_scopes.is_empty()
                || state
                    .law_full
                    .get(&law.id)
                    .is_some_and(|version| version == &super::selector::law_version(law));
            if state.served.contains(&law.id) && unchanged {
                if !ev.allowed_scopes.is_empty() {
                    // Benchmark mode keeps the legacy reminder line.
                    law_reminders.push(law.id.clone());
                }
                continue;
            }
            // One generic word says little about the prompt: the law is named once per session
            // and never takes a place among the laws in full. A law the session already holds
            // in an older version competes like any other keyword law, limit included.
            if real_mode && !forced && generic && !state.served.contains(&law.id) {
                if !state.pointed.contains_key(&law.id) {
                    held_laws.push(law.id.clone());
                    generic_laws.push(law.id.clone());
                }
                continue;
            }
            if real_mode && !forced && max_full_laws > 0 && keyword_laws >= max_full_laws {
                held_laws.push(law.id.clone());
                continue;
            }
            let mut next = full.clone();
            next.push(law.id.clone());
            if fits(&next, &[]) {
                full = next;
                keyword_laws += usize::from(!forced);
                if !forced {
                    keyword_full.push(law.id.clone());
                }
            } else if real_mode && !forced {
                // A keyword law that does not fit is named on the held-back line, never dropped
                // unseen. A forced one that does not fit stays a coverage overflow.
                held_laws.push(law.id.clone());
            }
        }
        // The held-back law line keeps its room: the other layers fit around it.
        let held_room = held_laws.clone();
        let fits = |ids: &[String], ptr: &[String]| {
            let mut next = Selection::new(fx, ev, ids.to_vec(), ptr.to_vec());
            if real_mode && !held_room.is_empty() {
                next.held_laws = held_room.clone();
                next.used_bytes = render(fx, ev, &next).len();
            }
            next.used_bytes <= budget
        };
        // Then layers in order with their quota of the remaining budget; leftovers become pointers.
        scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.id.cmp(&b.1.id)));
        let quotas = [
            fx.config.quotas.project,
            fx.config.quotas.link,
            fx.config.quotas.global,
        ];
        let base = Selection::new(fx, ev, full.clone(), vec![]).used_bytes;
        let remaining = budget.saturating_sub(base) as f64;
        let mut carry = 0.0;
        let mut pointers: Vec<String> = Vec::new();
        for (idx, quota) in quotas.iter().enumerate() {
            let allowance = remaining * quota + carry;
            let start = Selection::new(fx, ev, full.clone(), vec![]).used_bytes;
            for (_, item) in scored
                .iter()
                .filter(|(_, i)| layer(i) == idx && !is_note(i))
            {
                if indexed.contains(&item.id) {
                    // Item outside the focus: uses only the index line.
                    pointers.push(item.id.clone());
                    continue;
                }
                if state.served.contains(&item.id) {
                    // Already delivered in full this session. Benchmark mode keeps the legacy
                    // pointer; real mode drops it to reduce noise.
                    if !ev.allowed_scopes.is_empty() {
                        pointers.push(item.id.clone());
                    }
                    continue;
                }
                let mut next = full.clone();
                next.push(item.id.clone());
                let used = Selection::new(fx, ev, next.clone(), vec![]).used_bytes;
                if used <= budget && (used - start) as f64 <= allowance {
                    full = next;
                } else {
                    pointers.push(item.id.clone());
                }
            }
            let spent = Selection::new(fx, ev, full.clone(), vec![])
                .used_bytes
                .saturating_sub(start);
            carry = (allowance - spent as f64).max(0.0);
        }
        // Preserve the existing law/rule pointer fit predicate, including the envelope.
        let mut kept = Vec::new();
        for id in law_reminders.into_iter().chain(pointers.iter().cloned()) {
            let mut next = kept.clone();
            next.push(id);
            if fits(&full, &next) {
                kept = next;
            }
        }
        // Freeze laws and rules before notes can consume any budget.
        let mut selection = Selection::new(fx, ev, full, kept);
        let remaining = budget.saturating_sub(selection.used_bytes) as f64;
        let mut carry = 0.0;
        let mut full_notes = 0;
        let mut pending_pointers = Vec::new();
        // Notes allowed in full (not indexed, not served yet), for slot reuse.
        let eligible: BTreeSet<String> = scored
            .iter()
            .filter(|(_, i)| {
                is_note(i) && !indexed.contains(&i.id) && !state.served.contains(&i.id)
            })
            .map(|(_, i)| i.id.clone())
            .collect();
        for (idx, quota) in quotas.iter().enumerate() {
            let allowance = remaining * quota + carry;
            let start = render(fx, ev, &selection).len();
            let mut notes: Vec<_> = scored
                .iter()
                .filter(|(_, i)| layer(i) == idx && is_note(i))
                .map(|(_, i)| *i)
                .collect();
            // Notes keep their legacy recency order; in real mode the ranking adjustment comes
            // first, so with every adjustment at zero the order is exactly the legacy one.
            let adjust = |item: &Item| {
                if ev.allowed_scopes.is_empty() && fx.config.ranking.enabled() {
                    item.ranking.total()
                } else {
                    0.0
                }
            };
            notes.sort_by(|a, b| {
                adjust(b)
                    .total_cmp(&adjust(a))
                    .then_with(|| {
                        DateTime::parse_from_rfc3339(&b.updated_at)
                            .ok()
                            .cmp(&DateTime::parse_from_rfc3339(&a.updated_at).ok())
                    })
                    .then_with(|| a.id.cmp(&b.id))
            });
            let mut note_pointers = Vec::new();
            for item in notes {
                let mut next = selection.clone();
                next.full_ids.push(item.id.clone());
                let used = render(fx, ev, &next).len();
                if !indexed.contains(&item.id)
                    && !state.served.contains(&item.id)
                    && (fx.config.workspace.full_notes_max == 0
                        || full_notes < fx.config.workspace.full_notes_max)
                    && used <= budget
                    && (used - start) as f64 <= allowance
                {
                    selection = next;
                    full_notes += 1;
                } else {
                    note_pointers.push(item.id.clone());
                }
            }
            let spent = render(fx, ev, &selection).len().saturating_sub(start);
            carry = (allowance - spent as f64).max(0.0);
            pending_pointers.extend(note_pointers);
        }
        selection.pointer_ids.extend(pending_pointers);
        limit_notes(fx, ev, &text, &mut selection, &eligible);
        // Real mode only: too many note/decision pointers is noise; keep the best five.
        // Benchmark mode (allowed_scopes filled) keeps measuring the legacy policy.
        if ev.allowed_scopes.is_empty() {
            limit_note_pointers(fx, &scored, &mut selection);
        }
        // Add cross-project keyword pointers (max 3) that fit inside the budget.
        // Candidates are sorted by relevance (more keyword matches first, then id), duplicates
        // against existing pointers/full items are skipped, and the budget is checked for each
        // candidate in order; if one does not fit the next candidate is tried instead of stopping.
        let mut cross_pointer_entries = cross_project_pointers;
        cross_pointer_entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.id.cmp(&b.0.id)));
        let mut inserted = 0;
        for (item, _) in &cross_pointer_entries {
            if inserted >= 3 {
                break;
            }
            let id = &item.id;
            if selection.pointer_ids.contains(id) || selection.full_ids.contains(id) {
                continue;
            }
            let mut next = selection.pointer_ids.clone();
            next.push(id.clone());
            if fits(&selection.full_ids, &next) {
                selection.pointer_ids.push(id.clone());
                inserted += 1;
            }
        }
        let fallback = real_prompt && ev.prompt.is_some() && words == 0 && !matched;
        if fallback {
            if let Some(primary) = &scope.primary {
                let project = format!("project:{primary}");
                let mut candidates: Vec<_> = fx
                    .items
                    .iter()
                    .filter(|item| {
                        matches!(item.kind, Kind::Rule | Kind::Law)
                            && item.scope == project
                            && is_current(item, &ev.now)
                            && !state.served.contains(&item.id)
                    })
                    .collect();
                candidates.sort_by(|a, b| {
                    b.importance
                        .total_cmp(&a.importance)
                        .then_with(|| {
                            DateTime::parse_from_rfc3339(&b.updated_at)
                                .ok()
                                .cmp(&DateTime::parse_from_rfc3339(&a.updated_at).ok())
                        })
                        .then_with(|| a.id.cmp(&b.id))
                });
                let fallback_fits = |next: &Selection| {
                    #[cfg(test)]
                    FALLBACK_RENDER_CALLS.with(|calls| calls.set(calls.get() + 1));
                    render(fx, ev, next).len() <= budget
                };
                // Bound evaluations even when candidates are skipped or do not fit.
                // Up to 3 rules actually added (an item already in full does not use a slot).
                let mut added = 0;
                for item in candidates.into_iter().take(MAX_POINTERS + 3) {
                    if added >= 3 {
                        break;
                    }
                    if selection.full_ids.contains(&item.id) {
                        continue;
                    }
                    let path_hit = item
                        .triggers
                        .paths
                        .iter()
                        .any(|p| touched.iter().any(|t| path_matches(p, t)));
                    // An unscored fallback has no evidence for full delivery.
                    let score = scored
                        .iter()
                        .find(|(_, candidate)| candidate.id == item.id)
                        .map(|(score, _)| *score);
                    if item.kind != Kind::Law
                        && !path_hit
                        && (score.is_none_or(|score| score < fx.config.workspace.full_min_score)
                            || item
                                .usage_window
                                .demoted(item.kind, fx.config.workspace.demote_unused_min)
                            || held_back_candidate(fx, item))
                    {
                        if selection.pointer_ids.len() < MAX_POINTERS
                            && !selection.pointer_ids.contains(&item.id)
                        {
                            let mut next = selection.clone();
                            next.pointer_ids.push(item.id.clone());
                            if fallback_fits(&next) {
                                selection = next;
                            }
                        }
                        continue;
                    }
                    let mut next = selection.clone();
                    next.pointer_ids.retain(|id| id != &item.id);
                    next.full_ids.push(item.id.clone());
                    if fallback_fits(&next) {
                        selection = next;
                        added += 1;
                    } else if selection.pointer_ids.len() < MAX_POINTERS
                        && !selection.pointer_ids.contains(&item.id)
                    {
                        let mut next = selection.clone();
                        next.pointer_ids.push(item.id.clone());
                        if fallback_fits(&next) {
                            selection = next;
                        }
                    }
                }
            }
        }
        finalize_pointers(
            fx,
            &mut selection,
            &scored,
            &cross_pointer_entries,
            ev,
            state,
        );
        if real_prompt && ev.prompt.is_some() && !text.trim().is_empty() {
            let mut end = text.len().min(400);
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            state.recent_prompts.push(text[..end].to_string());
            let excess = state.recent_prompts.len().saturating_sub(2);
            state.recent_prompts.drain(..excess);
        }
        let path_hit = |item: &Item| {
            item.triggers
                .paths
                .iter()
                .any(|p| touched.iter().any(|t| path_matches(p, t)))
        };
        // Path scores and always-only rules are not evidence from the prompt.
        let mut candidates = raw_scored
            .iter()
            .filter(|(_, item)| !path_hit(item) && keyword_matches(item, &matching_text) > 0);
        let best = candidates.next();
        let top = best.map_or(0.0, |(score, _)| *score);
        let second = candidates.next().map_or(0.0, |(score, _)| *score);
        let minimum = if fx.config.workspace.abstain_below > 0.0 {
            fx.config.workspace.abstain_below
        } else {
            fx.config.shadow.abstain_min_score
        };
        let mut decision = crate::shadow::ShadowDecision::new(
            top,
            top - second,
            best.map_or(0, |(_, item)| keyword_matches(item, &matching_text)),
            minimum,
        );
        decision.would_abstain &= !fallback;
        let abstained =
            real_prompt && fx.config.workspace.abstain_below > 0.0 && decision.would_abstain;
        if abstained {
            selection.full_ids.retain(|id| {
                fx.items
                    .iter()
                    .any(|item| &item.id == id && (item.kind == Kind::Law || path_hit(item)))
            });
            selection
                .pointer_ids
                .retain(|id| fx.items.iter().any(|item| &item.id == id && path_hit(item)));
            selection.omitted_notes.clear();
            selection.omitted_pointers = 0;
        }
        selection.held_laws = held_laws;
        selection.generic_laws = generic_laws;
        if real_mode {
            selection.law_reminder = law_reminder(fx, &selection.full_ids);
            // The held line must not push the delivery past the budget: the last keyword laws
            // in full move to it (a title costs far less than a body) until everything fits.
            let budget = fx.config.workspace.budget_bytes as usize;
            while !selection.held_laws.is_empty() && render(fx, ev, &selection).len() > budget {
                // Pointers go first; only then does a law in full give way.
                if selection.pointer_ids.pop().is_some() {
                    selection.omitted_pointers += 1;
                    continue;
                }
                let Some(id) = keyword_full.pop() else { break };
                selection.full_ids.retain(|f| f != &id);
                selection.law_versions.remove(&id);
                selection.held_laws.insert(0, id);
                selection.law_reminder = law_reminder(fx, &selection.full_ids);
            }
        }
        trim_pointers_to_budget(fx, ev, &mut selection);
        if real_prompt && fx.config.shadow.enabled {
            decision.abstained = abstained;
            selection.shadow = Some(decision);
        }
        selection.path_ids = fx
            .items
            .iter()
            .filter(|item| {
                selection.full_ids.contains(&item.id)
                    && item
                        .triggers
                        .paths
                        .iter()
                        .any(|p| touched.iter().any(|t| path_matches(p, t)))
            })
            .map(|item| item.id.clone())
            .collect();
        selection.law_versions = fx
            .items
            .iter()
            .filter(|item| item.kind == Kind::Law && selection.full_ids.contains(&item.id))
            .map(|item| (item.id.clone(), super::selector::law_version(item)))
            .collect();
        selection
    }
}

#[cfg(test)]
mod tests {
    use super::{has_word, prose, safe_relative, under};

    #[test]
    fn notes_keep_recency_order_when_adjustments_are_equal() {
        let (mut fx, ev) = prompt_fixture();
        let mut base = fx.items[0].clone();
        base.kind = Kind::Note;
        base.triggers.paths = vec!["src/*".into()];
        base.scope = "global".into();
        fx.items = [
            ("old", "2025-01-01T00:00:00Z"),
            ("new", "2026-12-01T00:00:00Z"),
        ]
        .into_iter()
        .map(|(id, at)| {
            let mut item = base.clone();
            item.id = id.into();
            item.updated_at = at.into();
            item
        })
        .collect();
        fx.config.workspace.full_notes_max = 1;
        fx.config.workspace.full_min_score = 0.0;
        let pick = |fx: &Fixture| {
            let mut state = SessionState::default();
            state.touched.push(("src/main.rs".into(), ev.event_seq));
            E1.select(fx, &ev, &mut state).full_ids
        };
        assert_eq!(pick(&fx), vec!["new"]);
        // A recency bonus on the newer note never hands the slot to the older one.
        fx.items[1].ranking.recent_bonus = 0.03;
        assert_eq!(pick(&fx), vec!["new"]);
        fx.items[0].ranking.use_bonus = 0.05;
        assert_eq!(pick(&fx), vec!["old"]);
    }

    #[test]
    fn ranking_orders_decisions_and_path_notes_before_packing() {
        for kind in [Kind::Decision, Kind::Note] {
            let (mut fx, ev) = prompt_fixture();
            let mut base = fx.items[0].clone();
            base.kind = kind;
            base.triggers.paths = vec!["src/*".into()];
            base.scope = "global".into();
            fx.items = (0..2)
                .map(|n| {
                    let mut item = base.clone();
                    item.id = format!("n{n}");
                    item
                })
                .collect();
            fx.config.workspace.full_notes_max = 1;
            fx.config.workspace.full_min_score = 0.0;
            let mut state = SessionState::default();
            state.touched.push(("src/main.rs".into(), ev.event_seq));
            fx.items[1].ranking.use_bonus = 0.05;
            let selected = E1.select(&fx, &ev, &mut state);
            assert_eq!(selected.full_ids, vec!["n1"]);
        }
    }

    #[test]
    fn ranking_changes_order_and_full_threshold_but_not_gates_or_benchmarks() {
        let (mut fx, mut ev) = prompt_fixture();
        let mut base = fx.items[0].clone();
        base.kind = Kind::Rule;
        base.triggers.always = true;
        base.triggers.keywords = vec!["ranking".into()];
        base.scope = "global".into();
        base.body = "A short rule.".into();
        fx.items = (0..3)
            .map(|n| {
                let mut item = base.clone();
                item.id = format!("r{n}");
                item
            })
            .collect();
        ev.prompt = Some("ranking".into());
        fx.config.workspace.full_min_score = 0.0;
        let select = |fx: &Fixture, ev: &Event| E1.select(fx, ev, &mut SessionState::default());
        let baseline = select(&fx, &ev);
        fx.items[2].ranking.use_bonus = 0.05;
        fx.items[0].ranking.unused_penalty = 0.05;
        let adjusted = select(&fx, &ev);
        assert_eq!(adjusted.full_ids, vec!["r2", "r1", "r0"]);
        assert_eq!(
            adjusted.shadow.as_ref().unwrap().top,
            baseline.shadow.as_ref().unwrap().top
        );
        let raw = baseline.shadow.as_ref().unwrap().top;
        fx.config.workspace.full_min_score = raw + 0.025;
        let threshold = select(&fx, &ev);
        assert_eq!(threshold.full_ids, vec!["r2"]);
        fx.config.workspace.abstain_below = raw + 0.025;
        assert!(select(&fx, &ev).shadow.unwrap().abstained);
        fx.config.workspace.abstain_below = 0.0;
        fx.config.workspace.min_score = raw + 0.025;
        assert!(select(&fx, &ev).full_ids.is_empty());
        fx.config.workspace.min_score = 0.0;
        fx.config.workspace.full_min_score = 0.0;
        fx.config.ranking = crate::config::Ranking {
            use_bonus: 0.0,
            unused_penalty: 0.0,
            recent_bonus: 0.0,
        };
        assert_eq!(select(&fx, &ev).full_ids, baseline.full_ids);
        fx.config.ranking = Default::default();
        ev.allowed_scopes = vec!["global".into()];
        let benchmark = select(&fx, &ev);
        for item in &mut fx.items {
            item.ranking = Default::default();
        }
        assert_eq!(
            render(&fx, &ev, &benchmark),
            render(&fx, &ev, &select(&fx, &ev))
        );
        ev.allowed_scopes.clear();
        fx.items[2].ranking.recent_bonus = 0.03;
        assert_eq!(select(&fx, &ev).full_ids[0], "r2");
        fx.items[2].kind = Kind::Law;
        let law = select(&fx, &ev);
        fx.items[2].ranking.recent_bonus = 0.0;
        assert_eq!(render(&fx, &ev, &law), render(&fx, &ev, &select(&fx, &ev)));
    }

    #[test]
    fn an_excerpt_longer_than_the_body_is_not_sent() {
        let (mut fx, ev) = prompt_fixture();
        fx.config.hook.full_max_bytes = 100;
        fx.items.truncate(1);
        fx.items[0].kind = Kind::Rule;
        fx.items[0].body = "x".repeat(150);
        let ids = fx.items.iter().map(|i| i.id.clone()).collect();
        let selection = Selection::new(&fx, &ev, ids, vec![]);
        let output = render(&fx, &ev, &selection);
        assert!(output.contains(&"x".repeat(150)), "{output}");
        assert!(!output.contains("(full: elo context"), "{output}");
    }

    #[test]
    fn layered_rendering_and_packing() {
        let (mut fx, ev) = prompt_fixture();
        fx.config.hook.full_max_bytes = 360;
        let opening = "This opening sentence has enough bytes to stand alone as a useful summary.";
        let body = format!("{opening} {}", "hidden detail ".repeat(100));
        fx.items.truncate(3);
        for item in &mut fx.items {
            item.kind = Kind::Rule;
            item.body = body.clone();
        }
        let ids = fx.items.iter().map(|i| i.id.clone()).collect();
        let selection = Selection::new(&fx, &ev, ids, vec![]);
        let output = render(&fx, &ev, &selection);
        assert!(output.contains(&format!(
            "{opening}… (full: elo context global --ids note-0)"
        )));
        assert!(!output.contains("hidden detail"));
        fx.items[0].kind = Kind::Law;
        fx.items[1].body = "Short body.".into();
        let output = render(&fx, &ev, &selection);
        assert!(output.contains(&body));
        assert!(output.contains("note-1: Short body.\n"));
        fx.config.hook.full_max_bytes = 0;
        assert!(render(&fx, &ev, &selection).contains(&format!("note-2: {body}\n")));

        for item in &mut fx.items {
            item.kind = Kind::Rule;
            item.body = body.clone();
        }
        fx.config.workspace.full_min_score = 0.0;
        fx.config.workspace.budget_bytes = 1800;
        let legacy = E1.select(&fx, &ev, &mut SessionState::default());
        fx.config.hook.full_max_bytes = 360;
        let layered = E1.select(&fx, &ev, &mut SessionState::default());
        assert!(layered.full_ids.len() > legacy.full_ids.len());
        assert_eq!(layered.used_bytes, render(&fx, &ev, &layered).len());
        assert!(layered.used_bytes <= 1800);
    }

    #[test]
    fn abstention_preserves_laws_paths_and_legacy_events() {
        let (mut fx, mut ev) = prompt_fixture();
        fx.items[0].kind = Kind::Law;
        fx.items[1].kind = Kind::Rule;
        fx.items[1].triggers.paths = vec!["src/*".into()];
        fx.config.workspace.full_min_score = 0.0;
        let select = |fx: &Fixture, ev: &Event| E1.select(fx, ev, &mut SessionState::default());
        let baseline = select(&fx, &ev);
        assert!(!baseline.shadow.as_ref().unwrap().abstained);
        fx.config.workspace.abstain_below = 1.0;
        let gated = select(&fx, &ev);
        assert_eq!(gated.full_ids, ["note-0"]);
        assert!(gated.pointer_ids.is_empty());
        assert!(gated.omitted_notes.is_empty());
        assert_eq!(gated.omitted_pointers, 0);
        assert_eq!(gated.used_bytes, render(&fx, &ev, &gated).len());
        assert!(gated.shadow.as_ref().unwrap().abstained);
        assert_eq!(
            baseline.shadow.as_ref().unwrap().top,
            gated.shadow.as_ref().unwrap().top
        );
        let mut state = SessionState::default();
        state.touched.push(("src/main.rs".into(), ev.event_seq));
        let paths = E1.select(&fx, &ev, &mut state);
        assert!(paths.shadow.unwrap().abstained);
        assert!(paths.full_ids.contains(&"note-1".into()));
        assert!(paths.path_ids.contains(&"note-1".into()));
        fx.config.workspace.abstain_below = baseline.shadow.as_ref().unwrap().top;
        let boundary = select(&fx, &ev);
        assert!(!boundary.shadow.as_ref().unwrap().abstained);
        assert!(!boundary.shadow.as_ref().unwrap().would_abstain);
        assert_eq!(render(&fx, &ev, &baseline), render(&fx, &ev, &boundary));
        fx.config.shadow.abstain_min_score = 1.0;
        fx.config.workspace.abstain_below = 0.01;
        assert!(!select(&fx, &ev).shadow.unwrap().would_abstain);
        assert_eq!(
            render(&fx, &ev, &baseline),
            render(&fx, &ev, &select(&fx, &ev))
        );
        for benchmark in [false, true] {
            ev.event_type = if benchmark {
                "user-prompt-submit"
            } else {
                "pre-tool-use"
            }
            .into();
            if benchmark {
                ev.allowed_scopes.push("global".into());
            }
            fx.config.workspace.abstain_below = 0.0;
            let before = select(&fx, &ev);
            fx.config.workspace.abstain_below = 1.0;
            assert_eq!(
                render(&fx, &ev, &before),
                render(&fx, &ev, &select(&fx, &ev))
            );
        }
        ev.allowed_scopes.clear();
        fx.items.retain(|item| item.kind != Kind::Law);
        assert!(render(&fx, &ev, &select(&fx, &ev)).is_empty());
        fx.config.shadow.enabled = false;
        assert!(render(&fx, &ev, &select(&fx, &ev)).is_empty());
    }

    #[test]
    fn recent_path_does_not_mask_weak_prompt_and_keeps_its_pointer() {
        let (mut fx, mut ev) = prompt_fixture();
        fx.items[0].kind = Kind::Law;
        fx.items[1].kind = Kind::Rule;
        fx.items[1].triggers.paths = vec!["src/*".into()];
        fx.config.workspace.full_min_score = 0.0;
        fx.config.workspace.abstain_below = 0.6;
        fx.config.shadow.abstain_min_score = 0.1;
        ev.event_seq = 10;
        for large_body in [false, true] {
            fx.config.workspace.budget_bytes = 1500;
            if large_body {
                fx.items[1].body = "x".repeat(5000);
            }
            let mut state = SessionState::default();
            state.touched.push(("src/main.rs".into(), 7));
            let sel = E1.select(&fx, &ev, &mut state);
            let shadow = sel.shadow.as_ref().unwrap();
            assert!(shadow.top < 0.6);
            assert!(shadow.abstained && shadow.would_abstain);
            assert!(sel.full_ids.contains(&"note-0".into()));
            if large_body {
                assert_eq!(sel.full_ids, ["note-0"]);
                assert_eq!(sel.pointer_ids, ["note-1"]);
            } else {
                assert_eq!(sel.full_ids.len(), 2);
                assert!(sel.full_ids.contains(&"note-1".into()));
                assert!(sel.pointer_ids.is_empty());
            }
            assert!(sel.omitted_notes.is_empty());
            assert_eq!(sel.omitted_pointers, 0);
            assert!(render(&fx, &ev, &sel).len() <= 1500);
        }
    }

    #[test]
    fn wordless_fallback_bypasses_both_actual_and_shadow_abstention() {
        let (mut fx, mut ev) = fallback_fixture(3);
        for prompt in ["", "[Image: source: /tmp/picture.png]", "..."] {
            ev.prompt = Some(prompt.into());
            fx.config.workspace.abstain_below = 0.0;
            let baseline = E1.select(&fx, &ev, &mut SessionState::default());
            assert!(!baseline.pointer_ids.is_empty());
            fx.config.workspace.abstain_below = 0.9;
            let gated = E1.select(&fx, &ev, &mut SessionState::default());
            assert_eq!(render(&fx, &ev, &baseline), render(&fx, &ev, &gated));
            let shadow = gated.shadow.unwrap();
            assert_eq!(shadow.top, 0.0);
            assert!(!shadow.abstained && !shadow.would_abstain);
        }
    }

    #[test]
    fn shadow_preserves_delivery_and_only_observes_real_prompts() {
        let (mut fx, mut ev) = prompt_fixture();
        let mut enabled = SessionState::default();
        let mut disabled = enabled.clone();
        for (seq, prompt) in ["zebra herd", "unrelated topic", "zebra", "zebra herd again"]
            .iter()
            .enumerate()
        {
            ev.event_seq = seq as u64;
            ev.prompt = Some((*prompt).into());
            fx.config.shadow.enabled = true;
            let a = E1.select(&fx, &ev, &mut enabled);
            assert!(a.shadow.is_some());
            fx.config.shadow.enabled = false;
            let b = E1.select(&fx, &ev, &mut disabled);
            assert!(b.shadow.is_none());
            assert_eq!(a.full_ids, b.full_ids);
            assert_eq!(a.pointer_ids, b.pointer_ids);
            assert_eq!(a.used_bytes, b.used_bytes);
            assert_eq!(render(&fx, &ev, &a), render(&fx, &ev, &b));
            enabled.record(&ev, &a);
            disabled.record(&ev, &b);
        }
        fx.config.shadow.enabled = true;
        fx.items.truncate(1);
        fx.items[0].kind = Kind::Rule;
        fx.items[0].importance = 1.0;
        fx.items[0].triggers.always = true;
        fx.items[0].updated_at = ev.now.clone();
        let high = E1.select(&fx, &ev, &mut enabled).shadow.unwrap();
        assert!(high.top >= 0.55);
        assert!(!high.would_abstain);
        fx.items.clear();
        assert!(
            E1.select(&fx, &ev, &mut enabled)
                .shadow
                .unwrap()
                .would_abstain
        );
        ev.allowed_scopes.push("global".into());
        assert!(E1.select(&fx, &ev, &mut enabled).shadow.is_none());
        ev.allowed_scopes.clear();
        ev.event_type = "session-start".into();
        assert!(E1.select(&fx, &ev, &mut enabled).shadow.is_none());
    }

    #[test]
    fn a_fence_opened_mid_line_hides_the_block() {
        let p = prose("Sort these: ```text\nrelease-check\naudit\n```. done api");
        assert!(!has_word(&p, "release-check"));
        assert!(has_word(&p, "api"));
        let q = prose("open ```\nbilling never closed");
        assert!(!has_word(&q, "billing"));
    }

    #[test]
    fn words_inside_code_never_count() {
        let p = prose("fix api\n```\nbilling.charge()\n```\nand `web` too");
        assert!(has_word(&p, "api"));
        assert!(!has_word(&p, "billing"));
        assert!(!has_word(&p, "web"));
    }

    #[test]
    fn double_backtick_spans_and_unmatched_ticks() {
        let p = prose("see ``a `web` b`` then billing and a lone ` tick");
        assert!(!has_word(&p, "web"));
        assert!(has_word(&p, "billing"));
    }

    #[test]
    fn indented_code_blocks_are_ignored() {
        let p = prose("check this:\n    billing.run()\nok api");
        assert!(!has_word(&p, "billing"));
        assert!(has_word(&p, "api"));
    }

    #[test]
    fn root_dot_covers_workspace_and_paths_are_confined() {
        assert!(under("api/src/x.ts", "."));
        assert!(under(".", "."));
        assert!(!under("", "."));
        assert!(!under("api2/x.ts", "api"));
        assert!(under("api/x.ts", "api/"));
        assert!(under("./api/x.ts", "./api/"));
        assert!(!under("../api/x.ts", "api"));
        assert!(!under(".api/x.ts", "api"));
        assert!(!safe_relative("/etc/passwd"));
        assert!(!safe_relative("../outside.ts"));
        assert!(safe_relative("api/src/x.ts"));
    }

    use super::*;

    fn note_fixture(rules: usize, benchmark: bool) -> (Fixture, Event) {
        let mut fx = super::super::load_fixture("bench/fixture/v0").unwrap();
        fx.config.workspace.min_score = 0.0;
        // These policy fixtures exercise legacy full-body packing.
        fx.config.hook.full_max_bytes = 0;
        fx.config.hook.pointer_min_score = 0.0;
        fx.config.workspace.full_notes_max = 1;
        let note_base = fx
            .items
            .iter()
            .find(|i| is_note(i))
            .cloned()
            .expect("fixture has a note");
        let rule_base = fx
            .items
            .iter()
            .find(|i| !is_note(i) && i.kind != Kind::Law)
            .cloned()
            .expect("fixture has a rule");
        let mut items = Vec::new();
        for n in 0..8 {
            let mut it = note_base.clone();
            it.id = format!("note-{n}");
            it.kind = Kind::Note;
            it.status = Status::Active;
            it.scope = "global".into();
            it.triggers.keywords = vec!["zebra".into()];
            it.triggers.paths.clear();
            it.triggers.always = false;
            it.importance = 0.5;
            it.expires_at = None;
            // note-7 is the most recent, so it scores highest; bodies never fit in full.
            it.updated_at = format!("2026-01-0{}T00:00:00Z", n + 1);
            it.body = "n".repeat(50_000);
            items.push(it);
        }
        for r in 0..rules {
            let mut it = rule_base.clone();
            it.id = format!("rule-{r}");
            it.status = Status::Active;
            it.scope = "global".into();
            it.triggers.keywords = vec!["zebra".into()];
            it.triggers.paths.clear();
            it.triggers.always = false;
            it.importance = 0.9;
            it.expires_at = None;
            it.updated_at = "2026-01-09T00:00:00Z".into();
            it.body = "r".repeat(50_000);
            items.push(it);
        }
        fx.items = items;
        let mut ev = fx.events[0].clone();
        ev.prompt = Some("zebra herd".into());
        ev.now = "2026-01-10T00:00:00Z".into();
        ev.cwd = ".".into();
        ev.allowed_scopes = if benchmark {
            ["project:other".to_string()].into_iter().collect()
        } else {
            Default::default()
        };
        (fx, ev)
    }

    fn prompt_fixture() -> (Fixture, Event) {
        let (mut fx, mut ev) = note_fixture(1, false);
        ev.event_type = "user-prompt-submit".into();
        fx.config.workspace.budget_bytes = 100_000;
        for item in &mut fx.items {
            item.body = "Short body".into();
        }
        (fx, ev)
    }

    fn fallback_fixture(count: usize) -> (Fixture, Event) {
        let (mut fx, mut ev) = prompt_fixture();
        fx.config.projects = crate::config::Config::parse(
            "[[project]]\nname='sample'\nroot='.'",
            std::path::Path::new("."),
        )
        .unwrap()
        .projects;
        ev.prompt = Some(String::new());
        let base = fx.items[0].clone();
        fx.items = (0..count)
            .map(|n| {
                let mut item = base.clone();
                item.id = format!("rule-{n:03}");
                item.kind = Kind::Rule;
                item.scope = "project:sample".into();
                item.triggers.keywords.clear();
                item.importance = 1.0;
                item.updated_at = ev.now.clone();
                item
            })
            .collect();
        (fx, ev)
    }

    #[test]
    fn fallback_render_work_is_bounded_for_two_hundred_untriggered_rules() {
        let (mut fx, ev) = fallback_fixture(200);
        for (budget, expected_calls) in [(100_000, MAX_POINTERS), (0, MAX_POINTERS + 3)] {
            fx.config.workspace.budget_bytes = budget;
            FALLBACK_RENDER_CALLS.with(|calls| calls.set(0));
            let selection = E1.select(&fx, &ev, &mut SessionState::default());
            assert_eq!(
                FALLBACK_RENDER_CALLS.with(|calls| calls.get()),
                expected_calls
            );
            assert!(selection.full_ids.is_empty());
            assert_eq!(
                selection.pointer_ids.len(),
                if budget == 0 { 0 } else { MAX_POINTERS }
            );
        }
    }

    #[test]
    fn fallback_never_promotes_unscored_rules_with_a_high_synthetic_score() {
        let (mut fx, ev) = fallback_fixture(1);
        fx.config.workspace.min_score = 0.9;
        fx.config.workspace.full_min_score = 0.5;
        let synthetic = fallback_score(&fx.items[0], 0, DateTime::parse_from_rfc3339(&ev.now).ok())
            + W_PROXIMITY * (0.6 - 0.2);
        assert!(synthetic > fx.config.workspace.full_min_score);
        for always in [false, true] {
            fx.items[0].triggers.always = always;
            let selection = E1.select(&fx, &ev, &mut SessionState::default());
            assert!(selection.full_ids.is_empty());
            assert_eq!(selection.pointer_ids, ["rule-000"]);
        }
    }

    #[test]
    fn vague_prompts_inherit_only_recent_topics() {
        let (mut fx, mut ev) = prompt_fixture();
        fx.items[0].kind = Kind::Decision;
        fx.items[0].triggers.keywords = vec!["widget".into()];
        let mut state = SessionState::default();
        ev.prompt = Some("corrigir o widget".into());
        E1.select(&fx, &ev, &mut state);
        ev.prompt = Some("pode fazer o 2".into());
        let inherited = E1.select(&fx, &ev, &mut state);
        // One inherited word can still suggest a decision pointer.
        assert!(
            inherited.full_ids.contains(&"note-0".into())
                || inherited.pointer_ids.contains(&"note-0".into())
        );
        let fresh = E1.select(&fx, &ev, &mut SessionState::default());
        assert!(fresh.full_ids.is_empty() && fresh.pointer_ids.is_empty());
        ev.prompt = Some("please repair these other broken components".into());
        let long = E1.select(&fx, &ev, &mut state);
        assert!(long.full_ids.is_empty() && long.pointer_ids.is_empty());
        assert_eq!(state.recent_prompts.len(), 2);
        let saved = state.recent_prompts.clone();
        ev.prompt = None;
        let absent = E1.select(&fx, &ev, &mut state);
        assert!(absent.full_ids.is_empty() && absent.pointer_ids.is_empty());
        assert_eq!(state.recent_prompts, saved);
        ev.event_type = "compaction".into();
        state.begin_event(&ev);
        assert_eq!(state.recent_prompts, saved);
        ev.event_type = "session-start".into();
        state.begin_event(&ev);
        assert!(state.recent_prompts.is_empty());
    }

    #[test]
    fn history_is_utf8_safe_and_old_states_load() {
        let (fx, mut ev) = prompt_fixture();
        let mut state: SessionState =
            serde_json::from_str(r#"{"served":[],"touched":[]}"#).unwrap();
        assert!(state.recent_prompts.is_empty());
        ev.prompt = Some(format!("aa{}", "界".repeat(200)));
        E1.select(&fx, &ev, &mut state);
        assert_eq!(state.recent_prompts[0].len(), 398);
    }

    #[test]
    fn full_score_boundary_and_path_and_law_exemptions() {
        for kind in [
            Kind::Note,
            Kind::Decision,
            Kind::Rule,
            Kind::Pitfall,
            Kind::Law,
        ] {
            let (mut fx, mut ev) = prompt_fixture();
            ev.allowed_scopes.push("global".into());
            fx.items.truncate(1);
            let item = &mut fx.items[0];
            item.kind = kind;
            item.triggers.keywords = vec!["zebra".into(), "herd".into()];
            item.triggers.always = true;
            item.triggers.paths = vec!["src/*".into()];
            item.updated_at = ev.now.clone();
            item.importance = 0.6;
            // Global proximity 0.08 + recency 0.1 + importance 0.12 + match 0.3.
            for (threshold, full) in [(0.599, true), (0.6, true), (0.601, false)] {
                fx.config.workspace.full_min_score = threshold;
                let selection = E1.select(&fx, &ev, &mut SessionState::default());
                assert_eq!(!selection.full_ids.is_empty(), full || kind == Kind::Law);
                assert!(selection.path_ids.is_empty());
                assert_eq!(
                    !selection.pointer_ids.is_empty(),
                    !full && kind != Kind::Law
                );
            }
            fx.config.workspace.full_min_score = 1.0;
            let mut state = SessionState::default();
            state.touched.push(("src/main.rs".into(), ev.event_seq));
            let selection = E1.select(&fx, &ev, &mut state);
            assert_eq!(selection.full_ids, ["note-0"]);
            assert_eq!(selection.path_ids, ["note-0"]);
        }
    }

    #[test]
    fn score_demotions_respect_both_pointer_caps() {
        for kind in [Kind::Rule, Kind::Note] {
            let (mut fx, ev) = prompt_fixture();
            fx.config.workspace.full_min_score = 1.0;
            fx.config.workspace.notes_budget_bytes = 0;
            let base = fx.items[0].clone();
            fx.items = (0..12)
                .map(|n| {
                    let mut item = base.clone();
                    item.id = format!("item-{n:02}");
                    item.kind = kind;
                    item.triggers.keywords = vec!["zebra".into(), "herd".into()];
                    item
                })
                .collect();
            let selection = E1.select(&fx, &ev, &mut SessionState::default());
            assert!(selection.full_ids.is_empty());
            assert_eq!(
                selection.pointer_ids.len(),
                if kind == Kind::Note { 0 } else { MAX_POINTERS }
            );
        }
    }

    #[test]
    fn history_and_single_current_keywords_never_promote_notes() {
        for kind in [Kind::Note, Kind::Decision] {
            for prompt in ["please proceed", "zebra", "zebra herd"] {
                let (mut fx, mut ev) = prompt_fixture();
                fx.items.truncate(1);
                fx.config.workspace.full_min_score = 0.0;
                fx.config.workspace.full_notes_max = 0;
                fx.items[0].kind = kind;
                fx.items[0].triggers.keywords = vec!["zebra".into(), "herd".into()];
                // "Zebra" reads like a name, so one current word is specific.
                fx.items[0].body = "We feed Zebra every day.".into();
                add_fillers(&mut fx, 15);
                ev.prompt = Some(prompt.into());
                let mut state = SessionState {
                    recent_prompts: vec!["zebra herd".into()],
                    ..Default::default()
                };
                let selection = E1.select(&fx, &ev, &mut state);
                assert_eq!(
                    !selection.full_ids.is_empty(),
                    kind == Kind::Decision && prompt != "please proceed"
                );
                assert_eq!(
                    !selection.pointer_ids.is_empty(),
                    kind == Kind::Decision && prompt == "please proceed"
                );
                fx.items[0].triggers.paths = vec!["src/*".into()];
                state.touched.push(("src/main.rs".into(), ev.event_seq));
                assert_eq!(E1.select(&fx, &ev, &mut state).full_ids, ["note-0"]);
            }
        }
    }

    #[test]
    fn single_keywords_only_allow_pointers() {
        for keyword in ["150.000", "longkeyword", "widget", "zebra"] {
            for benchmark in [false, true] {
                let (mut fx, mut ev) = prompt_fixture();
                fx.items
                    .retain(|item| item.id == "note-0" || !is_note(item));
                fx.items[0].triggers.keywords = vec![keyword.into()];
                ev.prompt = Some(keyword.into());
                if benchmark {
                    ev.allowed_scopes.push("global".into());
                }
                let sel = E1.select(&fx, &ev, &mut SessionState::default());
                assert!(!sel.full_ids.contains(&"note-0".into()));
                assert_eq!(sel.pointer_ids.contains(&"note-0".into()), benchmark);
            }
        }
    }

    #[test]
    fn image_only_prompts_use_top_unserved_project_rules() {
        let (mut fx, mut ev) = prompt_fixture();
        fx.config.projects = vec![crate::config::Project {
            name: "app".into(),
            root: "app".into(),
            aliases: vec![],
        }];
        ev.cwd = "app/src".into();
        ev.prompt = Some("[Image: source: /tmp/x/app/y.png] [Image #2]".into());
        let base = fx.items.last().unwrap().clone();
        fx.items = (0..5)
            .map(|n| {
                let mut item = base.clone();
                item.id = format!("rule-{n}");
                item.kind = if n == 3 { Kind::Law } else { Kind::Rule };
                item.scope = "project:app".into();
                item.importance = n as f64 / 5.0;
                item.triggers.keywords = vec!["app".into()];
                item
            })
            .collect();
        let mut state = SessionState::default();
        state.served.insert("rule-4".into());
        let sel = E1.select(&fx, &ev, &mut state);
        assert_eq!(sel.full_ids, ["rule-3"]);
        assert!(sel.pointer_ids.contains(&"rule-2".into()));
        assert!(sel.pointer_ids.contains(&"rule-1".into()));
        assert!(!sel.pointer_ids.contains(&"rule-4".into()));
        assert!(state.recent_prompts.is_empty());
        // History never hides the project rules of an image-only prompt.
        let mut with_history = SessionState::default();
        with_history.served.insert("rule-4".into());
        with_history.recent_prompts = vec!["corrigir o widget".into()];
        let mut note = base.clone();
        note.id = "note-widget".into();
        note.kind = Kind::Note;
        note.scope = "global".into();
        note.triggers.keywords = vec!["widget".into()];
        fx.items.push(note);
        let sel = E1.select(&fx, &ev, &mut with_history);
        fx.items.pop();
        assert_eq!(sel.full_ids, ["rule-3"]);
        assert!(sel.pointer_ids.contains(&"rule-2".into()));
        assert!(sel.pointer_ids.contains(&"rule-1".into()));
        assert!(!sel.pointer_ids.contains(&"note-widget".into()));
        let image_prompt = ev.prompt.clone();
        ev.prompt = Some("[Image #2]".into());
        ev.allowed_scopes.push("project:app".into());
        let legacy = E1.select(&fx, &ev, &mut state);
        assert!(legacy.full_ids.is_empty() && legacy.pointer_ids.is_empty());
        ev.allowed_scopes.clear();
        ev.event_type = "tool-use".into();
        let legacy = E1.select(&fx, &ev, &mut state);
        assert!(legacy.full_ids.is_empty() && legacy.pointer_ids.is_empty());
        ev.event_type = "user-prompt-submit".into();
        ev.prompt = image_prompt;
        fx.items[3].body = "x".repeat(200_000);
        let sel = E1.select(&fx, &ev, &mut state);
        assert!(sel.pointer_ids.contains(&"rule-3".into()));
        assert!(sel.used_bytes <= fx.config.workspace.budget_bytes as usize);
    }

    #[test]
    fn benchmark_and_other_events_keep_legacy_prompt_behavior() {
        for benchmark in [false, true] {
            let (mut fx, mut ev) = prompt_fixture();
            fx.items[0].triggers.keywords = vec!["widget".into()];
            if benchmark {
                ev.allowed_scopes.push("global".into());
            } else {
                ev.event_type = "tool-use".into();
            }
            let mut state = SessionState {
                recent_prompts: vec!["widget".into()],
                ..Default::default()
            };
            ev.prompt = Some("please do it".into());
            let sel = E1.select(&fx, &ev, &mut state);
            assert!(sel.full_ids.is_empty() && sel.pointer_ids.is_empty());
            assert_eq!(state.recent_prompts, ["widget"]);
            ev.prompt = Some("[Image: source: /tmp/widget/image.png]".into());
            let sel = E1.select(&fx, &ev, &mut state);
            assert_eq!(sel.pointer_ids.contains(&"note-0".into()), benchmark);
            ev.prompt = Some("[Image #2]".into());
            let sel = E1.select(&fx, &ev, &mut state);
            assert!(sel.full_ids.is_empty() && sel.pointer_ids.is_empty());
        }
    }

    fn note_pointers(sel: &Selection) -> BTreeSet<String> {
        sel.pointer_ids
            .iter()
            .filter(|id| id.starts_with("note-"))
            .cloned()
            .collect()
    }

    #[test]
    fn notes_without_paths_never_produce_pointers_or_notices() {
        let (fx, ev) = note_fixture(0, false);
        let sel = E1.select(&fx, &ev, &mut SessionState::default());
        assert!(sel.full_ids.is_empty());
        assert!(sel.pointer_ids.is_empty());
        assert!(sel.omitted_notes.is_empty());
        assert!(render(&fx, &ev, &sel).is_empty());
    }

    #[test]
    fn rule_pointers_survive_without_unmatched_notes() {
        let (fx, ev) = note_fixture(2, false);
        let sel = E1.select(&fx, &ev, &mut SessionState::default());
        assert!(note_pointers(&sel).is_empty());
        assert!(sel.pointer_ids.contains(&"rule-0".to_string()));
        assert!(sel.pointer_ids.contains(&"rule-1".to_string()));
    }

    #[test]
    fn real_mode_caps_total_pointers_at_three_with_twelve_rules() {
        // Enough rules to trigger the cap and force an omitted-pointers line.
        // Notes are removed and the budget is tight so every rule becomes a pointer.
        let (mut fx, mut ev) = note_fixture(12, false);
        fx.config.workspace.notes_budget_bytes = 0;
        fx.config.workspace.budget_bytes = 2_000;
        fx.items.retain(|i| !is_note(i));
        for item in &mut fx.items {
            item.body = "b".repeat(3_000);
        }
        ev.prompt = Some("zebra".into());
        let sel = E1.select(&fx, &ev, &mut SessionState::default());
        assert_eq!(sel.pointer_ids.len(), MAX_POINTERS);
        assert_eq!(sel.omitted_pointers, 9);
        let out = render(&fx, &ev, &sel);
        assert!(out.contains("+9 more → elo context"));
        assert!(sel.used_bytes <= fx.config.workspace.budget_bytes as usize);
    }

    #[test]
    fn zero_pointer_threshold_keeps_pointers_with_negative_scores() {
        let (mut fx, ev) = note_fixture(12, false);
        fx.config.hook.pointer_min_score = 0.0;
        let before = E1.select(&fx, &ev, &mut SessionState::default());
        assert!(!before.pointer_ids.is_empty());
        for item in &mut fx.items {
            item.ranking.unused_penalty = 5.0;
        }
        let penalized = E1.select(&fx, &ev, &mut SessionState::default());
        assert_eq!(before.pointer_ids.len(), penalized.pointer_ids.len());
    }

    #[test]
    fn pointer_threshold_filters_only_real_pointers() {
        let (mut fx, ev) = note_fixture(12, false);
        let before = E1.select(&fx, &ev, &mut SessionState::default());
        assert!(!before.pointer_ids.is_empty());
        fx.config.hook.pointer_min_score = 1.0;
        let filtered = E1.select(&fx, &ev, &mut SessionState::default());
        assert!(filtered.pointer_ids.is_empty());
        assert_eq!(filtered.omitted_pointers, 0);
        assert_eq!(before.full_ids, filtered.full_ids);
        let mut benchmark = ev.clone();
        benchmark.allowed_scopes.push("global".into());
        let high = E1.select(&fx, &benchmark, &mut SessionState::default());
        fx.config.hook.pointer_min_score = 0.0;
        let zero = E1.select(&fx, &benchmark, &mut SessionState::default());
        assert_eq!(
            render(&fx, &benchmark, &high),
            render(&fx, &benchmark, &zero)
        );
    }

    #[test]
    fn benchmark_mode_keeps_the_old_pointer_policy() {
        let (fx, ev) = note_fixture(0, true);
        let sel = E1.select(&fx, &ev, &mut SessionState::default());
        assert_eq!(note_pointers(&sel).len(), 8);
    }

    #[test]
    fn served_law_without_a_recorded_version_returns_in_full() {
        let (mut fx, mut ev) = prompt_fixture();
        fx.config.workspace.budget_bytes = 10_000;
        let mut law = fx.items[0].clone();
        law.id = "L1".into();
        law.kind = Kind::Law;
        law.scope = "global".into();
        law.body = "law body".into();
        law.triggers.keywords = vec!["kw".into()];
        law.triggers.paths.clear();
        fx.items = vec![law.clone()];
        ev.prompt = Some("kw".into());
        // A session saved by an older release: served, but no version kept.
        let mut state = SessionState::default();
        state.served.insert(law.id.clone());
        let sel = E1.select(&fx, &ev, &mut state);
        assert!(sel.full_ids.contains(&law.id));
        state.record(&ev, &sel);
        assert!(!E1.select(&fx, &ev, &mut state).full_ids.contains(&law.id));
    }

    #[test]
    fn served_law_reminder_is_skipped_in_real_mode_and_returns_after_compaction() {
        let (mut fx, mut ev) = prompt_fixture();
        fx.config.workspace.budget_bytes = 10_000;
        let mut law = fx.items[0].clone();
        law.id = "L1".into();
        law.kind = Kind::Law;
        law.scope = "global".into();
        law.body = "law body".into();
        law.triggers.keywords = vec!["kw".into()];
        law.triggers.paths.clear();
        let mut rule = fx.items[0].clone();
        rule.id = "R1".into();
        rule.kind = Kind::Rule;
        rule.scope = "global".into();
        rule.body = "rule body".into();
        rule.triggers.keywords = vec!["kw".into()];
        rule.triggers.paths.clear();
        fx.items = vec![law.clone(), rule];
        ev.prompt = Some("kw".into());
        let mut state = SessionState::default();
        let sel1 = E1.select(&fx, &ev, &mut state);
        assert!(sel1.full_ids.contains(&law.id));
        state.record(&ev, &sel1);
        ev.event_seq = 2;
        let sel2 = E1.select(&fx, &ev, &mut state);
        assert!(!sel2.full_ids.contains(&law.id));
        assert!(!sel2.pointer_ids.contains(&law.id));
        assert!(!render(&fx, &ev, &sel2).contains("L1:"));
        fx.items[0].triggers.paths = vec!["src/check.rs".into()];
        let paths = vec!["src/check.rs".into()];
        let cue = crate::cue::select(
            &paths,
            &fx.items,
            &Default::default(),
            &ev.id,
            0,
            &state.law_full,
        )
        .unwrap();
        assert!(cue.ids.is_empty());
        assert!(cue.rendered.contains("(full: elo context global --ids L1)"));
        ev.event_type = "compaction".into();
        state.begin_event(&ev);
        ev.event_type = "user-prompt-submit".into();
        ev.event_seq = 3;
        let cue = crate::cue::select(
            &paths,
            &fx.items,
            &Default::default(),
            &ev.id,
            0,
            &state.law_full,
        )
        .unwrap();
        assert_eq!(cue.ids, vec![law.id.clone()]);
        assert!(cue.rendered.contains("law body"));
        let sel3 = E1.select(&fx, &ev, &mut state);
        assert!(sel3.full_ids.contains(&law.id));
    }

    #[test]
    fn served_full_rule_is_not_pointed_again_in_real_mode() {
        let (mut fx, mut ev) = note_fixture(1, false);
        // Isolate session suppression from the full-delivery score threshold.
        fx.config.workspace.full_min_score = 0.0;
        fx.config.workspace.budget_bytes = 10_000;
        let mut rule = fx
            .items
            .iter()
            .find(|i| !is_note(i) && i.kind != Kind::Law)
            .cloned()
            .unwrap();
        rule.body = "rule body".into();
        rule.triggers.keywords = vec!["kw".into()];
        fx.items.retain(|i| i.id == rule.id || is_note(i));
        for item in fx.items.iter_mut() {
            if !is_note(item) {
                item.body = "rule body".into();
                item.triggers.keywords = vec!["kw".into()];
            }
        }
        ev.prompt = Some("kw".into());
        let mut state = SessionState::default();
        let sel1 = E1.select(&fx, &ev, &mut state);
        assert!(sel1.full_ids.contains(&rule.id));
        state.record(&ev, &sel1);
        ev.event_seq = 2;
        let sel2 = E1.select(&fx, &ev, &mut state);
        assert!(!sel2.pointer_ids.contains(&rule.id));
        assert!(!sel2.full_ids.contains(&rule.id));
    }

    #[test]
    fn pointers_are_once_per_session_even_with_two_keywords_and_return_after_reset() {
        let (mut fx, mut ev) = note_fixture(0, false);
        // Keep the note as a pointer by giving it an oversized body and a tight budget.
        fx.config.workspace.budget_bytes = 500;
        fx.config.workspace.full_notes_max = 0;
        let mut note = fx.items.iter().find(|i| is_note(i)).cloned().unwrap();
        note.kind = Kind::Decision;
        note.triggers.keywords = vec!["alpha".into(), "beta".into()];
        note.body = "b".repeat(1000);
        fx.items = vec![note.clone()];
        ev.prompt = Some("alpha".into());
        let mut state = SessionState::default();
        let sel1 = E1.select(&fx, &ev, &mut state);
        assert!(sel1.pointer_ids.contains(&note.id));
        state.record(&ev, &sel1);
        ev.event_seq = 2;
        let sel2 = E1.select(&fx, &ev, &mut state);
        assert!(!sel2.pointer_ids.contains(&note.id));
        ev.prompt = Some("alpha beta".into());
        let sel3 = E1.select(&fx, &ev, &mut state);
        assert!(!sel3.pointer_ids.contains(&note.id));
        state.record(&ev, &sel3);
        ev.prompt = Some("alpha".into());
        ev.event_seq = 22;
        let sel4 = E1.select(&fx, &ev, &mut state);
        assert!(!sel4.pointer_ids.contains(&note.id));
        for reset in ["compaction", "session-start"] {
            ev.event_type = reset.into();
            state.begin_event(&ev);
            ev.event_type = "user-prompt-submit".into();
            let selection = E1.select(&fx, &ev, &mut state);
            assert!(selection.pointer_ids.contains(&note.id));
            state.record(&ev, &selection);
        }
    }

    #[test]
    fn real_mode_caps_total_pointers_at_three_and_shows_omitted_line() {
        let (mut fx, mut ev) = note_fixture(1, false);
        // Small budget forces every rule into a pointer; 30 rules become 3 kept + 27 omitted.
        fx.config.workspace.budget_bytes = 2_000;
        fx.config.workspace.notes_budget_bytes = 0;
        let base = fx
            .items
            .iter()
            .find(|i| !is_note(i) && i.kind != Kind::Law)
            .cloned()
            .unwrap();
        fx.items = (0..30)
            .map(|n| {
                let mut it = base.clone();
                it.id = format!("rule-{n:02}");
                it.kind = Kind::Rule;
                it.scope = "global".into();
                it.triggers.keywords = vec!["zebra".into()];
                it.triggers.paths.clear();
                it.body = "b".repeat(3_000);
                it
            })
            .collect();
        ev.prompt = Some("zebra".into());
        let sel = E1.select(&fx, &ev, &mut SessionState::default());
        assert_eq!(sel.pointer_ids.len(), MAX_POINTERS);
        assert_eq!(sel.omitted_pointers, 27);
        let out = render(&fx, &ev, &sel);
        assert!(out.contains("+27 more → elo context"));
    }

    #[test]
    fn candidate_items_follows_score_order_not_alphabetical() {
        // Regression for the zip bug: score_of.keys() is alphabetical while scored is by
        // score. Two candidates with different scores and ids out of alphabetical order:
        // the higher-scored one was pointed 5 events ago and must be suppressed, the
        // never-pointed one must appear. The old zip mapped ids to the wrong items.
        let (mut fx, mut ev) = note_fixture(0, false);
        fx.config.workspace.budget_bytes = 500;
        fx.config.workspace.full_notes_max = 0;
        let mut high = fx.items.iter().find(|i| is_note(i)).cloned().unwrap();
        high.kind = Kind::Decision;
        high.id = "z-high".into(); // alphabetically after the other item
        high.triggers.keywords = vec!["alpha".into()];
        high.importance = 0.9;
        high.body = "b".repeat(1_000);
        let mut low = high.clone();
        low.id = "a-low".into();
        low.importance = 0.5;
        low.updated_at = "2025-01-01T00:00:00Z".into();
        fx.items = vec![high, low];
        ev.prompt = Some("alpha".into());
        let mut state = SessionState::default();
        state.pointed.insert("z-high".into(), 1);
        ev.event_seq = 6;
        let sel2 = E1.select(&fx, &ev, &mut state);
        assert!(!sel2.pointer_ids.contains(&"z-high".to_string()));
        assert!(sel2.pointer_ids.contains(&"a-low".to_string()));
    }

    #[test]
    fn real_mode_trim_pops_pointers_and_respects_budget() {
        // Force at least one pop: many pointers, tiny budget.
        let (mut fx, mut ev) = note_fixture(12, false);
        fx.config.workspace.notes_budget_bytes = 0;
        fx.config.workspace.budget_bytes = 1_400;
        fx.items.retain(|i| !is_note(i));
        for item in &mut fx.items {
            item.body = "b".repeat(3_000);
        }
        ev.prompt = Some("zebra".into());
        let sel = E1.select(&fx, &ev, &mut SessionState::default());
        assert!(sel.used_bytes <= fx.config.workspace.budget_bytes as usize);
        assert!(sel.omitted_pointers >= 1);
        let out = render(&fx, &ev, &sel);
        assert!(out.contains("more → elo context"));
    }

    #[test]
    fn real_mode_trim_zeros_omitted_when_notice_does_not_fit() {
        // Tight budget where even the omission notice would overflow, so the trim
        // prefers silence (omitted_pointers = 0) and still respects the hard budget.
        let (mut fx, mut ev) = note_fixture(2, false);
        fx.config.workspace.notes_budget_bytes = 0;
        fx.config.workspace.budget_bytes = 1_350;
        fx.items.retain(|i| !is_note(i));
        for item in &mut fx.items {
            item.body = "b".repeat(3_000);
        }
        ev.prompt = Some("zebra".into());
        let sel = E1.select(&fx, &ev, &mut SessionState::default());
        assert!(sel.used_bytes <= fx.config.workspace.budget_bytes as usize);
        assert_eq!(sel.omitted_pointers, 0);
    }

    #[test]
    fn benchmark_mode_does_not_trim_or_emit_omission_line() {
        // Benchmark must keep the legacy output, so trim is a no-op even when the
        // budget is exceeded.
        let (mut fx, mut ev) = note_fixture(12, true);
        fx.config.workspace.notes_budget_bytes = 0;
        fx.config.workspace.budget_bytes = 1_500;
        fx.items.retain(|i| !is_note(i));
        for item in &mut fx.items {
            item.body = "b".repeat(3_000);
        }
        ev.prompt = Some("zebra".into());
        let sel = E1.select(&fx, &ev, &mut SessionState::default());
        assert_eq!(sel.omitted_pointers, 0);
        let out = render(&fx, &ev, &sel);
        assert!(!out.contains("more → elo context"));
    }

    #[test]
    fn cross_project_pointers_rank_below_eligible_project_rules() {
        // Nine eligible project rules plus one cross-project pointer, each with two
        // keyword matches. The cross-project item scores lower than otherwise equally
        // matched eligible rules and is the one dropped by the cap.
        let (mut fx, mut ev) = note_fixture(1, false);
        fx.config.workspace.notes_budget_bytes = 0;
        fx.config.workspace.budget_bytes = 2_000;
        let base = fx
            .items
            .iter()
            .find(|i| !is_note(i) && i.kind != Kind::Law)
            .cloned()
            .unwrap();
        let mut words: Vec<String> = Vec::new();
        fx.items = (0..9)
            .map(|n| {
                let a = format!("kw{n}a");
                let b = format!("kw{n}b");
                let mut it = base.clone();
                it.id = format!("proj-{n}");
                it.kind = Kind::Rule;
                it.scope = "global".into();
                it.triggers.keywords = vec![a.clone(), b.clone()];
                it.triggers.paths.clear();
                it.body = "b".repeat(3_000);
                it
            })
            .collect();
        for n in 0..9 {
            words.push(format!("kw{n}a"));
            words.push(format!("kw{n}b"));
        }
        let mut cross = base.clone();
        cross.id = "cross-1".into();
        cross.kind = Kind::Rule;
        cross.scope = "project:other".into();
        cross.triggers.keywords = vec!["zebra".into(), "herd".into()];
        cross.triggers.paths.clear();
        cross.body = "b".repeat(3_000);
        fx.items.push(cross);
        words.extend(["zebra".into(), "herd".into()]);
        ev.prompt = Some(words.join(" "));
        let sel = E1.select(&fx, &ev, &mut SessionState::default());
        assert_eq!(sel.pointer_ids.len(), MAX_POINTERS);
        // The cross-project pointer is the lowest-ranked and is dropped.
        assert!(!sel.pointer_ids.contains(&"cross-1".to_string()));
        assert_eq!(sel.omitted_pointers, 7);
    }

    #[test]
    fn final_render_fits_budget_and_recalculates_used_bytes() {
        // Tight budget where the omitted-pointers line itself would push us over.
        let (mut fx, mut ev) = note_fixture(12, false);
        fx.config.workspace.notes_budget_bytes = 0;
        fx.config.workspace.budget_bytes = 1_500;
        let base = fx
            .items
            .iter()
            .find(|i| !is_note(i) && i.kind != Kind::Law)
            .cloned()
            .unwrap();
        let mut items = Vec::new();
        for n in 0..12 {
            let mut it = base.clone();
            it.id = format!("rule-{n:02}");
            it.kind = Kind::Rule;
            it.scope = "global".into();
            it.triggers.keywords = vec!["zebra".into()];
            it.triggers.paths.clear();
            it.body = "b".repeat(3_000);
            items.push(it);
        }
        fx.items = items;
        ev.prompt = Some("zebra".into());
        let sel = E1.select(&fx, &ev, &mut SessionState::default());
        assert!(sel.used_bytes <= fx.config.workspace.budget_bytes as usize);
        assert!(sel.used_bytes == render(&fx, &ev, &sel).len());
    }

    #[test]
    fn benchmark_mode_keeps_legacy_served_law_reminder_and_served_pointer() {
        // Served law still emits the one-line legacy reminder in benchmark mode, and a
        // served item still becomes a pointer.
        let (mut fx, mut ev) = note_fixture(1, true);
        fx.config.workspace.budget_bytes = 10_000;
        let mut law = fx.items[0].clone();
        law.id = "L1".into();
        law.kind = Kind::Law;
        law.scope = "global".into();
        law.body = "law body".into();
        law.triggers.keywords = vec!["kw".into()];
        law.triggers.paths.clear();
        let mut rule = fx.items[0].clone();
        rule.id = "R1".into();
        rule.kind = Kind::Rule;
        rule.scope = "global".into();
        rule.body = "rule body".into();
        rule.triggers.keywords = vec!["kw".into()];
        rule.triggers.paths.clear();
        fx.items = vec![law.clone(), rule];
        ev.prompt = Some("kw".into());
        let mut state = SessionState::default();
        let sel1 = E1.select(&fx, &ev, &mut state);
        assert!(sel1.full_ids.contains(&law.id));
        state.record(&ev, &sel1);
        ev.event_seq = 2;
        let sel2 = E1.select(&fx, &ev, &mut state);
        let out = render(&fx, &ev, &sel2);
        assert!(out.contains("[law] L1 (in force)") || out.contains("L1"));
        assert!(sel2.pointer_ids.contains(&"R1".to_string()));
    }

    #[test]
    fn old_session_state_without_pointed_loads() {
        let state: SessionState = serde_json::from_str(r#"{"served":[],"touched":[]}"#).unwrap();
        assert!(state.pointed.is_empty());
    }

    /// `ages` (hours before `ev.now`) become decisions `dec-0..` on the common word "widget".
    fn wanted(words: &[&str]) -> BTreeSet<String> {
        words.iter().map(|w| (*w).to_string()).collect()
    }

    /// Archived rules that only make the other keywords rare (the rarity counts every
    /// non-note item, archived ones included).
    fn add_fillers(fx: &mut Fixture, count: usize) {
        let mut base = fx.items[0].clone();
        base.kind = Kind::Rule;
        base.scope = "project:unrelated".into();
        base.status = Status::Archived;
        base.triggers.keywords = vec!["filler".into()];
        base.triggers.paths.clear();
        for n in 0..count {
            let mut item = base.clone();
            item.id = format!("filler-{n}");
            fx.items.push(item);
        }
    }

    fn recent_fixture(ages: &[i64]) -> (Fixture, Event) {
        let (mut fx, mut ev) = prompt_fixture();
        fx.config.workspace.full_notes_max = 2;
        let base = fx.items[0].clone();
        let now = DateTime::parse_from_rfc3339(&ev.now).unwrap();
        fx.items = ages
            .iter()
            .enumerate()
            .map(|(n, hours)| {
                let mut item = base.clone();
                item.id = format!("dec-{n}");
                item.kind = Kind::Decision;
                item.triggers.keywords = vec!["widget".into()];
                item.updated_at = (now - chrono::Duration::hours(*hours)).to_rfc3339();
                item
            })
            .collect();
        let mut common = base.clone();
        common.id = "common-rule".into();
        common.kind = Kind::Rule;
        common.scope = "project:unrelated".into();
        common.status = Status::Archived;
        common.triggers.keywords = vec!["widget".into()];
        fx.items.push(common);
        ev.prompt = Some("o que falta para melhorar o widget".into());
        (fx, ev)
    }

    #[test]
    fn specific_global_matches_open_the_gate_only_from_the_current_prompt() {
        let (mut fx, mut ev) = recent_fixture(&[0, 0, 0]);
        fx.config.workspace.full_min_score = 0.6;
        fx.config.workspace.abstain_below = 0.6;
        fx.config.workspace.full_notes_max = 0;
        fx.config.workspace.notes_budget_bytes = 0;
        fx.config.shadow.enabled = true;
        fx.items.retain(|item| item.kind == Kind::Decision);
        for item in &mut fx.items {
            item.triggers.keywords = vec!["rareword".into(), "secondword".into()];
            item.body = "We moved to Rareword last week.".into();
        }
        // Three decisions share the words, so only two distinct words are specific here.
        ev.prompt = Some("rareword secondword".into());
        let sel = E1.select(&fx, &ev, &mut SessionState::default());
        assert_eq!(sel.full_ids.len(), 2);
        assert_eq!(sel.pointer_ids.len(), 1);
        assert!(!sel.shadow.as_ref().unwrap().abstained);
        assert!(sel.shadow.as_ref().unwrap().top >= 0.6);
        ev.prompt = Some("continue".into());
        let mut state = SessionState {
            recent_prompts: vec!["rareword secondword".into()],
            ..Default::default()
        };
        let sel = E1.select(&fx, &ev, &mut state);
        assert!(sel.full_ids.is_empty());
        assert!(sel.shadow.unwrap().abstained);
        ev.prompt = Some("rareword secondword".into());
        ev.allowed_scopes.push("global".into());
        let sel = E1.select(&fx, &ev, &mut SessionState::default());
        assert!(sel.full_ids.is_empty());
    }

    #[test]
    fn a_rare_common_word_or_a_function_word_is_not_specific() {
        for (keywords, body, prompt, full) in [
            (vec!["motor"], "the motor plans the week", "motor", false),
            (vec!["motor"], "We tuned Motor yesterday", "motor", true),
            (
                vec!["porque", "plano"],
                "explains the plan",
                "porque o plano",
                false,
            ),
        ] {
            let (mut fx, mut ev) = prompt_fixture();
            let base = fx.items.last().unwrap().clone();
            fx.items = (0..15)
                .map(|n| {
                    let mut item = base.clone();
                    item.id = format!("rule-{n}");
                    item.kind = Kind::Rule;
                    item.scope = "global".into();
                    item.importance = 0.5;
                    item.updated_at = ev.now.clone();
                    item.body = "filler text".into();
                    item.triggers.keywords = vec!["common".into()];
                    if n == 0 {
                        item.triggers.keywords = keywords.iter().map(|k| (*k).into()).collect();
                        item.body = body.into();
                    }
                    item
                })
                .collect();
            fx.config.workspace.full_min_score = 0.6;
            ev.prompt = Some(prompt.into());
            let sel = E1.select(&fx, &ev, &mut SessionState::default());
            assert_eq!(
                sel.full_ids.contains(&"rule-0".into()),
                full,
                "{prompt} / {body}"
            );
        }
    }

    #[test]
    fn name_words_need_capitals_mid_sentence_at_least_as_often_as_lower_case() {
        let (fx, _) = prompt_fixture();
        let mut item = fx.items[0].clone();
        item.title = "Chave nova".into();
        item.body =
            "Use Zorvex here. Motor runs. the chave, a chave, and Zorvex again; zorvex".into();
        let names = name_words(
            std::iter::once(&item),
            &wanted(&["zorvex", "chave", "motor", "config", "item"]),
        );
        assert!(names.contains("zorvex"));
        assert!(!names.contains("chave"));
        assert!(!names.contains("motor"));
        assert!(!name_like_keyword("opção 2", &names));
        assert!(name_like_keyword("v2", &names));
        assert!(name_like_keyword("open-code-review", &names));
        assert!(!name_like_keyword("porque", &names));
    }

    #[test]
    fn a_name_the_user_types_all_the_time_is_not_specific() {
        for (count, full) in [(30, false), (10, true)] {
            let (mut fx, mut ev) = prompt_fixture();
            let base = fx.items.last().unwrap().clone();
            fx.items = (0..15)
                .map(|n| {
                    let mut item = base.clone();
                    item.id = format!("rule-{n}");
                    item.kind = Kind::Rule;
                    item.scope = "global".into();
                    item.importance = 0.5;
                    item.updated_at = ev.now.clone();
                    item.body = "We publish on Apple first.".into();
                    item.triggers.keywords = vec![if n == 0 { "apple" } else { "common" }.into()];
                    item
                })
                .collect();
            fx.config.workspace.full_min_score = 0.6;
            // "apple" in 30 of 1000 prompts (3%) is common; in 10 (1%) it is not.
            fx.prompt_words = crate::prompt_words::PromptWords {
                total: 1000,
                counts: BTreeMap::from([("apple".to_string(), count)]),
            };
            ev.prompt = Some("abre a apple".into());
            let sel = E1.select(&fx, &ev, &mut SessionState::default());
            assert_eq!(sel.full_ids.contains(&"rule-0".into()), full, "{count}");
        }
    }

    fn candidate_fixture(origin: Origin, candidacy: crate::stats::Candidacy) -> (Fixture, Event) {
        let (mut fx, mut ev) = prompt_fixture();
        let base = fx.items.last().unwrap().clone();
        fx.items = (0..15)
            .map(|n| {
                let mut item = base.clone();
                item.id = format!("rule-{n}");
                item.kind = Kind::Rule;
                item.scope = "global".into();
                item.importance = 0.5;
                item.updated_at = ev.now.clone();
                item.body = "We publish on Apple first.".into();
                item.triggers.keywords = vec![if n == 0 { "apple" } else { "common" }.into()];
                if n == 0 {
                    item.origin = origin;
                    item.candidacy = candidacy.clone();
                }
                item
            })
            .collect();
        fx.config.workspace.full_min_score = 0.6;
        ev.prompt = Some("abre a apple".into());
        (fx, ev)
    }

    #[test]
    fn an_agent_item_goes_in_full_on_trial_and_once_confirmed() {
        use crate::stats::Candidacy;
        let on_trial = Candidacy {
            confirmed: 0,
            unused_trials: 2,
            contradicted: false,
        };
        let confirmed = Candidacy {
            confirmed: 3,
            unused_trials: 5,
            contradicted: true,
        };
        for candidacy in [on_trial, confirmed] {
            let (fx, ev) = candidate_fixture(Origin::Agent, candidacy.clone());
            let sel = E1.select(&fx, &ev, &mut SessionState::default());
            assert!(sel.full_ids.contains(&"rule-0".into()), "{candidacy:?}");
        }
    }

    #[test]
    fn a_failed_or_contradicted_agent_item_is_only_a_pointer() {
        use crate::stats::Candidacy;
        let failed = Candidacy {
            confirmed: 2,
            unused_trials: 3,
            contradicted: false,
        };
        let contradicted = Candidacy {
            confirmed: 2,
            unused_trials: 0,
            contradicted: true,
        };
        for candidacy in [failed, contradicted] {
            let (fx, ev) = candidate_fixture(Origin::Agent, candidacy.clone());
            let sel = E1.select(&fx, &ev, &mut SessionState::default());
            assert!(!sel.full_ids.contains(&"rule-0".into()), "{candidacy:?}");
            assert!(sel.pointer_ids.contains(&"rule-0".into()), "{candidacy:?}");
        }
    }

    #[test]
    fn candidacy_holds_back_only_agent_items_in_real_use() {
        use crate::stats::Candidacy;
        let failed = Candidacy {
            confirmed: 0,
            unused_trials: 3,
            contradicted: true,
        };
        // The owner's own items ignore the record.
        let (fx, ev) = candidate_fixture(Origin::User, failed.clone());
        let sel = E1.select(&fx, &ev, &mut SessionState::default());
        assert!(sel.full_ids.contains(&"rule-0".into()));
        // Zero disables candidacy.
        let (mut fx, ev) = candidate_fixture(Origin::Agent, failed.clone());
        fx.config.workspace.candidate_sessions = 0;
        let sel = E1.select(&fx, &ev, &mut SessionState::default());
        assert!(sel.full_ids.contains(&"rule-0".into()));
        // A touched trigger path still delivers it in full.
        let (mut fx, mut ev) = candidate_fixture(Origin::Agent, failed);
        fx.items[0].triggers.paths = vec!["src/publish.rs".into()];
        ev.tool_paths = Some(vec!["src/publish.rs".into()]);
        let mut state = SessionState::default();
        state.begin_event(&ev);
        let sel = E1.select(&fx, &ev, &mut state);
        assert!(sel.full_ids.contains(&"rule-0".into()), "{sel:?}");
    }

    #[test]
    fn a_project_decision_keeps_a_name_the_user_types_all_the_time() {
        let (mut fx, mut ev) = fallback_fixture(15);
        ev.cwd = ".".into();
        fx.config.workspace.full_min_score = 0.6;
        for (n, item) in fx.items.iter_mut().enumerate() {
            item.importance = 0.5;
            item.body = "We publish on Apple first.".into();
            item.triggers.keywords = vec![if n == 0 { "apple" } else { "common" }.into()];
            if n == 0 {
                item.kind = Kind::Decision;
            }
        }
        fx.prompt_words = crate::prompt_words::PromptWords {
            total: 1000,
            counts: BTreeMap::from([("apple".to_string(), 40)]),
        };
        ev.prompt = Some("abre a apple".into());
        let sel = E1.select(&fx, &ev, &mut SessionState::default());
        assert!(
            sel.full_ids.contains(&"rule-000".into()),
            "{:?}",
            sel.full_ids
        );
    }

    #[test]
    fn a_rare_name_uses_the_specific_idf_boundary() {
        // One item in `count` has the word: idf = ln((count + 1) / 2) / ln(count + 1),
        // which first reaches SPECIFIC_NAME_MIN_IDF (0.65) at seven items.
        for count in [6, 7] {
            let (mut fx, mut ev) = prompt_fixture();
            let mut base = fx.items.last().unwrap().clone();
            base.body = "Use the Rare tool.".into();
            fx.items = (0..count)
                .map(|n| {
                    let mut item = base.clone();
                    item.id = format!("rule-{n}");
                    item.kind = Kind::Rule;
                    item.triggers.keywords = vec![if n == 0 { "rare" } else { "common" }.into()];
                    item.importance = 0.5;
                    item.updated_at = ev.now.clone();
                    item
                })
                .collect();
            fx.config.workspace.full_min_score = 0.6;
            ev.prompt = Some("rare".into());
            let selection = E1.select(&fx, &ev, &mut SessionState::default());
            assert_eq!(selection.full_ids.contains(&"rule-0".into()), count == 7);
        }
    }

    #[test]
    fn common_distinct_keywords_boost_globals_but_duplicates_do_not() {
        let (mut fx, mut ev) = prompt_fixture();
        fx.items.retain(|item| item.kind == Kind::Rule);
        let item = &mut fx.items[0];
        item.triggers.always = true;
        item.triggers.keywords = vec!["common".into(), "second".into()];
        item.importance = 0.5;
        item.updated_at = ev.now.clone();
        fx.config.workspace.full_min_score = 0.6;
        ev.prompt = Some("common second".into());
        assert_eq!(
            E1.select(&fx, &ev, &mut SessionState::default())
                .full_ids
                .len(),
            1
        );
        fx.items[0].triggers.keywords = vec!["common".into(), "COMMON".into()];
        ev.prompt = Some("common common".into());
        assert!(E1
            .select(&fx, &ev, &mut SessionState::default())
            .full_ids
            .is_empty());
    }

    #[test]
    fn notes_require_a_path_even_when_specific_or_always() {
        let (mut fx, ev) = prompt_fixture();
        fx.items.truncate(1);
        fx.items[0].triggers.always = true;
        fx.items[0].triggers.keywords = vec!["zebra".into(), "herd".into()];
        fx.items[0].triggers.paths = vec!["src/*".into()];
        let sel = E1.select(&fx, &ev, &mut SessionState::default());
        assert!(render(&fx, &ev, &sel).is_empty());
        let mut state = SessionState::default();
        state.touched.push(("src/main.rs".into(), ev.event_seq));
        let sel = E1.select(&fx, &ev, &mut state);
        assert_eq!(sel.full_ids, ["note-0"]);
        fx.items[0].body = "large".repeat(30_000);
        let sel = E1.select(&fx, &ev, &mut state);
        assert_eq!(sel.pointer_ids, ["note-0"]);
        assert!(sel.omitted_notes.is_empty());
    }

    #[test]
    fn recent_decision_with_one_common_word_stays_a_pointer() {
        let (fx, ev) = recent_fixture(&[10]);
        let sel = E1.select(&fx, &ev, &mut SessionState::default());
        assert!(sel.full_ids.is_empty());
        assert_eq!(sel.pointer_ids, ["dec-0"]);
    }

    #[test]
    fn recent_decision_accepts_two_current_words_or_one_rare_word() {
        for words in [vec!["widget42"], vec!["payments"], vec!["widget", "view"]] {
            let (mut fx, mut ev) = recent_fixture(&[10]);
            fx.config.workspace.full_min_score = 0.0;
            fx.items[0].triggers.keywords = words.iter().map(|s| (*s).into()).collect();
            fx.items[0].body = "Billing runs on Payments now.".into();
            add_fillers(&mut fx, 15);
            ev.prompt = Some(words.join(" "));
            let sel = E1.select(&fx, &ev, &mut SessionState::default());
            assert!(sel.full_ids.contains(&"dec-0".into()));
            assert!(!sel.pointer_ids.contains(&"dec-0".into()));
        }
    }

    #[test]
    fn a_project_decision_keeps_its_slot_when_promoted_globals_exceed_the_cap() {
        let (mut fx, mut ev) = fallback_fixture(0);
        ev.cwd = ".".into();
        fx.config.workspace.full_min_score = 0.0;
        fx.config.workspace.min_score = 0.0;
        // These policy fixtures exercise legacy full-body packing.
        fx.config.hook.full_max_bytes = 0;
        fx.config.hook.pointer_min_score = 0.0;
        fx.config.workspace.full_notes_max = 1;
        let (base, _) = prompt_fixture();
        let make = |id: &str, kind: Kind, scope: &str, importance: f64| {
            let mut item = base.items[0].clone();
            item.id = id.into();
            item.kind = kind;
            item.scope = scope.into();
            item.importance = importance;
            item.updated_at = ev.now.clone();
            item.triggers.keywords = vec!["alpha".into(), "beta".into()];
            item
        };
        fx.items = vec![
            make("rule-g0", Kind::Rule, "global", 1.0),
            make("rule-g1", Kind::Rule, "global", 1.0),
            make("dec-g2", Kind::Decision, "global", 0.8),
            make("dec-p", Kind::Decision, "project:sample", 0.5),
        ];
        ev.prompt = Some("alpha beta".into());
        let sel = E1.select(&fx, &ev, &mut SessionState::default());
        assert!(sel.full_ids.contains(&"rule-g0".into()));
        assert!(sel.full_ids.contains(&"rule-g1".into()));
        // The third promoted global falls back to its plain score, so the project
        // decision wins the only decision slot instead of losing it to a global
        // that would be dropped later.
        assert!(sel.full_ids.contains(&"dec-p".into()), "{:?}", sel.full_ids);
        assert!(!sel.full_ids.contains(&"dec-g2".into()));
    }

    #[test]
    fn decisions_count_towards_the_rarity_of_a_specific_word() {
        let (mut fx, mut ev) = prompt_fixture();
        let base = fx.items[0].clone();
        fx.items = (0..30)
            .map(|n| {
                let mut item = base.clone();
                item.id = format!("item-{n}");
                item.kind = if n < 16 { Kind::Rule } else { Kind::Decision };
                item.scope = "global".into();
                item.importance = 0.5;
                item.updated_at = ev.now.clone();
                item.body = "We use Zebra daily.".into();
                // Only one rule has the word, but fourteen decisions do: it is not rare.
                item.triggers.keywords =
                    vec![if n == 0 || n >= 16 { "zebra" } else { "other" }.into()];
                item
            })
            .collect();
        fx.config.workspace.full_min_score = 0.6;
        ev.prompt = Some("zebra".into());
        let sel = E1.select(&fx, &ev, &mut SessionState::default());
        assert!(
            !sel.full_ids.contains(&"item-0".into()),
            "{:?}",
            sel.full_ids
        );
    }

    #[test]
    fn names_inside_code_do_not_count() {
        let (fx, _) = prompt_fixture();
        let mut item = fx.items[0].clone();
        item.title = "Settings".into();
        item.body = "Edit the config file.\n```rust\nlet c = Config::new(Item::default());\n```\nsee `Config` and `Item`".into();
        let names = name_words(
            std::iter::once(&item),
            &wanted(&["zorvex", "chave", "motor", "config", "item"]),
        );
        assert!(!names.contains("config"), "{names:?}");
        assert!(!names.contains("item"), "{names:?}");
    }

    #[test]
    fn a_pointer_is_shown_once_per_session_until_compaction() {
        let (fx, mut ev) = recent_fixture(&[10]);
        let mut state = SessionState::default();
        state.begin_event(&ev);
        let first = E1.select(&fx, &ev, &mut state);
        state.record(&ev, &first);
        assert_eq!(first.pointer_ids, ["dec-0"]);
        ev.event_seq += 40;
        state.begin_event(&ev);
        let again = E1.select(&fx, &ev, &mut state);
        state.record(&ev, &again);
        assert!(again.pointer_ids.is_empty(), "{:?}", again.pointer_ids);
        let mut compaction = ev.clone();
        compaction.event_type = "compaction".into();
        compaction.event_seq += 1;
        state.begin_event(&compaction);
        ev.event_seq += 2;
        state.begin_event(&ev);
        assert_eq!(E1.select(&fx, &ev, &mut state).pointer_ids, ["dec-0"]);
    }

    #[test]
    fn the_same_decision_five_days_old_stays_a_pointer() {
        let (fx, ev) = recent_fixture(&[5 * 24]);
        let sel = E1.select(&fx, &ev, &mut SessionState::default());
        assert!(sel.full_ids.is_empty());
        assert_eq!(sel.pointer_ids, ["dec-0"]);
    }

    #[test]
    fn recent_decisions_with_a_common_word_stay_as_pointers() {
        let (fx, ev) = recent_fixture(&[30, 5, 20, 1]);
        let sel = E1.select(&fx, &ev, &mut SessionState::default());
        let full: BTreeSet<_> = sel.full_ids.iter().cloned().collect();
        let pointers: BTreeSet<_> = sel.pointer_ids.iter().cloned().collect();
        assert!(full.is_empty());
        assert_eq!(
            pointers,
            ["dec-1", "dec-2", "dec-3"].map(String::from).into()
        );
    }

    #[test]
    fn a_match_only_through_the_history_gets_no_exception() {
        let (fx, mut ev) = recent_fixture(&[10]);
        let mut state = SessionState {
            recent_prompts: vec!["corrigir o widget".into()],
            ..Default::default()
        };
        ev.prompt = Some("pode fazer o 2".into());
        let sel = E1.select(&fx, &ev, &mut state);
        assert!(sel.full_ids.is_empty());
        assert_eq!(sel.pointer_ids, ["dec-0"]);
    }

    #[test]
    fn benchmark_mode_ignores_the_recent_decision_exception() {
        let (fx, mut ev) = recent_fixture(&[10]);
        ev.allowed_scopes.push("global".into());
        let sel = E1.select(&fx, &ev, &mut SessionState::default());
        assert!(sel.full_ids.is_empty());
        assert_eq!(sel.pointer_ids, ["dec-0"]);
    }
}

#[cfg(test)]
mod scope_v2_tests {
    use super::*;
    #[test]
    fn workspace_root_and_equivalent_depth() {
        let config = crate::config::Config::parse(
            "[[project]]\nname='workspace'\nroot='.'\n[[project]]\nname='first'\nroot='./a/b/'\n[[project]]\nname='last'\nroot='a/b'",
            std::path::Path::new("test"),
        ).unwrap();
        let mut fx = super::super::load_fixture("bench/fixture/v0").unwrap();
        fx.config = config;
        let mut ev = fx.events[0].clone();
        ev.cwd = ".".into();
        let scope = resolve(&fx, &ev, &[], "");
        assert_eq!(scope.primary.as_deref(), Some("workspace"));
        assert_eq!(scope.projects.len(), 1);
        ev.cwd = "other/src".into();
        assert_eq!(
            resolve(&fx, &ev, &[], "").primary.as_deref(),
            Some("workspace")
        );
        ev.cwd = "a/b/src".into();
        assert_eq!(resolve(&fx, &ev, &[], "").primary.as_deref(), Some("last"));
        fx.config.projects[1].root = "a/b".into();
        assert_eq!(resolve(&fx, &ev, &[], "").primary.as_deref(), Some("last"));
    }

    #[test]
    fn pasta_mae_nao_vira_primaria_e_raiz_vazia_nao_ativa() {
        let mut fx = super::super::load_fixture("bench/fixture/v0").unwrap();
        fx.config.projects = [
            ("pai", "Exemplo-Sistema"),
            ("app", "Exemplo-Sistema/app-exemplo"),
            ("vazio", ""),
        ]
        .into_iter()
        .map(|(name, root)| crate::config::Project {
            name: name.into(),
            root: root.into(),
            aliases: vec![],
        })
        .collect();
        let mut ev = fx.events[0].clone();
        ev.cwd = "Exemplo-Sistema".into();
        let scope = resolve(&fx, &ev, &[], "");
        assert_eq!(scope.primary.as_deref(), Some("pai"));
        assert!(scope.projects.contains("app"));
        assert!(!scope.projects.contains("vazio"));
        ev.cwd = "Exemplo-Sistema/app-exemplo/src".into();
        assert_eq!(resolve(&fx, &ev, &[], "").primary.as_deref(), Some("app"));
        ev.cwd = ".".into();
        let scope = resolve(&fx, &ev, &[], "");
        assert!(scope.primary.is_none());
        assert_eq!(scope.projects.len(), 0);
        ev.cwd = "".into();
        assert!(resolve(&fx, &ev, &[], "").projects.is_empty());
        ev.cwd = "Exemplo".into();
        assert!(resolve(&fx, &ev, &[], "").projects.is_empty());
    }
}

#[cfg(test)]
mod law_limit_tests {
    use super::super::fixture::{Kind, Status};
    use super::super::selector::{render, Selector, SessionState};
    use super::E1;

    /// Nine global laws on "zebra" (law-0 also on the rarer "stripe") and one always law.
    fn fixture(benchmark: bool) -> (super::super::fixture::Fixture, super::super::fixture::Event) {
        let mut fx = super::super::load_fixture("bench/fixture/v0").unwrap();
        fx.config.workspace.budget_bytes = 100_000;
        let base = fx
            .items
            .iter()
            .find(|i| i.kind == Kind::Law)
            .cloned()
            .expect("fixture has a law");
        fx.items = (0..10)
            .map(|n| {
                let mut it = base.clone();
                it.id = format!("law-{n}");
                it.title = format!("Title {n}");
                it.body = format!("Body {n}");
                it.status = Status::Active;
                it.scope = "global".into();
                it.triggers.keywords = vec!["zebra".into()];
                it.triggers.paths.clear();
                it.triggers.always = n == 9;
                it.importance = 0.5;
                it.expires_at = None;
                it.updated_at = "2026-01-09T00:00:00Z".into();
                it
            })
            .collect();
        fx.items[0].triggers.keywords.push("stripe".into());
        let mut ev = fx.events[0].clone();
        ev.event_type = "user-prompt-submit".into();
        ev.prompt = Some("zebra stripe".into());
        ev.now = "2026-01-10T00:00:00Z".into();
        ev.cwd = ".".into();
        ev.allowed_scopes = if benchmark {
            ["project:other".to_string()].into_iter().collect()
        } else {
            Default::default()
        };
        (fx, ev)
    }

    #[test]
    fn keyword_laws_past_the_limit_are_held_back_in_one_line() {
        let (fx, ev) = fixture(false);
        let mut state = SessionState::default();
        let selection = E1.select(&fx, &ev, &mut state);
        // The always law opens, then the strongest match, then the rest by id; six on keywords.
        assert_eq!(
            selection.full_ids,
            ["law-9", "law-0", "law-1", "law-2", "law-3", "law-4", "law-5"]
        );
        assert_eq!(selection.held_laws, ["law-6", "law-7", "law-8"]);
        let out = render(&fx, &ev, &selection);
        assert!(out.contains(
            "+3 laws held back on global (law-6: Title 6, law-7: Title 7, law-8: Title 8) → \
             elo context global --ids law-6,law-7,law-8"
        ));
        assert!(out.contains("Above all: Title 9; Title 0"));
        assert!(out.contains("[law · critical · global · via keyword] law-9:"));
        assert!(out.contains("[law · global · via keyword] law-0:"));
        state.record(&ev, &selection);
        assert!(
            !state.served.contains("law-6"),
            "a held law is not delivered"
        );
        // Without generic words a held law is not marked as shown: its title comes again.
        assert!(!state.pointed.contains_key("law-6"));
        state.law_full.clear();
        assert!(E1
            .select(&fx, &ev, &mut state)
            .held_laws
            .contains(&"law-8".to_string()));
    }

    #[test]
    fn a_generic_word_alone_brings_only_the_title_once_per_session() {
        let (mut fx, mut ev) = fixture(false);
        fx.config.hook.generic_words = vec!["Zébra".into()];
        fx.items.truncate(3);
        fx.items[1].triggers.keywords.push("ZEBRA".into());
        fx.items[2].triggers.always = true;
        let mut state = SessionState::default();
        // law-0 matches two words and law-2 is always: both whole. law-1 has one word, twice.
        let selection = E1.select(&fx, &ev, &mut state);
        assert_eq!(selection.full_ids, ["law-2", "law-0"]);
        assert_eq!(selection.held_laws, ["law-1"]);
        assert!(render(&fx, &ev, &selection).contains("held back on global (law-1: Title 1)"));
        state.record(&ev, &selection);
        // The title does not come again in the session.
        ev.event_seq += 1;
        let selection = E1.select(&fx, &ev, &mut state);
        assert!(selection.held_laws.is_empty() && selection.full_ids.is_empty());
        // A second word, or a touched file, brings the law whole even after its title.
        fx.items[1].triggers.keywords.push("stripe".into());
        let selection = E1.select(&fx, &ev, &mut state);
        assert_eq!(selection.full_ids, ["law-1"]);
        fx.items[1].triggers.keywords.pop();
        fx.items[1].triggers.paths = vec!["src/a.rs".into()];
        ev.tool_paths = Some(vec!["src/a.rs".into()]);
        state.begin_event(&ev);
        let selection = E1.select(&fx, &ev, &mut state);
        assert_eq!(selection.full_ids, ["law-1"]);
    }

    #[test]
    fn a_generic_law_takes_no_place_and_an_outdated_one_competes_for_one() {
        let (mut fx, ev) = fixture(false);
        fx.config.hook.generic_words = vec!["zebra".into()];
        fx.config.hook.max_full_laws = 1;
        fx.items[8].triggers.keywords = vec!["stripe".into()];
        fx.items[0].triggers.keywords = vec!["zebra".into()];
        let mut state = SessionState::default();
        let selection = E1.select(&fx, &ev, &mut state);
        assert_eq!(selection.full_ids, ["law-9", "law-8"]);
        assert_eq!(selection.held_laws.len(), 8);
        // The session holds an older text of law-3: it competes for the free place.
        state.served.insert("law-3".into());
        state.law_full.insert("law-3".into(), "old".into());
        fx.items[8].triggers.keywords = vec!["other".into()];
        let selection = E1.select(&fx, &ev, &mut state);
        assert!(selection.full_ids.contains(&"law-3".to_string()));
        // Two outdated laws and one place: the limit still holds one of them back.
        state.served.insert("law-4".into());
        state.law_full.insert("law-4".into(), "old".into());
        let selection = E1.select(&fx, &ev, &mut state);
        assert!(selection.held_laws.contains(&"law-4".to_string()));
        // The strongest match is generic: it would open the delivery, yet the one place
        // goes to a weaker law.
        let (mut fx, ev) = fixture(false);
        fx.config.hook.max_full_laws = 1;
        fx.items[0].triggers.keywords = vec!["stripe".into()];
        let selection = E1.select(&fx, &ev, &mut SessionState::default());
        assert_eq!(selection.full_ids, ["law-9", "law-0"]);
        fx.config.hook.generic_words = vec!["stripe".into()];
        let selection = E1.select(&fx, &ev, &mut SessionState::default());
        assert_eq!(selection.full_ids, ["law-9", "law-1"]);
        assert_eq!(selection.generic_laws, ["law-0"]);
        // Benchmark mode ignores the list.
        let (mut fx, ev) = fixture(true);
        fx.config.hook.generic_words = vec!["zebra".into()];
        let selection = E1.select(&fx, &ev, &mut SessionState::default());
        assert_eq!(selection.full_ids.len(), 10);
    }

    #[test]
    fn zero_turns_the_limit_off_and_benchmark_mode_is_unchanged() {
        let (mut fx, ev) = fixture(false);
        fx.config.hook.max_full_laws = 0;
        let selection = E1.select(&fx, &ev, &mut SessionState::default());
        assert_eq!(selection.full_ids.len(), 10);
        assert!(selection.held_laws.is_empty());
        let (fx, ev) = fixture(true);
        let selection = E1.select(&fx, &ev, &mut SessionState::default());
        assert_eq!(selection.full_ids.len(), 10);
        assert_eq!(selection.full_ids[0], "law-0");
        assert!(selection.held_laws.is_empty() && selection.law_reminder.is_none());
    }

    #[test]
    fn the_reminder_then_held_entries_give_way_to_the_budget() {
        let (mut fx, ev) = fixture(false);
        let mut selection = E1.select(&fx, &ev, &mut SessionState::default());
        let mut bare = selection.clone();
        bare.law_reminder = None;
        bare.held_laws.truncate(1);
        fx.config.workspace.budget_bytes = render(&fx, &ev, &bare).len() as u64;
        super::trim_pointers_to_budget(&fx, &ev, &mut selection);
        assert!(selection.law_reminder.is_none());
        assert_eq!(selection.held_laws, ["law-6"]);
        assert!(selection.used_bytes <= fx.config.workspace.budget_bytes as usize);
    }

    #[test]
    fn other_items_fit_around_the_held_back_line() {
        let (mut fx, ev) = fixture(false);
        let laws_only = E1.select(&fx, &ev, &mut SessionState::default());
        let mut rule = fx.items[1].clone();
        rule.id = "rule-big".into();
        rule.kind = Kind::Rule;
        rule.triggers.always = false;
        rule.body = "zebra ".repeat(60);
        fx.items.push(rule);
        let mut tight = laws_only.clone();
        tight.law_reminder = None;
        fx.config.workspace.budget_bytes = render(&fx, &ev, &tight).len() as u64 + 40;
        let selection = E1.select(&fx, &ev, &mut SessionState::default());
        assert_eq!(selection.held_laws, ["law-6", "law-7", "law-8"]);
        assert!(!selection.full_ids.contains(&"rule-big".to_string()));
    }

    #[test]
    fn the_held_line_never_pushes_past_the_budget() {
        let (mut fx, ev) = fixture(false);
        for item in &mut fx.items {
            item.body = format!("{} {}", item.body, "x".repeat(200));
        }
        let all = E1.select(&fx, &ev, &mut SessionState::default());
        let mut three = all.clone();
        three.full_ids.truncate(3);
        three.held_laws.clear();
        three.law_reminder = None;
        let budget = render(&fx, &ev, &three).len() + 5;
        fx.config.workspace.budget_bytes = budget as u64;
        let selection = E1.select(&fx, &ev, &mut SessionState::default());
        assert!(!selection.held_laws.is_empty());
        assert!(render(&fx, &ev, &selection).len() <= budget);
    }

    #[test]
    fn few_laws_get_no_reminder() {
        let (mut fx, ev) = fixture(false);
        fx.items.truncate(3);
        let selection = E1.select(&fx, &ev, &mut SessionState::default());
        assert_eq!(selection.full_ids.len(), 3);
        assert!(selection.law_reminder.is_none());
    }
}
