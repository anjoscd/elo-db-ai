//! Agent hooks record context under `.elo/shadow/` in both shadow and live modes.
//! Live mode also returns the rendered prompt context after all writes succeed.
//! The CLI keeps errors and panics from breaking the agent session.
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::{SecondsFormat, Utc};
use serde::Deserialize;

use crate::bench::elo_selector::E1;
use crate::bench::fixture::{Event, Item, Status};
use crate::bench::selector::{render, Selector, SessionState};
use crate::config::Config;
use crate::discover::{discover, to_toml};
use crate::live::{live_fixture, load_items};
use crate::stats::Mode;
use crate::store::{Store, DATA_DIR};

#[derive(Debug, Deserialize)]
struct HookInput {
    session_id: String,
    #[serde(default)]
    source: Option<String>,
    cwd: String,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    tool_input: Option<serde_json::Value>,
    #[serde(default)]
    tool_name: String,
    #[serde(default)]
    tool_response: Option<serde_json::Value>,
    #[serde(default)]
    defer_prompt: bool,
    #[serde(default)]
    suppress_pre_context: bool,
    #[serde(default)]
    transcript_path: Option<String>,
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct Session {
    seq: u64,
    state: SessionState,
    #[serde(default)]
    shown_work_project: Option<String>,
    #[serde(default)]
    pending_context: Option<String>,
    /// Intentions inside `pending_context`: they expire when it is delivered.
    #[serde(default)]
    pending_fulfilled: Vec<String>,
    /// event_seq of the last real prompt: its deliveries are scored against the answer.
    #[serde(default)]
    last_prompt_seq: u64,
    /// Ranking usage evidence and when it was read: the aggregate is reused for
    /// `RANKING_CACHE_SECS`, since its 30-day windows move slowly.
    #[serde(default)]
    /// `None` inside means the tables were unavailable: that read is also reused.
    ranking_evidence: Option<(i64, Option<crate::ranking::Evidence>)>,
}

/// How long a session reuses the ranking usage evidence.
const RANKING_CACHE_SECS: i64 = 600;

/// Bytes read from the end of the transcript: enough for the last answer, cheap on the hook.
const TRANSCRIPT_TAIL: u64 = 512 * 1024;

/// Visible text of the last answer (Claude Code transcript JSONL): assistant `text` blocks
/// after the previous user prompt. Thinking and tool calls are not the answer. Any error
/// gives an empty string; a transcript in another format simply yields nothing.
fn last_answer(path: &Path) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = fs::File::open(path) else {
        return String::new();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(TRANSCRIPT_TAIL);
    let mut bytes = Vec::new();
    if file.seek(SeekFrom::Start(start)).is_err() || file.read_to_end(&mut bytes).is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<&str> = text.lines().collect();
    if start > 0 && !lines.is_empty() {
        lines.remove(0); // first line may be cut in the middle
    }
    let mut parts: Vec<String> = Vec::new();
    let mut seen_answer = false;
    let mut skipped_new_prompt = false;
    for line in lines.iter().rev() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let content = value.pointer("/message/content");
        match value.get("type").and_then(serde_json::Value::as_str) {
            Some("assistant") => {
                seen_answer = true;
                // Walking backwards: blocks of one message are taken last to first too.
                if let Some(t) = content.and_then(serde_json::Value::as_str) {
                    parts.push(t.to_string());
                }
                for block in content
                    .and_then(serde_json::Value::as_array)
                    .into_iter()
                    .flatten()
                    .rev()
                {
                    if block.get("type").and_then(serde_json::Value::as_str) == Some("text") {
                        if let Some(t) = block.get("text").and_then(serde_json::Value::as_str) {
                            parts.push(t.to_string());
                        }
                    }
                }
            }
            Some("user") => {
                let is_prompt = content.is_some_and(|c| {
                    c.is_string()
                        || c.as_array().is_some_and(|a| {
                            a.iter().any(|b| {
                                b.get("type").and_then(serde_json::Value::as_str) == Some("text")
                            })
                        })
                });
                // The new prompt may already be written (no answer after it yet): skip it.
                // Any other prompt ends the answer, even one with no visible text, so an
                // older turn is never taken for the last one.
                if is_prompt {
                    if seen_answer || skipped_new_prompt {
                        break;
                    }
                    skipped_new_prompt = true;
                }
            }
            _ => {}
        }
    }
    parts.reverse();
    parts.join("\n")
}

