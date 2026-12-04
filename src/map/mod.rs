//! Code map base: entities, store and queries (SPEC §7, part 1).

pub mod diff;
pub mod extract;
pub mod query;
pub mod refs;
pub mod resolve;
mod rust;
pub mod scip;
pub mod store;

use std::path::Path;

use serde::Serialize;

/// Kind of a code entity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    File,
    Function,
    Method,
    Class,
    Component,
    Callback,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::File => "file",
            Kind::Function => "function",
            Kind::Method => "method",
            Kind::Class => "class",
            Kind::Component => "component",
            Kind::Callback => "callback",
        }
    }

    pub fn parse(text: &str) -> Option<Kind> {
        Some(match text {
            "file" => Kind::File,
            "function" => Kind::Function,
            "method" => Kind::Method,
            "class" => Kind::Class,
            "component" => Kind::Component,
            "callback" => Kind::Callback,
            _ => return None,
        })
    }
}

/// One indexed entity.
#[derive(Debug, Clone, Serialize)]
pub struct Entity {
    pub id: String,
    pub kind: Kind,
    pub name: String,
    pub file: String,
    pub line: u32,
    pub container: Option<String>,
    #[serde(skip)]
    pub parent_id: Option<String>,
}

/// Outcome of one `map sync` run.
#[derive(Debug, Default, Clone, Copy)]
pub struct SyncReport {
    pub indexed: usize,
    pub unchanged: usize,
    pub removed: usize,
    /// Files left out: over the size limit, binary or not valid UTF-8.
    pub skipped: usize,
    /// Files whose references were (re)resolved in this run.
    pub resolved: usize,
    /// Rust calls linked by rust-analyzer (SCIP) that tree-sitter left unresolved.
    pub scip_linked: usize,
    /// Cargo projects rust-analyzer indexed in this run (unchanged ones reuse the cache).
    pub scip_ran: usize,
    /// Cargo projects where rust-analyzer failed or ran out of time.
    pub scip_failed: usize,
    /// Milliseconds spent running rust-analyzer.
    pub scip_ms: u64,
    /// Cargo projects to index but no working rust-analyzer installed.
    pub scip_missing: bool,
}

/// Options of `map sync`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SyncOptions {
    /// After tree-sitter, link the Rust calls it left unresolved with rust-analyzer.
    pub scip: bool,
    /// Run rust-analyzer even when its cached links look current (`--scip-fresh`).
    pub scip_fresh: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum MapError {
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("{0}")]
    Schema(String),
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Json(String),
}

/// Index `target` (default: the whole `root`), incrementally.
pub fn sync(root: &Path, target: Option<&Path>) -> Result<SyncReport, MapError> {
    sync_with(root, target, SyncOptions::default())
}

/// [`sync`] with options (the CLI turns rust-analyzer on).
pub fn sync_with(
    root: &Path,
    target: Option<&Path>,
    options: SyncOptions,
) -> Result<SyncReport, MapError> {
    let mut store = store::MapStore::open(root)?;
    let mut report = store.sync(root, target)?;
    if options.scip {
        store.scip_pass(root, target, options.scip_fresh, &mut report)?;
    }
    Ok(report)
}

/// Reindex only `file` in an existing map; a deleted file is removed.
/// Never creates or migrates a map. Relative paths are resolved from `root`.
pub fn sync_file(root: &Path, file: &Path) -> Result<(), MapError> {
    store::MapStore::sync_file(root, file)
}

/// Entities declared in `file`.
pub fn query_file(root: &Path, file: &str) -> Result<query::Report, MapError> {
    query::file(root, file)
}

/// Entities whose name contains `name`.
pub fn query_contains(root: &Path, name: &str) -> Result<query::Report, MapError> {
    query::contains(root, name)
}

/// Raw calls recorded for the entity named `owner`.
pub fn raw_calls(root: &Path, owner: &str) -> Result<Vec<(String, u32)>, MapError> {
    store::MapStore::open_read(root)?.raw_calls(owner)
}

/// Callers of `name` (SPEC §7), with unresolved same-name references.
pub fn query_calls(root: &Path, name: &str) -> Result<refs::RefReport, MapError> {
    refs::calls(root, name)
}

/// What `name` calls.
pub fn query_callees(root: &Path, name: &str) -> Result<refs::RefReport, MapError> {
    refs::callees(root, name)
}

/// Files importing `file`.
pub fn query_imports(root: &Path, file: &str) -> Result<refs::RefReport, MapError> {
    refs::imports(root, file)
}

/// Transitive callers of `name`.
pub fn query_impact(root: &Path, name: &str, depth: usize) -> Result<refs::RefReport, MapError> {
    refs::impact(root, name, depth)
}
