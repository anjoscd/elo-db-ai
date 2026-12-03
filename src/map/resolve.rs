//! Resolution of raw calls and imports into typed edges (SPEC §7, part 2).
//!
//! Order for a call: (a) definition in the same file; (b) imported name, following relative
//! imports, re-exports and tsconfig/deno import-map aliases; (c) member of a namespace import.
//! Whatever fails is stored as `unresolved` with a reason.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::rc::Rc;

use rusqlite::{params, Connection};

use super::{Kind, MapError};

const CODE_EXTS: [&str; 6] = ["ts", "tsx", "js", "jsx", "mjs", "cjs"];

const ASSET_EXTS: &[&str] = &[
    "css", "scss", "sass", "less", "json", "svg", "png", "jpg", "jpeg", "gif", "webp", "ico",
    "woff", "woff2", "ttf", "md", "html", "txt", "mp3", "mp4", "wasm", "yaml", "yml", "sql",
];

const GLOBALS: &[&str] = &[
    "console",
    "JSON",
    "Math",
    "Object",
    "Array",
    "Promise",
    "Date",
    "String",
    "Number",
    "Boolean",
    "Symbol",
    "BigInt",
    "Error",
    "TypeError",
    "RangeError",
    "Map",
    "Set",
    "WeakMap",
    "WeakSet",
    "RegExp",
    "Response",
    "Request",
    "Headers",
    "URL",
    "URLSearchParams",
    "fetch",
    "setTimeout",
    "clearTimeout",
    "setInterval",
    "clearInterval",
    "parseInt",
    "parseFloat",
    "isNaN",
    "isFinite",
    "encodeURIComponent",
    "decodeURIComponent",
    "encodeURI",
    "decodeURI",
    "atob",
    "btoa",
    "structuredClone",
    "queueMicrotask",
    "Deno",
    "process",
    "Buffer",
    "require",
    "window",
    "document",
    "navigator",
    "localStorage",
    "sessionStorage",
    "crypto",
    "performance",
    "AbortController",
    "FormData",
    "Blob",
    "File",
    "TextEncoder",
    "TextDecoder",
    "Intl",
    "Reflect",
    "Proxy",
    "Uint8Array",
    "ArrayBuffer",
    "EventTarget",
    "Event",
    "CustomEvent",
    "WebSocket",
    "ReadableStream",
    "WritableStream",
    "TransformStream",
    "alert",
    "confirm",
    "prompt",
    "globalThis",
    "self",
    "Function",
    "requestAnimationFrame",
    "cancelAnimationFrame",
    "IntersectionObserver",
    "ResizeObserver",
    "MutationObserver",
    "Image",
];

/// What changed in one sync; decides which files must be resolved again.
pub struct Plan {
    pub changed: Vec<String>,
    pub removed: Vec<String>,
    /// Files that pointed at a changed or removed file (see `dependents_of`), taken before the edit.
    pub dependents: Vec<String>,
    /// Export names that a changed file gained or lost.
    pub export_names: Vec<String>,
    /// A file appeared or vanished: previously missing modules may exist now.
    pub membership_changed: bool,
    /// A tsconfig / import map changed: everything is resolved again.
    pub everything: bool,
    /// The hook's one-file update: a Rust package larger than `RUST_HOOK_LIMIT` files is
    /// not re-resolved whole (the next `elo map sync` does it).
    pub from_hook: bool,
    /// A Rust file's top-level `mod` declarations changed (or a Rust file appeared): which
    /// files are compiled may have changed, so its whole package resolves again.
    pub rust_modules_changed: bool,
}

/// Rust files of one package the hook re-resolves at most after a structural edit.
pub const RUST_HOOK_LIMIT: usize = 300;

pub fn is_config_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    ((lower.starts_with("tsconfig") || lower.starts_with("jsconfig")) && lower.ends_with(".json"))
        || lower == "deno.json"
        || lower == "deno.jsonc"
        || lower == "package.json"
        || (lower.starts_with("import_map") && lower.ends_with(".json"))
}

/// Files that import or re-export (transitively) any of `files`, per the edges stored now.
pub fn dependents_of(conn: &Connection, files: &[String]) -> Result<Vec<String>, MapError> {
    let mut out: HashSet<String> = HashSet::new();
    let mut frontier: Vec<String> = files.to_vec();
    let mut visited: HashSet<String> = files.iter().cloned().collect();
    let mut stmt = conn.prepare_cached(
        "SELECT DISTINCT src_file FROM edges WHERE dst_file = ?1 AND kind IN ('imports', 're_exports')",
    )?;
    while let Some(file) = frontier.pop() {
        let rows = stmt.query_map(params![file], |row| row.get::<_, String>(0))?;
        for row in rows {
            let dependent = row?;
            out.insert(dependent.clone());
            if visited.insert(dependent.clone()) {
                frontier.push(dependent);
            }
        }
    }
    let mut out: Vec<String> = out.into_iter().collect();
    out.sort();
    Ok(out)
}

/// Files with any edge (import, call, re-export) into `files`, taken before they change.
pub fn pointing_into(conn: &Connection, files: &[String]) -> Result<Vec<String>, MapError> {
    let mut stmt =
        conn.prepare_cached("SELECT DISTINCT src_file FROM edges WHERE dst_file = ?1")?;
    let mut out: HashSet<String> = HashSet::new();
    for file in files {
        let rows = stmt.query_map(params![file], |row| row.get::<_, String>(0))?;
        for row in rows {
            out.insert(row?);
        }
    }
    let mut out: Vec<String> = out.into_iter().collect();
    out.sort();
    Ok(out)
}

/// Resolve the files in `plan` and the files that depend on them; returns how many were resolved.
/// Runs inside the caller's transaction.
pub fn run(conn: &Connection, root: &Path, plan: &Plan) -> Result<usize, MapError> {
    let targets = select_targets(conn, plan)?;
    if targets.is_empty() {
        return Ok(0);
    }
    let mut resolver = Resolver::new(conn, root)?;
    for file in &targets {
        conn.execute("DELETE FROM edges WHERE src_file = ?1", params![file])?;
        conn.execute("DELETE FROM unresolved WHERE file = ?1", params![file])?;
        resolver.resolve_file(file)?;
    }
    Ok(targets.len())
}

/// `[package] name` of a Cargo.toml, dashes as underscores (the name `use` sees).
pub(super) fn cargo_package_name(text: &str) -> Option<String> {
    let value: toml::Value = toml::from_str(text).ok()?;
    let name = value.get("package")?.get("name")?.as_str()?;
    Some(name.replace('-', "_"))
}

/// The package folder of a Rust file (with a trailing `/`, empty at the root): the part
/// of the path before `src/`, `tests/`, `benches/` or `examples/`, else its folder.
pub(super) fn rust_crate(file: &str) -> String {
    let marks = ["src/", "tests/", "benches/", "examples/"];
    let mut best: Option<usize> = None;
    for mark in marks {
        if file.starts_with(mark) {
            return String::new();
        }
        if let Some(i) = file.find(&format!("/{mark}")) {
            best = Some(best.map_or(i, |b| b.min(i)));
        }
    }
    match best {
        Some(i) => file[..=i].to_string(),
        None => file
            .rsplit_once('/')
            .map(|(d, _)| format!("{d}/"))
            .unwrap_or_default(),
    }
}

/// The crate (cargo target) a Rust file belongs to, as `<package>/<key>`: the library and
/// main binary share `src`; each `src/bin/x`, `tests/x`, `examples/x` and `benches/x`
/// (a file `x.rs` or a folder `x/`) is its own crate.
pub(super) fn rust_target(file: &str) -> String {
    let package = rust_crate(file);
    let rest = &file[package.len()..];
    let parts: Vec<&str> = rest.split('/').collect();
    let key = match parts.as_slice() {
        ["src", "bin", name, ..] => format!("src/bin/{}", name.trim_end_matches(".rs")),
        [dir @ ("tests" | "examples" | "benches"), name, ..] => {
            format!("{dir}/{}", name.trim_end_matches(".rs"))
        }
        ["src", ..] => "src".to_string(),
        _ => rest
            .rsplit_once('/')
            .map(|(d, _)| d.to_string())
            .unwrap_or_default(),
    };
    format!("{package}{key}")
}

/// Folder where `crate::` starts for the crate of `file`.
fn rust_root_dir(file: &str) -> String {
    let package = rust_crate(file);
    let rest = &file[package.len()..];
    let parts: Vec<&str> = rest.split('/').collect();
    match parts.as_slice() {
        ["src", "bin", name, _, ..] => format!("{package}src/bin/{name}/"),
        ["src", "bin", _] => format!("{package}src/bin/"),
        [dir @ ("tests" | "examples" | "benches"), name, _, ..] => {
            format!("{package}{dir}/{name}/")
        }
        [dir @ ("tests" | "examples" | "benches"), _] => format!("{package}{dir}/"),
        _ => format!("{package}src/"),
    }
}

/// The files that can be the root of the crate of `file`, most likely first.
fn rust_root_files(file: &str) -> Vec<String> {
    let package = rust_crate(file);
    let rest = &file[package.len()..];
    let parts: Vec<&str> = rest.split('/').collect();
    match parts.as_slice() {
        ["src", "bin", name, _, ..] => vec![format!("{package}src/bin/{name}/main.rs")],
        ["src", "bin", name] => vec![format!("{package}src/bin/{name}")],
        [dir @ ("tests" | "examples" | "benches"), name, _, ..] => {
            vec![format!("{package}{dir}/{name}/main.rs")]
        }
        [dir @ ("tests" | "examples" | "benches"), name] => vec![format!("{package}{dir}/{name}")],
        ["src", "main.rs"] => vec![format!("{package}src/main.rs")],
        ["src", "lib.rs"] => vec![format!("{package}src/lib.rs")],
        _ => vec![
            format!("{package}src/lib.rs"),
            format!("{package}src/main.rs"),
        ],
    }
}