/// Local heuristic: checks lines and their concatenation before the cut.
/// Does not guarantee detecting secrets without a marker, short ones, or with inner separators.
fn has_secret(prompt: &str) -> bool {
    let lower = prompt.to_ascii_lowercase();
    let assignment = [
        "token",
        "senha",
        "password",
        "passwd",
        "secret",
        "api_key",
        "apikey",
        "authorization",
    ]
    .iter()
    .any(|key| {
        lower.match_indices(key).any(|(start, _)| {
            let suffix = lower[start + key.len()..].trim_start();
            // Also accepts quoted keys in JSON/YAML.
            let suffix = suffix.trim_start_matches(['\"', '\'']).trim_start();
            suffix.starts_with([':', '='])
        })
    });
    let prefix = [
        "bearer ",
        "sk-",
        "sk_",
        "rk_",
        "pk_live",
        "akia",
        "asia",
        "xox",
        "ghp_",
        "gho_",
        "github_pat_",
        "eyj",
        "aiza",
    ]
    .iter()
    .any(|marker| lower.contains(marker));
    let private_key = lower
        .split("begin")
        .skip(1)
        .any(|tail| tail.contains("private key"));
    let postgres = lower.split("postgres://").skip(1).any(|tail| {
        let authority = tail.split(['/', '?', '#']).next().unwrap_or_default();
        authority.rsplit_once('@').is_some_and(|(userinfo, _)| {
            userinfo
                .split_once(':')
                .is_some_and(|(_, password)| !password.is_empty())
        })
    });
    let encoded = prompt
        .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '-' | '_')))
        .any(|part| {
            let hex = part.bytes().all(|b| b.is_ascii_hexdigit());
            let uuid = part.len() == 36
                && part.bytes().enumerate().all(|(i, b)| {
                    if matches!(i, 8 | 13 | 18 | 23) {
                        b == b'-'
                    } else {
                        b.is_ascii_hexdigit()
                    }
                });
            part.len() >= 32
                && !hex
                && !uuid
                && part.bytes().any(|b| b.is_ascii_uppercase())
                && part.bytes().any(|b| b.is_ascii_lowercase())
                && part.bytes().any(|b| b.is_ascii_digit())
        });
    assignment || prefix || private_key || postgres || encoded
}

fn logged_prompt(prompt: &str) -> String {
    let joined: String = prompt.lines().map(str::trim).collect();
    if prompt.lines().any(has_secret) || has_secret(&joined) {
        return "[secret removed]".into();
    }
    let mut end = prompt.len().min(4000);
    while !prompt.is_char_boundary(end) {
        end -= 1;
    }
    prompt[..end].to_owned()
}

/// Only active, unexpired items that nobody replaced may be delivered (SPEC §6.1).
pub fn deliverable(item: &Item, now: chrono::DateTime<Utc>) -> bool {
    item.status == Status::Active
        && item.superseded_by.is_none()
        && item
            .expires_at
            .as_deref()
            .is_none_or(|exp| chrono::DateTime::parse_from_rfc3339(exp).is_ok_and(|exp| exp > now))
}

/// Nearest ancestor of `cwd` that holds a `.elo/elo.db` file.
pub fn find_root(cwd: &Path) -> Option<PathBuf> {
    cwd.ancestors()
        .find(|a| a.join(DATA_DIR).join("elo.db").is_file())
        .map(Path::to_path_buf)
}

pub(crate) fn safe_id(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// `elo.toml` when present, otherwise the projects discovered right now (zero config).
pub(crate) fn config_for(
    root: &Path,
    found: &crate::discover::Discovery,
) -> Result<Config, String> {
    if root.join("elo.toml").is_file() {
        return Config::load(root).map_err(|e| e.to_string());
    }
    let text = format!(
        "[workspace]\nbudget_bytes = 9000\n{}",
        to_toml(&found.projects)
    );
    Config::parse(&text, root).map_err(|e| e.to_string())
}

/// Lexical `.`/`..` resolution, for paths that do not exist yet.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Workspace-relative path (relative inputs are resolved against `base`), with worktree
/// copies mapped onto their main project. Paths outside the workspace give `.`.
pub(crate) fn relative(
    root: &Path,
    base: &Path,
    path: &Path,
    worktrees: &[(String, PathBuf)],
) -> String {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    };
    let canon_root = fs::canonicalize(root).unwrap_or_else(|_| lexical(root));
    let canon = fs::canonicalize(&absolute).unwrap_or_else(|_| lexical(&absolute));
    let rel = canon
        .strip_prefix(&canon_root)
        .map(Path::to_path_buf)
        .or_else(|_| {
            lexical(&absolute)
                .strip_prefix(lexical(root))
                .map(Path::to_path_buf)
        });
    let Ok(rel) = rel else {
        return ".".into();
    };
    let mut rel = rel.to_string_lossy().replace('\\', "/");
    for (wt, main) in worktrees {
        let wt = wt.trim_end_matches('/');
        if rel == wt || rel.starts_with(&format!("{wt}/")) {
            if let Ok(main_rel) = main.strip_prefix(&canon_root) {
                let main_rel = main_rel.to_string_lossy().replace('\\', "/");
                rel = format!("{main_rel}{}", &rel[wt.len()..]);
            }
            break;
        }
    }
    if rel.is_empty() {
        ".".into()
    } else {
        rel
    }
}

