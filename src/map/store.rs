//! Separate SQLite store for the code map: `.elo/map.db`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OpenFlags};
use sha2::{Digest, Sha256};

use super::extract;
use super::resolve;
use super::{Entity, Kind, MapError, SyncReport};

/// v4: Rust files (entities, calls, `use`, locals) join the map; older maps are rebuilt.
const SCHEMA_VERSION: i64 = 4;

const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// Files modified this recently are always hashed: mtime alone cannot prove them unchanged.
const RACY_WINDOW_NANOS: i64 = 2_000_000_000;

/// Folders the map never walks into: build output and caches (`SKIP_DIRS`), hidden
/// folders (`.cache`, `.git`, ...) except known config folders
/// (`KEEP_HIDDEN`), and linked git worktrees (a `.git` file pointing into
/// `.git/worktrees/`): they are copies of code indexed elsewhere. Submodules are code
/// and stay. A folder named with `--target` is indexed anyway (see `explicit_roots`).
fn skipped_dir(path: &Path, name: &str) -> bool {
    if name.starts_with('.') {
        return !KEEP_HIDDEN
            .iter()
            .any(|keep| name.eq_ignore_ascii_case(keep));
    }
    SKIP_DIRS.iter().any(|skip| name.eq_ignore_ascii_case(skip)) || linked_worktree(path)
}

/// A linked worktree has a `.git` file whose `gitdir:` ends in `.git/worktrees/<name>`;
/// a submodule's ends in `modules/<name>`, even when the superproject is itself a
/// worktree (`.git/worktrees/<wt>/modules/<name>`).
fn linked_worktree(path: &Path) -> bool {
    let git = path.join(".git");
    if !git.is_file() {
        return false;
    }
    let Ok(text) = fs::read_to_string(&git) else {
        return false;
    };
    let Some(target) = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("gitdir:"))
    else {
        return false;
    };
    let target = target.trim().replace('\\', "/");
    let target = target.trim_end_matches('/');
    target
        .rsplit_once("/worktrees/")
        .is_some_and(|(_, name)| !name.is_empty() && !name.contains('/'))
}

/// Hidden folders that hold project code or config, indexed like any other folder.
const KEEP_HIDDEN: &[&str] = &[
    ".storybook",
    ".vitepress",
    ".vuepress",
    ".docusaurus",
    ".github",
];

const SKIP_DIRS: &[&str] = &[
    "node_modules",
    "dist",
    "build",
    "target",
    "coverage",
    "vendor",
];

/// True when `dir` or a folder between it and `root` is one the map skips.
fn under_skipped(root: &Path, dir: &Path) -> bool {
    let mut current = dir;
    while current != root && current.starts_with(root) {
        let name = current
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if skipped_dir(current, &name) {
            return true;
        }
        match current.parent() {
            Some(up) => current = up,
            None => break,
        }
    }
    false
}

/// Folders (relative, no trailing slash) indexed on request with `--target` although the
/// map would skip them: the full sync walks them too and the hook keeps them fresh.
fn explicit_roots(conn: &Connection) -> Vec<String> {
    let query = || -> rusqlite::Result<Vec<String>> {
        let mut stmt = conn.prepare("SELECT substr(key, 8) FROM meta WHERE key LIKE 'target:%'")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect()
    };
    query().unwrap_or_default()
}

/// `root` joined with a stored relative path, one component at a time (stored paths
/// use `/`, which a verbatim Windows path would not split).
fn join_rel(root: &Path, rel: &str) -> PathBuf {
    rel.split('/')
        .filter(|part| !part.is_empty())
        .fold(root.to_path_buf(), |path, part| path.join(part))
}

/// The deepest explicit root holding the file `rel`, if any (a file is never a root).
fn explicit_root_of<'a>(rel: &str, roots: &'a [String]) -> Option<&'a String> {
    roots
        .iter()
        .filter(|root| rel.starts_with(&format!("{root}/")))
        .max_by_key(|root| root.len())
}

/// Whether the folder `parent` (holding the file `rel`) is outside every skipped folder,
/// counting an explicit root as allowed but still skipping folders below it.
fn walkable(root: &Path, parent: &Path, rel: &str, roots: &[String]) -> bool {
    match explicit_root_of(rel, roots) {
        Some(explicit) => !under_skipped(&join_rel(root, explicit), parent),
        None => !under_skipped(root, parent),
    }
}