/// Folder holding the child modules of the module in `file`: the file's own folder for
/// `mod.rs`, `lib.rs`, `main.rs` and crate roots, else `<folder>/<stem>/`.
fn rust_module_dir(file: &str) -> String {
    let (dir, name) = file.rsplit_once('/').map_or(("", file), |(d, n)| (d, n));
    let dir = if dir.is_empty() {
        String::new()
    } else {
        format!("{dir}/")
    };
    let package = rust_crate(file);
    let parts: Vec<&str> = file[package.len()..].split('/').collect();
    let crate_root_file = matches!(
        parts.as_slice(),
        ["tests" | "examples" | "benches", _] | ["src", "bin", _]
    );
    let is_root = matches!(name, "mod.rs" | "lib.rs" | "main.rs") || crate_root_file;
    if is_root {
        dir
    } else {
        format!("{dir}{}/", name.trim_end_matches(".rs"))
    }
}

fn parent_dir(dir: &str) -> String {
    dir.trim_end_matches('/')
        .rsplit_once('/')
        .map(|(d, _)| format!("{d}/"))
        .unwrap_or_default()
}

fn select_targets(conn: &Connection, plan: &Plan) -> Result<Vec<String>, MapError> {
    let mut all: Vec<String> = Vec::new();
    {
        let mut stmt = conn.prepare("SELECT path FROM files ORDER BY path")?;
        let rows = stmt.query_map(params![], |row| row.get::<_, String>(0))?;
        for row in rows {
            all.push(row?);
        }
    }
    // Rust packages the hook left half-resolved (over `RUST_HOOK_LIMIT`): any sync
    // outside the hook resolves them whole.
    let mut pending: Vec<String> = Vec::new();
    if !plan.from_hook {
        let mut stmt = conn.prepare("SELECT key FROM meta WHERE key LIKE 'rust_pending:%'")?;
        let rows = stmt.query_map(params![], |row| row.get::<_, String>(0))?;
        for row in rows {
            pending.push(row?["rust_pending:".len()..].to_string());
        }
        conn.execute(
            "DELETE FROM meta WHERE key LIKE 'rust_pending:%'",
            params![],
        )?;
    }
    if plan.everything {
        return Ok(all);
    }
    let known: HashSet<&String> = all.iter().collect();
    let mut set: HashSet<String> = plan.changed.iter().cloned().collect();
    for package in &pending {
        set.extend(
            all.iter()
                .filter(|f| f.ends_with(".rs") && &rust_crate(f) == package)
                .cloned(),
        );
    }
    set.extend(plan.dependents.iter().cloned());
    // Rust. A structural change (`mod` declarations, the kind, name or container of
    // any entity, a file appearing or vanishing) can change which files are compiled and
    // which calls are certain anywhere in the package: every Rust file of the package
    // resolves again. An edit to bodies or positions only: the file itself and the files
    // whose edges point into it (entity ids move with positions).
    let rust_changed: Vec<&String> = plan
        .changed
        .iter()
        .chain(plan.removed.iter())
        .filter(|f| f.ends_with(".rs"))
        .collect();
    if !rust_changed.is_empty() {
        let structural =
            plan.rust_modules_changed || plan.membership_changed || !plan.removed.is_empty();
        if structural {
            let packages: HashSet<String> = rust_changed.iter().map(|f| rust_crate(f)).collect();
            for package in &packages {
                let members: Vec<&String> = all
                    .iter()
                    .filter(|f| f.ends_with(".rs") && &rust_crate(f) == package)
                    .collect();
                if plan.from_hook && members.len() > RUST_HOOK_LIMIT {
                    // Too large for the hook: at least the files that pointed into the
                    // changed ones (their ids moved); the package is marked so the next
                    // `elo map sync` resolves it whole.
                    conn.execute(
                        "INSERT INTO meta (key, value) VALUES (?1, '1') ON CONFLICT(key) DO NOTHING",
                        params![format!("rust_pending:{package}")],
                    )?;
                    let mut pointing = conn.prepare_cached(
                        "SELECT DISTINCT src_file FROM edges WHERE dst_file = ?1",
                    )?;
                    for file in rust_changed.iter().filter(|f| &rust_crate(f) == package) {
                        let rows =
                            pointing.query_map(params![file], |row| row.get::<_, String>(0))?;
                        for row in rows {
                            set.insert(row?);
                        }
                    }
                    continue;
                }
                set.extend(members.into_iter().cloned());
            }
        } else {
            // Bodies or positions only: the file itself and the files whose edges point
            // into it (its entity ids moved).
            let mut pointing =
                conn.prepare_cached("SELECT DISTINCT src_file FROM edges WHERE dst_file = ?1")?;
            for file in rust_changed {
                let rows = pointing.query_map(params![file], |row| row.get::<_, String>(0))?;
                for row in rows {
                    set.insert(row?);
                }
            }
        }
    }
    if plan.membership_changed {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT file FROM unresolved WHERE kind IN ('imports', 're_exports') AND reason != 'external'",
        )?;
        let rows = stmt.query_map(params![], |row| row.get::<_, String>(0))?;
        for row in rows {
            set.insert(row?);
        }
    }
    // a file that gained or lost an export may fix (or break) unresolved uses of that name
    {
        let mut by_binding = conn.prepare_cached(
            "SELECT DISTINCT b.file FROM raw_bindings b JOIN unresolved u ON u.file = b.file \
             AND (u.name = b.local OR u.name LIKE b.local || '.%' ESCAPE '\\') WHERE b.imported = ?1",
        )?;
        let mut by_member = conn.prepare_cached(
            "SELECT DISTINCT file FROM unresolved WHERE name LIKE ?1 ESCAPE '\\'",
        )?;
        for name in &plan.export_names {
            let rows = by_binding.query_map(params![name], |row| row.get::<_, String>(0))?;
            for row in rows {
                set.insert(row?);
            }
            let pattern = format!("%.{}", super::store::like_escape(name));
            let rows = by_member.query_map(params![pattern], |row| row.get::<_, String>(0))?;
            for row in rows {
                set.insert(row?);
            }
        }
    }
    let mut out: Vec<String> = set.into_iter().filter(|f| known.contains(f)).collect();
    out.sort();
    Ok(out)
}

#[derive(Clone)]
struct Ent {
    id: String,
    kind: Kind,
    name: String,
    line: u32,
    container: Option<String>,
    parent_id: Option<String>,
}

struct Bind {
    local: String,
    spec: String,
    imported: String,
    kind: String,
}

struct Exp {
    exported: String,
    local: Option<String>,
    spec: Option<String>,
    kind: String,
    line: u32,
}

struct FileData {
    ents: Vec<Ent>,
    binds: Vec<Bind>,
    exps: Vec<Exp>,
    /// (scope entity id, name) of parameters and local variables.
    locals: HashSet<(String, String)>,
}

#[derive(Clone)]
struct Target {
    id: String,
    file: String,
    kind: Kind,
    name: String,
}

#[derive(Clone, PartialEq)]
enum Module {
    File(String),
    External,
    /// A bare specifier that is no known package, alias or import map entry.
    Alias,
    Missing,
    Asset,
}

enum Res {
    Hit(Target),
    Unres(&'static str, String),
    Skip,
}

#[derive(Default)]
struct Config {
    base_url: Option<String>,
    paths_base: String,
    paths: Vec<(String, Vec<String>)>,
}

struct Resolver<'a> {
    conn: &'a Connection,
    root: &'a Path,
    files: HashSet<String>,
    data: HashMap<String, Rc<FileData>>,
    modules: HashMap<(String, String), Module>,
    configs: HashMap<String, Rc<Vec<Config>>>,
    packages: HashMap<String, Rc<HashSet<String>>>,
    import_maps: HashMap<String, Rc<Vec<String>>>,
    rust_names: HashMap<String, Option<String>>,
    rust_reach: HashMap<String, Vec<String>>,
}

struct Call {
    name: String,
    line: u32,
    owner_id: Option<String>,
    shape: String,
    class: Option<String>,
}

impl<'a> Resolver<'a> {
    fn new(conn: &'a Connection, root: &'a Path) -> Result<Self, MapError> {
        let mut files = HashSet::new();
        {
            let mut stmt = conn.prepare("SELECT path FROM files")?;
            let rows = stmt.query_map(params![], |row| row.get::<_, String>(0))?;
            for row in rows {
                files.insert(row?);
            }
        }
        Ok(Self {
            conn,
            root,
            files,
            data: HashMap::new(),
            modules: HashMap::new(),
            configs: HashMap::new(),
            packages: HashMap::new(),
            import_maps: HashMap::new(),
            rust_names: HashMap::new(),
            rust_reach: HashMap::new(),
        })
    }

    fn data(&mut self, file: &str) -> Result<Rc<FileData>, MapError> {
        if let Some(found) = self.data.get(file) {
            return Ok(found.clone());
        }
        let mut ents = Vec::new();
        {
            let mut stmt = self.conn.prepare_cached(
                "SELECT id, kind, name, line, container, parent_id FROM entities WHERE file = ?1",
            )?;
            let rows = stmt.query_map(params![file], |row| {
                let kind: String = row.get(1)?;
                Ok(Ent {
                    id: row.get(0)?,
                    kind: Kind::parse(&kind).unwrap_or(Kind::Function),
                    name: row.get(2)?,
                    line: row.get::<_, i64>(3)? as u32,
                    container: row.get(4)?,
                    parent_id: row.get(5)?,
                })
            })?;
            for row in rows {
                ents.push(row?);
            }
        }
        let mut binds = Vec::new();
        {
            let mut stmt = self.conn.prepare_cached(
                "SELECT local, spec, imported, kind FROM raw_bindings WHERE file = ?1",
            )?;
            let rows = stmt.query_map(params![file], |row| {
                Ok(Bind {
                    local: row.get(0)?,
                    spec: row.get(1)?,
                    imported: row.get(2)?,
                    kind: row.get(3)?,
                })
            })?;
            for row in rows {
                binds.push(row?);
            }
        }
        let mut exps = Vec::new();
        {
            let mut stmt = self.conn.prepare_cached(
                "SELECT exported, local, spec, kind, line FROM raw_exports WHERE file = ?1",
            )?;
            let rows = stmt.query_map(params![file], |row| {
                Ok(Exp {
                    exported: row.get(0)?,
                    local: row.get(1)?,
                    spec: row.get(2)?,
                    kind: row.get(3)?,
                    line: row.get::<_, i64>(4)? as u32,
                })
            })?;
            for row in rows {
                exps.push(row?);
            }
        }
        let mut locals = HashSet::new();
        {
            let mut stmt = self
                .conn
                .prepare_cached("SELECT scope_id, name FROM raw_locals WHERE file = ?1")?;
            let rows = stmt.query_map(params![file], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                locals.insert(row?);
            }
        }
        let data = Rc::new(FileData {
            ents,
            binds,
            exps,
            locals,
        });
        self.data.insert(file.to_string(), data.clone());
        Ok(data)
    }

