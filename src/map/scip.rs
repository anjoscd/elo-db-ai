//! Second pass for Rust (SPEC §7): rust-analyzer's SCIP index links the calls the
//! tree-sitter resolver left unresolved. Only `elo map sync` runs it (never the hook),
//! offline (`CARGO_NET_OFFLINE`, and on macOS inside `sandbox-exec` with the network
//! denied). Only a call the map already recorded as unresolved, on the same line and
//! with the same name, can gain an edge, and only to a function or method of the map.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::MapError;

/// One reference found by rust-analyzer: `name` called at `file:line` (1-based) goes
/// to the function whose body spans `start..=end` in `dst_file`, named on line `def`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Link {
    pub file: String,
    pub line: u32,
    pub name: String,
    pub dst_file: String,
    pub start: u32,
    pub end: u32,
    pub def: u32,
    /// How many references to functions named `name` rust-analyzer saw on that line;
    /// the map must have recorded exactly as many calls there.
    pub count: u32,
}

/// One occurrence of a symbol in a SCIP document.
#[derive(Debug, Default, Clone)]
struct Occurrence {
    range: Vec<u64>,
    symbol: String,
    roles: u64,
    enclosing: Vec<u64>,
}

/// A decoded SCIP document: path relative to the project root and its occurrences.
#[derive(Debug, Default)]
struct Document {
    path: String,
    occurrences: Vec<Occurrence>,
}

/// A decoded SCIP index.
#[derive(Debug, Default)]
struct Index {
    project_root: Option<String>,
    documents: Vec<Document>,
}

const ROLE_DEFINITION: u64 = 1;
const ROLE_IMPORT: u64 = 2;

/// `bin` wrapped so it cannot reach the network: Cargo and rustup offline, and on macOS
/// inside `sandbox-exec` with the network denied.
fn offline(bin: &Path) -> Command {
    let sandbox = Path::new("/usr/bin/sandbox-exec");
    let mut command = if sandbox.is_file() {
        let mut command = Command::new(sandbox);
        command
            .arg("-p")
            .arg("(version 1)(allow default)(deny network*)")
            .arg(bin);
        command
    } else {
        Command::new(bin)
    };
    command
        .env("CARGO_NET_OFFLINE", "true")
        .env("RUSTUP_AUTO_INSTALL", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // its own process group, so a timeout also stops cargo, build scripts and the
        // proc-macro server it started
        command.process_group(0);
    }
    command
}

/// Runs `command` for at most `timeout`. However it ends (exit, error or timeout), its
/// whole process group is killed before the leader is reaped, so cargo, build scripts
/// and the proc-macro server do not outlive it and the group id cannot have been reused.
fn run_limited(mut command: Command, timeout: Duration) -> Result<ExitStatus, String> {
    // with SIGCHLD ignored the system reaps the child by itself, at any moment, and its
    // pid could be someone else's by the time the group is signalled: never start then
    if sigchld_ignored() {
        return Err("SIGCHLD is ignored: rust-analyzer could not be stopped safely".to_string());
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("could not start rust-analyzer: {error}"))?;
    let started = Instant::now();
    loop {
        match exited(&mut child) {
            Ok(true) => {
                kill_group(&child);
                return child
                    .wait()
                    .map_err(|error| format!("rust-analyzer: {error}"));
            }
            Ok(false) if started.elapsed() >= timeout => {
                kill_group(&child);
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("rust-analyzer took over {} s", timeout.as_secs()));
            }
            Ok(false) => std::thread::sleep(Duration::from_millis(50)),
            // already reaped by the system (a parent left SIGCHLD ignored): its pid,
            // and so the group id, may belong to someone else now, so no signal
            #[cfg(unix)]
            Err(error) if error.raw_os_error() == Some(libc::ECHILD) => {
                return Err(format!("rust-analyzer: {error}"));
            }
            Err(error) => {
                kill_group(&child);
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("rust-analyzer: {error}"));
            }
        }
    }
}

/// Whether this process has its children reaped by the system as soon as they end:
/// SIGCHLD ignored (inherited from a parent that did) or `SA_NOCLDWAIT` set. Also true
/// when the disposition cannot be read.
#[cfg(unix)]
pub fn sigchld_ignored() -> bool {
    // SAFETY: zeroed sigaction is a valid value; a null new action only reads the old one
    let mut old: libc::sigaction = unsafe { std::mem::zeroed() };
    // SAFETY: plain syscall reading the current disposition
    let rc = unsafe { libc::sigaction(libc::SIGCHLD, std::ptr::null(), &mut old) };
    rc != 0 || old.sa_sigaction == libc::SIG_IGN || old.sa_flags & libc::SA_NOCLDWAIT != 0
}

