//! Delivery anchored to the file a tool is about to touch (pre-tool-use).
//!
//! Agents rarely look memory up by themselves; delivering the rule at the moment they
//! touch the file it cites works better (arXiv 2607.20972). This module only chooses and
//! renders; the hook (`hook::run`) owns the session lock, the event counter and the
//! injection records, exactly like for user-prompt-submit.
use std::collections::{BTreeMap, BTreeSet};

use crate::bench::fixture::{Item, Kind};

/// At most this many items per pre-tool-use event.
pub const MAX_ITEMS: usize = 3;
/// At most this many bytes for the whole envelope.
pub const MAX_BYTES: usize = 1500;
/// An item delivered in full in the last N events of the session is not repeated.
pub const DEDUP_WINDOW: u64 = 10;

/// The chosen items and the rendered envelope.
#[derive(Debug, Default, PartialEq)]
pub struct Cue {
    /// Full deliveries only; title reminders must not create injection rows.
    pub ids: Vec<String>,
    /// Laws sent as a title line: the hook keeps them out of the next window too.
    pub titles: Vec<String>,
    /// Rendered full and title line byte counts for each title delivery.
    pub title_bytes: Vec<(String, usize, usize)>,
    pub rendered: String,
}

fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Law => "law",
        Kind::Rule => "rule",
        Kind::Decision => "decision",
        Kind::Note => "note",
        Kind::Pitfall => "pitfall",
    }
}

fn kind_rank(kind: Kind) -> u8 {
    match kind {
        Kind::Law => 0,
        Kind::Pitfall => 1,
        Kind::Rule => 2,
        Kind::Decision => 3,
        Kind::Note => 4,
    }
}

/// A keyword that names a file (`guard.rs`, `src/hook.rs`).
fn file_like(word: &str) -> bool {
    !word.contains(char::is_whitespace)
        && (word.contains('/')
            || word.rsplit_once('.').is_some_and(|(_, ext)| {
                // `stem` may be empty: dotfiles like `.env` or `.gitignore` are files too.
                !ext.is_empty() && ext.chars().all(char::is_alphanumeric)
            }))
}

/// `path` ends with the whole component(s) of `suffix`.
pub(crate) fn ends_with_component(path: &str, suffix: &str) -> bool {
    let path = path.trim_start_matches("./").trim_start_matches('/');
    let suffix = suffix.trim_start_matches("./").trim_start_matches('/');
    !suffix.is_empty() && (path == suffix || path.ends_with(&format!("/{suffix}")))
}

/// The trigger of `item` that matches one of `paths`, if any.
fn anchor(item: &Item, paths: &[String]) -> Option<String> {
    for pattern in &item.triggers.paths {
        let hit = paths.iter().any(|p| match pattern.strip_suffix('*') {
            Some(prefix) => p.starts_with(prefix),
            None => p == pattern,
        });
        if hit {
            return Some(pattern.clone());
        }
    }
    item.triggers
        .keywords
        .iter()
        .find(|word| file_like(word) && paths.iter().any(|p| ends_with_component(p, word)))
        .cloned()
}

/// Same neutralization as the prompt hook: the text cannot close the wrapper or forge lines.
fn escape(text: &str) -> String {
    text.replace("<elo", "‹elo")
        .replace("</elo", "‹/elo")
        .chars()
        .map(|c| {
            if c.is_control() && c != '\n' {
                '\u{FFFD}'
            } else {
                c
            }
        })
        .collect::<String>()
        .replace('\n', "\n  ")
}

fn inline(text: &str) -> String {
    escape(text).replace('\n', " ").replace('"', "&quot;")
}

fn envelope(nonce: u64, event_id: &str, content: &str) -> String {
    let mut used = 0;
    loop {
        let out = format!(
            "<elo-{nonce:016x} event=\"{}\" budget=\"{MAX_BYTES}\" used=\"{used}\">\n{content}</elo-{nonce:016x}>\n",
            inline(event_id)
        );
        if out.len() == used {
            return out;
        }
        used = out.len();
    }
}