/// Project discovery cached in `.elo/discovery.json` for ten minutes, so a hook event
/// never walks the workspace more than once and usually not at all.
fn discovery(root: &Path) -> crate::discover::Discovery {
    #[derive(serde::Serialize, serde::Deserialize)]
    struct Cached {
        at: i64,
        projects: Vec<(String, String)>,
        worktrees: Vec<(String, PathBuf)>,
    }
    let file = root.join(DATA_DIR).join("discovery.json");
    let now = Utc::now().timestamp();
    if let Some(c) = fs::read_to_string(&file)
        .ok()
        .and_then(|t| serde_json::from_str::<Cached>(&t).ok())
        .filter(|c| now - c.at < 600)
    {
        return crate::discover::Discovery {
            projects: c
                .projects
                .into_iter()
                .map(|(name, root)| crate::discover::Discovered { name, root })
                .collect(),
            worktrees: c.worktrees,
            ..Default::default()
        };
    }
    let found = discover(root);
    let cached = Cached {
        at: now,
        projects: found
            .projects
            .iter()
            .map(|p| (p.name.clone(), p.root.clone()))
            .collect(),
        worktrees: found.worktrees.clone(),
    };
    if let Ok(text) = serde_json::to_string(&cached) {
        let _ = atomic_write(&file, &text);
    }
    found
}

/// Write to a temporary sibling, then rename: readers never see a half-written file.
fn atomic_write(path: &Path, text: &str) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    fs::write(&tmp, text)?;
    fs::rename(&tmp, path)
}

/// Holds an exclusive advisory lock on `path` until dropped.
fn lock(path: &Path) -> std::io::Result<fs::File> {
    let f = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    f.lock()?;
    Ok(f)
}

fn log_error(root: &Path, message: &str) {
    let dir = root.join(DATA_DIR).join("shadow");
    if fs::create_dir_all(&dir).is_ok() {
        if let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("errors.log"))
        {
            let _ = writeln!(f, "{} {message}", Utc::now().to_rfc3339());
        }
    }
}

/// Prompts that come from the agent runtime (subagent messages, system reminders,
/// notifications, etc.) carry many unrelated keywords and must not trigger rules.
pub fn is_automatic_prompt(prompt: &str) -> bool {
    let trimmed = prompt.trim_start();
    [
        "<agent-message",
        "<task-notification",
        "<system-reminder",
        "[SYSTEM NOTIFICATION",
        "Another Claude session sent a message",
        "<local-command",
        "<command-name",
    ]
    .iter()
    .any(|marker| trimmed.starts_with(marker))
}

/// Runs one hook event in shadow mode. Returns Ok(()) even when ELO is not set up here.
pub fn shadow(event_name: &str, stdin: &str) -> Result<(), String> {
    prepare_for(event_name, stdin, false).map(|_| ())
}

/// Returns context only after the complete hook succeeds; errors remain silent.
/// An intention (`on:once`) delivered in full has done its job: it expires now. Laws and
/// rules never carry it (`elo add` refuses), and are never touched here.
fn intentions(items: &[crate::bench::fixture::Item], delivered: &[String]) -> Vec<String> {
    use crate::bench::fixture::Kind;
    items
        .iter()
        .filter(|i| {
            delivered.contains(&i.id)
                && crate::cue::once(i)
                && !matches!(i.kind, Kind::Law | Kind::Rule)
        })
        .map(|i| i.id.clone())
        .collect()
}

/// Expires the intentions delivered in full, all or none, once the session is saved.
fn fulfil_once(root: &Path, ids: &[String]) -> Result<(), String> {
    if ids.is_empty() {
        return Ok(());
    }
    let Some(store) = open_for_hook(root)? else {
        return Ok(());
    };
    let now = crate::store::now_seconds();
    let tx = store
        .conn
        .unchecked_transaction()
        .map_err(|e| e.to_string())?;
    for id in ids {
        tx.execute(
            "UPDATE items SET expires_at = ?1 WHERE id = ?2 AND status = 'active'",
            rusqlite::params![now, id],
        )
        .map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())
}

pub fn prepare(event_name: &str, stdin: &str) -> Result<Option<String>, String> {
    prepare_for(event_name, stdin, true)
}

/// `delivers`: whether the agent will read the context. Only then do intentions (`on:once`)
/// expire: shadow mode and events whose output is dropped never fulfil them.
pub fn prepare_for(
    event_name: &str,
    stdin: &str,
    delivers: bool,
) -> Result<Option<String>, String> {
    let input: HookInput = match serde_json::from_str(stdin) {
        Ok(input) => input,
        Err(e) => {
            if let Some(root) = std::env::current_dir().ok().as_deref().and_then(find_root) {
                // Event and masked shape only (letters and digits become 'x'): never the content.
                let shape: String = stdin
                    .chars()
                    .take(24)
                    .map(|c| if c.is_alphanumeric() { 'x' } else { c })
                    .collect();
                log_error(
                    &root,
                    &format!(
                        "bad hook input ({event_name}, {} bytes, shape {shape:?}): {e}",
                        stdin.len()
                    ),
                );
            }
            return Err(format!("bad hook input: {e}"));
        }
    };
    let cwd = PathBuf::from(&input.cwd);
    let Some(root) = find_root(&cwd) else {
        return Ok(None);
    };
    let result = run(&root, event_name, &input, delivers);
    if let Err(e) = &result {
        log_error(&root, e);
    }
    Ok(result.ok().flatten())
}