    fn file_target(&mut self, file: &str) -> Result<Option<Target>, MapError> {
        let data = self.data(file)?;
        Ok(data
            .ents
            .iter()
            .find(|e| e.kind == Kind::File)
            .map(|e| Target {
                id: e.id.clone(),
                file: file.to_string(),
                kind: Kind::File,
                name: e.name.clone(),
            }))
    }

    fn resolve_file(&mut self, file: &str) -> Result<(), MapError> {
        let Some(file_ent) = self.file_target(file)? else {
            return Ok(());
        };
        let data = self.data(file)?;
        let mut imports: Vec<(String, u32)> = Vec::new();
        {
            let mut stmt = self
                .conn
                .prepare_cached("SELECT spec, line FROM raw_imports WHERE file = ?1")?;
            let rows = stmt.query_map(params![file], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? as u32))
            })?;
            for row in rows {
                imports.push(row?);
            }
        }
        for (spec, line) in imports {
            self.link_module(file, &file_ent, "imports", &spec, line)?;
        }
        let mut seen: HashSet<(String, u32)> = HashSet::new();
        for export in &data.exps {
            if let Some(spec) = &export.spec {
                if seen.insert((spec.clone(), export.line)) {
                    self.link_module(file, &file_ent, "re_exports", spec, export.line)?;
                }
            }
        }
        let mut calls: Vec<Call> = Vec::new();
        for ent in data.ents.iter().filter(|e| e.kind == Kind::Callback) {
            let src_id = ent.parent_id.clone().unwrap_or_else(|| file_ent.id.clone());
            self.conn
                .prepare_cached(
                    "INSERT INTO edges (kind, src_id, src_file, dst_id, dst_file, name, line) VALUES ('registers_callback', ?1, ?2, ?3, ?2, ?4, ?5)",
                )?
                .execute(params![src_id, file, ent.id, ent.name, ent.line as i64])?;
        }
        {
            let mut stmt = self.conn.prepare_cached(
                "SELECT name, line, owner_id, shape, class FROM raw_calls WHERE file = ?1",
            )?;
            let rows = stmt.query_map(params![file], |row| {
                Ok(Call {
                    name: row.get(0)?,
                    line: row.get::<_, i64>(1)? as u32,
                    owner_id: row.get(2)?,
                    shape: row.get(3)?,
                    class: row.get(4)?,
                })
            })?;
            for row in rows {
                calls.push(row?);
            }
        }
        for call in calls {
            let src_id = call.owner_id.clone().unwrap_or_else(|| file_ent.id.clone());
            let kind = match call.shape.as_str() {
                "jsx" => "renders",
                "ref" => "registers_callback",
                _ => "calls",
            };
            match self.resolve_call(file, &data, &call)? {
                Res::Hit(target) => {
                    self.conn
                        .prepare_cached(
                            "INSERT INTO edges (kind, src_id, src_file, dst_id, dst_file, name, line) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        )?
                        .execute(params![
                            kind,
                            src_id,
                            file,
                            target.id,
                            target.file,
                            call.name,
                            call.line as i64
                        ])?;
                }
                Res::Unres(reason, detail) => {
                    self.conn
                        .prepare_cached(
                            "INSERT INTO unresolved (file, kind, name, line, owner_id, reason, detail) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        )?
                        .execute(params![
                            file,
                            kind,
                            call.name,
                            call.line as i64,
                            call.owner_id,
                            reason,
                            detail
                        ])?;
                }
                Res::Skip => {}
            }
        }
        Ok(())
    }

    fn link_module(
        &mut self,
        file: &str,
        file_ent: &Target,
        kind: &str,
        spec: &str,
        line: u32,
    ) -> Result<(), MapError> {
        if file.ends_with(".rs") {
            return self.link_rust_module(file, file_ent, kind, spec, line);
        }
        match self.module(file, spec)? {
            Module::File(target) => {
                if let Some(dst) = self.file_target(&target)? {
                    self.conn
                        .prepare_cached(
                            "INSERT INTO edges (kind, src_id, src_file, dst_id, dst_file, name, line) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        )?
                        .execute(params![
                            kind,
                            file_ent.id,
                            file,
                            dst.id,
                            dst.file,
                            spec,
                            line as i64
                        ])?;
                }
            }
            Module::Asset => {}
            other => {
                let (reason, detail) = match other {
                    Module::External => ("external", "package, jsr or URL".to_string()),
                    Module::Alias => ("unknown-binding", alias_detail(spec)),
                    _ => ("unknown-binding", "module not found".to_string()),
                };
                self.conn
                    .prepare_cached(
                        "INSERT INTO unresolved (file, kind, name, line, owner_id, reason, detail) VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6)",
                    )?
                    .execute(params![file, kind, spec, line as i64, reason, detail])?;
            }
        }
        Ok(())
    }

    /// Rust entities named `name` in the same target (lib, binary, test...) as `file`.
    fn rust_named(
        &self,
        file: &str,
        name: &str,
        kinds: &[&str],
    ) -> Result<Vec<(Target, Option<String>)>, MapError> {
        let target = rust_target(file);
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, file, kind, name, container FROM entities WHERE name = ?1 AND file LIKE ?2 ESCAPE '\\' AND file LIKE '%.rs'",
        )?;
        let pattern = format!("{}%", super::store::like_escape(&rust_crate(file)));
        let rows = stmt.query_map(params![name, pattern], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, ent_file, kind, name, container) = row?;
            if !kinds.contains(&kind.as_str()) || rust_target(&ent_file) != target {
                continue;
            }
            let Some(kind) = Kind::parse(&kind) else {
                continue;
            };
            out.push((
                Target {
                    id,
                    file: ent_file,
                    kind,
                    name,
                },
                container,
            ));
        }
        Ok(out)
    }

    /// Top-level items of `kind` named `name` in `module_file` (not inside an inline
    /// `mod`, an `impl` or another function).
    fn rust_top_level(
        &self,
        module_file: &str,
        name: &str,
        kind: &str,
    ) -> Result<Vec<Target>, MapError> {
        let base = module_file.rsplit('/').next().unwrap_or(module_file);
        let mut stmt = self.conn.prepare_cached(
            "SELECT id FROM entities WHERE file = ?1 AND name = ?2 AND kind = ?3 AND container = ?4",
        )?;
        let rows = stmt.query_map(params![module_file, name, kind, base], |row| {
            row.get::<_, String>(0)
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(Target {
                id: row?,
                file: module_file.to_string(),
                kind: Kind::parse(kind).unwrap_or(Kind::Function),
                name: name.to_string(),
            });
        }
        Ok(out)
    }

    fn rust_function_in(&self, module_file: &str, name: &str) -> Result<Vec<Target>, MapError> {
        self.rust_top_level(module_file, name, "function")
    }

    /// Whether `parent` declares `mod name;` at its top level (a `use` does not count).
    fn rust_declares(&self, parent: &str, name: &str) -> Result<bool, MapError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT 1 FROM raw_bindings WHERE file = ?1 AND local = ?2 AND kind = 'mod' LIMIT 1",
        )?;
        Ok(stmt.exists(params![parent, name])?)
    }

    /// The crate root files whose `mod` tree includes `file` (itself, for a root). Empty
    /// for a file no `mod` declares: it is not compiled and gets no edges.
    fn rust_roots(&mut self, file: &str) -> Result<Vec<String>, MapError> {
        if let Some(known) = self.rust_reach.get(file) {
            return Ok(known.clone());
        }
        // Guard against cycles while the answer is being worked out.
        self.rust_reach.insert(file.to_string(), Vec::new());
        let package = rust_crate(file);
        let parts: Vec<&str> = file[package.len()..].split('/').collect();
        let root = matches!(
            parts.as_slice(),
            ["src", "lib.rs" | "main.rs"]
                | ["src", "bin", _]
                | ["src", "bin", _, "main.rs"]
                | ["tests" | "examples" | "benches", _]
                | ["tests" | "examples" | "benches", _, "main.rs"]
        );
        let mut roots: Vec<String> = Vec::new();
        if root {
            roots.push(file.to_string());
        } else {
            let (dir, name) = file.rsplit_once('/').unwrap_or(("", file));
            let (dir, name) = if name == "mod.rs" {
                let (up, module) = dir.rsplit_once('/').unwrap_or(("", dir));
                (up.to_string(), module.to_string())
            } else {
                (dir.to_string(), name.trim_end_matches(".rs").to_string())
            };
            let dir = if dir.is_empty() {
                String::new()
            } else {
                format!("{dir}/")
            };
            let trimmed = dir.trim_end_matches('/').to_string();
            let mut parents = vec![format!("{dir}mod.rs"), format!("{trimmed}.rs")];
            if dir == rust_root_dir(file) {
                parents.extend(rust_root_files(file));
            }
            // A helper module next to crate roots (`tests/common/mod.rs` declared by
            // `tests/a.rs`): any root file of that folder may declare it.
            let rest = &dir[package.len().min(dir.len())..];
            if matches!(rest, "tests/" | "examples/" | "benches/" | "src/bin/") {
                let mut stmt = self.conn.prepare_cached(
                    "SELECT path FROM files WHERE path LIKE ?1 ESCAPE '\\' AND path LIKE '%.rs'",
                )?;
                let pattern = format!("{}%", super::store::like_escape(&dir));
                let rows = stmt.query_map(params![pattern], |row| row.get::<_, String>(0))?;
                for row in rows {
                    let path = row?;
                    if !path[dir.len()..].contains('/') {
                        parents.push(path);
                    }
                }
            }
            for parent in parents {
                if parent != file
                    && self.file_target(&parent)?.is_some()
                    && self.rust_declares(&parent, &name)?
                {
                    for found in self.rust_roots(&parent)? {
                        if !roots.contains(&found) {
                            roots.push(found);
                        }
                    }
                }
            }
        }
        self.rust_reach.insert(file.to_string(), roots.clone());
        Ok(roots)
    }

    fn rust_reachable(&mut self, file: &str) -> Result<bool, MapError> {
        Ok(!self.rust_roots(file)?.is_empty())
    }

    /// The root file of the crate of `file`, when it is certain: under `src/`, a module
    /// may belong to the library or to the main binary, so with both present only
    /// `lib.rs` and `main.rs` themselves know their root.
    fn rust_root_file(&mut self, file: &str) -> Result<Option<String>, MapError> {
        // The roots whose `mod` tree holds the file decide; with both lib.rs and main.rs
        // holding it (or none known), `crate::` is not certain.
        let mut roots = self.rust_roots(file)?;
        Ok(if roots.len() == 1 { roots.pop() } else { None })
    }

    /// The module file of the folder `dir`: its `mod.rs` or `<dir>.rs`, else the crate
    /// root when `dir` is where the crate starts.
    fn rust_folder_module(&mut self, file: &str, dir: &str) -> Result<Option<String>, MapError> {
        let trimmed = dir.trim_end_matches('/');
        for candidate in [format!("{dir}mod.rs"), format!("{trimmed}.rs")] {
            if self.file_target(&candidate)?.is_some() {
                return Ok(Some(candidate));
            }
        }
        if dir == rust_root_dir(file) {
            return self.rust_root_file(file);
        }
        Ok(None)
    }

    /// The file of the module `segments` names from `file` (`crate`, `self`, `super`, the
    /// package name, or a child module). Every step must exist and be declared with
    /// `mod` by its parent; otherwise `None` (never a guess).
    fn rust_module_file(
        &mut self,
        file: &str,
        segments: &[&str],
    ) -> Result<Option<String>, MapError> {
        let crate_dir = rust_crate(file);
        let (start, rest): (Option<String>, &[&str]) = match segments.first().copied() {
            Some("crate") => (self.rust_root_file(file)?, &segments[1..]),
            Some("self") => (Some(file.to_string()), &segments[1..]),
            Some("super") => {
                let mut dir = rust_module_dir(file);
                let mut used = 0;
                for segment in segments {
                    if *segment != "super" {
                        break;
                    }
                    dir = parent_dir(&dir);
                    used += 1;
                }
                (self.rust_folder_module(file, &dir)?, &segments[used..])
            }
            Some(first) if self.rust_crate_name(&crate_dir).as_deref() == Some(first) => {
                let lib = format!("{crate_dir}src/lib.rs");
                let lib = self.file_target(&lib)?.map(|_| lib);
                (lib, &segments[1..])
            }
            Some(_) => (Some(file.to_string()), segments),
            None => return Ok(None),
        };
        let Some(mut current) = start else {
            return Ok(None);
        };
        for segment in rest {
            let dir = rust_module_dir(&current);
            let mut next = None;
            for candidate in [
                format!("{dir}{segment}.rs"),
                format!("{dir}{segment}/mod.rs"),
            ] {
                if self.file_target(&candidate)?.is_some() {
                    next = Some(candidate);
                    break;
                }
            }
            match next {
                Some(module) if self.rust_declares(&current, segment)? => current = module,
                _ => return Ok(None),
            }
        }
        Ok(Some(current))
    }

    /// The file and real name of the type that `segments` names (`Foo`, `a::Foo`, an
    /// alias `use a::Foo as Bar`), defined at that file's top level: the same file, a
    /// `use` naming it, or the module of the path.
    fn rust_type_file(
        &mut self,
        file: &str,
        data: &FileData,
        segments: &[&str],
    ) -> Result<Option<(String, String)>, MapError> {
        let Some((ty, module)) = segments.split_last() else {
            return Ok(None);
        };
        if module.is_empty() {
            if !self.rust_top_level(file, ty, "class")?.is_empty() {
                return Ok(Some((file.to_string(), ty.to_string())));
            }
            let Some(bind) = data
                .binds
                .iter()
                .find(|b| b.kind == "named" && b.local == *ty)
            else {
                return Ok(None);
            };
            let path: Vec<String> = bind.imported.split("::").map(str::to_string).collect();
            let (real, module) = path.split_last().unwrap();
            let module: Vec<&str> = module.iter().map(String::as_str).collect();
            return match self.rust_module_file(file, &module)? {
                Some(m) if !self.rust_top_level(&m, real, "class")?.is_empty() => {
                    Ok(Some((m, real.clone())))
                }
                _ => Ok(None),
            };
        }
        let module = self.rust_bound_path(data, module);
        let module: Vec<&str> = module.iter().map(String::as_str).collect();
        match self.rust_module_file(file, &module)? {
            Some(m) if !self.rust_top_level(&m, ty, "class")?.is_empty() => {
                Ok(Some((m, ty.to_string())))
            }
            _ => Ok(None),
        }
    }

    /// A path whose first segment a `use` names, rewritten to the imported path.
    fn rust_bound_path(&self, data: &FileData, segments: &[&str]) -> Vec<String> {
        let mut out: Vec<String> = segments.iter().map(|s| s.to_string()).collect();
        if let Some(bind) = data
            .binds
            .iter()
            .find(|b| b.kind == "named" && Some(&b.local) == out.first())
        {
            let mut imported: Vec<String> = bind.imported.split("::").map(str::to_string).collect();
            imported.extend(out.drain(1..));
            out = imported;
        }
        out
    }

    /// Calls in Rust resolve only where the language makes the target certain:
    /// a parameter or local shadows everything; `f()` to a top-level function of the same
    /// file, a `use` naming it or a glob `use` of a module holding it; `module::f()` to
    /// the function of that module when every module step is declared; `Type::m()` when
    /// the type itself is found (same file, `use`, or its module path) and is the only
    /// type with that name in the target; `Self::m()` and `self.m()` likewise for the
    /// enclosing type; `value.m()` never (the receiver's type is unknown).
    fn resolve_rust(&mut self, file: &str, data: &FileData, call: &Call) -> Result<Res, MapError> {
        let single = |hits: Vec<Target>, what: &str| -> Res {
            match hits.len() {
                1 => Res::Hit(hits.into_iter().next().unwrap()),
                0 => Res::Unres("external", format!("{what} not found in the crate")),
                _ => Res::Unres("unknown-binding", format!("{what} defined more than once")),
            }
        };
        if !self.rust_reachable(file)? {
            return Ok(Res::Unres(
                "unknown-binding",
                "file is not part of a crate (no mod declares it)".to_string(),
            ));
        }
        // Inside an inline `mod`, names, `self::` and `super::` mean that module's items,
        // which are not tracked: only `crate::` paths, `self`/`Self` and methods resolve.
        let inline = inline_mod(data, call.owner_id.as_deref());
        if inline.is_some() && call.shape == "rust_path" {
            let first = call.name.split("::").next().unwrap_or_default();
            let via_self = call.name.rsplit("::").nth(1) == Some("Self");
            if first != "crate" && !via_self {
                return Ok(Res::Unres(
                    "unknown-binding",
                    "call inside an inline module".to_string(),
                ));
            }
        }
        match call.shape.as_str() {
            "rust_method" => Ok(Res::Unres(
                "unknown-binding",
                "method on a value: receiver type unknown".to_string(),
            )),
            "rust_self" | "rust_path"
                if (call.shape == "rust_self" || call.name.starts_with("Self::"))
                    && !in_tracked_impl(data, call.owner_id.as_deref()) =>
            {
                Ok(Res::Unres(
                    "unknown-binding",
                    "impl inside a function body".to_string(),
                ))
            }
            "rust_self" => match call.class.clone() {
                Some(class) if class_shadowed(data, call, &class) => Ok(Res::Unres(
                    "unknown-binding",
                    format!("'{class}' is a generic parameter"),
                )),
                Some(class) => {
                    let path: Vec<&str> = class.split("::").collect();
                    self.rust_method_via(file, data, &path, &call.name, inline.as_deref())
                }
                None => Ok(Res::Unres(
                    "unknown-binding",
                    "self outside an impl".to_string(),
                )),
            },
            "rust_path" => {
                let segments: Vec<&str> = call.name.split("::").collect();
                let (last, prefix) = segments.split_last().unwrap();
                let last = *last;
                // A first segment a local `use`, type or glob binds: its meaning there is
                // not tracked.
                if let Some(first) = prefix.first().copied() {
                    let special = matches!(first, "crate" | "self" | "super" | "Self");
                    if !special && (is_shadowed(data, call, first) || is_shadowed(data, call, "*"))
                    {
                        return Ok(Res::Unres(
                            "unknown-binding",
                            format!("'{first}' is bound locally"),
                        ));
                    }
                }
                match prefix.last().copied() {
                    Some("Self") => match call.class.clone() {
                        Some(class) if class_shadowed(data, call, &class) => Ok(Res::Unres(
                            "unknown-binding",
                            format!("'{class}' is a generic parameter"),
                        )),
                        Some(class) => {
                            let path: Vec<&str> = class.split("::").collect();
                            self.rust_method_via(file, data, &path, last, inline.as_deref())
                        }
                        None => Ok(Res::Unres(
                            "unknown-binding",
                            "Self outside an impl".to_string(),
                        )),
                    },
                    Some(ty) if ty.chars().next().is_some_and(char::is_uppercase) => {
                        if prefix.len() == 1
                            && (is_shadowed(data, call, ty) || is_shadowed(data, call, "*"))
                        {
                            return Ok(Res::Unres(
                                "unknown-binding",
                                format!("'{ty}' is a generic parameter"),
                            ));
                        }
                        self.rust_method_via(file, data, prefix, last, None)
                    }
                    Some(first)
                        if prefix.len() == 1
                            && (is_shadowed(data, call, first) || is_shadowed(data, call, "*")) =>
                    {
                        Ok(Res::Unres(
                            "unknown-binding",
                            format!("'{first}' is bound by a local use"),
                        ))
                    }
                    Some(_) => {
                        let module = self.rust_bound_path(data, prefix);
                        let module: Vec<&str> = module.iter().map(String::as_str).collect();
                        match self.rust_module_file(file, &module)? {
                            Some(module_file) => Ok(single(
                                self.rust_function_in(&module_file, last)?,
                                "function",
                            )),
                            None => Ok(Res::Unres(
                                "external",
                                "module outside the crate".to_string(),
                            )),
                        }
                    }
                    None => {
                        if is_shadowed(data, call, last) || is_shadowed(data, call, "*") {
                            return Ok(Res::Unres(
                                "unknown-binding",
                                format!("'{last}' is a parameter or local variable"),
                            ));
                        }
                        let here = self.rust_function_in(file, last)?;
                        if !here.is_empty() {
                            return Ok(single(here, "function"));
                        }
                        if let Some(bind) = data
                            .binds
                            .iter()
                            .find(|b| b.kind == "named" && b.local == last)
                        {
                            let path: Vec<String> =
                                bind.imported.split("::").map(str::to_string).collect();
                            let (item, module) = path.split_last().unwrap();
                            let module: Vec<&str> = module.iter().map(String::as_str).collect();
                            return match self.rust_module_file(file, &module)? {
                                Some(module_file) => Ok(single(
                                    self.rust_function_in(&module_file, item)?,
                                    "function",
                                )),
                                None => Ok(Res::Unres(
                                    "external",
                                    "imported from outside the crate".to_string(),
                                )),
                            };
                        }
                        let mut hits = Vec::new();
                        let globs: Vec<String> = data
                            .binds
                            .iter()
                            .filter(|b| b.kind == "namespace")
                            .map(|b| b.imported.clone())
                            .collect();
                        for glob in globs {
                            let module: Vec<&str> =
                                glob.trim_end_matches("::*").split("::").collect();
                            if let Some(module_file) = self.rust_module_file(file, &module)? {
                                hits.extend(self.rust_function_in(&module_file, last)?);
                            }
                        }
                        if hits.is_empty() {
                            return Ok(Res::Unres(
                                "external",
                                format!("'{last}' is not defined or imported in the file"),
                            ));
                        }
                        Ok(single(hits, "function"))
                    }
                }
            }
            _ => Ok(Res::Unres(
                "unknown-binding",
                "called expression is not a name".to_string(),
            )),
        }
    }

    /// The `impl` block holding `method` names the type `ty` of `type_file`: resolved
    /// from the method's own file, or, for an `impl` of a type of the same inline `mod`,
    /// written `Foo` or `self::Foo` next to it with no `use` of that name.
    fn rust_impl_names(
        &mut self,
        method: &Target,
        type_file: &str,
        ty: &str,
        enclosing_mod: Option<&str>,
    ) -> Result<bool, MapError> {
        let data = self.data(&method.file)?;
        let prefix = super::rust::IMPL_OF;
        let Some(written) = data
            .locals
            .iter()
            .find(|(scope, name)| scope == &method.id && name.starts_with(prefix))
            .map(|(_, name)| name[prefix.len()..].to_string())
        else {
            return Ok(false);
        };
        // `path|<generics>|<arguments>`: the generics of the `impl` block itself and the
        // type arguments it names.
        let mut parts = written.split('|');
        let written = parts.next().unwrap_or_default().to_string();
        let generics = parts.next().unwrap_or_default();
        let arguments = parts.next().unwrap_or_default();
        let segments: Vec<&str> = written.split("::").collect();
        let generic_names: Vec<&str> = generics
            .trim_start_matches('<')
            .trim_end_matches('>')
            .split(',')
            .map(|g| g.split([':', '=']).next().unwrap_or_default())
            .filter(|g| !g.is_empty())
            .collect();
        // `impl<Foo> Tr for Foo`: a generic parameter, not the type named Foo.
        if generic_names.contains(&segments[0]) {
            return Ok(false);
        }
        // `impl Foo<u8>` covers one instance only; `impl<T> Foo<T>` (only generics or
        // lifetimes as arguments) covers every one.
        let every_instance = arguments
            .trim_start_matches('<')
            .trim_end_matches('>')
            .split(',')
            .filter(|a| !a.is_empty())
            .all(|a| a.starts_with('\'') || generic_names.contains(&a));
        if !every_instance {
            return Ok(false);
        }
        let parent = data
            .ents
            .iter()
            .find(|e| e.id == method.id)
            .and_then(|e| e.parent_id.clone());
        let in_inline = parent
            .as_deref()
            .is_some_and(|p| p.contains(super::rust::MOD_SCOPE));
        if !in_inline || segments.first() == Some(&"crate") {
            if let Some(found) = self.rust_type_file(&method.file, &data, &segments)? {
                return Ok(found.0 == type_file && found.1 == ty);
            }
        }
        let bare = match segments.as_slice() {
            [one] | ["self", one] => *one == ty,
            _ => false,
        };
        Ok(bare
            && method.file == type_file
            && enclosing_mod.is_some()
            && parent.as_deref() == enclosing_mod
            && !data.binds.iter().any(|b| b.local == ty))
    }

    /// Method `name` of the type `type_path` names, resolved to its real name and file
    /// (for `self`/`Self`, a type of the same file also counts, inside an inline `mod`
    /// too). The type must be defined once among the compiled files of its target, and
    /// the method once on it among the files that share a crate root with the caller (an
    /// `impl` in a file no `mod` includes, or only in another root's tree, does not count).
    fn rust_method_via(
        &mut self,
        file: &str,
        data: &FileData,
        type_path: &[&str],
        name: &str,
        enclosing_mod: Option<&str>,
    ) -> Result<Res, MapError> {
        // Inside an inline `mod`, only a `crate::` path means what it means at the top.
        let mut found = if enclosing_mod.is_none() || type_path.first() == Some(&"crate") {
            self.rust_type_file(file, data, type_path)?
        } else {
            None
        };
        // The enclosing type of an `impl` (`Foo` or `self::Foo`) written inside an inline
        // `mod`: the type defined in that same `mod`, and the only one of that name in the
        // file (the `use`s of an inline `mod` are not tracked; its own items shadow them).
        let local = type_path
            .split_last()
            .is_some_and(|(_, prefix)| prefix.is_empty() || prefix == ["self"]);
        if let (None, Some(scope), true) = (&found, enclosing_mod, local) {
            let ty = type_path[type_path.len() - 1];
            let same: Vec<Option<String>> = data
                .ents
                .iter()
                .filter(|e| e.kind == Kind::Class && e.name == ty)
                .map(|e| e.parent_id.clone())
                .collect();
            if same.len() == 1 && same[0].as_deref() == Some(scope) {
                found = Some((file.to_string(), ty.to_string()));
            }
        }
        let Some((type_file, ty)) = found else {
            return Ok(Res::Unres(
                "external",
                format!("type {} not found in the crate", type_path.join("::")),
            ));
        };
        let caller_roots = self.rust_roots(file)?;
        let mut types = 0;
        for (target, _) in self.rust_named(&type_file, &ty, &["class"])? {
            if self.rust_reachable(&target.file)? {
                types += 1;
            }
        }
        if types != 1 {
            return Ok(Res::Unres(
                "unknown-binding",
                format!("type {ty} defined more than once"),
            ));
        }
        let mut hits: Vec<Target> = Vec::new();
        for (target, container) in self.rust_named(&type_file, name, &["method"])? {
            if container.as_deref() != Some(ty.as_str()) {
                continue;
            }
            // The same name is not the same type: the `impl` must name this one.
            if !self.rust_impl_names(&target, &type_file, &ty, enclosing_mod)? {
                continue;
            }
            let roots = self.rust_roots(&target.file)?;
            if roots.iter().any(|root| caller_roots.contains(root)) {
                hits.push(target);
            }
        }
        Ok(match hits.len() {
            1 => Res::Hit(hits.into_iter().next().unwrap()),
            0 => Res::Unres(
                "external",
                format!("method {name} of {ty} not found (trait or derive)"),
            ),
            _ => Res::Unres("unknown-binding", format!("{ty} has more than one {name}")),
        })
    }

    /// `use` paths and `mod x;` link to the module file they name, when it exists.
    fn link_rust_module(
        &mut self,
        file: &str,
        file_ent: &Target,
        kind: &str,
        spec: &str,
        line: u32,
    ) -> Result<(), MapError> {
        let path = spec.trim_end_matches("::*");
        let segments: Vec<&str> = path.split("::").filter(|s| !s.is_empty()).collect();
        let first = segments.first().copied().unwrap_or("");
        let local = matches!(first, "crate" | "self" | "super")
            || self.rust_crate_name(&rust_crate(file)).as_deref() == Some(first);
        if !local {
            self.conn
                .prepare_cached(
                    "INSERT INTO unresolved (file, kind, name, line, owner_id, reason, detail) VALUES (?1, ?2, ?3, ?4, NULL, 'external', 'crate outside the workspace')",
                )?
                .execute(params![file, kind, spec, line as i64])?;
            return Ok(());
        }
        // The module itself, or the module holding the item the path ends with.
        let mut target = self.rust_module_file(file, &segments)?;
        if target.is_none() && segments.len() > 1 {
            target = self.rust_module_file(file, &segments[..segments.len() - 1])?;
        }
        match target.filter(|t| t != file) {
            Some(module) => {
                if let Some(dst) = self.file_target(&module)? {
                    self.conn
                        .prepare_cached(
                            "INSERT INTO edges (kind, src_id, src_file, dst_id, dst_file, name, line) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        )?
                        .execute(params![kind, file_ent.id, file, dst.id, dst.file, spec, line as i64])?;
                }
            }
            None => {
                self.conn
                    .prepare_cached(
                        "INSERT INTO unresolved (file, kind, name, line, owner_id, reason, detail) VALUES (?1, ?2, ?3, ?4, NULL, 'unknown-binding', 'module not found')",
                    )?
                    .execute(params![file, kind, spec, line as i64])?;
            }
        }
        Ok(())
    }

    /// The crate's own name (`[package] name`, dashes as underscores), from its Cargo.toml.
    fn rust_crate_name(&mut self, crate_dir: &str) -> Option<String> {
        if let Some(name) = self.rust_names.get(crate_dir) {
            return name.clone();
        }
        let name = std::fs::read_to_string(self.root.join(crate_dir).join("Cargo.toml"))
            .ok()
            .and_then(|text| cargo_package_name(&text));
        self.rust_names.insert(crate_dir.to_string(), name.clone());
        name
    }

    fn resolve_call(&mut self, file: &str, data: &FileData, call: &Call) -> Result<Res, MapError> {
        if file.ends_with(".rs") {
            return self.resolve_rust(file, data, call);
        }
        let is_ref = call.shape == "ref";
        match call.shape.as_str() {
            "dynamic" => {
                return Ok(Res::Unres("dynamic", "dynamic import()".to_string()));
            }
            "subscript" => {
                return Ok(Res::Unres(
                    "computed-member",
                    "member computed at runtime".to_string(),
                ));
            }
            "other" => {
                let detail = if call.name.starts_with("(expr).") {
                    "receiver is the result of another expression"
                } else {
                    "called expression is not a name"
                };
                return Ok(Res::Unres("unknown-binding", detail.to_string()));
            }
            _ => {}
        }
        let segments: Vec<&str> = call.name.split('.').collect();
        let root_name = segments[0];
        if segments.len() == 1 {
            match self.scoped_definition(file, data, root_name, call) {
                Scoped::Found(target) => return Ok(Res::Hit(target)),
                Scoped::Shadowed => return Ok(unknown_name(root_name, is_ref)),
                Scoped::None => {}
            }
            if let Some(bind) = data.binds.iter().find(|b| b.local == root_name) {
                if bind.kind == "namespace" {
                    return Ok(if is_ref {
                        Res::Skip
                    } else {
                        Res::Unres(
                            "unknown-binding",
                            format!("'{root_name}' is a namespace, not a function"),
                        )
                    });
                }
                return self.follow_binding(file, bind, is_ref);
            }
            if let Some(target) = top_level_definition(file, data, root_name) {
                return Ok(Res::Hit(target));
            }
            return Ok(unknown_name(root_name, is_ref));
        }
        if root_name == "this" {
            if segments.len() == 2 {
                let method = data.ents.iter().find(|e| {
                    e.kind == Kind::Method
                        && e.name == segments[1]
                        && (call.class.is_none() || e.container == call.class)
                });
                if let Some(method) = method {
                    return Ok(Res::Hit(Target {
                        id: method.id.clone(),
                        file: file.to_string(),
                        kind: method.kind,
                        name: method.name.clone(),
                    }));
                }
            }
            return Ok(Res::Unres(
                "unknown-binding",
                "method of this not found in the class".to_string(),
            ));
        }
        if is_shadowed(data, call, root_name) {
            return Ok(Res::Unres(
                "unknown-binding",
                format!("'{root_name}' is a parameter or local variable"),
            ));
        }
        if let Some(bind) = data.binds.iter().find(|b| b.local == root_name) {
            return self.follow_member(file, bind, &segments);
        }
        if segments.len() == 2 {
            let class = data
                .ents
                .iter()
                .find(|e| e.kind == Kind::Class && e.name == root_name);
            if class.is_some() {
                if let Some(method) = data.ents.iter().find(|e| {
                    e.kind == Kind::Method
                        && e.name == segments[1]
                        && e.container.as_deref() == Some(root_name)
                }) {
                    return Ok(Res::Hit(Target {
                        id: method.id.clone(),
                        file: file.to_string(),
                        kind: method.kind,
                        name: method.name.clone(),
                    }));
                }
            }
        }
        if GLOBALS.contains(&root_name) {
            return Ok(Res::Unres("external", format!("global '{root_name}'")));
        }
        Ok(Res::Unres(
            "unknown-binding",
            format!("'{root_name}' is neither an import nor a definition in the file"),
        ))
    }

    /// A function, component or class named `name` visible from the call's scope.
    fn scoped_definition(&self, file: &str, data: &FileData, name: &str, call: &Call) -> Scoped {
        for scope in scope_chain(data, call.owner_id.as_deref()) {
            if data.locals.contains(&(scope.clone(), name.to_string())) {
                return Scoped::Shadowed;
            }
            let found = data
                .ents
                .iter()
                .filter(|e| {
                    e.name == name
                        && e.parent_id.as_deref() == Some(scope.as_str())
                        && matches!(e.kind, Kind::Function | Kind::Component | Kind::Class)
                })
                .min_by(|a, b| (a.line, &a.id).cmp(&(b.line, &b.id)));
            if let Some(ent) = found {
                return Scoped::Found(target_of(file, ent));
            }
        }
        Scoped::None
    }

    fn follow_binding(&mut self, file: &str, bind: &Bind, is_ref: bool) -> Result<Res, MapError> {
        let module = self.module(file, &bind.spec)?;
        Ok(match module {
            Module::External => {
                if is_ref {
                    Res::Skip
                } else {
                    Res::Unres("external", format!("imported from '{}'", bind.spec))
                }
            }
            Module::Asset => Res::Skip,
            Module::Alias => {
                if is_ref {
                    Res::Skip
                } else {
                    Res::Unres("unknown-binding", alias_detail(&bind.spec))
                }
            }
            Module::Missing => {
                if is_ref {
                    Res::Skip
                } else {
                    Res::Unres(
                        "unknown-binding",
                        format!("module '{}' not found", bind.spec),
                    )
                }
            }
            Module::File(target) => {
                let mut seen = HashSet::new();
                match self.find_export(&target, &bind.imported, &mut seen)? {
                    Some(found) => Res::Hit(found),
                    None if is_ref => Res::Skip,
                    None => self.missing_export(&target, &bind.imported)?,
                }
            }
        })
    }

    /// Why `name` cannot be taken from `file`: declared there but not exported, or absent.
    fn missing_export(&mut self, file: &str, name: &str) -> Result<Res, MapError> {
        let data = self.data(file)?;
        let declared = data.ents.iter().any(|e| {
            e.name == name
                && e.container.is_none()
                && matches!(e.kind, Kind::Function | Kind::Component | Kind::Class)
        });
        Ok(if declared {
            Res::Unres(
                "not-exported",
                format!("'{name}' exists in {file} but is not exported"),
            )
        } else {
            Res::Unres(
                "unknown-binding",
                format!("'{name}' is not exported by {file}"),
            )
        })
    }

    fn follow_member(
        &mut self,
        file: &str,
        bind: &Bind,
        segments: &[&str],
    ) -> Result<Res, MapError> {
        let module = self.module(file, &bind.spec)?;
        let target_file = match module {
            Module::External => {
                return Ok(Res::Unres(
                    "external",
                    format!("imported from '{}'", bind.spec),
                ))
            }
            Module::Alias => {
                return Ok(Res::Unres("unknown-binding", alias_detail(&bind.spec)));
            }
            Module::Missing | Module::Asset => {
                return Ok(Res::Unres(
                    "unknown-binding",
                    format!("module '{}' not found", bind.spec),
                ))
            }
            Module::File(target) => target,
        };
        let mut seen = HashSet::new();
        if bind.kind == "namespace" {
            if segments.len() == 2 {
                return match self.find_export(&target_file, segments[1], &mut seen)? {
                    Some(found) => Ok(Res::Hit(found)),
                    None => self.missing_export(&target_file, segments[1]),
                };
            }
            return Ok(Res::Unres(
                "unknown-binding",
                "nested namespace member".to_string(),
            ));
        }
        // `export * as ns from "./x"` seen through `import { ns } from ...; ns.fn()`
        if segments.len() == 2 {
            let data = self.data(&target_file)?;
            let namespace = data
                .exps
                .iter()
                .find(|e| e.kind == "starns" && e.exported == bind.imported)
                .and_then(|e| e.spec.clone());
            if let Some(spec) = namespace {
                if let Module::File(next) = self.module(&target_file, &spec)? {
                    let mut inner = HashSet::new();
                    return match self.find_export(&next, segments[1], &mut inner)? {
                        Some(found) => Ok(Res::Hit(found)),
                        None => self.missing_export(&next, segments[1]),
                    };
                }
            }
        }
        // `import { Cls } from ...; Cls.method()`
        if segments.len() == 2 {
            if let Some(class) = self.find_export(&target_file, &bind.imported, &mut seen)? {
                if class.kind == Kind::Class {
                    let data = self.data(&class.file)?;
                    if let Some(method) = data.ents.iter().find(|e| {
                        e.kind == Kind::Method
                            && e.name == segments[1]
                            && e.container.as_deref() == Some(class.name.as_str())
                    }) {
                        return Ok(Res::Hit(Target {
                            id: method.id.clone(),
                            file: class.file.clone(),
                            kind: method.kind,
                            name: method.name.clone(),
                        }));
                    }
                }
            }
        }
        Ok(Res::Unres(
            "unknown-binding",
            format!("member of imported object '{}'", segments[0]),
        ))
    }

    /// The entity exported as `name` by `file`, following re-exports.
    fn find_export(
        &mut self,
        file: &str,
        name: &str,
        seen: &mut HashSet<(String, String)>,
    ) -> Result<Option<Target>, MapError> {
        if !seen.insert((file.to_string(), name.to_string())) {
            return Ok(None);
        }
        let data = self.data(file)?;
        for export in data.exps.iter().filter(|e| e.exported == name) {
            let found = match (export.kind.as_str(), &export.local) {
                ("reexport", Some(local)) => match &export.spec {
                    Some(spec) => match self.module(file, spec)? {
                        Module::File(next) => self.find_export(&next, local, seen)?,
                        _ => None,
                    },
                    None => None,
                },
                ("named" | "default", Some(local)) => {
                    self.local_or_imported(file, &data, local, seen)?
                }
                _ => None,
            };
            if found.is_some() {
                return Ok(found);
            }
        }
        if name == "default" {
            return Ok(None);
        }
        for export in data.exps.iter().filter(|e| e.kind == "star") {
            let Some(spec) = &export.spec else { continue };
            if let Module::File(next) = self.module(file, spec)? {
                if let Some(found) = self.find_export(&next, name, seen)? {
                    return Ok(Some(found));
                }
            }
        }
        Ok(None)
    }

    fn local_or_imported(
        &mut self,
        file: &str,
        data: &FileData,
        local: &str,
        seen: &mut HashSet<(String, String)>,
    ) -> Result<Option<Target>, MapError> {
        if let Some(ent) = data.ents.iter().find(|e| {
            e.name == local
                && e.container.is_none()
                && matches!(
                    e.kind,
                    Kind::Function | Kind::Component | Kind::Class | Kind::Callback
                )
        }) {
            return Ok(Some(Target {
                id: ent.id.clone(),
                file: file.to_string(),
                kind: ent.kind,
                name: ent.name.clone(),
            }));
        }
        if let Some(bind) = data.binds.iter().find(|b| b.local == local) {
            if bind.kind != "namespace" {
                if let Module::File(next) = self.module(file, &bind.spec)? {
                    return self.find_export(&next, &bind.imported, seen);
                }
            }
        }
        Ok(None)
    }

    fn module(&mut self, from: &str, spec: &str) -> Result<Module, MapError> {
        let key = (from.to_string(), spec.to_string());
        if let Some(found) = self.modules.get(&key) {
            return Ok(found.clone());
        }
        let module = self.compute_module(from, spec);
        self.modules.insert(key, module.clone());
        Ok(module)
    }

    fn compute_module(&mut self, from: &str, spec: &str) -> Module {
        let dir = from.rsplit_once('/').map_or("", |(d, _)| d);
        let relative =
            spec == "." || spec == ".." || spec.starts_with("./") || spec.starts_with("../");
        if relative {
            return match join_norm(dir, spec).and_then(|p| self.try_candidates(&p)) {
                Some(found) => Module::File(found),
                None if is_asset(spec) => Module::Asset,
                None => Module::Missing,
            };
        }
        if spec.starts_with('/') {
            return Module::Missing;
        }
        if ["jsr:", "npm:", "node:", "data:", "http://", "https://"]
            .iter()
            .any(|p| spec.starts_with(p))
        {
            return Module::External;
        }
        let configs = self.configs_for(dir);
        let mut matched = false;
        for config in configs.iter() {
            let base = config
                .base_url
                .clone()
                .unwrap_or_else(|| config.paths_base.clone());
            let mut hits: Vec<(usize, &Vec<String>, String)> = Vec::new();
            for (pattern, targets) in &config.paths {
                if let Some(capture) = match_pattern(pattern, spec) {
                    let prefix = pattern.split('*').next().map_or(0, str::len);
                    hits.push((prefix, targets, capture));
                }
            }
            hits.sort_by_key(|a| std::cmp::Reverse(a.0));
            for (_, targets, capture) in hits {
                matched = true;
                for target in targets {
                    let replaced = target.replacen('*', &capture, 1);
                    if let Some(found) =
                        join_norm(&base, &replaced).and_then(|p| self.try_candidates(&p))
                    {
                        return Module::File(found);
                    }
                }
            }
            if let Some(base_url) = &config.base_url {
                if let Some(found) = join_norm(base_url, spec).and_then(|p| self.try_candidates(&p))
                {
                    return Module::File(found);
                }
            }
        }
        if matched {
            Module::Missing
        } else if self.is_known_package(dir, spec) {
            Module::External
        } else {
            Module::Alias
        }
    }

    /// A package from a package.json up the tree, a node_modules folder, an import map or a Node builtin.
    fn is_known_package(&mut self, dir: &str, spec: &str) -> bool {
        let package = package_name(spec);
        if NODE_BUILTINS.contains(&package) {
            return true;
        }
        let mut current = dir.to_string();
        loop {
            if self.package_names(&current).contains(package)
                || self
                    .root
                    .join(&current)
                    .join("node_modules")
                    .join(package)
                    .is_dir()
                || self.import_map_keys(&current).iter().any(|key| {
                    key == spec || (key.ends_with('/') && spec.starts_with(key.as_str()))
                })
            {
                return true;
            }
            if current.is_empty() {
                return false;
            }
            current = current
                .rsplit_once('/')
                .map_or(String::new(), |(parent, _)| parent.to_string());
        }
    }

    fn package_names(&mut self, dir: &str) -> Rc<HashSet<String>> {
        if let Some(found) = self.packages.get(dir) {
            return found.clone();
        }
        let rel = if dir.is_empty() {
            "package.json".to_string()
        } else {
            format!("{dir}/package.json")
        };
        let mut names = HashSet::new();
        if let Some(json) = read_jsonc(&self.root.join(rel)) {
            for section in [
                "dependencies",
                "devDependencies",
                "peerDependencies",
                "optionalDependencies",
            ] {
                if let Some(map) = json.get(section).and_then(|v| v.as_object()) {
                    names.extend(map.keys().cloned());
                }
            }
        }
        let names = Rc::new(names);
        self.packages.insert(dir.to_string(), names.clone());
        names
    }

    /// Keys of the `imports` map in `dir` (deno.json, deno.jsonc or import_map.json).
    fn import_map_keys(&mut self, dir: &str) -> Rc<Vec<String>> {
        if let Some(found) = self.import_maps.get(dir) {
            return found.clone();
        }
        let mut keys = Vec::new();
        for name in ["deno.json", "deno.jsonc", "import_map.json"] {
            let rel = if dir.is_empty() {
                name.to_string()
            } else {
                format!("{dir}/{name}")
            };
            if let Some(json) = read_jsonc(&self.root.join(rel)) {
                if let Some(map) = json.get("imports").and_then(|v| v.as_object()) {
                    keys.extend(map.keys().cloned());
                }
            }
        }
        let keys = Rc::new(keys);
        self.import_maps.insert(dir.to_string(), keys.clone());
        keys
    }

    fn try_candidates(&self, path: &str) -> Option<String> {
        if self.files.contains(path) {
            return Some(path.to_string());
        }
        if let Some((stem, ext)) = path.rsplit_once('.') {
            if matches!(ext, "js" | "jsx" | "mjs" | "cjs") {
                for alt in ["ts", "tsx"] {
                    let candidate = format!("{stem}.{alt}");
                    if self.files.contains(&candidate) {
                        return Some(candidate);
                    }
                }
            }
        }
        for ext in CODE_EXTS {
            let candidate = format!("{path}.{ext}");
            if self.files.contains(&candidate) {
                return Some(candidate);
            }
        }
        for ext in CODE_EXTS {
            let candidate = if path.is_empty() {
                format!("index.{ext}")
            } else {
                format!("{path}/index.{ext}")
            };
            if self.files.contains(&candidate) {
                return Some(candidate);
            }
        }
        None
    }

    /// Alias configs of the nearest folder (walking up) that has a tsconfig or import map.
    fn configs_for(&mut self, dir: &str) -> Rc<Vec<Config>> {
        if let Some(found) = self.configs.get(dir) {
            return found.clone();
        }
        let mut current = dir.to_string();
        let found = loop {
            let loaded = load_folder_configs(self.root, &current);
            if !loaded.is_empty() {
                break loaded;
            }
            if current.is_empty() {
                break Vec::new();
            }
            current = current
                .rsplit_once('/')
                .map_or(String::new(), |(parent, _)| parent.to_string());
        };
        let found = Rc::new(found);
        self.configs.insert(dir.to_string(), found.clone());
        found
    }
}