/// Chooses items anchored to `paths`, skipping `recent` ones (full or title), and
/// renders them. `items` must already be filtered to deliverable ones.
pub fn select(
    paths: &[String],
    items: &[Item],
    recent: &BTreeSet<String>,
    event_id: &str,
    nonce: u64,
    law_full: &BTreeMap<String, String>,
) -> Option<Cue> {
    if paths.is_empty() {
        return None;
    }
    let mut found: Vec<(&Item, String)> = items
        .iter()
        .filter(|item| !recent.contains(&item.id))
        .filter_map(|item| anchor(item, paths).map(|via| (item, via)))
        .collect();
    found.sort_by(|(a, _), (b, _)| {
        kind_rank(a.kind)
            .cmp(&kind_rank(b.kind))
            .then_with(|| b.importance.total_cmp(&a.importance))
            .then_with(|| a.id.cmp(&b.id))
    });
    let mut ids = Vec::new();
    let mut titles = Vec::new();
    let mut title_bytes = Vec::new();
    let mut content = String::new();
    let mut delivered = 0;
    // The cap counts delivered items: one too big to fit does not take a small one's place.
    for (item, via) in found {
        if delivered >= MAX_ITEMS {
            break;
        }
        let title = item.kind == Kind::Law
            && law_full.get(&item.id) == Some(&crate::bench::selector::law_version(item));
        // The text after the reason prefix: the title line for a repeated law, else the body.
        let shown = if title {
            crate::bench::selector::law_title(&item.title, &item.scope, &item.id)
        } else {
            escape(&item.body)
        };
        let line = format!(
            "[{} · {} · via file {}] {}: {}\n",
            kind_name(item.kind),
            inline(&item.scope),
            inline(&via),
            inline(&item.id),
            shown
        );
        let candidate = format!("{content}{line}");
        if envelope(nonce, event_id, &candidate).len() > MAX_BYTES {
            continue;
        }
        content = candidate;
        delivered += 1;
        if title {
            title_bytes.push((
                item.id.clone(),
                // The same line with the full escaped body in place of the title text.
                line.len() - shown.len() + escape(&item.body).len(),
                line.len(),
            ));
            titles.push(item.id.clone());
        } else {
            ids.push(item.id.clone());
        }
    }
    if delivered == 0 {
        return None;
    }
    Some(Cue {
        rendered: envelope(nonce, event_id, &content),
        ids,
        titles,
        title_bytes,
    })
}

/// The keyword that ties an item to a failed command or test instead of a word.
pub const ON_FAIL: &str = "on:fail";

/// The keyword that makes an item an intention: delivered in full once, then it expires.
pub const ON_ONCE: &str = "on:once";

/// Keywords that name an event, not a word of the prompt (`on:fail`, `on:once`,
/// `on:2026-12-10`).
/// Only the events ELO knows: an older `on:click` keeps matching the prompt as a word.
pub fn is_event_keyword(keyword: &str) -> bool {
    known_event_keyword(keyword)
}

/// The day an `on:YYYY-MM-DD` keyword names.
pub fn on_date(keyword: &str) -> Option<chrono::NaiveDate> {
    let rest = keyword.trim().to_lowercase();
    let rest = rest.strip_prefix("on:")?;
    chrono::NaiveDate::parse_from_str(rest, "%Y-%m-%d").ok()
}

/// Whether `keyword` is an event keyword ELO knows (`on:fail`, `on:once`, `on:YYYY-MM-DD`).
pub fn known_event_keyword(keyword: &str) -> bool {
    let k = keyword.trim();
    k.eq_ignore_ascii_case(ON_FAIL) || k.eq_ignore_ascii_case(ON_ONCE) || on_date(k).is_some()
}

/// Whether the item carries `on:once`.
pub fn once(item: &Item) -> bool {
    item.triggers
        .keywords
        .iter()
        .any(|k| k.trim().eq_ignore_ascii_case(ON_ONCE))
}

/// Whether an `on:YYYY-MM-DD` keyword of the item has come (on `today`, UTC).
pub fn due(item: &Item, today: chrono::NaiveDate) -> bool {
    item.triggers
        .keywords
        .iter()
        .filter_map(|k| on_date(k))
        .any(|day| day <= today)
}

/// Text that only a failed command or test prints.
const FAILURE_MARKERS: &[&str] = &[
    "test result: FAILED",
    "panicked at",
    "error[E",
    "error: could not compile",
    "npm ERR!",
    "Traceback (most recent call last)",
    "AssertionError",
    "Tests failed",
    "FAILED (",
    "BUILD FAILED",
    "--- FAIL:",
    "\nFAIL ",
    "\nFAIL\n",
    "\nFAIL\t",
];

