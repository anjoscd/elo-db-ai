//! `elo map diff`: the entities a git diff touches and who calls them, for reviews.
//!
//! The diff is read from the git repository of the current folder (a linked worktree
//! too). Changed files are parsed directly, so a worktree the map skips still works;
//! callers come from the map, under the path of the repository's main checkout.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;

use super::{extract, refs, Kind, MapError};

#[derive(Debug, Serialize)]
pub struct Changed {
    pub file: String,
    pub line: u32,
    pub kind: &'static str,
    pub name: String,
    /// `changed`, `added` (only in the new version) or `removed` (only in the base).
    pub how: &'static str,
}

#[derive(Debug, Serialize)]
pub struct Caller {
    pub of: String,
    pub file: String,
    pub line: u32,
    pub who: String,
}

#[derive(Debug, Serialize)]
pub struct MemoryMatch {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub reason: String,
}

#[derive(Debug, Default, Serialize)]
pub struct DiffReport {
    pub base: String,
    pub files: Vec<String>,
    pub changed: Vec<Changed>,
    pub callers: Vec<Caller>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<Vec<MemoryMatch>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_unavailable: Option<String>,
    /// Changed files the map cannot read (language not supported).
    pub unsupported: Vec<String>,
    /// Changed files that could not be read, with the reason.
    pub unread: Vec<String>,
}

fn distinctive_symbol(name: &str) -> bool {
    name.contains("::")
        || (name.chars().all(|c| c.is_alphanumeric() || c == '_')
            && crate::identifiers::parts(name)
                .iter()
                .filter(|part| part.chars().any(char::is_alphabetic))
                .count()
                >= 2)
}

/// Markdown inline code spans of one text (CommonMark, simplified): a run of backticks opens
/// a span closed by a run of the same length on the same line. A run of three or more at the
/// start of a line (up to three spaces before it) opens a fenced block instead, closed by a run
/// at least as long at the start of a line with only spaces or tabs after it, or by the end of
/// the text; its content is never read. Tilde fences (`~~~`) hide their content the same way.
/// A backtick escaped by an odd number of backslashes is plain text, and so is an unclosed run.
fn inline_code(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let run_at = |i: usize| bytes[i..].iter().take_while(|&&b| b == b'`').count();
    let escaped = |i: usize| bytes[..i].iter().rev().take_while(|&&b| b == b'\\').count() % 2 == 1;
    let mut spans = Vec::new();
    let mut i = 0;
    // Start of the line holding `k`, if only up to three spaces come before `k` on it.
    let fence_indent = |k: usize| {
        let from = bytes[..k]
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |p| p + 1);
        k - from <= 3 && bytes[from..k].iter().all(|&b| b == b' ')
    };
    while i < bytes.len() {
        // A tilde fence (~~~) is a code block too: skip it up to a closing line of at least as
        // many tildes followed only by spaces or tabs, or to the end of the text.
        if bytes[i] == b'~' && fence_indent(i) {
            let n = bytes[i..].iter().take_while(|&&b| b == b'~').count();
            if n >= 3 {
                let mut line = bytes[i..]
                    .iter()
                    .position(|&b| b == b'\n')
                    .map(|p| i + p + 1);
                let mut next = None;
                while let Some(k) = line {
                    let content = bytes[k..].iter().position(|&b| b != b' ').map(|p| k + p);
                    let end = bytes[k..]
                        .iter()
                        .position(|&b| b == b'\n')
                        .map_or(bytes.len(), |p| k + p);
                    if let Some(c) = content.filter(|&c| c - k <= 3 && c < end) {
                        let m = bytes[c..end].iter().take_while(|&&b| b == b'~').count();
                        if m >= n
                            && bytes[c + m..end]
                                .iter()
                                .all(|&b| b == b' ' || b == b'\t' || b == b'\r')
                        {
                            next = Some(end);
                            break;
                        }
                    }
                    line = (end < bytes.len()).then_some(end + 1);
                }
                match next {
                    Some(end) => {
                        i = end;
                        continue;
                    }
                    None => break,
                }
            }
            i += n;
            continue;
        }
        if bytes[i] != b'`' || escaped(i) {
            i += 1;
            continue;
        }
        let n = run_at(i);
        // CommonMark: three or more backticks open a fence only at the start of a line;
        // elsewhere any run opens an inline span closed on the same line.
        let fence = n >= 3 && fence_indent(i);
        let start = i + n;
        let mut j = start;
        let mut close = None;
        while j < bytes.len() {
            if bytes[j] == b'`' {
                let m = run_at(j);
                // A fence closes only with a run at the start of a line (CommonMark: up to
                // three spaces before it); inside the block a backslash is plain text.
                let line_start = || {
                    let before = &bytes[..j];
                    let from = before
                        .iter()
                        .rposition(|&b| b == b'\n')
                        .map_or(0, |p| p + 1);
                    j - from <= 3 && before[from..].iter().all(|&b| b == b' ')
                };
                // ...and with nothing but spaces or tabs after it on that line.
                let line_end = || {
                    bytes[j + m..]
                        .iter()
                        .take_while(|&&b| b != b'\n')
                        .all(|&b| b == b' ' || b == b'\t' || b == b'\r')
                };
                if (!fence && m == n) || (fence && m >= n && line_start() && line_end()) {
                    close = Some((j, m));
                    break;
                }
                j += m;
            } else {
                if !fence && bytes[j] == b'\n' {
                    break;
                }
                j += 1;
            }
        }
        match close {
            Some((end, m)) => {
                if !fence {
                    spans.push(text[start..end].trim());
                }
                i = end + m;
            }
            // An unclosed fence runs to the end of the text.
            None if fence => break,
            None => i = start,
        }
    }
    spans
}