fn unknown_name(name: &str, is_ref: bool) -> Res {
    if is_ref {
        Res::Skip
    } else if GLOBALS.contains(&name) {
        Res::Unres("external", format!("global '{name}'"))
    } else {
        Res::Unres(
            "unknown-binding",
            format!("'{name}' is a local variable, a parameter or an unknown global"),
        )
    }
}

enum Scoped {
    Found(Target),
    /// A parameter or local variable hides any outer definition of the name.
    Shadowed,
    None,
}

fn target_of(file: &str, ent: &Ent) -> Target {
    Target {
        id: ent.id.clone(),
        file: file.to_string(),
        kind: ent.kind,
        name: ent.name.clone(),
    }
}

/// Function, component or class declared at the top level; the first one by line.
fn top_level_definition(file: &str, data: &FileData, name: &str) -> Option<Target> {
    data.ents
        .iter()
        .filter(|e| {
            e.name == name
                && e.parent_id.is_none()
                && matches!(e.kind, Kind::Function | Kind::Component | Kind::Class)
        })
        .min_by(|a, b| (a.line, &a.id).cmp(&(b.line, &b.id)))
        .map(|e| target_of(file, e))
}

fn is_shadowed(data: &FileData, call: &Call, name: &str) -> bool {
    scope_chain(data, call.owner_id.as_deref())
        .into_iter()
        .any(|scope| data.locals.contains(&(scope, name.to_string())))
}

