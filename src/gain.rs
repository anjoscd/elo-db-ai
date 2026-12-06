//! Counted savings; missing historical evidence stays unmeasured.
use std::{collections::HashMap, io::BufRead, path::Path};

use serde::Serialize;

use rusqlite::OptionalExtension;

use crate::store::{Store, StoreError};

/// What the hook writes after an excerpt (see `bench::selector::render_content`).
const SUMMARY_MARK: &str = "… (full: elo context";

#[derive(Debug, Serialize)]
pub struct Gain {
    pub since: i64,
    pub requests_seen: u64,
    pub requests_with_content: u64,
    pub abstentions: u64,
    pub injected_bytes: u64,
    pub average_bytes: Option<f64>,
    pub approximate_tokens: f64,
    pub token_rule: &'static str,
    pub pointer_saved_bytes: Option<u64>,
    pub summarized_saved_bytes: Option<u64>,
    pub saved_bytes: Option<i64>,
    pub law_title_items: u64,
    pub law_title_saved_bytes: i64,
    /// Pointer deliveries left out of the sum: the body changed (or the item went) since.
    pub pointer_unmeasured: u64,
    /// Summarized full deliveries counted, and those left out for the same reason.
    pub summarized_items: u64,
    pub summarized_unmeasured: u64,
    pub full_items: u64,
    pub pointers_offered: u64,
    pub pointer_session_items: u64,
    pub pointers_opened: Option<u64>,
    pub auto_used: u64,
    pub usage_rate: Option<f64>,
    pub laws: u64,
    pub laws_prompt: u64,
    pub laws_path: u64,
    pub coverage: &'static str,
}

pub fn parse_since(value: &str) -> Result<i64, String> {
    if let Some(days) = value.strip_suffix('d') {
        let seconds = days
            .parse::<u64>()
            .ok()
            .and_then(|d| d.checked_mul(86400))
            .and_then(|s| i64::try_from(s).ok())
            .ok_or("expected unix seconds or Nd (nonnegative days)")?;
        crate::store::now_seconds()
            .checked_sub(seconds)
            .ok_or_else(|| "since is out of range".into())
    } else {
        value
            .parse()
            .map_err(|_| "expected unix seconds or Nd (nonnegative days)".into())
    }
}