/// Programs that build or test; only their output is read for failure markers.
const RUNNERS: &[&str] = &[
    "cargo",
    "unittest",
    "npm",
    "pnpm",
    "yarn",
    "npx",
    "bun",
    "deno",
    "pytest",
    "jest",
    "vitest",
    "go",
    "make",
    "tsc",
    "gradle",
    "gradlew",
    "mvn",
    "dotnet",
    "swift",
    "xcodebuild",
    "tox",
    "phpunit",
    "rspec",
    "mix",
    "flutter",
    "dart",
];

/// Whether the program a shell command runs (not its arguments) builds or tests:
/// `cargo test`, `/usr/bin/make`, `FOO=1 npm test`, `python -m pytest`; never `cat cargo`.
fn runs_a_runner(words: &[String]) -> bool {
    let mut rest = words.iter().map(String::as_str).peekable();
    // The wrapper being read, for the options that take a value: `sudo -u builder`,
    // `env -u VAR`, `nice -n 10` (but `sudo -n` takes none).
    let mut wrapper: Option<&str> = None;
    while let Some(&word) = rest.peek() {
        let base = word.rsplit('/').next().unwrap_or(word);
        if word.contains('=') && !word.starts_with('=') && !word.starts_with('-') {
            rest.next();
        } else if matches!(base, "time" | "env" | "sudo" | "exec" | "nice" | "command") {
            wrapper = Some(base);
            rest.next();
        } else if wrapper.is_some() && word.starts_with('-') {
            rest.next();
            // `command -v cargo` only looks the program up.
            if wrapper == Some("command") && matches!(word, "-v" | "-V") {
                return false;
            }
            // Long options carry their value after `=` or in the next word; a short
            // cluster takes one when its last letter does (`sudo -Eu builder`).
            let takes_value = if word.starts_with("--") {
                matches!(
                    (wrapper, word),
                    (
                        Some("sudo"),
                        "--user" | "--group" | "--close-from" | "--host" | "--prompt" | "--chdir"
                    ) | (Some("env"), "--unset" | "--chdir")
                        | (Some("nice"), "--adjustment")
                )
            } else {
                let last = word.chars().last().unwrap_or('-');
                word.len() > 1
                    && match wrapper {
                        Some("sudo") => matches!(last, 'u' | 'g' | 'C' | 'h' | 'p' | 'D'),
                        Some("env") => matches!(last, 'u' | 'C'),
                        Some("nice") => last == 'n',
                        Some("exec") => last == 'a',
                        _ => false,
                    }
            };
            if takes_value {
                rest.next();
            }
        } else {
            break;
        }
    }
    let Some(program) = rest.next() else {
        return false;
    };
    let name = program.rsplit('/').next().unwrap_or(program);
    // `bash -lc 'cargo test'`: with -c the first operand is the command string.
    if matches!(name, "sh" | "bash" | "zsh" | "dash") {
        // Options run until `--` or the first operand (a script, whose own arguments do
        // not count). -c may sit in a cluster (-lc, -ce); -o/+o/-O/+O take a value in
        // the same word (`-onoclobber`) or the next one (`-euo pipefail`).
        let mut has_c = false;
        while let Some(arg) = rest.next() {
            if matches!(arg, "--rcfile" | "--init-file") {
                rest.next();
            } else if arg == "--" {
                return has_c
                    && rest
                        .next()
                        .is_some_and(|inner| commands(inner).iter().any(|w| runs_a_runner(w)));
            } else if arg.starts_with("--") {
                continue;
            } else if (arg.starts_with('-') || arg.starts_with('+')) && arg.len() > 1 {
                let flags = &arg[1..];
                for (i, f) in flags.char_indices() {
                    if matches!(f, 'o' | 'O') {
                        if i + 1 == flags.len() {
                            rest.next();
                        }
                        break;
                    }
                    if f == 'c' && arg.starts_with('-') {
                        has_c = true;
                    }
                }
            } else {
                return has_c && commands(arg).iter().any(|w| runs_a_runner(w));
            }
        }
        return false;
    }
    if name.starts_with("python") {
        // `python3 -u -m pytest`, `-um pytest`, `-mpytest`: flags may come before -m;
        // -W and -X take a value; -c (code), `--`, `-` and a script end the options.
        while let Some(arg) = rest.next() {
            if arg == "--check-hash-based-pycs" {
                rest.next();
                continue;
            }
            if arg.starts_with("--") || !arg.starts_with('-') || arg == "-" {
                return false;
            }
            let flags = &arg[1..];
            for (i, f) in flags.char_indices() {
                let tail = &flags[i + f.len_utf8()..];
                match f {
                    'c' => return false,
                    'm' if tail.is_empty() => {
                        return rest.next().is_some_and(|m| RUNNERS.contains(&m));
                    }
                    'm' => return RUNNERS.contains(&tail),
                    'W' | 'X' => {
                        if tail.is_empty() {
                            rest.next();
                        }
                        break;
                    }
                    _ => {}
                }
            }
        }
        return false;
    }
    RUNNERS.contains(&name)
}