#[cfg(not(unix))]
pub fn sigchld_ignored() -> bool {
    false
}

/// Puts SIGCHLD back to its default action with no flags (`SA_NOCLDWAIT` off), so
/// children stay until waited for. For the command line, which owns its process; a
/// library caller decides for itself.
#[cfg(unix)]
pub fn default_sigchld() {
    // SAFETY: zeroed sigaction (no flags, empty mask) is a valid value
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = libc::SIG_DFL;
    // SAFETY: setting the default disposition of SIGCHLD has no other effect
    unsafe {
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaction(libc::SIGCHLD, &action, std::ptr::null_mut());
    }
}

#[cfg(not(unix))]
pub fn default_sigchld() {}

/// Whether `child` has ended, without reaping it (so its pid, the group id, stays
/// taken until `wait`).
#[cfg(unix)]
fn exited(child: &mut std::process::Child) -> std::io::Result<bool> {
    let pid = libc::id_t::try_from(child.id())
        .map_err(|_| std::io::Error::other("process id out of range"))?;
    loop {
        // SAFETY: zeroed siginfo_t is a valid value; waitid only writes into it
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: plain syscall on a child this process started and has not reaped
        let rc = unsafe {
            libc::waitid(
                libc::P_PID,
                pid,
                &mut info,
                libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
            )
        };
        if rc == 0 {
            // with WNOHANG and nothing to report the structure is left zeroed
            return Ok(info.si_signo != 0);
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

#[cfg(not(unix))]
fn exited(child: &mut std::process::Child) -> std::io::Result<bool> {
    child.try_wait().map(|status| status.is_some())
}

/// SIGKILL to the process group `offline` gave `child`; call it only while `child` is
/// not reaped yet.
fn kill_group(child: &std::process::Child) {
    #[cfg(unix)]
    if let Ok(group) = libc::pid_t::try_from(child.id()) {
        // SAFETY: plain syscall on a process group this function's caller created
        unsafe {
            libc::kill(-group, libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = child;
}

/// The rust-analyzer binary, when it is installed and actually runs (the rustup proxy
/// exists without the component and then fails). Probed offline, 10 s at most.
pub fn available() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            // absolute now: `index` runs it from the project's folder, where a
            // relative PATH entry would name another file
            if let Ok(bin) = std::path::absolute(dir.join("rust-analyzer")) {
                candidates.push(bin);
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        if let Ok(bin) = std::path::absolute(Path::new(&home).join(".cargo/bin/rust-analyzer")) {
            candidates.push(bin);
        }
    }
    candidates.into_iter().find(|bin| {
        if !bin.is_file() {
            return false;
        }
        let mut command = offline(bin);
        command.arg("--version");
        run_limited(command, Duration::from_secs(10)).is_ok_and(|status| status.success())
    })
}

/// Runs `rust-analyzer scip` on `dir` (offline, network denied where the OS allows it)
/// and returns the links of its index, with paths relative to `map_root`.
pub fn index(
    bin: &Path,
    map_root: &Path,
    dir: &Path,
    timeout: Duration,
) -> Result<Vec<Link>, String> {
    let out = tempfile::Builder::new()
        .prefix("elo-scip-")
        .suffix(".scip")
        .tempfile()
        .map_err(|error| format!("temporary file: {error}"))?;
    let mut command = offline(bin);
    command
        .arg("scip")
        .arg(dir)
        .arg("--output")
        .arg(out.path())
        .current_dir(dir);
    // it runs in `dir`: Cargo folders given relative to this process's folder are
    // passed as absolute paths, the same folders the fingerprint skips
    for var in ["CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR", "CARGO_HOME"] {
        if let Some(value) = std::env::var_os(var).filter(|value| !value.is_empty()) {
            if let Ok(absolute) = std::path::absolute(&value) {
                command.env(var, absolute);
            }
        }
    }
    let status = run_limited(command, timeout)?;
    if !status.success() {
        return Err(format!("rust-analyzer failed ({status})"));
    }
    let bytes = std::fs::read(out.path()).map_err(|error| format!("reading the index: {error}"))?;
    let index = decode(&bytes)?;
    let project = index
        .project_root
        .as_deref()
        .and_then(path_of_uri)
        .unwrap_or_else(|| dir.to_path_buf());
    let map_root = std::fs::canonicalize(map_root).unwrap_or_else(|_| map_root.to_path_buf());
    let project = std::fs::canonicalize(&project).unwrap_or(project);
    let Ok(prefix) = project.strip_prefix(&map_root) else {
        return Err("rust-analyzer indexed a folder outside the map".to_string());
    };
    let prefix = prefix.to_string_lossy().replace('\\', "/");
    Ok(links(&index, &prefix, |path| {
        std::fs::read_to_string(project.join(path)).ok()
    }))
}

/// `file:///a%20b/c` -> `/a b/c`.
fn path_of_uri(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(byte) =
                u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?, 16)
            {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    Some(PathBuf::from(String::from_utf8(out).ok()?))
}

/// Name of a function or method symbol (`... MapStore#sync().` -> `sync`); `None` for
/// any other symbol, for locals and for escaped (backquoted) names.
fn function_name(symbol: &str) -> Option<&str> {
    if symbol.starts_with("local ") || symbol.contains('`') {
        return None;
    }
    let body = symbol.strip_suffix(").")?;
    let open = body.rfind('(')?;
    let head = &body[..open];
    let start = head.rfind(['/', '#', '.', ' ', ']']).map_or(0, |at| at + 1);
    let name = &head[start..];
    let valid = !name.is_empty()
        && name.chars().all(|c| c == '_' || c.is_alphanumeric())
        && !name.starts_with(|c: char| c.is_ascii_digit());
    valid.then_some(name)
}

/// 1-based line or column from a SCIP coordinate; `None` when out of range.
fn one_based(value: u64) -> Option<u32> {
    u32::try_from(value).ok()?.checked_add(1)
}

/// Text of a one-line occurrence (`[line, start, end]`, UTF-8 byte columns).
fn text_at<'a>(lines: &[&'a str], range: &[u64]) -> Option<&'a str> {
    if range.len() != 3 {
        return None;
    }
    let line = lines.get(usize::try_from(range[0]).ok()?)?;
    line.get(usize::try_from(range[1]).ok()?..usize::try_from(range[2]).ok()?)
}

/// Whether `(` follows a one-line occurrence, after a turbofish if any (a call, not a
/// value).
fn called_at(lines: &[&str], range: &[u64]) -> bool {
    let after = (|| {
        let line = lines.get(usize::try_from(*range.first()?).ok()?)?;
        line.get(usize::try_from(*range.get(2)?).ok()?..)
    })();
    after.is_some_and(|after| {
        let after = after.trim_start();
        match after.strip_prefix("::<") {
            // a turbofish: a call only when `(` follows its closing `>`
            Some(generics) => {
                let mut depth = 1usize;
                let mut previous = ' ';
                for (at, c) in generics.char_indices() {
                    let arrow = previous == '-';
                    previous = c;
                    match c {
                        // a block, literal or char inside: too hard to read, not a call
                        '{' | '"' | '\'' => return false,
                        '<' => depth += 1,
                        // `->` of a function type does not close anything
                        '>' if arrow => {}
                        '>' => {
                            depth -= 1;
                            if depth == 0 {
                                return generics[at + 1..].trim_start().starts_with('(');
                            }
                        }
                        _ => {}
                    }
                }
                false
            }
            None => after.starts_with('('),
        }
    })
}

/// Calls to functions defined in the index (a reference followed by `(`), each kept
/// only when its line leaves no doubt: every occurrence there spelled like the function
/// is a call to a function (no closure, variable, macro or function used as a value of
/// that name), the columns read back as the name, and the definition is the only
/// function of that name on its own line.
/// A symbol defined more than once (the same path in the library and in a test crate)
/// never links. `source` reads a document's text by its index path.
fn links(index: &Index, prefix: &str, source: impl Fn(&str) -> Option<String>) -> Vec<Link> {
    let join = |path: &str| {
        if prefix.is_empty() {
            path.to_string()
        } else {
            format!("{prefix}/{path}")
        }
    };
    let mut defs: HashMap<&str, Vec<(String, u32, u32, u32)>> = HashMap::new();
    let mut def_lines: HashMap<(String, u32, &str), BTreeSet<&str>> = HashMap::new();
    for doc in &index.documents {
        for occ in &doc.occurrences {
            if occ.roles & ROLE_DEFINITION == 0 {
                continue;
            }
            let Some(name) = function_name(&occ.symbol) else {
                continue;
            };
            let (Some(line), Some(start)) = (
                occ.range.first().copied().and_then(one_based),
                occ.enclosing.first().copied().and_then(one_based),
            ) else {
                continue;
            };
            let end = match occ.enclosing.len() {
                4 => match one_based(occ.enclosing[2]) {
                    Some(end) => end,
                    None => continue,
                },
                _ => start,
            };
            let file = join(&doc.path);
            def_lines
                .entry((file.clone(), line, name))
                .or_default()
                .insert(occ.symbol.as_str());
            defs.entry(occ.symbol.as_str())
                .or_default()
                .push((file, start, end, line));
        }
    }
    let mut out: BTreeSet<Link> = BTreeSet::new();
    for doc in &index.documents {
        let file = join(&doc.path);
        let text = source(&doc.path).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        // per (line, name): references to functions, and whether anything else on the
        // line is spelled the same or cannot be read back
        let mut refs: BTreeMap<(u32, &str), Vec<&Occurrence>> = BTreeMap::new();
        let mut doubtful: BTreeSet<(u32, String)> = BTreeSet::new();
        let mut unreadable: BTreeSet<u32> = BTreeSet::new();
        for occ in &doc.occurrences {
            let Some(line) = occ.range.first().copied().and_then(one_based) else {
                continue;
            };
            let spelled = text_at(&lines, &occ.range);
            match function_name(&occ.symbol) {
                Some(name) if occ.roles & ROLE_DEFINITION == 0 => {
                    if spelled != Some(name) {
                        unreadable.insert(line);
                    }
                    if occ.roles & ROLE_IMPORT == 0 && called_at(&lines, &occ.range) {
                        refs.entry((line, name)).or_default().push(occ);
                    } else {
                        // imported, or used as a value (`let cb = f;`): not a call
                        doubtful.insert((line, name.to_string()));
                    }
                }
                _ => match spelled {
                    Some(word) => {
                        doubtful.insert((line, word.to_string()));
                    }
                    None if occ.roles & ROLE_DEFINITION == 0 => {
                        unreadable.insert(line);
                    }
                    None => {}
                },
            }
        }
        for ((line, name), occs) in refs {
            if unreadable.contains(&line) || doubtful.contains(&(line, name.to_string())) {
                continue;
            }
            let Ok(count) = u32::try_from(occs.len()) else {
                continue;
            };
            // every call of that name on the line must have a certain target, or the
            // line links nothing (one call to `std` or to an ambiguous symbol could be
            // the unresolved one)
            let mut found: Vec<Link> = Vec::new();
            for occ in occs {
                let Some(candidates) = defs.get(occ.symbol.as_str()) else {
                    break;
                };
                // The symbol names no cargo target: the same path in the library and in
                // a test crate is one symbol, and which one a call means depends on the
                // scope. Two definitions: no link.
                let [chosen] = candidates.as_slice() else {
                    break;
                };
                let alone = def_lines
                    .get(&(chosen.0.clone(), chosen.3, name))
                    .is_some_and(|symbols| symbols.len() == 1);
                if !alone {
                    break;
                }
                found.push(Link {
                    file: file.clone(),
                    line,
                    name: name.to_string(),
                    dst_file: chosen.0.clone(),
                    start: chosen.1,
                    end: chosen.2,
                    def: chosen.3,
                    count,
                });
            }
            if found.len() == count as usize {
                out.extend(found);
            }
        }
    }
    out.into_iter().collect()
}

/// `(file, line, name)` of a call.
type CallKey<'a> = (&'a str, u32, &'a str);
/// `(dst_file, start, end, def)` of a target.
type Target<'a> = (&'a str, u32, u32, u32);

/// Turns links into edges: each `calls` row of `unresolved` with the same file, line
/// and name goes to the function or method of the map named on the definition line
/// (or the nearest one above it inside the body), when it is the only one on its line.
/// The map must hold as many calls of that name on the line as rust-analyzer saw
/// references, and both files must still be the version rust-analyzer read (`hashes`:
/// path -> content hash at indexing). Several targets on one line link only when there
/// are as many unresolved calls there, all from the same caller.
/// Returns how many calls were linked.
pub fn apply(
    conn: &Connection,
    links: &[Link],
    hashes: &BTreeMap<String, String>,
) -> Result<usize, MapError> {
    let mut current: HashMap<&str, Option<String>> = HashMap::new();
    let mut same = |path: &'_ str| -> Result<bool, MapError> {
        let Some(expected) = hashes.get(path) else {
            return Ok(false);
        };
        let stored = match current.get(path) {
            Some(stored) => stored.clone(),
            None => {
                let stored: Option<String> = conn
                    .prepare_cached("SELECT hash FROM files WHERE path = ?1")?
                    .query_row(params![path], |row| row.get(0))
                    .optional()?;
                let key = hashes
                    .get_key_value(path)
                    .map(|(k, _)| k.as_str())
                    .unwrap_or("");
                current.insert(key, stored.clone());
                stored
            }
        };
        Ok(stored.as_deref() == Some(expected.as_str()))
    };
    let mut by_call: BTreeMap<CallKey<'_>, BTreeSet<Target<'_>>> = BTreeMap::new();
    let mut counts: BTreeMap<CallKey<'_>, u32> = BTreeMap::new();
    // a call whose file or any of whose targets is not the version rust-analyzer read
    // drops its whole line: the targets left would not account for every call there
    let mut stale: BTreeSet<CallKey<'_>> = BTreeSet::new();
    for link in links {
        if !same(&link.file)? || !same(&link.dst_file)? {
            stale.insert((link.file.as_str(), link.line, link.name.as_str()));
        }
    }
    for link in links {
        if stale.contains(&(link.file.as_str(), link.line, link.name.as_str())) {
            continue;
        }
        counts.insert(
            (link.file.as_str(), link.line, link.name.as_str()),
            link.count,
        );
        by_call
            .entry((link.file.as_str(), link.line, link.name.as_str()))
            .or_default()
            .insert((link.dst_file.as_str(), link.start, link.end, link.def));
    }
    let mut linked = 0;
    for ((file, line, name), targets) in by_call {
        let rows: Vec<(i64, Option<String>)> = {
            let mut stmt = conn.prepare_cached(
                "SELECT rowid, owner_id FROM unresolved WHERE file = ?1 AND line = ?2 AND name = ?3 AND kind = 'calls'",
            )?;
            let rows = stmt.query_map(params![file, line as i64, name], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?;
            rows.collect::<Result<_, _>>()?
        };
        if rows.is_empty() {
            continue;
        }
        let recorded: i64 = conn
            .prepare_cached(
                "SELECT count(*) FROM raw_calls WHERE file = ?1 AND line = ?2 AND name = ?3",
            )?
            .query_row(params![file, line as i64, name], |row| row.get(0))?;
        if counts.get(&(file, line, name)).map(|&c| i64::from(c)) != Some(recorded) {
            continue;
        }
        let mut ids: BTreeSet<(String, String)> = BTreeSet::new();
        for (dst_file, start, end, def) in &targets {
            let found: Vec<(String, i64)> = {
                let mut stmt = conn.prepare_cached(
                    "SELECT id, line FROM entities WHERE file = ?1 AND name = ?2 AND kind IN ('function', 'method') AND line BETWEEN ?3 AND ?4 ORDER BY line DESC LIMIT 2",
                )?;
                let rows = stmt.query_map(
                    params![dst_file, name, *start as i64, (*def).min(*end) as i64],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                rows.collect::<Result<_, _>>()?
            };
            // two functions of that name on the nearest line: which one is unknown
            let id = match found.as_slice() {
                [(id, _)] => Some(id.clone()),
                [(id, a), (_, b)] if a != b => Some(id.clone()),
                _ => None,
            };
            match id {
                Some(id) => {
                    ids.insert((id, dst_file.to_string()));
                }
                None => break,
            }
        }
        if ids.len() != targets.len() {
            continue;
        }
        let owners: BTreeSet<&Option<String>> = rows.iter().map(|(_, owner)| owner).collect();
        // several targets: each pending call is one of them, so every call of that name
        // on the line must be pending (none resolved by tree-sitter), one per target,
        // all from the same caller
        let all_pending = i64::try_from(rows.len()).is_ok_and(|n| n == recorded);
        if ids.len() > 1 && (ids.len() != rows.len() || owners.len() != 1 || !all_pending) {
            continue;
        }
        let file_id: Option<String> = conn
            .prepare_cached("SELECT id FROM entities WHERE file = ?1 AND kind = 'file'")?
            .query_row(params![file], |row| row.get(0))
            .optional()?;
        let source = |owner: &Option<String>| owner.clone().or_else(|| file_id.clone());
        let pairs: Vec<(Option<String>, &(String, String))> = if ids.len() == 1 {
            let target = ids.iter().next().expect("one target");
            rows.iter()
                .map(|(_, owner)| (source(owner), target))
                .collect()
        } else {
            ids.iter()
                .map(|target| (source(&rows[0].1), target))
                .collect()
        };
        if pairs.iter().any(|(src, _)| src.is_none()) {
            continue;
        }
        for (src, (dst_id, dst_file)) in pairs {
            let src = src.expect("checked above");
            let exists: bool = conn
                .prepare_cached(
                    "SELECT 1 FROM edges WHERE kind = 'calls' AND src_id = ?1 AND dst_id = ?2 AND line = ?3",
                )?
                .exists(params![src, dst_id, line as i64])?;
            if !exists {
                conn.prepare_cached(
                    "INSERT INTO edges (kind, src_id, src_file, dst_id, dst_file, name, line) VALUES ('calls', ?1, ?2, ?3, ?4, ?5, ?6)",
                )?
                .execute(params![src, file, dst_id, dst_file, name, line as i64])?;
            }
        }
        for (rowid, _) in &rows {
            conn.prepare_cached("DELETE FROM unresolved WHERE rowid = ?1")?
                .execute(params![rowid])?;
        }
        linked += rows.len();
    }
    Ok(linked)
}

// ---- protobuf (only what SCIP needs) ----

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

enum Value<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Skip,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Reader { bytes, at: 0 }
    }

    fn varint(&mut self) -> Result<u64, String> {
        let mut out = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = *self.bytes.get(self.at).ok_or("truncated varint")?;
            self.at += 1;
            // the tenth byte holds only the top bit of a u64
            if shift == 63 && byte & 0x7f > 1 {
                return Err("varint overflows 64 bits".to_string());
            }
            out |= u64::from(byte & 0x7f) << shift;
            if byte < 0x80 {
                return Ok(out);
            }
        }
        Err("varint too long".to_string())
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], String> {
        let end = self.at.checked_add(len).ok_or("length overflow")?;
        let slice = self.bytes.get(self.at..end).ok_or("truncated field")?;
        self.at = end;
        Ok(slice)
    }

    fn next(&mut self) -> Result<Option<(u64, Value<'a>)>, String> {
        if self.at >= self.bytes.len() {
            return Ok(None);
        }
        let key = self.varint()?;
        let value = match key & 7 {
            0 => Value::Varint(self.varint()?),
            1 => {
                self.take(8)?;
                Value::Skip
            }
            2 => {
                let len = usize::try_from(self.varint()?).map_err(|_| "length overflow")?;
                Value::Bytes(self.take(len)?)
            }
            5 => {
                self.take(4)?;
                Value::Skip
            }
            other => return Err(format!("unsupported wire type {other}")),
        };
        Ok(Some((key >> 3, value)))
    }
}

