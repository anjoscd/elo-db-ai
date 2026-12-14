//! Common contract and rendering measured in UTF-8 bytes.
use std::collections::{BTreeMap, BTreeSet};

use super::fixture::{Event, Fixture, Kind};

pub trait Selector {
    fn name(&self) -> &str;
    fn select(&self, fx: &Fixture, ev: &Event, state: &mut SessionState) -> Selection;
}

#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct SessionState {
    pub served: BTreeSet<String>,
    #[serde(default)]
    pub law_full: BTreeMap<String, String>,
    /// Laws last sent as a title line by the pre-tool cue, with the event_seq.
    #[serde(default)]
    pub law_titled: BTreeMap<String, u64>,
    #[serde(default)]
    pub recent_prompts: Vec<String>,
    /// Files touched in this session, with the event_seq of the last touch.
    pub touched: Vec<(String, u64)>,
    /// Items emitted as pointers in this session, mapped to the event_seq of the last pointer.
    /// Cleared on compaction and session-start together with `served`.
    #[serde(default)]
    pub pointed: BTreeMap<String, u64>,
}

impl SessionState {
    pub fn begin_event(&mut self, ev: &Event) {
        self.begin_event_with_resume(ev, true);
    }

    pub fn begin_event_with_resume(&mut self, ev: &Event, keep_state_on_resume: bool) {
        let resume = keep_state_on_resume
            && ev
                .source
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case("resume"));
        if ev.event_type == "compaction" || (ev.event_type == "session-start" && !resume) {
            self.served.clear();
            self.law_full.clear();
            self.law_titled.clear();
            self.pointed.clear();
            self.touched.clear();
        }
        // The topic survives a compaction and a resume; only a new session forgets it.
        if ev.event_type == "session-start" && !resume {
            self.recent_prompts.clear();
        }
        for path in ev.tool_paths.iter().flatten() {
            self.touched.retain(|(p, _)| p != path);
            self.touched.push((path.clone(), ev.event_seq));
        }
    }

    pub fn record(&mut self, ev: &Event, selection: &Selection) {
        self.served.extend(selection.full_ids.iter().cloned());
        for (id, updated) in &selection.law_versions {
            self.law_full.insert(id.clone(), updated.clone());
        }
        // Only a title held by a generic word counts as shown: a law held by the limit keeps
        // its title and its pointers on later prompts.
        let titled = selection
            .held_laws
            .iter()
            .filter(|id| selection.generic_laws.contains(id));
        for id in selection.pointer_ids.iter().chain(titled) {
            self.pointed.insert(id.clone(), ev.event_seq);
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct Selection {
    pub shadow: Option<crate::shadow::ShadowDecision>,
    pub full_ids: Vec<String>,
    pub law_versions: BTreeMap<String, String>,
    pub path_ids: Vec<String>,
    pub pointer_ids: Vec<String>,
    pub used_bytes: usize,
    pub omitted_notes: Vec<(usize, String)>,
    /// Number of pointer candidates dropped by the real-mode pointer cap.
    pub omitted_pointers: usize,
    /// Optional agent self-evaluation request rendered inside the envelope.
    pub feedback_line: Option<String>,
    /// Real mode: laws past `max_full_laws`, or brought by one generic word alone, listed in
    /// one pointer line.
    pub held_laws: Vec<String>,
    /// The laws of this event brought by one generic word alone (see `[hook] generic_words`).
    pub generic_laws: Vec<String>,
    /// Real mode: the titles of the first laws again at the end of a long delivery.
    pub law_reminder: Option<String>,
}

impl Selection {
    pub fn new(fx: &Fixture, ev: &Event, full_ids: Vec<String>, pointer_ids: Vec<String>) -> Self {
        let mut selection = Self {
            full_ids,
            law_versions: BTreeMap::new(),
            path_ids: vec![],
            pointer_ids,
            used_bytes: 0,
            shadow: None,
            omitted_notes: vec![],
            omitted_pointers: 0,
            feedback_line: None,
            held_laws: vec![],
            generic_laws: vec![],
            law_reminder: None,
        };
        selection.used_bytes = render(fx, ev, &selection).len();
        selection
    }
}

// SplitMix64: fixed seed and stable position in the canonical event sequence.
// Benchmark only; the real hook must use unpredictable randomness.
fn nonce(fx: &Fixture, ev: &Event) -> u64 {
    let key = |e: &Event| (e.session_id.clone(), e.event_seq, e.id.clone());
    let index = fx.events.iter().filter(|e| key(e) < key(ev)).count() as u64;
    let mut z = 0x454c4f5f42454e43_u64
        .wrapping_add(0x9e3779b97f4a7c15_u64.wrapping_mul(index.wrapping_add(1)));
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
    z ^ (z >> 31)
}

/// [`escape`] for integration tests, which cannot see crate items.
#[doc(hidden)]
pub fn escape_for_tests(text: &str) -> String {
    escape(text)
}

pub(crate) fn escape(text: &str) -> String {
    text.replace("<elo", "‹elo")
        .replace("</elo", "‹/elo")
        .chars()
        .map(|c| {
            if c.is_control() && c != '\n' {
                '�'
            } else {
                c
            }
        })
        .collect::<String>()
        .replace('\n', "\n  ")
}

pub(crate) fn inline(text: &str) -> String {
    escape(text).replace('\n', " ").replace('"', "&quot;")
}

pub fn render(fx: &Fixture, ev: &Event, selection: &Selection) -> String {
    if selection.full_ids.is_empty()
        && selection.pointer_ids.is_empty()
        && selection.omitted_notes.is_empty()
        && selection.feedback_line.is_none()
        && selection.held_laws.is_empty()
    {
        return String::new();
    }
    let content = render_content(fx, selection, ev.allowed_scopes.is_empty());
    let nonce = nonce(fx, ev);
    let mut used = 0;
    loop {
        let output = format!("<elo-{nonce:016x} event=\"{}\" budget=\"{}\" used=\"{used}\">\n{content}</elo-{nonce:016x}>\n",
            inline(&ev.id), fx.config.workspace.budget_bytes);
        if output.len() == used {
            return output;
        }
        used = output.len();
    }
}

/// Keep the opening sentence, extending a short opening through the next sentence.
pub(crate) fn summary(body: &str) -> &str {
    let mut end = body.len();
    let mut first = true;
    let mut content = 0;
    for (index, ch) in body.char_indices() {
        if ch == '\n'
            || ch == ';'
            || (matches!(ch, '.' | '!' | '?') && body[index + ch.len_utf8()..].starts_with(' '))
        {
            let cut = index + ch.len_utf8();
            let length = body[..cut].trim().len();
            // A blank line or a repeated delimiter adds nothing: it is not a sentence.
            if length == content {
                continue;
            }
            content = length;
            if !first || length >= 60 {
                end = cut;
                break;
            }
            first = false;
        }
    }
    end = end.min(240);
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    body[..end].trim()
}

/// The excerpt and open command the hook sends in place of a body, or `None` when the body
/// goes out whole (a law, a short body, or an excerpt that would not be shorter).
pub(crate) fn excerpt_text(
    law: bool,
    body: &str,
    scope: &str,
    id: &str,
    limit: usize,
) -> Option<String> {
    if law || limit == 0 || body.len() <= limit {
        return None;
    }
    let short = format!(
        "{}… (full: elo context {} --ids {})",
        escape(summary(body)),
        inline(scope),
        inline(id)
    );
    // A low limit can make the excerpt and its command longer than the body.
    (short.len() < escape(body).len()).then_some(short)
}

/// Rendered payload bytes, including grouped pointers and omission notices.
/// `real` is real use: pointer lines name their ids, so opening one is attributable.
/// Benchmark mode keeps the legacy bytes.
/// Importance from which a law is marked critical in real deliveries (laws marked always
/// are critical too).
pub(crate) const CRITICAL_IMPORTANCE: f64 = 0.95;

pub(crate) fn render_content(fx: &Fixture, selection: &Selection, real: bool) -> String {
    let mut content = String::new();
    for id in &selection.full_ids {
        if let Some(item) = fx.items.iter().find(|item| &item.id == id) {
            // Real mode marks the laws that matter most, so they stand out in a long delivery.
            let reason = if item.kind == Kind::Law {
                if real && (item.triggers.always || item.importance >= CRITICAL_IMPORTANCE) {
                    "law · critical · "
                } else {
                    "law · "
                }
            } else {
                ""
            };
            content.push_str(&format!(
                "[{reason}{} · via keyword] {}: {}\n",
                inline(&item.scope),
                inline(id),
                real.then(|| {
                    // An intention is fulfilled by one delivery: it always goes out whole.
                    excerpt_text(
                        item.kind == Kind::Law || crate::cue::once(item),
                        &item.body,
                        &item.scope,
                        id,
                        fx.config.hook.full_max_bytes,
                    )
                })
                .flatten()
                .unwrap_or_else(|| escape(&item.body))
            ));
        }
    }
    let mut groups: BTreeMap<&str, Vec<(String, String)>> = BTreeMap::new();
    for id in &selection.pointer_ids {
        if let Some(item) = fx.items.iter().find(|item| &item.id == id) {
            groups.entry(&item.scope).or_default().push((
                inline(id),
                format!(
                    "{}: {}",
                    inline(id),
                    inline(&item.title.chars().take(80).collect::<String>())
                ),
            ));
        }
    }
    for (scope, entries) in groups {
        let scope = inline(scope);
        let listed: Vec<&str> = entries.iter().map(|(_, line)| line.as_str()).collect();
        let open = if real {
            let ids: Vec<&str> = entries.iter().map(|(id, _)| id.as_str()).collect();
            format!(" --ids {}", ids.join(","))
        } else {
            String::new()
        };
        content.push_str(&format!(
            "+{} more on {scope} ({}) → elo context {scope}{open}\n",
            entries.len(),
            listed.join(", ")
        ));
    }
    let mut held: BTreeMap<&str, Vec<(String, String)>> = BTreeMap::new();
    for id in &selection.held_laws {
        if let Some(item) = fx.items.iter().find(|item| &item.id == id) {
            held.entry(&item.scope).or_default().push((
                inline(id),
                format!(
                    "{}: {}",
                    inline(id),
                    inline(&item.title.chars().take(80).collect::<String>())
                ),
            ));
        }
    }
    for (scope, entries) in held {
        let scope = inline(scope);
        let listed: Vec<&str> = entries.iter().map(|(_, line)| line.as_str()).collect();
        let ids: Vec<&str> = entries.iter().map(|(id, _)| id.as_str()).collect();
        content.push_str(&format!(
            "+{} laws held back on {scope} ({}) → elo context {scope} --ids {}\n",
            entries.len(),
            listed.join(", "),
            ids.join(",")
        ));
    }
    if let Some(line) = &selection.law_reminder {
        content.push_str(&format!("{}\n", escape(line)));
    }
    for (count, keyword) in &selection.omitted_notes {
        content.push_str(&format!(
            "+{count} notes (elo recall {})\n",
            inline(keyword)
        ));
    }
    if selection.omitted_pointers > 0 {
        content.push_str(&format!(
            "+{} more → elo context\n",
            selection.omitted_pointers
        ));
    }
    if let Some(line) = &selection.feedback_line {
        content.push_str(&format!("{}\n", escape(line)));
    }
    content
}

pub(crate) fn law_version(item: &super::fixture::Item) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    for value in [&item.scope, &item.title, &item.body, &item.updated_at] {
        hash.update(value.len().to_le_bytes());
        hash.update(value.as_bytes());
    }
    format!("{:x}", hash.finalize())
}

pub(crate) fn law_title(title: &str, scope: &str, id: &str) -> String {
    format!(
        "{} (full: elo context {} --ids {})",
        inline(title),
        inline(scope),
        inline(id)
    )
}

#[cfg(test)]
mod tests {
    use super::{excerpt_text, summary};

    #[test]
    fn summary_threshold_is_strict_and_laws_are_exempt() {
        let long = |n: usize| {
            format!(
                "{}{}",
                "Opening sentence that is long enough to stand. ",
                "x".repeat(n)
            )
        };
        assert!(excerpt_text(false, &long(313), "g", "i", 360).is_none());
        assert!(excerpt_text(false, &long(314), "g", "i", 360).is_some());
        assert!(excerpt_text(true, &long(1000), "g", "i", 360).is_none());
        assert!(excerpt_text(false, &long(1000), "g", "i", 0).is_none());
        // Not shorter than the body: sent whole.
        assert!(excerpt_text(false, &"x".repeat(150), "g", "i", 100).is_none());
    }

    #[test]
    fn blank_lines_are_not_sentences() {
        let body = format!(
            "Note:\n\nThe real content starts here and it is long enough. {}",
            "x ".repeat(200)
        );
        assert_eq!(
            summary(&body),
            "Note:\n\nThe real content starts here and it is long enough."
        );
        let body = format!(
            "\n\nThe real content starts here and it is long enough to stand. {}",
            "x ".repeat(200)
        );
        assert_eq!(
            summary(&body),
            "The real content starts here and it is long enough to stand."
        );
    }

    #[test]
    fn summary_boundaries_are_utf8_safe() {
        for delimiter in [". ", "! ", "? ", ";", "\n"] {
            let first = "á".repeat(32);
            let body = format!("{first}{delimiter}{}", "tail ".repeat(100));
            assert_eq!(summary(&body), format!("{first}{}", delimiter.trim_end()));
            let body = format!("Hi{delimiter}Second sentence.{delimiter}Hidden");
            assert!(summary(&body).contains("Second sentence."));
            assert!(!summary(&body).contains("Hidden"));
        }
        for body in [
            "á".repeat(300),
            "😀".repeat(100),
            format!("a{}", "😀".repeat(100)),
        ] {
            let result = summary(&body);
            assert!(result.len() <= 240);
            assert!(result.len() >= 237);
            assert!(body.starts_with(result));
        }
    }
}