fn alias_detail(spec: &str) -> String {
    format!("alias-not-found: '{spec}' is not a known alias, package or import map entry")
}

/// `@scope/name/sub` -> `@scope/name`; `name/sub` -> `name`.
fn package_name(spec: &str) -> &str {
    let mut parts = spec.splitn(3, '/');
    let first = parts.next().unwrap_or(spec);
    if first.starts_with('@') {
        match parts.next() {
            Some(second) => &spec[..first.len() + 1 + second.len()],
            None => first,
        }
    } else {
        first
    }
}

const NODE_BUILTINS: &[&str] = &[
    "assert",
    "buffer",
    "child_process",
    "cluster",
    "crypto",
    "dns",
    "events",
    "fs",
    "http",
    "http2",
    "https",
    "net",
    "os",
    "path",
    "perf_hooks",
    "process",
    "querystring",
    "readline",
    "stream",
    "string_decoder",
    "timers",
    "tls",
    "url",
    "util",
    "vm",
    "worker_threads",
    "zlib",
];

/// The type path of the enclosing `impl` starts with a name something local hides
/// (a generic, a local `use`, type or glob).
fn class_shadowed(data: &FileData, call: &Call, class: &str) -> bool {
    let first = class.split("::").next().unwrap_or(class);
    let special = matches!(first, "crate" | "self" | "super");
    !special && (is_shadowed(data, call, first) || is_shadowed(data, call, "*"))
}