const TABLES: &[&str] = &[
    "files",
    "entities",
    "raw_calls",
    "raw_imports",
    "raw_bindings",
    "raw_exports",
    "raw_locals",
    "edges",
    "unresolved",
    "meta",
];

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS files (
  path TEXT PRIMARY KEY,
  mtime INTEGER NOT NULL,
  size INTEGER NOT NULL,
  hash TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS entities (
  id TEXT PRIMARY KEY,
  file TEXT NOT NULL,
  kind TEXT NOT NULL,
  name TEXT NOT NULL,
  line INTEGER NOT NULL,
  container TEXT,
  parent_id TEXT
);
CREATE INDEX IF NOT EXISTS entities_file ON entities(file);
CREATE INDEX IF NOT EXISTS entities_name ON entities(name);
CREATE TABLE IF NOT EXISTS raw_calls (
  file TEXT NOT NULL,
  name TEXT NOT NULL,
  line INTEGER NOT NULL,
  owner TEXT,
  owner_id TEXT,
  shape TEXT NOT NULL,
  class TEXT
);
CREATE INDEX IF NOT EXISTS raw_calls_file ON raw_calls(file);
CREATE TABLE IF NOT EXISTS raw_imports (
  file TEXT NOT NULL,
  spec TEXT NOT NULL,
  names TEXT NOT NULL,
  line INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS raw_imports_file ON raw_imports(file);
CREATE TABLE IF NOT EXISTS raw_bindings (
  file TEXT NOT NULL,
  local TEXT NOT NULL,
  spec TEXT NOT NULL,
  imported TEXT NOT NULL,
  kind TEXT NOT NULL,
  line INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS raw_bindings_file ON raw_bindings(file);
CREATE TABLE IF NOT EXISTS raw_exports (
  file TEXT NOT NULL,
  exported TEXT NOT NULL,
  local TEXT,
  spec TEXT,
  kind TEXT NOT NULL,
  line INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS raw_exports_file ON raw_exports(file);
CREATE TABLE IF NOT EXISTS raw_locals (
  file TEXT NOT NULL,
  scope_id TEXT NOT NULL,
  name TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS raw_locals_file ON raw_locals(file);
CREATE TABLE IF NOT EXISTS edges (
  kind TEXT NOT NULL,
  src_id TEXT NOT NULL,
  src_file TEXT NOT NULL,
  dst_id TEXT NOT NULL,
  dst_file TEXT NOT NULL,
  name TEXT NOT NULL,
  line INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS edges_src_file ON edges(src_file);
CREATE INDEX IF NOT EXISTS edges_dst_id ON edges(dst_id);
CREATE INDEX IF NOT EXISTS edges_dst_file ON edges(dst_file);
CREATE INDEX IF NOT EXISTS edges_src_id ON edges(src_id);
CREATE TABLE IF NOT EXISTS unresolved (
  file TEXT NOT NULL,
  kind TEXT NOT NULL,
  name TEXT NOT NULL,
  line INTEGER NOT NULL,
  owner_id TEXT,
  reason TEXT NOT NULL,
  detail TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS unresolved_file ON unresolved(file);
CREATE TABLE IF NOT EXISTS meta (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
";

pub struct MapStore {
    conn: Connection,
}

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

impl MapStore {
    pub fn open(root: &Path) -> Result<Self, MapError> {
        let dir = root.join(".elo");
        fs::create_dir_all(&dir)?;
        let conn = Connection::open(dir.join("map.db"))?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        let version: i64 = conn.query_row("PRAGMA user_version", params![], |row| row.get(0))?;
        if !(0..=SCHEMA_VERSION).contains(&version) {
            return Err(MapError::Schema(format!(
                "map.db has schema v{version}, expected v{SCHEMA_VERSION}"
            )));
        }
        if version != SCHEMA_VERSION {
            // The map is a rebuildable cache: older schemas are dropped and reindexed.
            for table in TABLES {
                conn.execute_batch(&format!("DROP TABLE IF EXISTS {table};"))?;
            }
            conn.execute_batch(SCHEMA)?;
            conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        Ok(Self { conn })
    }

    /// Opens the map for queries only; creates or migrates it when it is missing or old.
    pub fn open_read(root: &Path) -> Result<Self, MapError> {
        let path = root.join(".elo").join("map.db");
        if !path.is_file() {
            return Self::open(root);
        }
        let conn = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        let version: i64 = conn.query_row("PRAGMA user_version", params![], |row| row.get(0))?;
        if version != SCHEMA_VERSION {
            drop(conn);
            return Self::open(root);
        }
        Ok(Self { conn })
    }

    pub(super) fn db(&self) -> &Connection {
        &self.conn
    }

    /// Hook update: no directory traversal, database creation, migration or busy wait.
    pub fn sync_file(root: &Path, file: &Path) -> Result<(), MapError> {
        let root = fs::canonicalize(root)?;
        let path = root.join(file);
        let name = path
            .file_name()
            .ok_or_else(|| MapError::Invalid("target has no name".into()))?;
        let parent = fs::canonicalize(path.parent().unwrap_or(&root))?;
        let path = parent.join(name);
        if !path.starts_with(&root) || !extract::is_supported(&path.to_string_lossy()) {
            return Err(MapError::Invalid(
                "file outside the root or unsupported".into(),
            ));
        }
        if !parent.starts_with(&root) {
            return Err(MapError::Invalid("file outside the root".into()));
        }
        let rel = relative(&root, &path);
        let db_path = root.join(crate::store::DATA_DIR).join("map.db");
        if !db_path.is_file() {
            // No map yet: nothing to update, and no file read for nothing.
            return Err(MapError::Invalid("no map yet".into()));
        }
        // The same folders the full sync skips, unless indexed on request with --target;
        // decided before reading the file.
        if under_skipped(&root, &parent) {
            // Same no-wait rule as the write below: a busy map means "skip", never a stall.
            let roots = Connection::open_with_flags(
                &db_path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .and_then(|conn| {
                conn.busy_timeout(Duration::ZERO)?;
                Ok(explicit_roots(&conn))
            })
            .unwrap_or_default();
            if !walkable(&root, &parent, &rel, &roots) {
                return Err(MapError::Invalid("file in a folder the map skips".into()));
            }
        }
        let source = match fs::symlink_metadata(&path) {
            Ok(metadata) => {
                if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES {
                    return Err(MapError::Invalid("file cannot be indexed".into()));
                }
                let source = fs::read_to_string(&path)?;
                if source.as_bytes().contains(&0) {
                    return Err(MapError::Invalid("binary file".into()));
                }
                Some((metadata, source))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        let conn = Connection::open_with_flags(
            &db_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(Duration::ZERO)?;
        let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version != SCHEMA_VERSION {
            return Err(MapError::Schema(format!(
                "map.db has schema v{version}, expected v{SCHEMA_VERSION}"
            )));
        }
        let store = Self { conn };
        let tx = store.conn.unchecked_transaction()?;
        if let Some((metadata, source)) = source {
            let existed: bool = store.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM files WHERE path = ?1)",
                params![rel],
                |row| row.get(0),
            )?;
            let old_mods = store.module_decls(&rel)?;
            store.reindex(
                &rel,
                mtime_nanos(&metadata),
                metadata.len() as i64,
                &hash_of(source.as_bytes()),
                &source,
            )?;
            let rust_modules_changed = !existed || store.module_decls(&rel)? != old_mods;
            resolve::run(
                &store.conn,
                &root,
                &resolve::Plan {
                    changed: vec![rel],
                    removed: vec![],
                    dependents: vec![],
                    export_names: vec![],
                    membership_changed: false,
                    everything: false,
                    from_hook: true,
                    rust_modules_changed,
                },
            )?;
        } else {
            // A deleted file: what pointed into it (imports and calls, taken before its
            // edges go), and for Rust its whole package (which files are compiled may
            // change), resolve again. A file the map never had changes nothing.
            let existed: bool = store.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM files WHERE path = ?1)",
                params![rel],
                |row| row.get(0),
            )?;
            if !existed {
                return Ok(());
            }
            let gone = std::slice::from_ref(&rel);
            let mut dependents = resolve::dependents_of(&store.conn, gone)?;
            dependents.extend(resolve::pointing_into(&store.conn, gone)?);
            store.forget(&rel)?;
            resolve::run(
                &store.conn,
                &root,
                &resolve::Plan {
                    changed: vec![],
                    removed: vec![rel],
                    dependents,
                    export_names: vec![],
                    // Losing a file makes no missing module exist: what pointed into it is
                    // in `dependents` already.
                    membership_changed: false,
                    everything: false,
                    from_hook: true,
                    rust_modules_changed: true,
                },
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn sync(&mut self, root: &Path, target: Option<&Path>) -> Result<SyncReport, MapError> {
        let root = fs::canonicalize(root)?;
        let base = resolve_base(&root, target)?;
        let scope = scope_prefix(&root, &base);
        if let Err(error) = fs::read_dir(&base) {
            return Err(MapError::Invalid(format!(
                "could not read folder {}: {error}",
                base.display()
            )));
        }
        let mut report = SyncReport::default();
        let prior = self.stored_files()?;
        let tx = self.conn.unchecked_transaction()?;
        let mut seen: HashSet<String> = HashSet::new();
        let mut changed: Vec<String> = Vec::new();
        let mut export_names: HashSet<String> = HashSet::new();
        let mut membership_changed = false;
        let mut rust_modules_changed = false;
        let mut configs: Vec<(String, String)> = Vec::new();
        let mut manifests: Vec<(String, String)> = Vec::new();
        let mut unreadable: Vec<String> = Vec::new();
        let mut visited: HashSet<PathBuf> = HashSet::new();
        let now = now_nanos();
        if !scope.is_empty() && under_skipped(&root, &base) {
            tx.execute(
                "INSERT INTO meta (key, value) VALUES (?1, '1') ON CONFLICT(key) DO NOTHING",
                params![format!("target:{}", scope.trim_end_matches('/'))],
            )?;
        }
        let mut stack = vec![base];
        // Folders indexed on request stay in the map on any sync that covers them.
        for extra in explicit_roots(&self.conn) {
            if !(scope.is_empty() || format!("{extra}/").starts_with(&scope)) {
                continue;
            }
            let dir = join_rel(&root, &extra);
            // A real folder: no link anywhere on the way (the root is canonical already).
            let real_folder = fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir())
                && fs::canonicalize(&dir).is_ok_and(|real| real == dir);
            if real_folder {
                stack.push(dir);
            }
        }
        while let Some(dir) = stack.pop() {
            let Ok(real) = fs::canonicalize(&dir) else {
                unreadable.push(format!("{}/", relative(&root, &dir)));
                continue;
            };
            if !visited.insert(real) {
                continue;
            }
            let Ok(entries) = fs::read_dir(&dir) else {
                unreadable.push(format!("{}/", relative(&root, &dir)));
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(metadata) = fs::symlink_metadata(&path) else {
                    continue;
                };
                // links could escape the root or loop; only real files and folders are indexed
                if metadata.file_type().is_symlink() {
                    continue;
                }
                if metadata.is_dir() {
                    if !skipped_dir(&path, &entry.file_name().to_string_lossy()) {
                        stack.push(path);
                    }
                    continue;
                }
                if !metadata.is_file() {
                    continue;
                }
                if entry.file_name() == "Cargo.toml" && metadata.len() <= MAX_FILE_BYTES {
                    if let Ok(text) = fs::read_to_string(&path) {
                        let name = resolve::cargo_package_name(&text).unwrap_or_default();
                        manifests.push((relative(&root, &path), name));
                    }
                    continue;
                }
                if resolve::is_config_name(&entry.file_name().to_string_lossy()) {
                    if metadata.len() <= MAX_FILE_BYTES {
                        if let Ok(bytes) = fs::read(&path) {
                            configs.push((relative(&root, &path), hash_of(&bytes)));
                        }
                    }
                    continue;
                }
                if !extract::is_supported(&path.to_string_lossy()) {
                    continue;
                }
                let rel = relative(&root, &path);
                let mtime = mtime_nanos(&metadata);
                let size = metadata.len() as i64;
                if metadata.len() > MAX_FILE_BYTES {
                    report.skipped += 1;
                    continue;
                }
                let before = prior.get(&rel).cloned();
                let racy = now.saturating_sub(mtime) < RACY_WINDOW_NANOS;
                if let Some((mtime_before, size_before, _)) = &before {
                    if *mtime_before == mtime && *size_before == size && !racy {
                        seen.insert(rel);
                        report.unchanged += 1;
                        continue;
                    }
                }
                let Ok(bytes) = fs::read(&path) else {
                    continue;
                };
                let source = match String::from_utf8(bytes) {
                    Ok(text) if !text.as_bytes().contains(&0) => text,
                    _ => {
                        report.skipped += 1;
                        continue;
                    }
                };
                let hash = hash_of(source.as_bytes());
                seen.insert(rel.clone());
                if let Some((_, _, hash_before)) = &before {
                    if *hash_before == hash {
                        self.conn.execute(
                            "UPDATE files SET mtime = ?2, size = ?3 WHERE path = ?1",
                            params![rel, mtime, size],
                        )?;
                        report.unchanged += 1;
                        continue;
                    }
                } else {
                    membership_changed = true;
                }
                let old_exports = self.export_names(&rel)?;
                let old_mods = self.module_decls(&rel)?;
                self.reindex(&rel, mtime, size, &hash, &source)?;
                if self.module_decls(&rel)? != old_mods {
                    rust_modules_changed = true;
                }
                let new_exports = self.export_names(&rel)?;
                export_names.extend(old_exports.symmetric_difference(&new_exports).cloned());
                changed.push(rel);
                report.indexed += 1;
            }
        }
        let mut removed: Vec<String> = prior
            .keys()
            .filter(|path| {
                path.starts_with(&scope)
                    && !seen.contains(*path)
                    && !unreadable.iter().any(|dir| path.starts_with(dir.as_str()))
            })
            .cloned()
            .collect();
        removed.sort();
        let touched: Vec<String> = changed.iter().chain(removed.iter()).cloned().collect();
        let mut dependents = resolve::dependents_of(&self.conn, &touched)?;
        dependents.extend(resolve::pointing_into(&self.conn, &removed)?);
        for path in &removed {
            export_names.extend(self.export_names(path)?);
            self.forget(path)?;
            membership_changed = true;
            report.removed += 1;
        }
        let configs_changed = self.record_configs(&scope, &configs)?;
        // A package renamed in its Cargo.toml changes what `use <package>::...` means:
        // its Rust files resolve again.
        for (manifest, name) in &manifests {
            let key = format!("cargo:{manifest}");
            let before: Option<String> = self
                .conn
                .query_row("SELECT value FROM meta WHERE key = ?1", params![key], |r| {
                    r.get(0)
                })
                .ok();
            if before.as_deref() != Some(name.as_str()) {
                self.conn.execute(
                    "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = ?2",
                    params![key, name],
                )?;
                if before.is_some() {
                    let package = manifest.trim_end_matches("Cargo.toml");
                    for path in prior.keys().chain(seen.iter()) {
                        if path.starts_with(package)
                            && path.ends_with(".rs")
                            && !changed.contains(path)
                        {
                            changed.push(path.clone());
                        }
                    }
                }
            }
        }
        let plan = resolve::Plan {
            changed,
            removed,
            dependents,
            export_names: export_names.into_iter().collect(),
            membership_changed,
            everything: configs_changed,
            from_hook: false,
            rust_modules_changed,
        };
        report.resolved = resolve::run(&self.conn, &root, &plan)?;
        tx.commit()?;
        Ok(report)
    }

    /// Second pass for Rust (see `scip`), after `sync`: for each outermost Cargo project
    /// that overlaps the synced folder, rust-analyzer runs again only when the project's
    /// `.rs` files, manifests or lock file changed; otherwise the cached links are
    /// applied to the calls still unresolved (a hook edit may have re-resolved a file).
    /// `ELO_MAP_SCIP=0` turns it off; `ELO_MAP_SCIP_TIMEOUT` (seconds, default 300).
    pub fn scip_pass(
        &mut self,
        root: &Path,
        target: Option<&Path>,
        fresh: bool,
        report: &mut SyncReport,
    ) -> Result<(), MapError> {
        if std::env::var("ELO_MAP_SCIP").is_ok_and(|value| value.trim() == "0") {
            return Ok(());
        }
        let fresh =
            fresh || std::env::var("ELO_MAP_SCIP_FRESH").is_ok_and(|value| value.trim() == "1");
        let timeout = std::env::var("ELO_MAP_SCIP_TIMEOUT")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|secs| *secs > 0)
            .unwrap_or(300);
        let root = fs::canonicalize(root)?;
        let base = resolve_base(&root, target)?;
        let scope = scope_prefix(&root, &base);
        let manifests: Vec<String> = {
            let mut stmt = self
                .conn
                .prepare("SELECT substr(key, 7) FROM meta WHERE key LIKE 'cargo:%' ORDER BY key")?;
            let rows = stmt.query_map(params![], |row| row.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .filter(|manifest| join_rel(&root, manifest).is_file())
                .collect()
        };
        let dirs: Vec<String> = manifests
            .iter()
            .map(|manifest| manifest.trim_end_matches("Cargo.toml").to_string())
            .collect();
        let outer: Vec<&String> = dirs
            .iter()
            .filter(|dir| {
                !dirs
                    .iter()
                    .any(|other| other != *dir && dir.starts_with(other.as_str()))
            })
            .filter(|dir| dir.starts_with(&scope) || scope.starts_with(dir.as_str()))
            .collect();
        // A project whose manifest went, or that is now inside an outer one, keeps
        // its cache and its links: tree-sitter resolves its files again and the cache
        // goes, so no link of it survives.
        let orphans: Vec<String> = {
            let mut stmt = self
                .conn
                .prepare("SELECT substr(key, 6) FROM meta WHERE key LIKE 'scip:%' ORDER BY key")?;
            let rows = stmt.query_map(params![], |row| row.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .filter(|dir| !outer.contains(&dir))
                .filter(|dir| dir.starts_with(&scope) || scope.starts_with(dir.as_str()))
                .collect()
        };
        for dir in orphans {
            report.resolved += self.resolve_rust_project(&root, &dir)?;
            self.conn.execute(
                "DELETE FROM meta WHERE key = ?1",
                params![format!("scip:{dir}")],
            )?;
        }
        let mut bin: Option<Option<PathBuf>> = None;
        for dir in outer {
            let mapped: bool = self.conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM files WHERE substr(path, 1, length(?1)) = ?1 AND path LIKE '%.rs')",
                params![dir],
                |row| row.get(0),
            )?;
            if !mapped {
                continue;
            }
            // what rust-analyzer reads is the disk, not the map: fingerprint the disk
            let sources = rust_sources(&root, dir);
            let fingerprint = fingerprint_of(&sources);
            let key = format!("scip:{dir}");
            let cached: Option<ScipCache> = self
                .conn
                .query_row(
                    "SELECT value FROM meta WHERE key = ?1",
                    params![key],
                    |row| row.get::<_, String>(0),
                )
                .ok()
                .and_then(|text| serde_json::from_str(&text).ok());
            let now = now_nanos() / 1_000_000_000;
            let previous_links = cached.as_ref().is_some_and(|cache| !cache.links.is_empty());
            // The fingerprint cannot see every input of a build (a variable a build
            // script reads, a file in a tool folder): a result is trusted for a day at
            // most, and `--scip-fresh` runs it anyway. A failure is retried after an
            // hour (not on every sync: a timeout costs minutes).
            let reusable = cached.filter(|cache| {
                let age = now.saturating_sub(cache.at);
                !fresh
                    && cache.fingerprint == fingerprint
                    && age < SCIP_MAX_AGE_SECS
                    && (cache.error.is_none() || age < SCIP_RETRY_SECS)
            });
            let cache = match reusable {
                Some(cache) => cache,
                None => {
                    // too many files to tell an edit from none: no run, and the links of
                    // an earlier run go; retried after an hour like any failure
                    if sources.contains_key(UNBOUNDED) {
                        report.scip_failed += 1;
                        if previous_links {
                            report.resolved += self.resolve_rust_project(&root, dir)?;
                        }
                        self.store_scip_cache(
                            &key,
                            &ScipCache {
                                fingerprint,
                                at: now,
                                error: Some(format!(
                                    "over {SOURCES_MAX} files and folders to fingerprint"
                                )),
                                hashes: std::collections::BTreeMap::new(),
                                links: Vec::new(),
                            },
                        )?;
                        continue;
                    }
                    let Some(bin) = bin.get_or_insert_with(super::scip::available).clone() else {
                        report.scip_missing = true;
                        // the links of an earlier run may no longer hold: without
                        // rust-analyzer to check them, they go (tree-sitter alone), and so
                        // does the cache, so the next sync looks for rust-analyzer again
                        if previous_links {
                            report.resolved += self.resolve_rust_project(&root, dir)?;
                            self.conn
                                .execute("DELETE FROM meta WHERE key = ?1", params![key])?;
                        }
                        continue;
                    };
                    // any change but a lock file's means the index matches neither
                    // version
                    let unlocked = |sources: &std::collections::BTreeMap<String, String>| {
                        sources
                            .iter()
                            .filter(|(path, _)| {
                                *path != "Cargo.lock" && !path.ends_with("/Cargo.lock")
                            })
                            .map(|(path, hash)| (path.clone(), hash.clone()))
                            .collect::<Vec<_>>()
                    };
                    // A lock file that changed while it ran leaves it unknown which one
                    // the index used: run once more with the lock now in place; a second
                    // change is an edit.
                    let mut before = sources;
                    let mut second = false;
                    let (result, after, edited) = loop {
                        let started = std::time::Instant::now();
                        let result = super::scip::index(
                            &bin,
                            &root,
                            &join_rel(&root, dir),
                            Duration::from_secs(timeout),
                        );
                        report.scip_ms += started.elapsed().as_millis() as u64;
                        report.scip_ran += 1;
                        let after = rust_sources(&root, dir);
                        let edited = unlocked(&after) != unlocked(&before);
                        // any change of a lock (one appearing included: rust-analyzer
                        // does not write the project's own)
                        let lock_moved = !edited && after != before;
                        if lock_moved && !second && result.is_ok() {
                            second = true;
                            before = after;
                            continue;
                        }
                        break (result, after, edited || lock_moved);
                    };
                    let fingerprint = fingerprint_of(&after);
                    let sources = after;
                    // Edges a previous run added stay until their file is resolved again;
                    // its answer may have changed with files elsewhere, so tree-sitter
                    // resolves the whole project again before the new links apply (and
                    // also when the disk changed while it ran: then no link applies, and
                    // the old ones must go).
                    report.resolved += self.resolve_rust_project(&root, dir)?;
                    if edited {
                        // edited while it ran: the index matches neither version, and
                        // the cache of an earlier run goes too (it may be what a
                        // `--scip-fresh` run was meant to replace)
                        report.scip_failed += 1;
                        self.conn
                            .execute("DELETE FROM meta WHERE key = ?1", params![key])?;
                        continue;
                    }
                    let (links, error) = match result {
                        Ok(links) => (links, None),
                        Err(error) => {
                            report.scip_failed += 1;
                            (Vec::new(), Some(error))
                        }
                    };
                    let cache = ScipCache {
                        fingerprint,
                        at: now,
                        error,
                        hashes: sources
                            .into_iter()
                            .filter(|(path, _)| path.ends_with(".rs"))
                            .collect(),
                        links,
                    };
                    self.store_scip_cache(&key, &cache)?;
                    cache
                }
            };
            let tx = self.conn.unchecked_transaction()?;
            report.scip_linked += super::scip::apply(&tx, &cache.links, &cache.hashes)?;
            tx.commit()?;
        }
        Ok(())
    }

    /// Keeps `cache` in `meta` under `key`.
    fn store_scip_cache(&self, key: &str, cache: &ScipCache) -> Result<(), MapError> {
        let text =
            serde_json::to_string(cache).map_err(|error| MapError::Json(error.to_string()))?;
        self.conn.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = ?2",
            params![key, text],
        )?;
        Ok(())
    }

    /// Tree-sitter resolves every mapped `.rs` file of the Cargo project in `dir` again,
    /// which drops the edges an earlier rust-analyzer run added there.
    fn resolve_rust_project(&self, root: &Path, dir: &str) -> Result<usize, MapError> {
        let rust_files: Vec<String> = {
            let mut stmt = self.conn.prepare(
                "SELECT path FROM files WHERE substr(path, 1, length(?1)) = ?1 AND path LIKE '%.rs' ORDER BY path",
            )?;
            let rows = stmt.query_map(params![dir], |row| row.get(0))?;
            rows.collect::<Result<_, _>>()?
        };
        let tx = self.conn.unchecked_transaction()?;
        let plan = resolve::Plan {
            changed: rust_files,
            removed: Vec::new(),
            dependents: Vec::new(),
            export_names: Vec::new(),
            membership_changed: false,
            everything: false,
            from_hook: false,
            rust_modules_changed: false,
        };
        let resolved = resolve::run(&tx, root, &plan)?;
        tx.commit()?;
        Ok(resolved)
    }

    /// path -> (mtime, size, hash) of every indexed file.
    fn stored_files(&self) -> Result<HashMap<String, (i64, i64, String)>, MapError> {
        let mut stmt = self
            .conn
            .prepare("SELECT path, mtime, size, hash FROM files")?;
        let rows = stmt.query_map(params![], |row| {
            Ok((row.get(0)?, (row.get(1)?, row.get(2)?, row.get(3)?)))
        })?;
        let mut out = HashMap::new();
        for row in rows {
            let (path, value) = row?;
            out.insert(path, value);
        }
        Ok(out)
    }

    fn export_names(&self, file: &str) -> Result<HashSet<String>, MapError> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT exported FROM raw_exports WHERE file = ?1")?;
        let rows = stmt.query_map(params![file], |row| row.get::<_, String>(0))?;
        let mut out = HashSet::new();
        for row in rows {
            out.insert(row?);
        }
        Ok(out)
    }

    /// Stores the hash of every tsconfig seen; true when any differs from the last sync.
    fn record_configs(&self, scope: &str, seen: &[(String, String)]) -> Result<bool, MapError> {
        let mut changed = false;
        let mut previous: Vec<(String, String)> = Vec::new();
        {
            let mut stmt = self
                .conn
                .prepare("SELECT key, value FROM meta WHERE key LIKE 'config:%'")?;
            let rows = stmt.query_map(params![], |row| Ok((row.get(0)?, row.get(1)?)))?;
            for row in rows {
                previous.push(row?);
            }
        }
        for (path, hash) in seen {
            let key = format!("config:{path}");
            let before = previous.iter().find(|(k, _)| *k == key);
            if before.map(|(_, v)| v) != Some(hash) {
                changed = true;
                self.conn.execute(
                    "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = ?2",
                    params![key, hash],
                )?;
            }
        }
        for (key, _) in &previous {
            let path = key.trim_start_matches("config:");
            if path.starts_with(scope) && !seen.iter().any(|(p, _)| p == path) {
                changed = true;
                self.conn
                    .execute("DELETE FROM meta WHERE key = ?1", params![key])?;
            }
        }
        Ok(changed)
    }

    /// What a Rust file contributes to resolution elsewhere: its top-level `mod x;`
    /// declarations and the (kind, name, container) of its entities. When this changes,
    /// calls in other files may resolve differently (a new or vanished `Foo` makes another
    /// one ambiguous or certain), so the package resolves again; edits that only move or
    /// change bodies keep it equal.
    fn module_decls(&self, rel: &str) -> Result<Vec<String>, MapError> {
        if !rel.ends_with(".rs") {
            return Ok(Vec::new());
        }
        // A list, not a set: two `#[cfg]` twins named alike count twice.
        let mut out = Vec::new();
        // Every `mod` and glob `use`, and the named `use`s an `impl` path goes through:
        // they decide which type a method belongs to. Adding an ordinary import is not
        // structural.
        let mut stmt = self.conn.prepare_cached(
            "SELECT name FROM raw_locals WHERE file = ?1 AND name LIKE '#impl:%'",
        )?;
        let mut impl_heads: HashSet<String> = HashSet::new();
        for row in stmt.query_map(params![rel], |row| row.get::<_, String>(0))? {
            let path = row?;
            let head = path["#impl:".len()..]
                .split('|')
                .next()
                .unwrap_or_default()
                .split("::")
                .next()
                .unwrap_or_default()
                .to_string();
            impl_heads.insert(head);
        }
        let mut stmt = self
            .conn
            .prepare_cached("SELECT kind, local, imported FROM raw_bindings WHERE file = ?1")?;
        let rows = stmt.query_map(params![rel], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (kind, local, imported) = row?;
            if kind != "named" || impl_heads.contains(&local) {
                out.push(format!("{kind} {local} = {imported}"));
            }
        }
        // Each entity with the `impl` path of its block (methods) and the inline `mod` it
        // sits in, kept together.
        let mut stmt = self.conn.prepare_cached(
            "SELECT e.kind, e.name, COALESCE(e.container, '') || COALESCE(' ' || l.name, '') \
             || CASE WHEN instr(e.parent_id, '#mod:') > 0 \
             THEN ' in ' || substr(e.parent_id, instr(e.parent_id, '#mod:')) ELSE '' END \
             FROM entities e LEFT JOIN raw_locals l ON l.file = e.file AND l.scope_id = e.id \
             AND l.name LIKE '#impl:%' WHERE e.file = ?1",
        )?;
        let rows = stmt.query_map(params![rel], |row| {
            Ok(format!(
                "{} {} in {}",
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?
            ))
        })?;
        for row in rows {
            out.push(row?);
        }
        out.sort();
        Ok(out)
    }

    fn reindex(
        &self,
        rel: &str,
        mtime: i64,
        size: i64,
        hash: &str,
        source: &str,
    ) -> Result<(), MapError> {
        let extracted = extract::parse(rel, source);
        let tx = &self.conn;
        for table in [
            "entities",
            "raw_calls",
            "raw_imports",
            "raw_bindings",
            "raw_exports",
            "raw_locals",
        ] {
            tx.execute(
                &format!("DELETE FROM {table} WHERE file = ?1"),
                params![rel],
            )?;
        }
        if let Some(extracted) = extracted {
            {
                let mut insert = tx.prepare_cached(
                    "INSERT OR REPLACE INTO entities (id, file, kind, name, line, container, parent_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                )?;
                for entity in &extracted.entities {
                    insert.execute(params![
                        entity.id,
                        entity.file,
                        entity.kind.as_str(),
                        entity.name,
                        entity.line as i64,
                        entity.container,
                        entity.parent_id
                    ])?;
                }
            }
            {
                let mut insert = tx.prepare_cached(
                    "INSERT INTO raw_calls (file, name, line, owner, owner_id, shape, class) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                )?;
                for call in &extracted.calls {
                    insert.execute(params![
                        rel,
                        call.name,
                        call.line as i64,
                        call.owner,
                        call.owner_id,
                        call.shape,
                        call.class
                    ])?;
                }
            }
            for import in &extracted.imports {
                tx.execute(
                    "INSERT INTO raw_imports (file, spec, names, line) VALUES (?1, ?2, ?3, ?4)",
                    params![rel, import.spec, import.names.join(","), import.line as i64],
                )?;
                for binding in &import.bindings {
                    tx.execute(
                        "INSERT INTO raw_bindings (file, local, spec, imported, kind, line) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        params![
                            rel,
                            binding.local,
                            import.spec,
                            binding.imported,
                            binding.kind,
                            import.line as i64
                        ],
                    )?;
                }
            }
            for export in &extracted.exports {
                tx.execute(
                    "INSERT INTO raw_exports (file, exported, local, spec, kind, line) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        rel,
                        export.exported,
                        export.local,
                        export.spec,
                        export.kind,
                        export.line as i64
                    ],
                )?;
            }
            for local in &extracted.locals {
                tx.execute(
                    "INSERT INTO raw_locals (file, scope_id, name) VALUES (?1, ?2, ?3)",
                    params![rel, local.scope_id, local.name],
                )?;
            }
        }
        tx.execute(
            "INSERT INTO files (path, mtime, size, hash) VALUES (?1, ?2, ?3, ?4) ON CONFLICT(path) DO UPDATE SET mtime = ?2, size = ?3, hash = ?4",
            params![rel, mtime, size, hash],
        )?;
        Ok(())
    }

    fn forget(&self, path: &str) -> Result<(), MapError> {
        for table in [
            "entities",
            "raw_calls",
            "raw_imports",
            "raw_bindings",
            "raw_exports",
            "raw_locals",
            "unresolved",
        ] {
            self.conn.execute(
                &format!("DELETE FROM {table} WHERE file = ?1"),
                params![path],
            )?;
        }
        self.conn.execute(
            "DELETE FROM edges WHERE src_file = ?1 OR dst_file = ?1",
            params![path],
        )?;
        self.conn
            .execute("DELETE FROM files WHERE path = ?1", params![path])?;
        Ok(())
    }

    pub fn entities_for_file(&self, file: &str) -> Result<Vec<Entity>, MapError> {
        let mut hits = self.query_entities(
            "SELECT id, kind, name, file, line, container FROM entities WHERE file = ?1 ORDER BY line LIMIT 1000",
            params![file],
        )?;
        if hits.is_empty() {
            hits = self.query_entities(
                "SELECT id, kind, name, file, line, container FROM entities WHERE file LIKE ?1 ESCAPE '\\' ORDER BY file, line LIMIT 1000",
                params![format!("%/{}", like_escape(file))],
            )?;
        }
        Ok(hits)
    }

    pub fn entities_containing(&self, name: &str) -> Result<Vec<Entity>, MapError> {
        use rusqlite::functions::FunctionFlags;
        let key = crate::identifiers::map_key(name);
        // Only separators (`_`, `-`): a folded key would be empty and match every name.
        if key.is_empty() {
            return self.query_entities(
                "SELECT id, kind, name, file, line, container FROM entities WHERE name LIKE ?1 ESCAPE '\\' ORDER BY file, line LIMIT 1000",
                params![format!("%{}%", like_escape(name))],
            );
        }
        self.conn.create_scalar_function(
            "elo_map_key",
            1,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            |ctx| Ok(crate::identifiers::map_key(&ctx.get::<String>(0)?)),
        )?;
        self.query_entities(
            "SELECT id, kind, name, file, line, container FROM entities
             WHERE instr(elo_map_key(name), ?1) > 0
             ORDER BY (name = ?2) DESC, (instr(name, ?2) > 0) DESC, file, line LIMIT 1000",
            params![key, name],
        )
    }

    /// Raw calls of the entity `owner`; a callback also matches without its `@L<line>` suffix.
    pub fn raw_calls(&self, owner: &str) -> Result<Vec<(String, u32)>, MapError> {
        let mut stmt = self.conn.prepare(
            "SELECT name, line FROM raw_calls WHERE owner = ?1 OR owner LIKE ?2 ESCAPE '\\' ORDER BY file, line",
        )?;
        let rows = stmt.query_map(
            params![owner, format!("{}@L%", like_escape(owner))],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        )?;
        let mut out = Vec::new();
        for row in rows {
            let (name, line) = row?;
            out.push((name, line as u32));
        }
        Ok(out)
    }

    /// Which of `files` changed on disk since they were indexed (mtime and size only).
    pub fn stale_among(&self, root: &Path, files: &[String]) -> Result<Vec<String>, MapError> {
        let mut out = Vec::new();
        let mut stmt = self
            .conn
            .prepare_cached("SELECT mtime, size FROM files WHERE path = ?1")?;
        for file in files {
            let mut rows = stmt.query_map(params![file], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
            })?;
            let Some(row) = rows.next() else { continue };
            let (mtime, size) = row?;
            if !is_fresh(&root.join(file), mtime, size) {
                out.push(file.clone());
            }
        }
        Ok(out)
    }

    /// (indexed files, files whose mtime or size differ from the index); never reads file contents.
    pub fn counts(&self, root: &Path) -> Result<(usize, usize), MapError> {
        let mut stmt = self.conn.prepare("SELECT path, mtime, size FROM files")?;
        let rows = stmt.query_map(params![], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?;
        let mut indexed = 0;
        let mut stale = 0;
        for row in rows {
            let (path, mtime, size) = row?;
            indexed += 1;
            if !is_fresh(&root.join(&path), mtime, size) {
                stale += 1;
            }
        }
        Ok((indexed, stale))
    }

    fn query_entities(
        &self,
        sql: &str,
        args: impl rusqlite::Params,
    ) -> Result<Vec<Entity>, MapError> {
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map(args, entity_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }
}

fn is_fresh(path: &Path, mtime: i64, size: i64) -> bool {
    match fs::symlink_metadata(path) {
        Ok(metadata) => mtime_nanos(&metadata) == mtime && metadata.len() as i64 == size,
        Err(_) => false,
    }
}

/// Escapes `%`, `_` and `\` for a `LIKE ... ESCAPE '\'` pattern.
pub(super) fn like_escape(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn entity_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Entity> {
    let kind: String = row.get(1)?;
    let line: i64 = row.get(4)?;
    Ok(Entity {
        id: row.get(0)?,
        kind: Kind::parse(&kind).unwrap_or(Kind::Function),
        name: row.get(2)?,
        file: row.get(3)?,
        line: line as u32,
        container: row.get(5)?,
        parent_id: None,
    })
}

fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// The sync folder as an absolute path inside `root`; errors when it escapes the root.
fn resolve_base(root: &Path, target: Option<&Path>) -> Result<PathBuf, MapError> {
    let Some(target) = target.filter(|p| !p.as_os_str().is_empty()) else {
        return Ok(root.to_path_buf());
    };
    let shown = target.display();
    let canonical = fs::canonicalize(root.join(target)).map_err(|error| {
        MapError::Invalid(format!("target '{shown}' could not be opened: {error}"))
    })?;
    if canonical.strip_prefix(root).is_err() {
        return Err(MapError::Invalid(format!(
            "target '{shown}' is outside the project root ({})",
            root.display()
        )));
    }
    if !canonical.is_dir() {
        return Err(MapError::Invalid(format!(
            "target '{shown}' is not a folder"
        )));
    }
    Ok(canonical)
}

/// Prefix (`dir/`) that the paths under `base` share; empty for the whole root.
fn scope_prefix(root: &Path, base: &Path) -> String {
    let rel = relative(root, base);
    if rel.is_empty() {
        String::new()
    } else {
        format!("{rel}/")
    }
}

fn mtime_nanos(metadata: &fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|delta| delta.as_nanos() as i64)
        .unwrap_or(0)
}

fn now_nanos() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|delta| delta.as_nanos() as i64)
        .unwrap_or(0)
}

fn hash_of(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for &byte in digest.iter() {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// What `scip_pass` keeps per Cargo project in `meta` (`scip:<folder>`): the
/// fingerprint of its sources when rust-analyzer last ran, and the links it found.
#[derive(serde::Serialize, serde::Deserialize)]
struct ScipCache {
    fingerprint: String,
    /// When rust-analyzer ran (seconds since the epoch).
    #[serde(default)]
    at: i64,
    /// Content hash of each `.rs` file rust-analyzer read; a link applies only while
    /// the map holds that same version of both of its files.
    #[serde(default)]
    hashes: std::collections::BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    links: Vec<super::scip::Link>,
}

/// Hidden folders `rust_sources` does not walk: version control, editors, agents,
/// environments and caches, never read by `include!` and often written meanwhile.
const TOOL_HIDDEN: &[&str] = &[
    ".git",
    ".elo",
    ".hg",
    ".svn",
    ".jj",
    ".idea",
    ".vscode",
    ".fleet",
    ".zed",
    ".venv",
    ".direnv",
    ".cache",
    ".next",
    ".turbo",
    ".nuxt",
    ".parcel-cache",
    ".pnpm-store",
    ".yarn",
    ".gradle",
    ".tox",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
];

/// Most entries `rust_sources` records before it gives up (a link to a huge folder).
const SOURCES_MAX: usize = 200_000;
/// Key `rust_sources` adds when it gave up: the cache is then never reused.
const UNBOUNDED: &str = "!unbounded";

/// A rust-analyzer result is reused for this many seconds at most.
const SCIP_MAX_AGE_SECS: i64 = 24 * 3600;

/// A failed rust-analyzer run is retried after this many seconds.
const SCIP_RETRY_SECS: i64 = 3600;

/// Every file under the folder `dir` (relative, ending in `/` or empty), as
/// rust-analyzer will find them on disk: path -> content hash (`.rs`, `Cargo.toml`,
/// `Cargo.lock`) or size and modification time (anything else).
/// Unlike the map, it enters hidden folders (an `include!` may read
/// `.generated/x.rs`), except those of tools and caches (`TOOL_HIDDEN`: written while
/// rust-analyzer runs, they would look like an edit), and follows links, to files and to
/// folders, inside the project or not (rust-analyzer reads through them); a folder
/// already on the way down (a loop) counts by where its link points. Only regular files
/// are read; anything else (a FIFO, a device) counts by its kind. It skips build output
/// and caches and worktree copies, as the map does, and the folders `CARGO_TARGET_DIR`
/// and `CARGO_HOME` name. Past `SOURCES_MAX` entries it stops
/// and adds `UNBOUNDED`: then rust-analyzer does not run (an edit could go unseen).
fn rust_sources(root: &Path, dir: &str) -> std::collections::BTreeMap<String, String> {
    let mut out = std::collections::BTreeMap::new();
    let start = join_rel(root, dir);
    let real_start = fs::canonicalize(&start).unwrap_or_else(|_| start.clone());
    let cargo_dirs = cargo_dirs(&real_start);
    // each folder to walk, with the real paths of the folders above it (loop check)
    let mut stack: Vec<(PathBuf, std::rc::Rc<Vec<PathBuf>>)> =
        vec![(start, std::rc::Rc::new(vec![real_start.clone()]))];
    // every entry seen, folders included (the cap), and the path dependencies outside
    // the project already queued
    let mut visited = 0usize;
    let mut outside_deps: HashSet<PathBuf> = HashSet::new();
    while let Some((folder, above)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited > SOURCES_MAX {
                out.insert(UNBOUNDED.to_string(), String::new());
                return out;
            }
            let path = entry.path();
            let Ok(link) = fs::symlink_metadata(&path) else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().to_string();
            let is_link = link.file_type().is_symlink();
            let target = if is_link {
                fs::read_link(&path)
                    .map(|target| target.display().to_string())
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let metadata = if is_link {
                match fs::metadata(&path) {
                    Ok(metadata) => metadata,
                    // dangling: only where it points
                    Err(_) => {
                        out.insert(relative(root, &path), format!("!link:{target}"));
                        continue;
                    }
                }
            } else {
                link
            };
            if metadata.is_dir() {
                if not_a_source_dir(&path, &name) {
                    continue;
                }
                let Ok(real) = fs::canonicalize(&path) else {
                    continue;
                };
                // Cargo's own output and home, wherever they are set to live
                if cargo_dirs.contains(&real) {
                    continue;
                }
                if is_link {
                    out.insert(relative(root, &path), format!("!link:{target}"));
                }
                if above.contains(&real) {
                    continue;
                }
                let mut chain = (*above).clone();
                chain.push(real);
                stack.push((path, std::rc::Rc::new(chain)));
                continue;
            }
            if !metadata.is_file() {
                out.insert(relative(root, &path), "!special".to_string());
                continue;
            }
            // Sources and manifests by content; any other file (what `include!`,
            // `include_str!` or a build script may read) by size and modification time.
            let hash = if name.ends_with(".rs") || name == "Cargo.toml" || name == "Cargo.lock" {
                let bytes = read_regular(&path).unwrap_or_default();
                // a path dependency outside the project is read by rust-analyzer too
                if name == "Cargo.toml" {
                    for dep in path_dependencies(&path, &bytes) {
                        // outside the project, or inside a folder the walk skips
                        // (`vendor/`, say): walked from the dependency itself
                        let walked = dep.starts_with(&real_start)
                            && dep
                                .strip_prefix(&real_start)
                                .map(|rest| {
                                    let mut at = real_start.clone();
                                    rest.components().all(|part| {
                                        at.push(part);
                                        let name = part.as_os_str().to_string_lossy();
                                        !not_a_source_dir(&at, &name) && !cargo_dirs.contains(&at)
                                    })
                                })
                                .unwrap_or(false);
                        if !walked && outside_deps.insert(dep.clone()) {
                            stack.push((dep.clone(), std::rc::Rc::new(vec![dep])));
                        }
                    }
                }
                hash_of(&bytes)
            } else {
                format!("{}:{}", metadata.len(), mtime_nanos(&metadata))
            };
            out.insert(relative(root, &path), hash);
        }
    }
    // what else changes how rust-analyzer resolves without touching a source: Cargo
    // configuration and toolchain files in the folder and above it, and the flags
    let mut folder = Some(join_rel(root, dir));
    while let Some(current) = folder {
        for name in [
            ".cargo/config.toml",
            ".cargo/config",
            "rust-toolchain.toml",
            "rust-toolchain",
        ] {
            if let Some(bytes) = read_regular(&current.join(name)) {
                out.insert(
                    format!("!config:{}", current.join(name).display()),
                    hash_of(&bytes),
                );
            }
        }
        folder = current.parent().map(Path::to_path_buf);
    }
    // Cargo's own configuration, wherever the project lives
    for home in cargo_homes() {
        for name in ["config.toml", "config"] {
            if let Some(bytes) = read_regular(&home.join(name)) {
                out.insert(
                    format!("!config:{}", home.join(name).display()),
                    hash_of(&bytes),
                );
            }
        }
    }
    for var in [
        "RUSTFLAGS",
        "CARGO_ENCODED_RUSTFLAGS",
        "CARGO_BUILD_TARGET",
        "RUSTUP_TOOLCHAIN",
        "CARGO_TARGET_DIR",
        "CARGO_BUILD_TARGET_DIR",
    ] {
        if let Ok(value) = std::env::var(var) {
            out.insert(format!("!env:{var}"), hash_of(value.as_bytes()));
        }
    }
    out
}

/// The bytes of `path` when it is (or links to) a regular file; never opens a FIFO or a
/// device, which could block or never end.
fn read_regular(path: &Path) -> Option<Vec<u8>> {
    if !fs::metadata(path).ok()?.is_file() {
        return None;
    }
    fs::read(path).ok()
}

/// The folders that `path = "..."` dependencies of the manifest at `manifest` name:
/// `[dependencies]`, `[dev-dependencies]`, `[build-dependencies]` (also under
/// `[target.*]`), `[workspace.dependencies]`, `[patch.*]` and `[replace]`; resolved
/// and real. Other tables (`[package.metadata]`, say) are not Cargo's to build.
fn path_dependencies(manifest: &Path, bytes: &[u8]) -> Vec<PathBuf> {
    fn deps(table: Option<&toml::Value>, out: &mut Vec<String>) {
        let Some(toml::Value::Table(table)) = table else {
            return;
        };
        for spec in table.values() {
            if let Some(toml::Value::String(path)) = spec.get("path") {
                out.push(path.clone());
            }
        }
    }
    fn kinds(table: &toml::Value, out: &mut Vec<String>) {
        for kind in ["dependencies", "dev-dependencies", "build-dependencies"] {
            deps(table.get(kind), out);
        }
    }
    let Some(folder) = manifest.parent() else {
        return Vec::new();
    };
    let Ok(value) = std::str::from_utf8(bytes)
        .map_err(|_| ())
        .and_then(|text| text.parse::<toml::Value>().map_err(|_| ()))
    else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    kinds(&value, &mut paths);
    if let Some(toml::Value::Table(targets)) = value.get("target") {
        for target in targets.values() {
            kinds(target, &mut paths);
        }
    }
    deps(
        value.get("workspace").and_then(|w| w.get("dependencies")),
        &mut paths,
    );
    if let Some(toml::Value::Table(patches)) = value.get("patch") {
        for source in patches.values() {
            deps(Some(source), &mut paths);
        }
    }
    deps(value.get("replace"), &mut paths);
    paths
        .into_iter()
        .filter_map(|path| fs::canonicalize(folder.join(path)).ok())
        .filter(|path| path.is_dir())
        .collect()
}

/// Folders `rust_sources` does not walk: tool and cache folders (`TOOL_HIDDEN`),
/// hidden worktrees, and what the map skips among the rest.
fn not_a_source_dir(path: &Path, name: &str) -> bool {
    if name.starts_with('.') {
        TOOL_HIDDEN
            .iter()
            .any(|skip| name.eq_ignore_ascii_case(skip))
            || linked_worktree(path)
    } else {
        skipped_dir(path, name)
    }
}

/// Where Cargo writes and keeps its own files, real paths: `CARGO_TARGET_DIR`,
/// `CARGO_BUILD_TARGET_DIR` and `CARGO_HOME` (relative to the current folder, as Cargo
/// reads them), and `build.target-dir` of every Cargo configuration it reads: in
/// `start` and the folders above it, in `CARGO_HOME` and in `~/.cargo` (relative to
/// the folder holding the `.cargo` folder, or to the home's parent).
fn cargo_dirs(start: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = ["CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR", "CARGO_HOME"]
        .iter()
        .filter_map(|var| env_path(var))
        .filter_map(|value| fs::canonicalize(value).ok())
        .collect();
    // (configuration file, folder its relative paths start from)
    let mut configs: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut folder = Some(start.to_path_buf());
    while let Some(current) = folder {
        for name in [".cargo/config.toml", ".cargo/config"] {
            configs.push((current.join(name), current.clone()));
        }
        folder = current.parent().map(Path::to_path_buf);
    }
    for home in cargo_homes() {
        let base = home.parent().map(Path::to_path_buf).unwrap_or_default();
        for name in ["config.toml", "config"] {
            configs.push((home.join(name), base.clone()));
        }
    }
    for (config, base) in configs {
        let Some(bytes) = read_regular(&config) else {
            continue;
        };
        let target = std::str::from_utf8(&bytes)
            .ok()
            .and_then(|text| text.parse::<toml::Value>().ok())
            .and_then(|value| {
                value
                    .get("build")
                    .and_then(|build| build.get("target-dir"))
                    .and_then(|dir| dir.as_str().map(str::to_string))
            });
        if let Some(real) = target.and_then(|dir| fs::canonicalize(base.join(dir)).ok()) {
            dirs.push(real);
        }
    }
    dirs
}

/// A variable naming a path, when set and not empty.
fn env_path(var: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(var).filter(|value| !value.is_empty())
}

/// Cargo's home folders whose configuration applies: `CARGO_HOME` (absolute, from the
/// current folder) and `~/.cargo`.
fn cargo_homes() -> Vec<PathBuf> {
    let mut homes: Vec<PathBuf> = Vec::new();
    if let Some(home) = env_path("CARGO_HOME").and_then(|value| std::path::absolute(value).ok()) {
        homes.push(home);
    }
    if let Some(home) = env_path("HOME") {
        homes.push(Path::new(&home).join(".cargo"));
    }
    homes
}

fn fingerprint_of(sources: &std::collections::BTreeMap<String, String>) -> String {
    let mut digest = Sha256::new();
    for (path, hash) in sources {
        digest.update(format!("{path}\0{hash}\n"));
    }
    hash_of(&digest.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_sources_sees_hidden_folders_and_links_but_not_git() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join(".generated")).unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::create_dir_all(root.join("target")).unwrap();
        fs::write(
            root.join("src/lib.rs"),
            "include!(\"../.generated/x.rs\");\n",
        )
        .unwrap();
        fs::write(root.join(".generated/x.rs"), "fn a() {}\n").unwrap();
        fs::write(root.join(".git/HEAD"), "ref\n").unwrap();
        fs::write(root.join("target/out.rs"), "fn b() {}\n").unwrap();
        let root = fs::canonicalize(root).unwrap();
        let before = rust_sources(&root, "");
        assert!(before.contains_key(".generated/x.rs"));
        assert!(before.contains_key("src/lib.rs"));
        assert!(!before.keys().any(|path| path.starts_with(".git/")));
        assert!(!before.keys().any(|path| path.starts_with("target/")));
        fs::write(root.join(".generated/x.rs"), "fn a2() {}\n").unwrap();
        let after = rust_sources(&root, "");
        assert_ne!(fingerprint_of(&before), fingerprint_of(&after));
    }

    #[cfg(unix)]
    #[test]
    fn rust_sources_follows_folder_links_stops_at_loops_and_never_reads_a_fifo() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join(".generated")).unwrap();
        fs::write(root.join(".generated/x.rs"), "fn a() {}\n").unwrap();
        fs::write(outside.path().join("types.rs"), "type T = A;\n").unwrap();
        fs::write(outside.path().join("y.rs"), "fn c() {}\n").unwrap();
        std::os::unix::fs::symlink(outside.path().join("y.rs"), root.join("src/y.rs")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("src/generated")).unwrap();
        std::os::unix::fs::symlink(root.join(".generated"), root.join("src/gen")).unwrap();
        std::os::unix::fs::symlink(root.join("src"), root.join("src/loop")).unwrap();
        let fifo = std::ffi::CString::new(
            root.join(".generated/input.rs")
                .to_string_lossy()
                .as_bytes(),
        )
        .unwrap();
        // SAFETY: plain syscall with a valid C string
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o644) }, 0);
        // a FIFO where Cargo's configuration goes must not block either
        fs::create_dir_all(root.join(".cargo")).unwrap();
        let config =
            std::ffi::CString::new(root.join(".cargo/config.toml").to_string_lossy().as_bytes())
                .unwrap();
        // SAFETY: plain syscall with a valid C string
        assert_eq!(unsafe { libc::mkfifo(config.as_ptr(), 0o644) }, 0);

        let before = rust_sources(&root, "");
        assert!(before.contains_key("src/y.rs"));
        assert!(before.contains_key("src/generated/types.rs"));
        assert!(before.contains_key("src/gen/x.rs"));
        assert!(before.contains_key(".generated/x.rs"));
        assert_eq!(
            before.get(".generated/input.rs").map(String::as_str),
            Some("!special")
        );
        assert!(before.contains_key("src/loop"));
        assert!(!before.keys().any(|path| path.starts_with("src/loop/")));
        assert!(!before.contains_key(UNBOUNDED));

        // a change behind a link to a folder outside the project counts
        fs::write(outside.path().join("types.rs"), "type T = Bee;\n").unwrap();
        let after = rust_sources(&root, "");
        assert_ne!(fingerprint_of(&before), fingerprint_of(&after));
    }

    #[test]
    fn rust_sources_skips_tool_folders_and_hidden_worktrees() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        for folder in [".idea", ".vscode", ".jj", ".venv", ".wt", "src"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        fs::write(root.join("src/lib.rs"), "fn a() {}\n").unwrap();
        fs::write(root.join(".idea/workspace.xml"), "x").unwrap();
        fs::write(root.join(".vscode/settings.json"), "{}").unwrap();
        fs::write(root.join(".jj/op"), "x").unwrap();
        fs::write(root.join(".venv/pyvenv.cfg"), "x").unwrap();
        fs::write(root.join(".wt/.git"), "gitdir: /repo/.git/worktrees/wt\n").unwrap();
        fs::write(root.join(".wt/lib.rs"), "fn b() {}\n").unwrap();
        let sources = rust_sources(&root, "");
        assert!(sources.contains_key("src/lib.rs"));
        for folder in [".idea/", ".vscode/", ".jj/", ".venv/", ".wt/"] {
            assert!(
                !sources.keys().any(|path| path.starts_with(folder)),
                "{folder} was walked"
            );
        }
    }

    #[test]
    fn rust_sources_follows_path_dependencies_outside_the_project() {
        let dir = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(dir.path()).unwrap();
        let root = base.join("app");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(base.join("dep/src")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[package.metadata.tool]\npath = \"../other\"\n\n[dependencies]\ndep = { path = \"../dep\" }\n\n[patch.crates-io]\nfork = { path = \"vendor/fork\" }\n",
        )
        .unwrap();
        fs::write(root.join("src/lib.rs"), "fn a() {}\n").unwrap();
        fs::write(
            base.join("dep/Cargo.toml"),
            "[package]\nname = \"dep\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        fs::write(base.join("dep/src/lib.rs"), "pub trait T {}\n").unwrap();
        fs::create_dir_all(base.join("other")).unwrap();
        fs::write(base.join("other/x.rs"), "fn o() {}\n").unwrap();
        fs::create_dir_all(root.join("vendor/fork/src")).unwrap();
        fs::write(root.join("vendor/fork/src/lib.rs"), "fn f() {}\n").unwrap();
        let before = rust_sources(&root, "");
        assert!(
            !before.keys().any(|path| path.contains("other/")),
            "a metadata path is not a dependency"
        );
        assert!(
            before.contains_key(
                &root
                    .join("vendor/fork/src/lib.rs")
                    .to_string_lossy()
                    .replace('\\', "/")
            ) || before.contains_key("vendor/fork/src/lib.rs")
        );
        let dep_lib = base
            .join("dep/src/lib.rs")
            .to_string_lossy()
            .replace('\\', "/");
        assert!(before.contains_key(&dep_lib), "{before:?}");
        fs::write(
            base.join("dep/src/lib.rs"),
            "pub trait T { fn go(&self) {} }\n",
        )
        .unwrap();
        let after = rust_sources(&root, "");
        assert_ne!(fingerprint_of(&before), fingerprint_of(&after));
    }
}