fn packed(into: &mut Vec<u64>, value: Value<'_>) -> Result<(), String> {
    match value {
        Value::Varint(v) => into.push(v),
        Value::Bytes(bytes) => {
            let mut reader = Reader::new(bytes);
            while reader.at < bytes.len() {
                into.push(reader.varint()?);
            }
        }
        Value::Skip => {}
    }
    Ok(())
}

fn text(value: Value<'_>) -> Result<String, String> {
    match value {
        Value::Bytes(bytes) => {
            String::from_utf8(bytes.to_vec()).map_err(|_| "invalid UTF-8".to_string())
        }
        _ => Err("expected a string".to_string()),
    }
}

/// Decodes the fields of a SCIP index used here: metadata.project_root, and each
/// document's relative_path and occurrences (range, symbol, symbol_roles,
/// enclosing_range).
fn decode(bytes: &[u8]) -> Result<Index, String> {
    let mut index = Index::default();
    let mut reader = Reader::new(bytes);
    while let Some((field, value)) = reader.next()? {
        match (field, value) {
            (1, Value::Bytes(meta)) => {
                let mut meta = Reader::new(meta);
                while let Some((field, value)) = meta.next()? {
                    if field == 3 {
                        index.project_root = Some(text(value)?);
                    }
                }
            }
            (2, Value::Bytes(doc)) => index.documents.push(document(doc)?),
            _ => {}
        }
    }
    Ok(index)
}