/// The simple commands of a shell line, as words: separators and spaces inside quotes
/// (or after a backslash) do not split, and the quotes go.
fn commands(line: &str) -> Vec<Vec<String>> {
    let mut all = Vec::new();
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut chars = line.chars();
    let end_word = |word: &mut String, words: &mut Vec<String>| {
        if !word.is_empty() {
            words.push(std::mem::take(word));
        }
    };
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            // Inside double quotes a backslash escapes only $ ` " and itself ("x\"; y");
            // before anything else it stays ("echo foo\; y" is one command).
            (Some('"'), '\\') => {
                if let Some(next) = chars.next() {
                    if !matches!(next, '"' | '\\' | '$' | '`') {
                        word.push('\\');
                    }
                    word.push(next);
                }
            }
            (Some(_), c) => word.push(c),
            (None, '\'' | '"') => quote = Some(c),
            (None, '\\') => {
                if let Some(next) = chars.next() {
                    word.push(next);
                }
            }
            (None, ';' | '&' | '|' | '(' | ')' | '\n') => {
                end_word(&mut word, &mut words);
                if !words.is_empty() {
                    all.push(std::mem::take(&mut words));
                }
            }
            (None, c) if c.is_whitespace() => end_word(&mut word, &mut words),
            (None, c) => word.push(c),
        }
    }
    end_word(&mut word, &mut words);
    if !words.is_empty() {
        all.push(words);
    }
    all
}

/// Whether a tool call failed: the agent reported the failure; else the shell's exit code
/// when the response carries one; else a build or test command (never one that only reads
/// text, such as `cat` or `rg`) printed what only a failure prints.
pub fn failed(
    tool_name: &str,
    failure_event: bool,
    response: Option<&serde_json::Value>,
    command: &str,
) -> bool {
    // Only commands: a Read or Edit error is no failed build or test.
    if !matches!(tool_name, "Bash" | "run_shell_command" | "shell") {
        return false;
    }
    if failure_event {
        return true;
    }
    let code = response.and_then(|r| {
        ["exit_code", "exitCode", "returncode"]
            .iter()
            .find_map(|k| r.get(*k).and_then(serde_json::Value::as_i64))
    });
    if let Some(code) = code {
        return code != 0;
    }
    if !commands(command).iter().any(|words| runs_a_runner(words)) {
        return false;
    }
    // The raw text, lines kept: some marks only count at the start of a line ("FAIL src/a").
    fn walk(value: &serde_json::Value, out: &mut String) {
        match value {
            serde_json::Value::String(text) => {
                out.push('\n');
                out.push_str(&text.replace("\r\n", "\n"));
            }
            serde_json::Value::Array(values) => values.iter().for_each(|v| walk(v, out)),
            // Claude Code sends the diff of the files a command edited beside its output.
            serde_json::Value::Object(map) => map
                .iter()
                .filter(|(key, _)| *key != "bashEditDiff")
                .for_each(|(_, v)| walk(v, out)),
            _ => {}
        }
    }
    let mut text = String::new();
    if let Some(response) = response {
        walk(response, &mut text);
    }
    text.push('\n');
    // A passing Rust run may print the panic of a test that expected it: then the Rust marks
    // say nothing, but the marks of other tools (jest, npm, Python...) still count.
    let rust_ok = text.contains("test result: ok") && !text.contains("test result: FAILED");
    FAILURE_MARKERS
        .iter()
        .filter(|m| !(rust_ok && matches!(**m, "panicked at" | "error[E")))
        .any(|m| text.contains(m))
}