fn memory(root: &Path, report: &DiffReport) -> Result<Vec<MemoryMatch>, crate::store::StoreError> {
    let store = crate::store::Store::open_read_only(root)?;
    let mut statement = store.conn.prepare(
        "SELECT id, kind, title, body, triggers FROM items
         WHERE status = 'active' AND (expires_at IS NULL OR expires_at > ?1)
         ORDER BY CASE kind WHEN 'law' THEN 0 WHEN 'rule' THEN 1
         WHEN 'decision' THEN 2 WHEN 'note' THEN 3 ELSE 4 END, id",
    )?;
    let rows = statement.query_map([crate::store::now_seconds()], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
        ))
    })?;
    let mut matches = Vec::new();
    for row in rows {
        let (id, kind, title, body, triggers) = row?;
        let triggers = serde_json::from_str::<crate::bench::fixture::Triggers>(&triggers).ok();
        let text = format!("{title}\n{body}");
        let cited: Vec<_> = text
            .split(|c: char| c.is_whitespace() || "`\"'()[]{}<>,;".contains(c))
            .map(|w| {
                let w = w.trim_end_matches(['.', ':', '!']);
                w.strip_prefix("./").unwrap_or(w)
            })
            .filter(|w| crate::maintain::code_path(w))
            .collect();
        let reason = report
            .files
            .iter()
            .find_map(|file| {
                if triggers.as_ref().is_some_and(|t| {
                    t.paths
                        .iter()
                        .any(|pattern| crate::bench::elo_selector::path_matches(pattern, file))
                }) {
                    Some(format!("path trigger: {file}"))
                } else if cited
                    .iter()
                    .any(|path| crate::cue::ends_with_component(file, path))
                {
                    Some(format!("file citation: {file}"))
                } else {
                    None
                }
            })
            .or_else(|| {
                // Only exact inline-code names count; prose and common names are too noisy.
                [title.as_str(), body.as_str()]
                    .into_iter()
                    .flat_map(inline_code)
                    .find_map(|name| {
                        report
                            .changed
                            .iter()
                            .find(|entity| entity.name == name && distinctive_symbol(name))
                            .map(|entity| {
                                format!("symbol citation: {} ({})", entity.name, entity.file)
                            })
                    })
            });
        if let Some(reason) = reason {
            matches.push(MemoryMatch {
                id,
                kind,
                title,
                reason,
            });
        }
    }
    Ok(matches)
}