fn document(bytes: &[u8]) -> Result<Document, String> {
    let mut doc = Document::default();
    let mut reader = Reader::new(bytes);
    while let Some((field, value)) = reader.next()? {
        match (field, value) {
            (1, value) => doc.path = text(value)?,
            (2, Value::Bytes(occ)) => doc.occurrences.push(occurrence(occ)?),
            _ => {}
        }
    }
    Ok(doc)
}

fn occurrence(bytes: &[u8]) -> Result<Occurrence, String> {
    let mut occ = Occurrence::default();
    let mut reader = Reader::new(bytes);
    while let Some((field, value)) = reader.next()? {
        match field {
            1 => packed(&mut occ.range, value)?,
            2 => occ.symbol = text(value)?,
            3 => {
                if let Value::Varint(v) = value {
                    occ.roles = v;
                }
            }
            7 => packed(&mut occ.enclosing, value)?,
            _ => {}
        }
    }
    Ok(occ)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn varint(out: &mut Vec<u8>, mut v: u64) {
        loop {
            let byte = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                out.push(byte);
                return;
            }
            out.push(byte | 0x80);
        }
    }

    fn field(out: &mut Vec<u8>, number: u64, bytes: &[u8]) {
        varint(out, number << 3 | 2);
        varint(out, bytes.len() as u64);
        out.extend_from_slice(bytes);
    }

    fn ints(values: &[u64]) -> Vec<u8> {
        let mut out = Vec::new();
        for &v in values {
            varint(&mut out, v);
        }
        out
    }

    fn occ(range: &[u64], symbol: &str, roles: u64, enclosing: &[u64]) -> Vec<u8> {
        let mut out = Vec::new();
        field(&mut out, 1, &ints(range));
        field(&mut out, 2, symbol.as_bytes());
        varint(&mut out, 3 << 3);
        varint(&mut out, roles);
        if !enclosing.is_empty() {
            field(&mut out, 7, &ints(enclosing));
        }
        out
    }

    fn doc(path: &str, occs: &[Vec<u8>]) -> Vec<u8> {
        let mut out = Vec::new();
        field(&mut out, 1, path.as_bytes());
        for o in occs {
            field(&mut out, 2, o);
        }
        out
    }

    fn source(path: &str) -> Option<String> {
        Some(
            match path {
                "src/lib.rs" => {
                    "pub fn run() {\n    run();\n    helper();\n}\npub fn helper() {}\n"
                }
                "tests/t.rs" => "pub fn helper() {}\n\n    helper();\n",
                "tests/a.rs" | "tests/b.rs" => "fn helper() {}\n",
                "src/c.rs" => "\n\n\n\n\n helper();\n",
                "src/v.rs" => "pub fn foo() {}\npub fn g(ext: X) { let cb = foo; ext.foo(); }\n",
                "tests/q.rs" => "fn helper() {}\nfn t() { my::helper(); helper(); }\n",
                "src/m.rs" => "pub fn f() {}\npub fn g() { let f = || {}; let _ = f; f(); }\n",
                _ => return None,
            }
            .to_string(),
        )
    }

    #[test]
    fn a_closure_spelled_like_the_function_blocks_its_line() {
        let f = "rust-analyzer cargo x 0.1 m/f().";
        let mut bytes = Vec::new();
        field(
            &mut bytes,
            2,
            &doc(
                "src/m.rs",
                &[
                    occ(&[0, 7, 8], f, 1, &[0, 0, 0, 13]),
                    // `let f = || {}` (a local), `let _ = f` (the function), `f()` (the local)
                    occ(&[1, 17, 18], "local 0", 1, &[]),
                    occ(&[1, 36, 37], f, 0, &[]),
                    occ(&[1, 39, 40], "local 0", 0, &[]),
                ],
            ),
        );
        assert!(links(&decode(&bytes).unwrap(), "", source).is_empty());
    }

    #[test]
    fn a_function_used_as_a_value_blocks_its_line() {
        let foo = "rust-analyzer cargo x 0.1 foo().";
        let mut bytes = Vec::new();
        field(
            &mut bytes,
            2,
            &doc(
                "src/v.rs",
                &[
                    occ(&[0, 7, 10], foo, 1, &[0, 0, 0, 15]),
                    // `let cb = foo;` refers to `foo`; `ext.foo()` has no occurrence
                    occ(&[1, 28, 31], foo, 0, &[]),
                ],
            ),
        );
        assert!(links(&decode(&bytes).unwrap(), "", source).is_empty());
    }

    #[test]
    fn a_qualified_call_to_a_symbol_of_two_crates_blocks_its_line() {
        let helper = "rust-analyzer cargo x 0.1 helper().";
        let mut bytes = Vec::new();
        field(
            &mut bytes,
            2,
            &doc("src/lib.rs", &[occ(&[4, 7, 13], helper, 1, &[4, 0, 4, 20])]),
        );
        field(
            &mut bytes,
            2,
            &doc(
                "tests/q.rs",
                &[
                    occ(&[0, 3, 9], helper, 1, &[0, 0, 0, 14]),
                    // `my::helper()` (could be the library's) and `helper()` (its own)
                    occ(&[1, 13, 19], helper, 0, &[]),
                    occ(&[1, 23, 29], helper, 0, &[]),
                ],
            ),
        );
        assert!(links(&decode(&bytes).unwrap(), "", source).is_empty());
    }

    #[test]
    fn a_turbofish_counts_as_a_call_only_when_called() {
        let lines = ["let cb = foo::<u32>; x.foo(); foo::<Vec<u8>>();"];
        assert!(!called_at(&lines, &[0, 9, 12]));
        assert!(called_at(&lines, &[0, 30, 33]));
        assert!(called_at(&lines, &[0, 23, 26]));
        let arrow = ["let cb = foo::<fn() -> ()>; x.foo(); foo::<fn() -> u8>();"];
        assert!(!called_at(&arrow, &[0, 9, 12]));
        assert!(called_at(&arrow, &[0, 37, 40]));
        assert!(!called_at(&["foo::<{ N }>();"], &[0, 0, 3]));
    }

    #[cfg(unix)]
    #[test]
    fn a_normal_exit_still_stops_the_processes_it_left() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let mut command = offline(Path::new("/bin/sh"));
        command.arg("-c").arg(format!(
            "sleep 60 & echo $! > '{}'; exit 0",
            pid_file.display()
        ));
        let status = run_limited(command, Duration::from_secs(20)).unwrap();
        assert!(status.success());
        let pid: libc::pid_t = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        // SAFETY: signal 0 only checks whether the process exists
        while unsafe { libc::kill(pid, 0) } == 0 {
            assert!(
                Instant::now() < deadline,
                "the background sleep outlived the run"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn huge_coordinates_are_skipped_not_a_panic() {
        let run = "rust-analyzer cargo x 0.1 run().";
        let mut bytes = Vec::new();
        field(
            &mut bytes,
            2,
            &doc(
                "src/lib.rs",
                &[
                    occ(&[u64::from(u32::MAX), 7, 10], run, 1, &[0, 0, 3, 1]),
                    occ(&[0, 7, 10], run, 1, &[u64::MAX, 0, 3, 1]),
                    occ(&[u64::MAX, 4, 7], run, 0, &[]),
                ],
            ),
        );
        assert!(links(&decode(&bytes).unwrap(), "", source).is_empty());
    }

    #[test]
    fn names_of_function_symbols() {
        assert_eq!(
            function_name("rust-analyzer cargo x 0.1 run()."),
            Some("run")
        );
        assert_eq!(
            function_name("rust-analyzer cargo x 0.1 map/store/MapStore#sync()."),
            Some("sync")
        );
        assert_eq!(
            function_name("rust-analyzer cargo x 0.1 impl#[Foo]go(+1)."),
            Some("go")
        );
        assert_eq!(function_name("rust-analyzer cargo x 0.1 Foo#"), None);
        assert_eq!(function_name("local 3"), None);
        assert_eq!(function_name("rust-analyzer cargo x 0.1 `r#type`()."), None);
    }

    #[test]
    fn decodes_links_and_drops_a_symbol_defined_twice() {
        let helper = "rust-analyzer cargo x 0.1 helper().";
        let run = "rust-analyzer cargo x 0.1 run().";
        let mut bytes = Vec::new();
        let mut meta = Vec::new();
        field(&mut meta, 3, b"file:///work/a%20b");
        field(&mut bytes, 1, &meta);
        field(
            &mut bytes,
            2,
            &doc(
                "src/lib.rs",
                &[
                    occ(&[0, 7, 10], run, 1, &[0, 0, 3, 1]),
                    occ(&[1, 4, 7], run, 0, &[]),
                    occ(&[2, 4, 10], helper, 0, &[]),
                    occ(&[4, 7, 13], helper, 1, &[4, 0, 4, 20]),
                ],
            ),
        );
        field(
            &mut bytes,
            2,
            &doc(
                "tests/t.rs",
                &[
                    occ(&[0, 7, 13], helper, 1, &[0, 0, 0, 20]),
                    occ(&[2, 4, 10], helper, 0, &[]),
                ],
            ),
        );
        let index = decode(&bytes).unwrap();
        assert_eq!(index.project_root.as_deref(), Some("file:///work/a%20b"));
        assert_eq!(
            path_of_uri("file:///work/a%20b"),
            Some(PathBuf::from("/work/a b"))
        );
        let found = links(&index, "pkg", source);
        let short: Vec<_> = found
            .iter()
            .map(|l| {
                (
                    l.file.as_str(),
                    l.line,
                    l.name.as_str(),
                    l.dst_file.as_str(),
                    l.def,
                )
            })
            .collect();
        assert_eq!(
            short,
            // `helper` is defined in the library and in the test crate: never linked
            vec![("pkg/src/lib.rs", 2, "run", "pkg/src/lib.rs", 1)]
        );
    }

    #[test]
    fn ambiguous_symbol_from_a_third_file_is_dropped() {
        let helper = "rust-analyzer cargo x 0.1 helper().";
        let mut bytes = Vec::new();
        for path in ["tests/a.rs", "tests/b.rs"] {
            field(
                &mut bytes,
                2,
                &doc(path, &[occ(&[0, 3, 9], helper, 1, &[0, 0, 0, 9])]),
            );
        }
        field(
            &mut bytes,
            2,
            &doc("src/c.rs", &[occ(&[5, 1, 7], helper, 0, &[])]),
        );
        assert!(links(&decode(&bytes).unwrap(), "", source).is_empty());
    }

    #[test]
    fn a_varint_past_64_bits_is_an_error() {
        let mut too_big = vec![0xff; 9];
        too_big.push(0x02);
        assert!(Reader::new(&too_big).varint().is_err());
        let mut max = vec![0xff; 9];
        max.push(0x01);
        assert_eq!(Reader::new(&max).varint(), Ok(u64::MAX));
    }

    #[test]
    fn truncated_input_is_an_error() {
        let mut bytes = Vec::new();
        field(&mut bytes, 2, &doc("src/lib.rs", &[]));
        bytes.truncate(bytes.len() - 1);
        assert!(decode(&bytes).is_err());
    }
}