/// Items tied to `on:fail` that this session has not received yet, most important first.
pub fn on_failure(
    items: &[Item],
    served: &BTreeSet<String>,
    event_id: &str,
    nonce: u64,
) -> Option<Cue> {
    let mut found: Vec<&Item> = items
        .iter()
        .filter(|item| !served.contains(&item.id))
        .filter(|item| {
            item.triggers
                .keywords
                .iter()
                .any(|k| k.trim().eq_ignore_ascii_case(ON_FAIL))
        })
        .collect();
    found.sort_by(|a, b| {
        kind_rank(a.kind)
            .cmp(&kind_rank(b.kind))
            .then_with(|| b.importance.total_cmp(&a.importance))
            .then_with(|| a.id.cmp(&b.id))
    });
    let mut ids = Vec::new();
    let mut content = String::new();
    for item in found {
        if ids.len() >= MAX_ITEMS {
            break;
        }
        let line = format!(
            "[{} · {} · on failure] {}: {}\n",
            kind_name(item.kind),
            inline(&item.scope),
            inline(&item.id),
            escape(&item.body)
        );
        let candidate = format!("{content}{line}");
        if envelope(nonce, event_id, &candidate).len() > MAX_BYTES {
            continue;
        }
        content = candidate;
        ids.push(item.id.clone());
    }
    (!ids.is_empty()).then(|| Cue {
        rendered: envelope(nonce, event_id, &content),
        ids,
        ..Cue::default()
    })
}

#[cfg(test)]
mod tests {
    use super::{ends_with_component, failed, file_like};