impl Store {
    pub fn gain(&self, since: i64, data_dir: &Path) -> Result<Gain, StoreError> {
        // Read-only opening accepts old stores, but the counts need the v6 tables and columns.
        let version = self.schema_version()?;
        if version < 6 {
            return Err(StoreError::MigrationPending {
                found: version,
                supported: crate::store::SCHEMA_VERSION,
            });
        }
        let mut g = self.conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(used_bytes > 0),0), COALESCE(SUM(used_bytes),0) FROM injected_events WHERE at >= ?1",
            [since], |r| {
                let seen: u64 = r.get(0)?;
                let content: u64 = r.get(1)?;
                let bytes: u64 = r.get(2)?;
                Ok(Gain { since, requests_seen: seen, requests_with_content: content,
                    abstentions: seen - content, injected_bytes: bytes,
                    average_bytes: (content > 0).then(|| bytes as f64 / content as f64),
                    approximate_tokens: bytes as f64 / 4.0, token_rule: "bytes / 4",
                    pointer_saved_bytes: None, summarized_saved_bytes: None, saved_bytes: None,
                    law_title_items: 0, law_title_saved_bytes: 0,
                    pointer_unmeasured: 0, summarized_items: 0, summarized_unmeasured: 0,
                    full_items: 0, pointers_offered: 0, pointer_session_items: 0, pointers_opened: None,
                    auto_used: 0, usage_rate: None, laws: 0, laws_prompt: 0, laws_path: 0,
                    coverage: "Recorded hook events (includes pre-tool deliveries); zero-byte events count as abstentions. Missing history is not measured; prompt origins include always-on and legacy laws." })
            })?;
        // Match stats' delivery cohort and objective-use join, without updating feedback.
        let mut stmt = self.conn.prepare(
            "SELECT mode, kind, via, COUNT(*), SUM(EXISTS(SELECT 1 FROM auto_usage u WHERE u.session_id=i.session_id AND u.event_seq=i.event_seq AND u.item_id=i.item_id)) FROM injections i WHERE at >= ?1 GROUP BY mode, kind, via")?;
        for row in stmt.query_map([since], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, u64>(3)?,
                r.get::<_, u64>(4)?,
            ))
        })? {
            let (mode, kind, via, count, used) = row?;
            if mode == "full" {
                g.full_items += count;
            } else {
                g.pointers_offered += count;
            }
            g.auto_used += used;
            if kind == "law" && mode == "full" {
                g.laws += count;
                if via == "path" {
                    g.laws_path += count;
                } else {
                    g.laws_prompt += count;
                }
            }
        }
        let delivered = g.full_items + g.pointers_offered;
        g.usage_rate = (delivered > 0).then(|| g.auto_used as f64 / delivered as f64);
        g.pointer_session_items = self.conn.query_row("SELECT COUNT(*) FROM (SELECT DISTINCT session_id,item_id FROM injections WHERE mode='pointer' AND at>=?1)", [since], |r| r.get(0))?;
        g.pointers_opened = self.pointer_opens(Some(since)).map(|(opened, _)| opened);
        if g.pointers_offered == 0 {
            g.pointer_saved_bytes = Some(0);
        } else if g.pointers_opened.is_some() {
            // A body counts only if it has not changed since delivery; the rest is reported
            // as unmeasured instead of guessed.
            let (bytes, missing): (u64, u64) = self.conn.query_row(
                "SELECT COALESCE(SUM(CASE WHEN b.updated_at<=i.at THEN length(CAST(b.body AS BLOB)) ELSE 0 END),0), COUNT(CASE WHEN b.id IS NULL OR b.updated_at>i.at THEN 1 END)
                 FROM injections i LEFT JOIN items b ON b.id=i.item_id WHERE i.mode='pointer' AND i.at>=?1
                 AND NOT EXISTS(SELECT 1 FROM item_access x WHERE x.session_id=i.session_id AND x.item_id=i.item_id)
                 AND NOT EXISTS(SELECT 1 FROM injections f WHERE f.session_id=i.session_id AND f.item_id=i.item_id AND f.mode='full')",
                [since], |r| Ok((r.get(0)?,r.get(1)?)))?;
            g.pointer_saved_bytes = Some(bytes);
            g.pointer_unmeasured = missing;
        }
        // Summarized bodies: the shadow log says which full deliveries went out as an
        // excerpt; the saving is the body minus the excerpt and its open command.
        let mut events: HashMap<(String, i64), i64> = HashMap::new();
        let mut stmt = self.conn.prepare(
            "SELECT session_id,event_seq,at FROM injected_events WHERE at>=?1 AND used_bytes>0",
        )?;
        for row in stmt.query_map([since], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })? {
            let (session, seq, at) = row?;
            events.insert((session, seq), at);
        }
        let mut records: HashMap<(String, i64), (String, Vec<String>)> = HashMap::new();
        // Without a readable log the excerpts sent cannot be known: not measured, not zero.
        let log = std::fs::File::open(data_dir.join("shadow/log.jsonl"));
        let mut log_read = log.is_ok();
        if let Ok(file) = log {
            for line in std::io::BufReader::new(file).lines() {
                // A read error (invalid UTF-8, a directory) leaves the rest unknown.
                let Ok(line) = line else {
                    log_read = false;
                    break;
                };
                let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
                    continue;
                };
                let (Some(session), Some(seq), Some(text)) = (
                    v["session_id"].as_str(),
                    v["event_seq"].as_i64(),
                    v["rendered"].as_str(),
                ) else {
                    continue;
                };
                let key = (session.to_owned(), seq);
                if !events.contains_key(&key) {
                    continue;
                }
                let ids = v["full_ids"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|i| i.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                // The last record of an event wins, as in the rest of the log readers.
                records.insert(key, (text.to_owned(), ids));
            }
        }
        let mut body_of = self
            .conn
            .prepare("SELECT kind, scope, body, updated_at FROM items WHERE id=?1")?;
        // What the hook recorded for that delivery, not what the item is today.
        let mut delivered_kind = self.conn.prepare(
            "SELECT kind FROM injections WHERE session_id=?1 AND event_seq=?2 AND item_id=?3 \
             AND mode='full' ORDER BY kind = 'law' DESC LIMIT 1",
        )?;
        // Latest open per session and item (a later open moves the time forward).
        let mut opened: HashMap<(String, String), i64> = HashMap::new();
        if let Ok(mut stmt) = self
            .conn
            .prepare("SELECT session_id, item_id, MAX(at) FROM item_access GROUP BY 1, 2")
        {
            for row in stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })? {
                let (session, item, at) = row?;
                opened.insert((session, item), at);
            }
        }
        let mut saved = 0u64;
        for (key, (text, ids)) in &records {
            if !text.contains(SUMMARY_MARK) {
                continue;
            }
            let Some(&at) = events.get(key) else {
                continue;
            };
            for id in ids {
                let shown_id = crate::bench::selector::inline(id);
                let head = format!("] {shown_id}: ");
                // Only an entry of this id that ends with its open command was an excerpt.
                let moved = format!("--ids {shown_id})");
                let entries: Vec<&str> = delivery(text, &head)
                    .into_iter()
                    .filter(|entry| entry.contains(SUMMARY_MARK) && entry.ends_with(&moved))
                    .collect();
                if entries.is_empty() {
                    continue;
                }
                // Opening the whole body afterwards spent what the excerpt saved.
                if opened
                    .get(&(key.0.clone(), id.clone()))
                    .is_some_and(|&open| open >= at)
                {
                    continue;
                }
                // Only a full non-law delivery of this event can have been an excerpt.
                let kind: Option<String> = delivered_kind
                    .query_row(rusqlite::params![key.0, key.1, id], |r| r.get(0))
                    .optional()?;
                if kind.is_none_or(|kind| kind == "law") {
                    continue;
                }
                let row: Option<(String, String, String, i64)> = body_of
                    .query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
                    .optional()?;
                // Deleted, or changed since: the excerpt cannot be measured against today's body.
                let Some((_, scope, body, _)) = row.filter(|row| row.3 <= at) else {
                    g.summarized_unmeasured += 1;
                    continue;
                };
                // What was sent decides, not today's configuration: the entry must be exactly
                // the hook's excerpt line (a body that merely quotes the marker went out whole).
                let tail = format!(
                    "{SUMMARY_MARK} {} --ids {shown_id})",
                    crate::bench::selector::inline(&scope)
                );
                let excerpt =
                    crate::bench::selector::escape(crate::bench::selector::summary(&body));
                // Any of the candidate entries may be the excerpt; a body that is itself an
                // excerpt line went out whole and is not one.
                let expected = format!("{head}{excerpt}{tail}");
                if expected == format!("{head}{}", crate::bench::selector::escape(&body))
                    || !entries.contains(&expected.as_str())
                {
                    // The item is unchanged, so these entries were its whole body quoting a command.
                    continue;
                }
                // What actually went out: the escaped excerpt and its command.
                let sent = (excerpt.len() + tail.len()) as u64;
                saved += (body.len() as u64).saturating_sub(sent);
                g.summarized_items += 1;
            }
        }
        g.summarized_saved_bytes = log_read.then_some(saved);
        if !log_read {
            // Counts from a partly read log would sit beside "not measured": drop them too.
            g.summarized_items = 0;
            g.summarized_unmeasured = 0;
        }
        if version >= 8 {
            (g.law_title_items, g.law_title_saved_bytes) = self.conn.query_row(
                "SELECT COUNT(*), COALESCE(SUM(full_bytes - title_bytes),0) FROM law_titles WHERE at >= ?1",
                [since], |r| Ok((r.get(0)?, r.get(1)?)))?;
        }
        g.saved_bytes = g
            .pointer_saved_bytes
            .zip(g.summarized_saved_bytes)
            .map(|(a, b)| a as i64 + b as i64 + g.law_title_saved_bytes);
        Ok(g)
    }
}