/// The method the call sits in (nearest one up the chain) records the type path of its
/// `impl`: the block is at the top of the file or of an inline `mod`.
fn in_tracked_impl(data: &FileData, owner_id: Option<&str>) -> bool {
    let prefix = super::rust::IMPL_OF;
    let nearest = scope_chain(data, owner_id).into_iter().find(|id| {
        data.ents
            .iter()
            .any(|e| &e.id == id && e.kind == Kind::Method)
    });
    nearest.is_some_and(|id| {
        data.locals
            .iter()
            .any(|(scope, name)| *scope == id && name.starts_with(prefix))
    })
}

/// The inline `mod` of its file a call sits in (the scope id of the innermost one), if any.
fn inline_mod(data: &FileData, owner_id: Option<&str>) -> Option<String> {
    let scope = super::rust::MOD_SCOPE;
    if let Some(id) = owner_id.filter(|id| id.contains(scope)) {
        return Some(id.to_string());
    }
    scope_chain(data, owner_id).iter().find_map(|id| {
        data.ents
            .iter()
            .find(|e| &e.id == id)
            .and_then(|e| e.parent_id.clone())
            .filter(|parent| parent.contains(scope))
    })
}

/// Entity ids from the one that owns the call up to the outermost, nearest first.
fn scope_chain(data: &FileData, owner_id: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = owner_id.map(str::to_string);
    while let Some(id) = current {
        let Some(ent) = data.ents.iter().find(|e| e.id == id) else {
            break;
        };
        out.push(ent.id.clone());
        current = ent.parent_id.clone();
        if out.len() > 64 {
            break;
        }
    }
    out
}