    #[test]
    fn failures_are_told_by_the_event_or_by_what_only_a_failure_prints() {
        let out = |text: &str| serde_json::json!({ "stdout": text });
        assert!(failed("Bash", true, None, ""));
        assert!(!failed("Read", true, None, ""));
        assert!(failed(
            "Bash",
            false,
            Some(&out("FAILED (failures=1)")),
            "python3 -m unittest"
        ));
        let failing = out("test result: FAILED. 3 passed; 1 failed");
        assert!(failed("Bash", false, Some(&failing), "cargo test"));
        let panic = out("thread 'main' panicked at src/lib.rs:3");
        assert!(failed("Bash", false, Some(&panic), "cd x && cargo run"));
        let passing = out("test result: ok. 3 passed; 0 failed");
        assert!(!failed("Bash", false, Some(&passing), "cargo test"));
        let expected = out("thread 't' panicked at x\ntest result: ok. 3 passed; 0 failed");
        assert!(!failed("Bash", false, Some(&expected), "cargo test"));
        assert!(failed(
            "Bash",
            false,
            Some(&out("--- FAIL: TestX")),
            "go test ./..."
        ));
        assert!(!failed(
            "Bash",
            false,
            Some(&out("summary: 0 FAIL here")),
            "make"
        ));
        assert!(failed(
            "Bash",
            false,
            Some(&out("ok\nFAIL src/a.test.js")),
            "npm test"
        ));
        // The diff of the files a command edited is not what it printed, wherever it comes.
        let diff = serde_json::json!({ "files": [{ "lines": ["+test result: FAILED"] }] });
        let ok = "test result: ok. 8 passed; 0 failed";
        for response in [
            serde_json::json!({ "stdout": ok, "stderr": "", "bashEditDiff": diff }),
            serde_json::json!({ "output": ok, "bashEditDiff": diff }),
            serde_json::json!({ "result": { "stdout": ok }, "bashEditDiff": diff }),
        ] {
            assert!(!failed("Bash", false, Some(&response), "cargo test"));
        }
        // The same text under any other name still counts, and so does a real failure
        // printed beside a diff.
        for response in [
            serde_json::json!({ "stdout": ok, "other": diff }),
            serde_json::json!({ "stdout": "test result: FAILED", "bashEditDiff": diff }),
            serde_json::json!({ "stdout": null, "stderr": null, "output": "test result: FAILED" }),
            serde_json::json!({ "stdout": "", "error": { "message": "npm ERR! code 1" } }),
        ] {
            assert!(failed("Bash", false, Some(&response), "cargo test"));
        }
        // Reading text that mentions a failure is not a failure.
        assert!(!failed("Read", false, Some(&failing), ""));
        assert!(!failed("Bash", false, Some(&failing), "cat notes.md"));
        assert!(!failed("Bash", false, Some(&failing), "cat cargo"));
        assert!(!failed(
            "Bash",
            false,
            Some(&failing),
            "echo 'x; cargo test result: FAILED'"
        ));
        assert!(failed(
            "Bash",
            false,
            Some(&failing),
            "env RUST_LOG=1 cargo test"
        ));
        assert!(failed(
            "Bash",
            false,
            Some(&failing),
            "sudo -u builder cargo test"
        ));
        assert!(failed("Bash", false, Some(&failing), "sudo -n cargo test"));
        assert!(failed(
            "Bash",
            false,
            Some(&failing),
            "/usr/bin/env npm test"
        ));
        assert!(failed(
            "Bash",
            false,
            Some(&failing),
            "bash -lc 'cargo test'"
        ));
        assert!(!failed(
            "Bash",
            false,
            Some(&failing),
            "bash -lc 'cat cargo'"
        ));
        assert!(failed(
            "Bash",
            false,
            Some(&failing),
            "env -u FOO cargo test"
        ));
        assert!(!failed(
            "Bash",
            false,
            Some(&failing),
            r#"echo "x\"; cargo test result: FAILED""#
        ));
        assert!(!failed(
            "Bash",
            false,
            Some(&out("summary: 0 FAIL\titems")),
            "make"
        ));
        let mixed = out("test result: ok. 3 passed\nFAIL src/a.test.js");
        assert!(failed(
            "Bash",
            false,
            Some(&mixed),
            "cargo test && npm test"
        ));
        assert!(failed("Bash", false, Some(&failing), "/usr/bin/make test"));
        // Commands that run a build or test, through shells, interpreters and wrappers.
        for runs in [
            "python3 -u -m pytest",
            "python3 -W error -X dev -m pytest",
            "python3 -mpytest",
            "python3 -um pytest",
            "bash -ce 'cargo test'",
            "bash -o pipefail -c 'cargo test'",
            "bash -euo pipefail -c 'cargo test'",
            "bash -c -- 'cargo test'",
            "bash -c -e 'cargo test'",
            "bash --rcfile /tmp/rc -ic 'cargo test'",
            "sh +x -c 'make'",
            "sudo --user builder cargo test",
            "sudo -Eu builder cargo test",
            "sudo -D /app cargo test",
            "env --unset FOO cargo test",
        ] {
            assert!(failed("Bash", false, Some(&failing), runs), "{runs}");
        }
        // And those that only look like it.
        for not_run in [
            "bash script.sh -c 'cargo test'",
            "bash -onoclobber script.sh",
            r#"bash -c "echo foo\; cargo test""#,
            "python -- -m pytest",
            "python '-cprint(1)' -m pytest",
            r#"python3 -c"import sys" -m pytest"#,
            "command -v cargo",
        ] {
            assert!(!failed("Bash", false, Some(&failing), not_run), "{not_run}");
        }
        assert!(failed(
            "Bash",
            false,
            Some(&out("ok\r\nFAIL\r\n")),
            "go test ./..."
        ));
        assert!(failed(
            "Bash",
            false,
            Some(&failing),
            "python3 -m pytest -q"
        ));
        assert!(failed(
            "Bash",
            false,
            Some(&failing),
            "cd x && RUST_LOG=1 cargo test"
        ));
        assert!(!failed(
            "Bash",
            false,
            Some(&failing),
            "rg 'test result: FAILED' src"
        ));
        // An exit code decides when the response carries one.
        let zero = serde_json::json!({ "stdout": "test result: FAILED", "exit_code": 0 });
        assert!(!failed("Bash", false, Some(&zero), "cargo test"));
        let one = serde_json::json!({ "stdout": "", "exit_code": 1 });
        assert!(failed("Bash", false, Some(&one), "ls"));
    }

    #[test]
    fn dotfiles_and_dot_slash_paths() {
        assert!(file_like(".env") && file_like(".gitignore") && file_like("guard.rs"));
        assert!(!file_like("travas") && !file_like("a b.rs"));
        assert!(ends_with_component("./src/guard.rs", "guard.rs"));
        assert!(ends_with_component("guard.rs", "./guard.rs"));
        assert!(!ends_with_component("src/myguard.rs", "guard.rs"));
    }
}