impl Gain {
    pub fn text(&self) -> String {
        let number = |n: Option<u64>| n.map_or("not measured".into(), |n| n.to_string());
        let skipped = |n: u64| {
            if n == 0 {
                String::new()
            } else {
                format!(", {n} deliveries not counted: item changed or deleted since")
            }
        };
        let average = self
            .average_bytes
            .map_or("n/a".into(), |n| format!("{n:.1}"));
        let rate = self
            .usage_rate
            .map_or("n/a".into(), |n| format!("{:.1}%", n * 100.0));
        let since = chrono::DateTime::from_timestamp(self.since, 0)
            .map_or(self.since.to_string(), |d| {
                d.format("%Y-%m-%d %H:%M UTC").to_string()
            });
        format!("ELO gain since {}{}\nRequests: {} seen, {} with content, {} abstentions\nInjected: {} bytes; {} average per request with content\nTokens: ≈{:.1} (bytes / 4)\nSaved bytes: {} (unopened pointer bodies: {}{}; summarized bodies: {}{}; law titles: {} bytes in {} deliveries)\nItems: {} full, {} pointers offered\nPointers opened: {} of {} distinct session/item pairs\nDetected use: {} deliveries; rate {} (all delivered items)\nLaws: {} full; {} prompt origin, {} touched file\n{}\n",
            since, if self.requests_seen == 0 { " — no data" } else { "" },
            self.requests_seen, self.requests_with_content, self.abstentions,
            self.injected_bytes, average, self.approximate_tokens, self.saved_bytes.map_or("not measured".into(), |n| n.to_string()), number(self.pointer_saved_bytes), skipped(self.pointer_unmeasured), self.summarized_saved_bytes.map_or("not measured".to_string(), |n| format!("{} in {} items", number(Some(n)), self.summarized_items)), skipped(self.summarized_unmeasured), self.law_title_saved_bytes, self.law_title_items,
            self.full_items, self.pointers_offered, number(self.pointers_opened), self.pointer_session_items,
            self.auto_used, rate, self.laws, self.laws_prompt, self.laws_path, self.coverage)
    }
}

/// The text of one delivery in the hook output, from its `] <id>: ` header to the end of the
/// entry: an escaped body continues on lines indented by two spaces.
/// Every entry of `text` whose header is `head`: the same id may head more than one line.
fn delivery<'a>(text: &'a str, head: &str) -> Vec<&'a str> {
    let mut found = Vec::new();
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        // The header is right after the reason tag: a body may quote another item's header.
        let tag_end = line.find("] ").map(|i| i + 2);
        if line.starts_with('[') && tag_end.is_some_and(|i| line[i - 2..].starts_with(head)) {
            if let Some(at) = tag_end.map(|i| i - 2) {
                let start = offset + at;
                let mut end = offset + line.len();
                for next in text[end..].split_inclusive('\n') {
                    if !next.starts_with("  ") {
                        break;
                    }
                    end += next.len();
                }
                found.push(text[start..end].trim_end_matches('\n'));
            }
        }
        offset += line.len();
    }
    found
}