fn git(dir: &Path, args: &[&str]) -> Result<String, MapError> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "core.quotePath=false"])
        .args(args)
        .output()
        .map_err(|error| MapError::Invalid(format!("git could not run: {error}")))?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr);
        return Err(MapError::Invalid(format!(
            "git {} failed: {}",
            args.first().copied().unwrap_or(""),
            message.trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// One changed file of `git diff -U0`: its path now, its path in the base (a rename),
/// and the changed line ranges on each side. A side with no lines (a pure insertion or
/// deletion) has no range on that side.
struct FileDiff {
    path: String,
    old_path: Option<String>,
    new_ranges: Vec<(u32, u32)>,
    old_ranges: Vec<(u32, u32)>,
    /// A path git had to quote (control characters): reported, not read.
    quoted: bool,
}

fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// A path git printed between quotes (control characters): the quotes dropped, so the
/// file is still listed (and then reported as not read).
fn unquote(path: &str) -> &str {
    path.strip_prefix('"')
        .and_then(|p| p.strip_suffix('"'))
        .unwrap_or(path)
}

fn parse_diff(text: &str) -> Vec<FileDiff> {
    let mut out: Vec<FileDiff> = Vec::new();
    let mut old_path: Option<String> = None;
    let mut quoted_old = false;
    for line in text.lines() {
        if let Some(path) = line.strip_prefix("--- ") {
            quoted_old = path.starts_with('"');
            old_path = unquote(path).strip_prefix("a/").map(str::to_string);
        } else if let Some(path) = line.strip_prefix("+++ ") {
            let quoted = quoted_old || path.starts_with('"');
            let new_path = unquote(path).strip_prefix("b/").map(str::to_string);
            if let Some(current) = new_path.clone().or_else(|| old_path.clone()) {
                out.push(FileDiff {
                    path: current,
                    old_path: if new_path.is_some() {
                        old_path.clone()
                    } else {
                        None
                    },
                    new_ranges: Vec::new(),
                    old_ranges: Vec::new(),
                    quoted,
                });
            }
        } else if let Some(rest) = line.strip_prefix("@@ ") {
            let Some(entry) = out.last_mut() else {
                continue;
            };
            let mut parts = rest.split_whitespace();
            let old = parts.next().and_then(|p| p.strip_prefix('-'));
            let new = parts.next().and_then(|p| p.strip_prefix('+'));
            let range = |spec: &str| -> Option<(u32, u32)> {
                let (start, count) = match spec.split_once(',') {
                    Some((s, c)) => (s.parse::<u32>().ok()?, c.parse::<u32>().ok()?),
                    None => (spec.parse::<u32>().ok()?, 1),
                };
                (count > 0).then(|| (start, start + count - 1))
            };
            if let Some(r) = new.and_then(range) {
                entry.new_ranges.push(r);
            }
            if let Some(r) = old.and_then(range) {
                entry.old_ranges.push(r);
            }
        }
    }
    out
}

/// An entity a diff touches: (name, kind, container, first line).
type Touched = (String, Kind, Option<String>, u32);

/// The entities of `source` overlapping `ranges`.
fn touched(path: &str, source: &str, ranges: &[(u32, u32)]) -> Vec<Touched> {
    let Some(parsed) = extract::parse(path, source) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entity in &parsed.entities {
        if matches!(entity.kind, Kind::File | Kind::Callback) {
            continue;
        }
        let Some((_, start, end)) = parsed.spans.iter().find(|(id, _, _)| *id == entity.id) else {
            continue;
        };
        if ranges.iter().any(|(a, b)| a <= end && b >= start) {
            out.push((
                entity.name.clone(),
                entity.kind,
                entity.container.clone(),
                *start,
            ));
        }
    }
    out
}

/// The entities changed between `base` and the working tree of the repository holding
/// `cwd`, and who calls them according to the map at `root` (one level, or `depth`).
pub fn diff(root: &Path, cwd: &Path, base: &str, depth: usize) -> Result<DiffReport, MapError> {
    if base.starts_with('-') || base.is_empty() {
        return Err(MapError::Invalid(
            "base must be a revision, not an option".into(),
        ));
    }
    let top = PathBuf::from(git(cwd, &["rev-parse", "--show-toplevel"])?.trim());
    let common = PathBuf::from(
        git(
            cwd,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?
        .trim(),
    );
    // A linked worktree maps to its main checkout, the copy the map indexes.
    let main = match (common.file_name(), common.parent()) {
        (Some(name), Some(parent)) if name == ".git" => parent.to_path_buf(),
        _ => top.clone(),
    };
    let root = std::fs::canonicalize(root)?;
    let main = std::fs::canonicalize(&main).unwrap_or(main);
    let prefix = main
        .strip_prefix(&root)
        .map(|p| {
            let p = p.to_string_lossy().replace('\\', "/");
            if p.is_empty() {
                p
            } else {
                format!("{p}/")
            }
        })
        .unwrap_or_default();
    let mut report = DiffReport {
        base: base.to_string(),
        ..DiffReport::default()
    };
    let mut files = parse_diff(&git(
        &top,
        &[
            "diff",
            "-U0",
            "--no-color",
            "--no-ext-diff",
            "-M",
            base,
            "--",
        ],
    )?);
    for path in git(&top, &["ls-files", "--others", "--exclude-standard"])?.lines() {
        if !path.is_empty() {
            files.push(FileDiff {
                path: path.to_string(),
                old_path: None,
                new_ranges: vec![(1, u32::MAX)],
                old_ranges: Vec::new(),
                quoted: path.starts_with('"'),
            });
        }
    }
    type Key = (String, &'static str, Option<String>);
    let mut targets: Vec<(String, String, Option<String>)> = Vec::new();
    for file in files {
        let mapped = format!("{prefix}{}", file.path);
        report.files.push(mapped.clone());
        if file.quoted {
            report
                .unread
                .push(format!("{mapped} (path with special characters)"));
            continue;
        }
        if !extract::is_supported(&file.path) {
            report.unsupported.push(mapped);
            continue;
        }
        let now = match std::fs::read(top.join(&file.path)) {
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(text) => text,
                Err(_) => {
                    report.unread.push(format!("{mapped} (not UTF-8)"));
                    continue;
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => {
                report.unread.push(format!("{mapped} ({error})"));
                continue;
            }
        };
        let old_path = file.old_path.clone().unwrap_or_else(|| file.path.clone());
        // A file new since the base has no base version; any other must be readable there.
        let before = match git(&top, &["show", &format!("{base}:{old_path}")]) {
            Ok(text) => text,
            Err(_) if file.old_ranges.is_empty() && file.old_path.is_none() => String::new(),
            Err(_) => {
                report
                    .unread
                    .push(format!("{mapped} (base version not readable)"));
                continue;
            }
        };
        // A top-level item's container is its file name: compared as "no container", so a
        // renamed file keeps its items; restored per path when looking them up.
        let bases = [base_name(&file.path), base_name(&old_path)];
        let key = |t: &Touched| -> Key {
            let container = t.2.clone().filter(|c| !bases.contains(&c.as_str()));
            (t.0.clone(), t.1.as_str(), container)
        };
        // The container as the map stores it under `path`: the original one, except that a
        // container which was the file's own name follows the file (a rename). An item with
        // no container (top-level JavaScript or TypeScript) keeps none.
        let container_at = |raw: &Option<String>, side: &str, path: &str| -> Option<String> {
            match raw {
                Some(c) if c == base_name(side) => Some(base_name(path).to_string()),
                other => other.clone(),
            }
        };
        let all_now: BTreeSet<Key> = touched(&file.path, &now, &[(1, u32::MAX)])
            .iter()
            .map(key)
            .collect();
        let all_before: BTreeSet<Key> = touched(&old_path, &before, &[(1, u32::MAX)])
            .iter()
            .map(key)
            .collect();
        let mut seen: BTreeSet<Key> = BTreeSet::new();
        let new_hits = touched(&file.path, &now, &file.new_ranges);
        let old_hits = touched(&old_path, &before, &file.old_ranges);
        for (hits, side_new) in [(new_hits, true), (old_hits, false)] {
            let side = if side_new {
                file.path.as_str()
            } else {
                old_path.as_str()
            };
            for hit in hits {
                let k = key(&hit);
                if !seen.insert(k.clone()) {
                    continue;
                }
                let how = match (side_new, all_before.contains(&k), all_now.contains(&k)) {
                    (true, false, _) => "added",
                    (false, _, false) => "removed",
                    _ => "changed",
                };
                // Callers in the map point at the entity under its path in the base when
                // the file was renamed.
                let lookup = if how == "removed" {
                    format!("{prefix}{old_path}")
                } else {
                    mapped.clone()
                };
                report.changed.push(Changed {
                    file: mapped.clone(),
                    line: hit.3,
                    kind: hit.1.as_str(),
                    name: hit.0.clone(),
                    how,
                });
                // A renamed file: the map may still hold it under the old path.
                if file.old_path.as_ref().is_some_and(|old| *old != file.path) && how != "removed" {
                    targets.push((
                        hit.0.clone(),
                        format!("{prefix}{old_path}"),
                        container_at(&hit.2, side, &old_path),
                    ));
                }
                let at = if how == "removed" {
                    old_path.as_str()
                } else {
                    file.path.as_str()
                };
                let container = container_at(&hit.2, side, at);
                targets.push((hit.0, lookup, container));
            }
        }
    }
    let mut callers: BTreeSet<(String, String, u32, String)> = BTreeSet::new();
    for (hit, inside) in refs::callers_of(&root, &targets, depth)? {
        // Callers inside the change itself (the very entities it touches) are not news.
        if inside {
            continue;
        }
        callers.insert((
            hit.to.clone().unwrap_or_default(),
            hit.file,
            hit.line,
            hit.who,
        ));
    }
    report.callers = callers
        .into_iter()
        .map(|(of, file, line, who)| Caller {
            of,
            file,
            line,
            who,
        })
        .collect();
    match memory(&root, &report) {
        Ok(items) => report.memory = Some(items),
        Err(error) => report.memory_unavailable = Some(format!("memory omitted: {error}")),
    }
    Ok(report)
}

pub fn print(
    out: &mut impl std::io::Write,
    report: &DiffReport,
    json: bool,
) -> Result<(), MapError> {
    if json {
        writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(report).map_err(|e| MapError::Invalid(e.to_string()))?
        )?;
        return Ok(());
    }
    writeln!(
        out,
        "diff against {}: {} files, {} entities changed, {} callers outside the change",
        report.base,
        report.files.len(),
        report.changed.len(),
        report.callers.len()
    )?;
    if !report.changed.is_empty() {
        writeln!(out, "changed:")?;
        for c in &report.changed {
            writeln!(
                out,
                "  {}:{}  {} {} ({})",
                c.file, c.line, c.kind, c.name, c.how
            )?;
        }
    }
    if !report.callers.is_empty() {
        writeln!(out, "callers:")?;
        for c in &report.callers {
            writeln!(out, "  {} <- {}:{} {}", c.of, c.file, c.line, c.who)?;
        }
    }
    if let Some(items) = &report.memory {
        writeln!(
            out,
            "memory: {} total (showing {})",
            items.len(),
            items.len().min(20)
        )?;
        for item in items.iter().take(20) {
            writeln!(
                out,
                "  {} [{}] {} — {}",
                item.id, item.kind, item.title, item.reason
            )?;
        }
    }
    if let Some(reason) = &report.memory_unavailable {
        writeln!(out, "{reason}")?;
    }
    if !report.unread.is_empty() {
        writeln!(out, "not read: {}", report.unread.join(", "))?;
    }
    if !report.unsupported.is_empty() {
        writeln!(
            out,
            "not read (language not supported): {}",
            report.unsupported.join(", ")
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{NewItem, Store};

    #[test]
    fn memory_uses_component_suffixes_and_exact_path_triggers() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::create(dir.path()).unwrap();
        for (id, body) in [
            ("suffix", "See ./src/user.rs."),
            ("boundary", "See rc/user.rs"),
            ("absolute", "See /src/user.rs"),
            ("alternative", "See lib.rs/user.rs"),
            ("trigger", "No citation"),
        ] {
            store
                .insert_item(&NewItem {
                    id,
                    kind: "note",
                    scope: "global",
                    title: id,
                    body,
                    origin: "user",
                })
                .unwrap();
        }
        store
            .conn
            .execute(
                "UPDATE items SET triggers = ?1 WHERE id = 'trigger'",
                [r#"{"paths":["project/src/user.rs"],"keywords":[],"always":false}"#],
            )
            .unwrap();
        let mut report = DiffReport {
            files: vec!["project/src/user.rs".into()],
            ..DiffReport::default()
        };
        let items = memory(dir.path(), &report).unwrap();
        assert_eq!(
            items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            ["suffix", "trigger"]
        );
        report.files = vec!["other/src/user.rs".into()];
        let items = memory(dir.path(), &report).unwrap();
        assert_eq!(
            items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            ["suffix"]
        );
    }

    #[test]
    fn fenced_blocks_are_not_symbol_citations() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::create(dir.path()).unwrap();
        for (id, body) in [
            ("fenced", "Example:\n```\nparse_user\n```\nend"),
            (
                "fenced_lang",
                "```rust\nlet x = 1;\n```\n`parse_user` is the one",
            ),
            ("inline", "Call `parse_user` first."),
        ] {
            store
                .insert_item(&NewItem {
                    id,
                    kind: "note",
                    scope: "global",
                    title: id,
                    body,
                    origin: "user",
                })
                .unwrap();
        }
        let report = DiffReport {
            files: vec!["src/user.rs".into()],
            changed: vec![Changed {
                name: "parse_user".into(),
                file: "src/user.rs".into(),
                line: 1,
                kind: "function",
                how: "changed",
            }],
            ..DiffReport::default()
        };
        let items = memory(dir.path(), &report).unwrap();
        assert_eq!(
            items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            ["fenced_lang", "inline"]
        );
    }

    #[test]
    fn inline_code_spans_follow_markdown_runs() {
        assert_eq!(inline_code("a `x` b ``y`` c"), ["x", "y"]);
        assert_eq!(inline_code("```\nparse_user\n```\n`z`"), ["z"]);
        assert_eq!(
            inline_code("unclosed ` then `w`"),
            [" then "].map(str::trim)
        );
        assert_eq!(inline_code("``a`b``"), ["a`b"]);
        assert!(inline_code("`line\nbreak`").is_empty());
        // A fence closes with a run at least as long; an unclosed fence hides the rest.
        assert_eq!(inline_code("```\n`a`\n````\n`b`"), ["b"]);
        assert!(inline_code("```\n`parse_user`\nno close").is_empty());
        // An escaped or mid-line run does not close a fence.
        assert!(inline_code("```\n\\```\n`parse_user`\n```").is_empty());
        assert!(inline_code("```\nx ``` `parse_user`\n```").is_empty());
        // A run followed by text (an info string) opens nothing and closes nothing.
        assert!(inline_code("```text\nexample\n```rust\n`parse_user`\n```").is_empty());
        assert_eq!(inline_code("```\nx\n```  \n`after`"), ["after"]);
        // Tilde fences hide their content the same way.
        assert_eq!(inline_code("~~~\n`parse_user`\n~~~\n`after`"), ["after"]);
        assert!(inline_code("~~~~\n`a`\n~~~\n`b`").is_empty());
        assert_eq!(inline_code("not ~~~ a fence `x`"), ["x"]);
        // Mid-line, three backticks are an inline span, not a fence.
        assert_eq!(inline_code("Call ```parse_user``` now."), ["parse_user"]);
        // CRLF line endings close fences too.
        assert_eq!(
            inline_code("~~~\r\n`a`\r\n~~~\r\nUse `parse_user`"),
            ["parse_user"]
        );
        assert_eq!(
            inline_code("```\r\n`a`\r\n```\r\nUse `parse_user`"),
            ["parse_user"]
        );
        // Inside a span a backslash is plain text: the span closes at the next backtick, and
        // the lone backtick left over opens nothing.
        assert_eq!(inline_code("`ignore\\`parse_user`"), ["ignore\\"]);
        // CommonMark: the backslash escapes one backtick; the rest is a real span.
        assert_eq!(inline_code("\\``parse_user`"), ["parse_user"]);
        // Escaped backticks are text; an even number of backslashes does not escape.
        assert!(inline_code("see \\`parse_user\\` here").is_empty());
        assert_eq!(inline_code("path\\\\`x`"), ["x"]);
    }

    #[test]
    fn symbols_require_distinctive_names() {
        for name in ["parseUser", "parse_user", "HTTPServer", "module::run"] {
            assert!(distinctive_symbol(name), "{name}");
        }
        for name in ["run", "User", "_run", "run_", "v2", "two words"] {
            assert!(!distinctive_symbol(name), "{name}");
        }
    }
}