fn is_asset(spec: &str) -> bool {
    let last = spec.rsplit('/').next().unwrap_or(spec);
    last.rsplit_once('.')
        .is_some_and(|(_, ext)| ASSET_EXTS.contains(&ext.to_ascii_lowercase().as_str()))
}

/// Join a relative path onto a folder (both relative to the root); `None` when it escapes the root.
fn join_norm(dir: &str, rel: &str) -> Option<String> {
    if rel.starts_with('/') {
        return None;
    }
    let mut parts: Vec<&str> = dir.split('/').filter(|p| !p.is_empty()).collect();
    for part in rel.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    Some(parts.join("/"))
}

/// Capture of the `*` when `spec` matches a tsconfig `paths` pattern.
fn match_pattern(pattern: &str, spec: &str) -> Option<String> {
    match pattern.split_once('*') {
        None => (pattern == spec).then(String::new),
        Some((prefix, suffix)) => {
            if spec.len() >= prefix.len() + suffix.len()
                && spec.starts_with(prefix)
                && spec.ends_with(suffix)
            {
                Some(spec[prefix.len()..spec.len() - suffix.len()].to_string())
            } else {
                None
            }
        }
    }
}

fn read_jsonc(path: &Path) -> Option<serde_json::Value> {
    let raw = fs::read_to_string(path).ok()?;
    let cleaned = strip_trailing_commas(&strip_comments(raw.trim_start_matches('\u{feff}')));
    serde_json::from_str(&cleaned).ok()
}