fn run(
    root: &Path,
    event_name: &str,
    input: &HookInput,
    delivers: bool,
) -> Result<Option<String>, String> {
    let sessions = root.join(DATA_DIR).join("sessions");
    fs::create_dir_all(&sessions).map_err(|e| e.to_string())?;
    let session_file = sessions.join(format!("{}.json", safe_id(&input.session_id)));
    // One event at a time per session: read-modify-write of the session file is locked.
    let _guard = lock(&session_file.with_extension("lock")).map_err(|e| e.to_string())?;
    let cwd_path = PathBuf::from(&input.cwd);
    let mut session: Session = fs::read_to_string(&session_file)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    session.seq += 1;

    let mut touches = if matches!(event_name, "post-tool-use" | "pre-tool-use") {
        crate::usage::extract(
            root,
            &cwd_path,
            &input.tool_name,
            input
                .tool_input
                .as_ref()
                .unwrap_or(&serde_json::Value::Null),
        )
    } else {
        crate::usage::Touches::default()
    };
    let file_path = input
        .tool_input
        .as_ref()
        .and_then(|t| t.get("file_path").and_then(|p| p.as_str()));
    if event_name == "pre-tool-use" && touches.paths.is_empty() && file_path.is_none() {
        let text = serde_json::to_string(&session).map_err(|e| e.to_string())?;
        atomic_write(&session_file, &text).map_err(|e| e.to_string())?;
        return Ok(None);
    }
    let found = discovery(root);
    for path in &mut touches.paths {
        *path = relative(root, root, Path::new(path), &found.worktrees);
    }
    if event_name == "post-tool-use" {
        if matches!(
            input.tool_name.as_str(),
            "Edit" | "Write" | "MultiEdit" | "NotebookEdit"
        ) {
            if let Some(path) = input.tool_input.as_ref().and_then(|tool| {
                // A null or missing file_path falls back to notebook_path.
                tool.get("file_path")
                    .and_then(serde_json::Value::as_str)
                    .or_else(|| {
                        tool.get("notebook_path")
                            .and_then(serde_json::Value::as_str)
                    })
            }) {
                crate::events::sync_changed_file(root, &cwd_path, Path::new(path));
            }
        }
        // Automatic evidence must never prevent the hook from completing.
        let _ = crate::usage::record(
            root,
            &input.session_id,
            session.seq,
            crate::usage::DEFAULT_WINDOW,
            &touches,
        );
        // Opening a pointer is usage evidence for that item.
        let opened = crate::usage::opened_ids(
            &input.tool_name,
            input
                .tool_input
                .as_ref()
                .unwrap_or(&serde_json::Value::Null),
        );
        if !opened.is_empty() {
            let shown = crate::usage::response_text(input.tool_response.as_ref());
            let _ =
                crate::usage::record_opens(root, &input.session_id, session.seq, &opened, &shown);
        }
    }
    // The event keeps its old meaning: only the file the tool names (file_path).
    // The full list of touched paths serves only the automatic usefulness signal above.
    let touched: Vec<String> = file_path
        .map(|p| vec![relative(root, &cwd_path, Path::new(p), &found.worktrees)])
        .unwrap_or_default();

    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
    let automatic = event_name == "user-prompt-submit"
        && input.prompt.as_deref().is_some_and(is_automatic_prompt);
    if event_name == "user-prompt-submit" && !automatic {
        // Laws and decisions rarely name a file: the answer to the previous prompt is the
        // evidence. Automatic evidence must never prevent the hook from completing.
        if let (Some(path), true) = (&input.transcript_path, session.last_prompt_seq > 0) {
            let answer = last_answer(Path::new(path));
            let window = session.seq.saturating_sub(session.last_prompt_seq);
            let _ = crate::usage::record_response(
                root,
                &input.session_id,
                session.seq,
                window,
                &answer,
            );
        }
        session.last_prompt_seq = session.seq;
    }
    let mut ev: Event = serde_json::from_value(serde_json::json!({
        "id": format!("{}:{}", input.session_id, session.seq),
        "event_type": event_name,
        "source": input.source,
        "session_id": input.session_id,
        "family": "live",
        "event_seq": session.seq,
        "cwd": relative(root, &cwd_path, &cwd_path, &found.worktrees),
        "prompt": input.prompt,
        "tool_paths": if touched.is_empty() { serde_json::Value::Null } else { serde_json::json!(touched) },
        "now": now,
        "allowed_scopes": [], "required": [], "forbidden": []
    }))
    .map_err(|e| e.to_string())?;
    if automatic {
        ev.prompt = None;
    }
    let keep_state = if event_name == "session-start" {
        config_for(root, &found)?.hook.keep_state_on_resume
    } else {
        true
    };
    session.state.begin_event_with_resume(&ev, keep_state);

    // Intentions delivered in full by this event: they expire once the session is saved.
    let mut fulfilled: Vec<String> = Vec::new();
    let mut output = if event_name == "post-tool-use" {
        // The deferred context and its intentions leave the queue only when the agent reads it.
        if delivers {
            fulfilled.append(&mut session.pending_fulfilled);
            session.pending_context.take()
        } else {
            None
        }
    } else {
        None
    };
    // A failed command or test brings the items tied to `on:fail`, once per session.
    if matches!(event_name, "post-tool-use" | "post-tool-use-failure")
        && crate::cue::failed(
            &input.tool_name,
            event_name == "post-tool-use-failure",
            input.tool_response.as_ref(),
            input
                .tool_input
                .as_ref()
                .and_then(|t| t.get("command"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or(""),
        )
    {
        if let Some(mut store) = open_for_hook(root)? {
            let mut items = load_items(&store).map_err(|e| e.to_string())?;
            items.retain(|item| deliverable(item, Utc::now()));
            // Only global items and those of the project the agent works in.
            let config = config_for(root, &found)?;
            let project = crate::bench::elo_selector::primary_project(&config.projects, &ev.cwd);
            items.retain(|item| {
                item.scope == "global"
                    || item
                        .scope
                        .strip_prefix("project:")
                        .is_some_and(|name| project.as_deref() == Some(name))
            });
            let seq = i64::try_from(session.seq).unwrap_or(i64::MAX);
            let nonce = u64::from_le_bytes(
                crate::store::now_seconds()
                    .wrapping_mul(0x9e37_79b9)
                    .wrapping_add(seq)
                    .to_le_bytes(),
            );
            if let Some(cue) = crate::cue::on_failure(&items, &session.state.served, &ev.id, nonce)
            {
                let ids: Vec<(&str, Mode)> =
                    cue.ids.iter().map(|i| (i.as_str(), Mode::Full)).collect();
                store
                    .record_injection_via(
                        &input.session_id,
                        seq,
                        cue.rendered.len() as u64,
                        &ids,
                        &[],
                    )
                    .map_err(|e| e.to_string())?;
                fulfilled.extend(intentions(&items, &cue.ids));
                for item in items.iter().filter(|i| cue.ids.contains(&i.id)) {
                    session.state.served.insert(item.id.clone());
                    if item.kind == crate::bench::fixture::Kind::Law {
                        session
                            .state
                            .law_full
                            .insert(item.id.clone(), crate::bench::selector::law_version(item));
                    }
                }
                output = Some(match output {
                    Some(context) => format!("{context}\n{}", cue.rendered),
                    None => cue.rendered,
                });
            }
        }
    }
    if event_name == "session-start"
        || (event_name == "user-prompt-submit" && !input.defer_prompt)
        || (event_name == "post-tool-use" && input.defer_prompt)
    {
        if let Some((project, block)) = crate::work::session_start_project_block(root, &cwd_path) {
            if event_name == "session-start"
                || session.shown_work_project.as_ref() != Some(&project)
            {
                output = Some(match output {
                    Some(context) => format!("{block}\n{context}"),
                    None => block,
                });
                session.shown_work_project = Some(project);
            }
        }
    }
    if event_name == "session-start" {
        if let (Ok(config), Some(store)) =
            (config_for(root, &found), open_for_hook(root).ok().flatten())
        {
            if config.maintain.auto_invite {
                let now = crate::store::now_seconds();
                if let Some(line) = crate::maintain::maybe_invite(&store, now).ok().flatten() {
                    output = Some(match output {
                        Some(block) => format!("{block}\n{line}"),
                        None => line,
                    });
                }
            }
        }
    }
    if event_name == "pre-tool-use" && !input.suppress_pre_context && !touches.paths.is_empty() {
        // Deliver the rules that cite the file the tool is about to touch (arXiv 2607.20972).
        if let Some(mut store) = open_for_hook(root)? {
            let mut items = load_items(&store).map_err(|e| e.to_string())?;
            items.retain(|item| deliverable(item, Utc::now()));
            let seq = i64::try_from(session.seq).unwrap_or(i64::MAX);
            let config = config_for(root, &found)?;
            let mut recent = recently_delivered(&store, &input.session_id, seq)?;
            // Title lines are not injection rows: their window lives in the session state. It
            // only holds while titles are on and the law is still the version delivered in full.
            if config.hook.law_titles_on_repeat {
                recent.extend(
                    session
                        .state
                        .law_titled
                        .iter()
                        .filter(|(_, at)| {
                            session.seq.saturating_sub(**at) < crate::cue::DEDUP_WINDOW
                        })
                        .filter(|(id, _)| {
                            items.iter().any(|item| {
                                &item.id == *id
                                    && session.state.law_full.get(*id)
                                        == Some(&crate::bench::selector::law_version(item))
                            })
                        })
                        .map(|(id, _)| id.clone()),
                );
            }
            // A law that changed since its full delivery is never held back by the window,
            // whichever record (injection row or title) put it there.
            recent.retain(|id| {
                !items.iter().any(|item| {
                    &item.id == id
                        && item.kind == crate::bench::fixture::Kind::Law
                        && session
                            .state
                            .law_full
                            .get(id)
                            .is_some_and(|v| v != &crate::bench::selector::law_version(item))
                })
            });
            let nonce = u64::from_le_bytes(
                crate::store::now_seconds()
                    .wrapping_mul(0x9e37_79b9)
                    .wrapping_add(seq)
                    .to_le_bytes(),
            );
            let empty = Default::default();
            let law_full = if config.hook.law_titles_on_repeat {
                &session.state.law_full
            } else {
                &empty
            };
            if let Some(cue) =
                crate::cue::select(&touches.paths, &items, &recent, &ev.id, nonce, law_full)
            {
                let ids: Vec<(&str, Mode)> =
                    cue.ids.iter().map(|i| (i.as_str(), Mode::Full)).collect();
                store
                    .record_injection_via(
                        &input.session_id,
                        seq,
                        cue.rendered.len() as u64,
                        &ids,
                        &cue.ids,
                    )
                    .map_err(|e| e.to_string())?;
                for item in items.iter().filter(|i| {
                    cue.ids.contains(&i.id) && i.kind == crate::bench::fixture::Kind::Law
                }) {
                    session.state.served.insert(item.id.clone());
                    session
                        .state
                        .law_full
                        .insert(item.id.clone(), crate::bench::selector::law_version(item));
                }
                fulfilled.extend(intentions(&items, &cue.ids));
                let _ = store.record_law_titles(&input.session_id, seq, &cue.title_bytes);
                for id in &cue.titles {
                    session.state.law_titled.insert(id.clone(), session.seq);
                }
                output = Some(cue.rendered);
            }
        }
    }
    if event_name == "user-prompt-submit" {
        let config = config_for(root, &found)?;
        let mut store = match Store::open_no_migrate(root) {
            Ok(store) => store,
            // Waiting for `elo doctor` to migrate, or no store yet: stay silent, log nothing.
            Err(
                crate::store::StoreError::MigrationPending { .. }
                | crate::store::StoreError::NotEloStore,
            ) => return Ok(None),
            // Another elo is writing (e.g. `elo doctor` migrating): skip this prompt quietly.
            Err(crate::store::StoreError::Sqlite(rusqlite::Error::SqliteFailure(f, _)))
                if matches!(
                    f.code,
                    rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                ) =>
            {
                return Ok(None)
            }
            Err(e) => return Err(e.to_string()),
        };
        let mut items = load_items(&store).map_err(|e| e.to_string())?;
        items.retain(|item| deliverable(item, Utc::now()));
        if config.workspace.demote_unused_min > 0 {
            let mut windows = store.unused_windows(
                crate::store::now_seconds(),
                config.workspace.demote_unused_days,
            );
            for item in &mut items {
                item.usage_window = windows.remove(&item.id).unwrap_or_default();
            }
        }
        if config.workspace.candidate_sessions > 0 {
            let mut candidacies = store.candidacies(
                crate::store::now_seconds(),
                config.workspace.demote_unused_days,
            );
            for item in &mut items {
                item.candidacy = candidacies.remove(&item.id).unwrap_or_default();
            }
        }
        let now = crate::store::now_seconds();
        let mut adjustments = if config.ranking.enabled() {
            let fresh = session
                .ranking_evidence
                .as_ref()
                .is_some_and(|(at, _)| (0..RANKING_CACHE_SECS).contains(&(now - at)));
            if !fresh {
                session.ranking_evidence = Some((now, crate::ranking::evidence(&store, now)));
            }
            match &session.ranking_evidence {
                Some((_, Some(evidence))) => {
                    crate::ranking::adjust(&items, &config.ranking, evidence, now)
                }
                _ => Default::default(),
            }
        } else {
            Default::default()
        };
        for item in &mut items {
            item.ranking = adjustments.remove(&item.id).unwrap_or_default();
        }
        let mut fx = live_fixture(root, config.clone(), items);
        // The user's own word counts: only real prompts are read and counted. Counting
        // must never prevent the hook from completing.
        // Like the shadow log, it is kept only while shadow telemetry is enabled.
        let prompt_words = ev
            .prompt
            .as_deref()
            .filter(|p| {
                config.shadow.enabled && event_name == "user-prompt-submit" && !p.trim().is_empty()
            })
            .map(crate::prompt_words::words_of);
        if let Some(words) = &prompt_words {
            let _ = crate::prompt_words::seed_if_missing(&mut store.conn, root);
            // Only words that are (part of) an item keyword can matter to the selector.
            let keywords = crate::prompt_words::keyword_parts(&fx.items);
            let needed: std::collections::BTreeSet<String> =
                words.intersection(&keywords).cloned().collect();
            if let Ok(counts) = crate::prompt_words::load(&store.conn, &needed) {
                fx.prompt_words = counts;
            }
        }
        let mut selection = E1.select(&fx, &ev, &mut session.state);
        if let Some(words) = &prompt_words {
            let _ = crate::prompt_words::record(&mut store.conn, words);
        }
        let seq = i64::try_from(session.seq).unwrap_or(i64::MAX);
        let rendered = render(&fx, &ev, &selection);
        selection.used_bytes = rendered.len();
        let ids: Vec<(&str, Mode)> = selection
            .full_ids
            .iter()
            .map(|i| (i.as_str(), Mode::Full))
            .chain(
                selection
                    .pointer_ids
                    .iter()
                    .chain(&selection.held_laws)
                    .map(|i| (i.as_str(), Mode::Pointer)),
            )
            .collect();
        store
            .record_injection_via(
                &input.session_id,
                seq,
                selection.used_bytes as u64,
                &ids,
                &selection.path_ids,
            )
            .map_err(|e| e.to_string())?;
        crate::shadow::record(&crate::store::data_dir(root), &fx, &ev, &selection);
        let shadow = root.join(DATA_DIR).join("shadow");
        fs::create_dir_all(&shadow).map_err(|e| e.to_string())?;
        let record = serde_json::json!({
            "at": now, "session_id": input.session_id, "event_seq": session.seq,
            "prompt": input.prompt.as_deref().map(logged_prompt),
            "automatic": automatic, "cwd": ev.cwd, "full_ids": selection.full_ids,
            "pointer_ids": selection.pointer_ids, "held_laws": selection.held_laws,
            "used_bytes": selection.used_bytes, "rendered": rendered,
        });
        // Lines can exceed PIPE_BUF: appends from parallel sessions go through a lock.
        let _log_guard = lock(&shadow.join("log.lock")).map_err(|e| e.to_string())?;
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(shadow.join("log.jsonl"))
            .map_err(|e| e.to_string())?;
        writeln!(f, "{record}").map_err(|e| e.to_string())?;
        fulfilled.extend(intentions(&fx.items, &selection.full_ids));
        session.state.record(&ev, &selection);
        if !rendered.is_empty() {
            output = Some(match output {
                Some(block) => format!("{block}\n{rendered}"),
                None => rendered,
            });
        }
    }
    if event_name == "user-prompt-submit" && input.defer_prompt {
        // A newer deferred context replaces the older one, and so do its intentions: the
        // replaced ones were never read and stay active.
        session.pending_context = output.take();
        session.pending_fulfilled = std::mem::take(&mut fulfilled);
    }
    let text = serde_json::to_string(&session).map_err(|e| e.to_string())?;
    atomic_write(&session_file, &text).map_err(|e| e.to_string())?;
    // Last of all, and only when the agent reads the context. A failure here is logged
    // and the context still goes: the intention stays active and comes back later.
    if delivers {
        if let Err(e) = fulfil_once(root, &fulfilled) {
            log_error(root, &e);
        }
    }
    Ok(output)
}

/// Opens the store for a hook: `None` (silence, nothing logged) while a migration is
/// pending, without a store, or while another elo holds the write lock.
fn open_for_hook(root: &Path) -> Result<Option<Store>, String> {
    match Store::open_no_migrate(root) {
        Ok(store) => Ok(Some(store)),
        Err(
            crate::store::StoreError::MigrationPending { .. }
            | crate::store::StoreError::NotEloStore,
        ) => Ok(None),
        Err(crate::store::StoreError::Sqlite(rusqlite::Error::SqliteFailure(f, _)))
            if matches!(
                f.code,
                rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Items delivered in full in this session in the last `cue::DEDUP_WINDOW` events.
fn recently_delivered(
    store: &Store,
    session: &str,
    seq: i64,
) -> Result<std::collections::BTreeSet<String>, String> {
    let lower = seq - i64::try_from(crate::cue::DEDUP_WINDOW).unwrap_or(i64::MAX);
    let mut stmt = store
        .conn
        .prepare(
            "SELECT DISTINCT item_id FROM injections \
             WHERE session_id = ?1 AND event_seq >= ?2 AND event_seq < ?3 AND mode = 'full'",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(rusqlite::params![session, lower, seq], |r| {
            r.get::<_, String>(0)
        })
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<_, _>>().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::{last_answer, logged_prompt};
    use std::fs;

    #[test]
    fn prompt_cut_is_bytes_and_utf8_safe() {
        let prompt = format!("{}🦀fim", "á ".repeat(1333));
        let logged = logged_prompt(&prompt);
        assert_eq!(logged.len(), 3999);
        assert!(prompt.starts_with(&logged));
        assert_eq!(logged_prompt("pedido normal"), "pedido normal");
    }

    fn assert_removed(secret: &str) {
        for prompt in [
            format!("pedido {secret} fim"),
            format!("{}{secret}", "á ".repeat(2000)),
        ] {
            assert_eq!(
                logged_prompt(&prompt),
                "[secret removed]",
                "caso: {secret:?}"
            );
        }
    }

    #[test]
    fn secret_assignments_accept_case_spacing_and_quotes() {
        for key in [
            "token",
            "senha",
            "password",
            "passwd",
            "secret",
            "api_key",
            "apikey",
            "authorization",
        ] {
            for key in [key.to_owned(), key.to_uppercase()] {
                for sep in [":", "=", " : ", " = ", "\t=\t", ":\n"] {
                    assert_removed(&format!("{key}{sep}abc"));
                    assert_removed(&format!("\"{key}\"{sep}\"abc\""));
                }
            }
        }
    }

    #[test]
    fn known_short_secrets_are_removed_before_cut() {
        for secret in [
            "Bearer abc",
            "sk-curta",
            "sk_live_abc",
            "sk_test_abc",
            "rk_abc",
            "pk_live_abc",
            "AKIA1234567890123456",
            "ASIA1234567890123456",
            "xoxb-abc",
            "ghp_abc",
            "gho_abc",
            "github_pat_abc",
            "eyJabc.def",
            "AIzaabc",
            "-----BEGIN PRIVATE KEY-----\nabc",
            "BEGIN RSA PRIVATE KEY",
            "BEGIN EC PRIVATE KEY",
            "postgres://user:abc@host/db",
        ] {
            assert_removed(secret);
            assert_removed(&secret.to_uppercase());
            assert_removed(&secret.to_lowercase());
        }
    }

    #[test]
    fn mixed_values_and_unmarked_multiline_values_are_removed() {
        for secret in [
            "YWJjZGVmZ2hpamtsbW5vcHFyc3R1dnd4",
            "YWJjZGVmZ2hpamts\nbW5vcHFyc3R1dnd4",
            "YWJjZGVmZ2hpamts\r\n  bW5vcHFyc3R1dnd4",
            "to\nken = abc",
            "Bea\nrer abc",
        ] {
            assert_removed(secret);
        }
        assert_removed(&format!("Aa0{}", "z".repeat(29)));
    }

    #[test]
    fn commits_uuids_and_ordinary_identifiers_survive() {
        for value in [
            "0123456789abcdef0123456789abcdef01234567",
            "0123456789aBcDeF".repeat(4).as_str(),
            "123e4567-e89b-12d3-a456-426614174000",
            "123E4567-e89B-12d3-A456-426614174000",
            "CustomAuthenticationFailureHandlerProvider",
            "abcdefghijklmnopqrstuvwxyz0123456789",
            "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789",
            "postgres://user@host/db",
            "postgres://user:@host/db",
            "documentar senha e password",
        ] {
            let prompt = format!("investigue {value}");
            assert_eq!(logged_prompt(&prompt), prompt);
        }
        let short = format!("Aa0{}", "z".repeat(28));
        assert_eq!(logged_prompt(&short), short);
    }

    #[test]
    fn last_answer_takes_only_visible_text_after_the_previous_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        let lines = [
            r#"{"type":"user","message":{"role":"user","content":"first prompt"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"old answer"}]}}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"second prompt"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"secret plan"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash"}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"ok"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"part one"}]}}"#,
            "not json",
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"part two"}]}}"#,
            r#"{"type":"user","message":{"role":"user","content":"new prompt already written"}}"#,
        ];
        fs::write(&path, lines.join("\n")).unwrap();
        assert_eq!(last_answer(&path), "part one\npart two");
        assert_eq!(last_answer(&dir.path().join("missing.jsonl")), "");
        let only_tools = [
            r#"{"type":"user","message":{"role":"user","content":"old prompt"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"old answer"}]}}"#,
            r#"{"type":"user","message":{"role":"user","content":"previous prompt"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash"}]}}"#,
            r#"{"type":"user","message":{"role":"user","content":"new prompt"}}"#,
        ];
        fs::write(&path, only_tools.join("\n")).unwrap();
        assert_eq!(last_answer(&path), "");
        let blocks = [
            r#"{"type":"user","message":{"role":"user","content":"p"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"a"},{"type":"text","text":"b"}]}}"#,
            r#"{"type":"assistant","message":{"content":"c"}}"#,
        ];
        fs::write(&path, blocks.join("\n")).unwrap();
        assert_eq!(last_answer(&path), "a\nb\nc");
    }
}