fn strip_comments(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut in_string = false;
    while i < chars.len() {
        let c = chars[i];
        if in_string {
            out.push(c);
            if c == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 1;
            } else if c == '"' {
                in_string = false;
            }
        } else if c == '"' {
            in_string = true;
            out.push(c);
        } else if c == '/' && chars.get(i + 1) == Some(&'/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        } else if c == '/' && chars.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i += 2;
            continue;
        } else {
            out.push(c);
        }
        i += 1;
    }
    out
}

fn strip_trailing_commas(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut in_string = false;
    for (i, &c) in chars.iter().enumerate() {
        if in_string {
            out.push(c);
            if c == '"' && chars[..i].iter().rev().take_while(|&&p| p == '\\').count() % 2 == 0 {
                in_string = false;
            }
            continue;
        }
        if c == '"' {
            in_string = true;
        } else if c == ',' {
            let next = chars[i + 1..].iter().find(|n| !n.is_whitespace());
            if matches!(next, Some('}') | Some(']')) {
                continue;
            }
        }
        out.push(c);
    }
    out
}

fn load_folder_configs(root: &Path, dir: &str) -> Vec<Config> {
    let mut out = Vec::new();
    for name in ["tsconfig.json", "jsconfig.json"] {
        let rel = if dir.is_empty() {
            name.to_string()
        } else {
            format!("{dir}/{name}")
        };
        if root.join(&rel).is_file() {
            load_ts_config(root, &rel, 0, &mut out);
        }
    }
    for name in ["deno.json", "deno.jsonc", "import_map.json"] {
        let rel = if dir.is_empty() {
            name.to_string()
        } else {
            format!("{dir}/{name}")
        };
        if let Some(config) = load_import_map(root, &rel) {
            out.push(config);
        }
    }
    out
}

fn load_ts_config(root: &Path, rel: &str, depth: usize, out: &mut Vec<Config>) {
    let Some(config) = merged_ts_config(root, rel, 0) else {
        return;
    };
    if config.base_url.is_some() || !config.paths.is_empty() {
        out.push(config);
    }
    if depth > 0 {
        return;
    }
    let Some(json) = read_jsonc(&root.join(rel)) else {
        return;
    };
    let dir = rel.rsplit_once('/').map_or("", |(d, _)| d);
    let references = json.get("references").and_then(|v| v.as_array());
    for reference in references.into_iter().flatten() {
        let Some(path) = reference.get("path").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(joined) = join_norm(dir, path) else {
            continue;
        };
        let file = if joined.ends_with(".json") {
            joined
        } else if joined.is_empty() {
            "tsconfig.json".to_string()
        } else {
            format!("{joined}/tsconfig.json")
        };
        if root.join(&file).is_file() {
            load_ts_config(root, &file, depth + 1, out);
        }
    }
}

fn merged_ts_config(root: &Path, rel: &str, depth: usize) -> Option<Config> {
    let json = read_jsonc(&root.join(rel))?;
    let dir = rel.rsplit_once('/').map_or("", |(d, _)| d);
    let options = json.get("compilerOptions");
    let mut config = Config {
        paths_base: dir.to_string(),
        ..Config::default()
    };
    if let Some(base) = options
        .and_then(|o| o.get("baseUrl"))
        .and_then(|v| v.as_str())
    {
        config.base_url = join_norm(dir, base);
    }
    if let Some(paths) = options
        .and_then(|o| o.get("paths"))
        .and_then(|v| v.as_object())
    {
        for (pattern, targets) in paths {
            let list: Vec<String> = targets
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| t.as_str().map(str::to_string))
                .collect();
            config.paths.push((pattern.clone(), list));
        }
    }
    if depth < 5 && (config.base_url.is_none() || config.paths.is_empty()) {
        if let Some(parent) = json.get("extends").and_then(|v| v.as_str()) {
            if parent.starts_with('.') {
                if let Some(joined) = join_norm(dir, parent) {
                    let candidates = [joined.clone(), format!("{joined}.json")];
                    for candidate in candidates {
                        if root.join(&candidate).is_file() {
                            if let Some(base) = merged_ts_config(root, &candidate, depth + 1) {
                                if config.base_url.is_none() {
                                    config.base_url = base.base_url;
                                }
                                if config.paths.is_empty() {
                                    config.paths = base.paths;
                                    config.paths_base = base.paths_base;
                                }
                            }
                            break;
                        }
                    }
                }
            }
        }
    }
    Some(config)
}

/// Local entries of a Deno `imports` map, as `paths`-like patterns.
fn load_import_map(root: &Path, rel: &str) -> Option<Config> {
    if !root.join(rel).is_file() {
        return None;
    }
    let json = read_jsonc(&root.join(rel))?;
    let imports = json.get("imports")?.as_object()?;
    let dir = rel.rsplit_once('/').map_or("", |(d, _)| d);
    let mut config = Config {
        paths_base: dir.to_string(),
        ..Config::default()
    };
    for (key, value) in imports {
        let Some(value) = value.as_str() else {
            continue;
        };
        if !(value.starts_with("./") || value.starts_with("../")) {
            continue;
        }
        if let Some(prefix) = key.strip_suffix('/') {
            let target = value.trim_end_matches('/');
            config
                .paths
                .push((format!("{prefix}/*"), vec![format!("{target}/*")]));
        } else {
            config.paths.push((key.clone(), vec![value.to_string()]));
        }
    }
    (!config.paths.is_empty()).then_some(config)
}
