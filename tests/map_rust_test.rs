//! Rust in the code map, and `elo map diff`.
use std::fs;
use std::path::Path;
use std::process::Command;

use elo_ctx::map::{diff, query_calls, query_contains, query_imports, sync};

fn write(dir: &Path, rel: &str, body: &str) {
    let path = dir.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

fn read(dir: &Path, rel: &str) -> String {
    fs::read_to_string(dir.join(rel)).unwrap()
}

fn crate_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "Cargo.toml",
        "[package]\nname = \"my-crate\"\nversion = \"0.1.0\"\n",
    );
    write(
        dir.path(),
        "src/lib.rs",
        "pub mod a;\nuse crate::a::helper;\n\npub fn top() {\n    helper();\n    a::helper();\n    let f = a::Foo::new();\n    f.go();\n}\n",
    );
    write(
        dir.path(),
        "src/a.rs",
        "pub fn helper() {}\n\npub struct Foo;\n\nimpl Foo {\n    pub fn new() -> Self {\n        Foo\n    }\n    pub fn go(&self) {\n        self.inner();\n        Self::new();\n    }\n    fn inner(&self) {}\n}\n",
    );
    write(
        dir.path(),
        "tests/t.rs",
        "use my_crate::a;\n\n#[test]\nfn t() {\n    a::helper();\n}\n",
    );
    dir
}

fn callers(dir: &Path, name: &str) -> Vec<String> {
    let report = query_calls(dir, name).unwrap();
    report
        .resolved
        .iter()
        .map(|h| h.who.split(" (in ").next().unwrap().to_string())
        .collect()
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .output()
        .unwrap();
    assert!(status.status.success(), "{status:?}");
}

#[test]
fn rust_entities_calls_and_uses_resolve_inside_the_crate() {
    let dir = crate_dir();
    sync(dir.path(), None).unwrap();
    let hits = query_contains(dir.path(), "new").unwrap().hits;
    assert!(
        hits.iter()
            .any(|e| e.name == "new" && e.container.as_deref() == Some("Foo")),
        "{hits:?}"
    );
    let mut helper = callers(dir.path(), "helper");
    helper.sort();
    assert_eq!(
        helper,
        ["t", "top", "top"],
        "use, child module path and package name"
    );
    assert_eq!(callers(dir.path(), "inner"), ["go"], "self.inner()");
    let mut new = callers(dir.path(), "new");
    new.sort();
    assert_eq!(new, ["go", "top"], "Type::new() and Self::new()");
    assert!(
        callers(dir.path(), "go").is_empty(),
        "value.go(): the receiver type is unknown"
    );
    let importers: Vec<String> = query_imports(dir.path(), "src/a.rs")
        .unwrap()
        .resolved
        .iter()
        .map(|h| h.file.clone())
        .collect();
    assert!(
        importers.contains(&"src/lib.rs".to_string()),
        "{importers:?}"
    );
    assert!(
        importers.contains(&"tests/t.rs".to_string()),
        "{importers:?}"
    );
}

#[test]
fn rust_never_links_what_the_language_would_not() {
    let dir = crate_dir();
    write(
        dir.path(),
        "src/b.rs",
        "pub fn f() {}\npub fn g(f: fn()) {\n    f();\n}\npub fn h(s: String) {\n    let _ = s.clone();\n}\npub fn later() {\n    fresh();\n}\n",
    );
    let lib = format!("{}pub mod b;\npub mod d;\n", read(dir.path(), "src/lib.rs"));
    write(dir.path(), "src/lib.rs", &lib);
    write(
        dir.path(),
        "src/d.rs",
        "pub fn fresh() {}\npub fn clone() {}\n",
    );
    sync(dir.path(), None).unwrap();
    assert!(
        callers(dir.path(), "f").is_empty(),
        "the call is to the parameter f"
    );
    assert!(
        callers(dir.path(), "clone").is_empty(),
        "s.clone() is not d::clone"
    );
    assert!(
        callers(dir.path(), "fresh").is_empty(),
        "fresh() without use is not visible"
    );
    // Once imported, it resolves, without any change to the file that defines it.
    let b = read(dir.path(), "src/b.rs")
        .replace("pub fn f() {}", "use crate::d::fresh;\npub fn f() {}");
    write(dir.path(), "src/b.rs", &b);
    sync(dir.path(), None).unwrap();
    assert_eq!(callers(dir.path(), "fresh"), ["later"]);
}

#[test]
fn each_binary_and_test_is_its_own_crate() {
    let dir = crate_dir();
    write(
        dir.path(),
        "src/bin/tool.rs",
        "fn helper() {}\nfn main() {\n    helper();\n}\n",
    );
    write(
        dir.path(),
        "tests/u.rs",
        "mod common;\nfn local() {}\n#[test]\nfn u() {\n    crate::local();\n    common::shared();\n}\n",
    );
    write(
        dir.path(),
        "tests/common/mod.rs",
        "pub fn shared() {}\npub mod deep;\n",
    );
    write(dir.path(), "tests/common/deep/mod.rs", "pub mod inner;\n");
    write(
        dir.path(),
        "tests/common/deep/inner.rs",
        "pub fn up() {\n    super::super::shared();\n}\n",
    );
    sync(dir.path(), None).unwrap();
    let bin = query_calls(dir.path(), "helper").unwrap();
    let from_main: Vec<_> = bin
        .resolved
        .iter()
        .filter(|h| h.file == "src/bin/tool.rs")
        .collect();
    assert_eq!(from_main.len(), 1, "{:?}", bin.resolved);
    assert_eq!(
        from_main[0].to_file.as_deref(),
        Some("src/bin/tool.rs"),
        "the binary's own helper"
    );
    assert_eq!(
        callers(dir.path(), "local"),
        ["u"],
        "crate:: in a test starts at the test file"
    );
    let mut shared = callers(dir.path(), "shared");
    shared.sort();
    assert_eq!(shared, ["u", "up"], "a child module and super::super");
}

#[test]
fn trait_declarations_are_methods() {
    let dir = crate_dir();
    write(
        dir.path(),
        "src/tr.rs",
        "pub trait Shape {\n    fn area(&self) -> f64;\n    fn twice(&self) -> f64 {\n        self.area() * 2.0\n    }\n}\n",
    );
    let lib = format!("{}pub mod tr;\n", read(dir.path(), "src/lib.rs"));
    write(dir.path(), "src/lib.rs", &lib);
    sync(dir.path(), None).unwrap();
    let hits = query_contains(dir.path(), "area").unwrap().hits;
    assert!(
        hits.iter()
            .any(|e| e.name == "area" && e.container.as_deref() == Some("Shape")),
        "{hits:?}"
    );
    assert_eq!(callers(dir.path(), "area"), ["twice"]);
}

#[test]
fn diff_lists_changed_entities_and_their_callers() {
    let dir = crate_dir();
    write(dir.path(), "src/gone.rs", "pub fn old_one() {}\n");
    git(dir.path(), &["init", "-q"]);
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "base"]);
    sync(dir.path(), None).unwrap();
    let a = read(dir.path(), "src/a.rs")
        .replace("pub fn helper() {}", "pub fn helper() {\n    let _ = 1;\n}");
    write(dir.path(), "src/a.rs", &a);
    fs::remove_file(dir.path().join("src/gone.rs")).unwrap();
    write(dir.path(), "src/extra.rs", "pub fn added_one() {}\n");
    let report = diff::diff(dir.path(), dir.path(), "HEAD", 1).unwrap();
    let changed: Vec<(String, &str)> = report
        .changed
        .iter()
        .map(|c| (c.name.clone(), c.how))
        .collect();
    assert!(
        changed.contains(&("helper".to_string(), "changed")),
        "{changed:?}"
    );
    assert!(
        changed.contains(&("old_one".to_string(), "removed")),
        "{changed:?}"
    );
    assert!(
        changed.contains(&("added_one".to_string(), "added")),
        "{changed:?}"
    );
    assert!(
        !changed.iter().any(|(n, _)| n == "go"),
        "untouched: {changed:?}"
    );
    let helper_callers: Vec<&str> = report
        .callers
        .iter()
        .filter(|c| c.of == "helper")
        .map(|c| c.file.as_str())
        .collect();
    assert!(
        helper_callers.contains(&"src/lib.rs") && helper_callers.contains(&"tests/t.rs"),
        "{helper_callers:?}"
    );
    assert!(
        diff::diff(dir.path(), dir.path(), "--output=x", 1).is_err(),
        "an option is not a base"
    );
}

#[test]
fn diff_is_exact_about_what_changed() {
    let dir = crate_dir();
    write(
        dir.path(),
        "src/two.rs",
        "pub struct A;\npub struct B;\nimpl A {\n    pub fn new() -> Self {\n        A\n    }\n}\nimpl B {\n    pub fn new() -> Self {\n        B\n    }\n}\npub fn first() {}\n\n#[cfg(test)]\nfn guarded() {}\n",
    );
    write(
        dir.path(),
        "src/moved.rs",
        "pub fn stays() {}\n\npub fn goes() {}\n",
    );
    let lib = format!(
        "{}pub mod two;\npub mod moved;\npub fn user() {{\n    two::A::new();\n    two::B::new();\n}}\n",
        read(dir.path(), "src/lib.rs")
    );
    write(dir.path(), "src/lib.rs", &lib);
    git(dir.path(), &["init", "-q"]);
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "base"]);
    sync(dir.path(), None).unwrap();
    // A new function at the top, only A::new's body changed, only an attribute changed.
    let two = read(dir.path(), "src/two.rs")
        .replace("        A\n", "        let a = A;\n        a\n")
        .replace("#[cfg(test)]", "#[cfg(not(test))]");
    write(
        dir.path(),
        "src/two.rs",
        &format!("pub fn top_new() {{}}\n{two}"),
    );
    // A rename with an edit: the removed function is still reported.
    git(dir.path(), &["mv", "src/moved.rs", "src/renamed.rs"]);
    write(dir.path(), "src/renamed.rs", "pub fn stays() {}\n");
    let report = diff::diff(dir.path(), dir.path(), "HEAD", 1).unwrap();
    let changed: Vec<(String, &str)> = report
        .changed
        .iter()
        .map(|c| (c.name.clone(), c.how))
        .collect();
    assert!(
        changed.contains(&("top_new".to_string(), "added")),
        "{changed:?}"
    );
    assert!(
        changed.contains(&("guarded".to_string(), "changed")),
        "attribute: {changed:?}"
    );
    assert!(
        changed.contains(&("goes".to_string(), "removed")),
        "rename: {changed:?}"
    );
    assert!(
        !changed.iter().any(|(n, _)| n == "first"),
        "only moved down: {changed:?}"
    );
    assert_eq!(
        changed.iter().filter(|(n, _)| n == "new").count(),
        1,
        "only A::new: {changed:?}"
    );
    let news: Vec<&str> = report
        .callers
        .iter()
        .filter(|c| c.of == "new")
        .map(|c| c.who.as_str())
        .collect();
    assert_eq!(news.len(), 1, "A::new's caller only: {:?}", report.callers);
}

#[test]
fn a_renamed_package_resolves_again() {
    let dir = crate_dir();
    sync(dir.path(), None).unwrap();
    assert!(callers(dir.path(), "helper").contains(&"t".to_string()));
    write(
        dir.path(),
        "Cargo.toml",
        "[package]\nname = \"other-name\"\nversion = \"0.1.0\"\n",
    );
    sync(dir.path(), None).unwrap();
    assert!(
        !callers(dir.path(), "helper").contains(&"t".to_string()),
        "my_crate:: no longer names it"
    );
}

#[test]
fn rust_scope_roots_and_types_are_exact() {
    let dir = crate_dir();
    // 1. crate:: from main.rs is main.rs; from a module shared by lib and main, unknown.
    write(
        dir.path(),
        "src/main.rs",
        "mod x;\nfn f() {}\nfn main() {\n    crate::f();\n}\n",
    );
    write(
        dir.path(),
        "src/x.rs",
        "pub fn y() {\n    crate::top();\n}\n",
    );
    // 2. An inline module's function is not the file's: the use wins (it is external).
    write(
        dir.path(),
        "src/inl.rs",
        "mod m {\n    pub fn ff() {}\n}\nuse dependencia::ff;\npub fn g() {\n    ff();\n}\n",
    );
    // 3. Loop, if-let and match bindings shadow functions.
    write(
        dir.path(),
        "src/sh.rs",
        "pub fn k() {}\npub fn l(v: Vec<fn()>, o: Option<fn()>) {\n    for k in v {\n        k();\n    }\n    if let Some(k) = o {\n        k();\n    }\n    match o {\n        Some(k) => k(),\n        None => {}\n    }\n}\n",
    );
    // 4. An inner Foo is not the imported one.
    write(
        dir.path(),
        "src/ty.rs",
        "mod inner {\n    pub struct Bar;\n    impl Bar {\n        pub fn make() {}\n    }\n}\nuse dependencia::Bar;\npub fn z() {\n    Bar::make();\n}\n",
    );
    // 5. A file no `mod` declares is not a module.
    write(dir.path(), "src/orphan.rs", "pub fn lost() {}\n");
    write(
        dir.path(),
        "src/uses.rs",
        "pub fn w() {\n    orphan::lost();\n}\n",
    );
    let lib = format!(
        "{}pub mod inl;\npub mod sh;\npub mod ty;\npub mod uses;\n",
        read(dir.path(), "src/lib.rs")
    );
    write(dir.path(), "src/lib.rs", &lib);
    sync(dir.path(), None).unwrap();
    let f = query_calls(dir.path(), "f").unwrap();
    assert_eq!(f.resolved.len(), 1, "{:?}", f.resolved);
    assert_eq!(f.resolved[0].to_file.as_deref(), Some("src/main.rs"));
    assert!(
        !callers(dir.path(), "top").contains(&"y".to_string()),
        "lib or main: unknown"
    );
    assert!(
        callers(dir.path(), "ff").is_empty(),
        "m::ff is not the imported ff"
    );
    assert!(
        callers(dir.path(), "k").is_empty(),
        "every k() calls a binding"
    );
    assert!(
        callers(dir.path(), "make").is_empty(),
        "the imported Bar is not inner::Bar"
    );
    assert!(
        callers(dir.path(), "lost").is_empty(),
        "orphan.rs is not a module"
    );
}

#[test]
fn a_package_name_with_comments_or_single_quotes_is_read() {
    for manifest in [
        "[package]\nname = \"my-crate\" # the name\nversion = \"0.1.0\"\n",
        "[package]\nname = 'my-crate'\nversion = '0.1.0'\n",
    ] {
        let dir = crate_dir();
        write(dir.path(), "Cargo.toml", manifest);
        sync(dir.path(), None).unwrap();
        assert!(
            callers(dir.path(), "helper").contains(&"t".to_string()),
            "{manifest}"
        );
    }
}

#[test]
fn diff_keeps_callers_across_a_rename_and_reports_odd_paths() {
    let dir = crate_dir();
    write(dir.path(), "src/odd\tname.rs", "pub fn odd() {}\n");
    git(dir.path(), &["init", "-q"]);
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "base"]);
    sync(dir.path(), None).unwrap();
    // a.rs renamed to b.rs with helper's body edited: helper keeps its callers.
    git(dir.path(), &["mv", "src/a.rs", "src/b.rs"]);
    let b = read(dir.path(), "src/b.rs")
        .replace("pub fn helper() {}", "pub fn helper() {\n    let _ = 2;\n}");
    write(dir.path(), "src/b.rs", &b);
    write(
        dir.path(),
        "src/odd\tname.rs",
        "pub fn odd() {\n    let _ = 3;\n}\n",
    );
    let report = diff::diff(dir.path(), dir.path(), "HEAD", 1).unwrap();
    assert!(
        report
            .changed
            .iter()
            .any(|c| c.name == "helper" && c.how == "changed"),
        "{:?}",
        report.changed
    );
    let helper: Vec<&str> = report
        .callers
        .iter()
        .filter(|c| c.of == "helper")
        .map(|c| c.file.as_str())
        .collect();
    assert!(
        helper.contains(&"src/lib.rs"),
        "callers found under the old path: {helper:?}"
    );
    assert!(
        report
            .unread
            .iter()
            .any(|u| u.contains("special characters")),
        "{:?}",
        report.unread
    );
}

#[test]
fn types_follow_aliases_and_modules_need_a_real_declaration() {
    let dir = crate_dir();
    // 1. An alias names the real type: Bar here is a::Foo, not c::Bar.
    write(
        dir.path(),
        "src/c.rs",
        "pub struct Bar;\nimpl Bar {\n    pub fn new() {}\n}\n",
    );
    write(
        dir.path(),
        "src/al.rs",
        "use crate::a::Foo as Bar;\npub fn via_alias() {\n    Bar::new();\n}\n",
    );
    // 2. `use self::x` and a `mod x;` inside an inline module do not declare src/x.rs.
    write(dir.path(), "src/x.rs", "pub fn in_x() {}\n");
    write(
        dir.path(),
        "src/decl.rs",
        "use self::x as other;\nmod inner {\n    mod x;\n}\npub fn caller() {\n    x::in_x();\n}\n",
    );
    // 3. A file no `mod` declares calls nothing.
    write(
        dir.path(),
        "src/orphan.rs",
        "pub fn o() {\n    crate::top();\n}\n",
    );
    let lib = format!(
        "{}pub mod c;\npub mod al;\npub mod decl;\n",
        read(dir.path(), "src/lib.rs")
    );
    write(dir.path(), "src/lib.rs", &lib);
    sync(dir.path(), None).unwrap();
    let new = query_calls(dir.path(), "new").unwrap();
    let alias: Vec<_> = new
        .resolved
        .iter()
        .filter(|h| h.file == "src/al.rs")
        .collect();
    assert_eq!(alias.len(), 1, "{:?}", new.resolved);
    assert_eq!(
        alias[0].to_file.as_deref(),
        Some("src/a.rs"),
        "the alias is a::Foo"
    );
    assert!(
        callers(dir.path(), "in_x").is_empty(),
        "src/x.rs is not declared"
    );
    assert!(
        !callers(dir.path(), "top").contains(&"o".to_string()),
        "orphan file"
    );
}

#[test]
fn diff_keeps_callers_of_top_level_typescript_functions() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "src/a.ts",
        "export function f() {\n  return 1;\n}\n",
    );
    write(
        dir.path(),
        "src/b.ts",
        "import { f } from './a';\nexport function g() {\n  return f();\n}\n",
    );
    git(dir.path(), &["init", "-q"]);
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "base"]);
    sync(dir.path(), None).unwrap();
    write(
        dir.path(),
        "src/a.ts",
        "export function f() {\n  return 2;\n}\n",
    );
    let report = diff::diff(dir.path(), dir.path(), "HEAD", 1).unwrap();
    assert!(
        report.changed.iter().any(|c| c.name == "f"),
        "{:?}",
        report.changed
    );
    assert!(
        report
            .callers
            .iter()
            .any(|c| c.of == "f" && c.file == "src/b.ts"),
        "{:?}",
        report.callers
    );
}

#[test]
fn crate_paths_follow_the_root_that_declares_the_module() {
    let dir = crate_dir();
    write(dir.path(), "src/main.rs", "fn main() {}\n");
    write(
        dir.path(),
        "src/only_lib.rs",
        "pub fn uses() {\n    crate::top();\n}\n",
    );
    let lib = format!("{}pub mod only_lib;\n", read(dir.path(), "src/lib.rs"));
    write(dir.path(), "src/lib.rs", &lib);
    sync(dir.path(), None).unwrap();
    assert!(
        callers(dir.path(), "top").contains(&"uses".to_string()),
        "only lib.rs declares only_lib: crate:: is the library"
    );
}

#[test]
fn an_impl_no_mod_compiles_is_never_a_target() {
    let dir = crate_dir();
    write(dir.path(), "src/b.rs", "pub struct Bee;\n");
    write(
        dir.path(),
        "src/orphan.rs",
        "use crate::b::Bee;\nimpl Bee {\n    pub fn make() {}\n}\n",
    );
    let lib = format!(
        "{}pub mod b;\npub fn makes() {{\n    b::Bee::make();\n}}\n",
        read(dir.path(), "src/lib.rs")
    );
    write(dir.path(), "src/lib.rs", &lib);
    sync(dir.path(), None).unwrap();
    assert!(
        callers(dir.path(), "make").is_empty(),
        "orphan.rs is not compiled"
    );
}

#[test]
fn declaring_or_dropping_a_helper_module_re_resolves_it() {
    let dir = crate_dir();
    write(
        dir.path(),
        "tests/u.rs",
        "mod common;\nfn local() {}\n#[test]\nfn u() {}\n",
    );
    write(
        dir.path(),
        "tests/common/mod.rs",
        "pub fn shared() {\n    crate::local();\n}\n",
    );
    sync(dir.path(), None).unwrap();
    assert_eq!(callers(dir.path(), "local"), ["shared"]);
    write(
        dir.path(),
        "tests/u.rs",
        "fn local() {}\n#[test]\nfn u() {}\n",
    );
    sync(dir.path(), None).unwrap();
    assert!(
        callers(dir.path(), "local").is_empty(),
        "common is no longer compiled"
    );
    write(
        dir.path(),
        "tests/u.rs",
        "mod common;\nfn local() {}\n#[test]\nfn u() {}\n",
    );
    sync(dir.path(), None).unwrap();
    assert_eq!(callers(dir.path(), "local"), ["shared"], "declared again");
}

#[test]
fn self_calls_work_in_inline_modules_and_qualified_impls() {
    let dir = crate_dir();
    write(
        dir.path(),
        "src/im.rs",
        "mod m {\n    pub struct Inner;\n    impl Inner {\n        fn f(&self) {\n            self.g();\n        }\n        fn g(&self) {}\n    }\n}\n",
    );
    write(
        dir.path(),
        "src/q.rs",
        "impl crate::a::Foo {\n    pub fn extra(&self) {\n        self.extra2();\n    }\n    pub fn extra2(&self) {}\n}\n",
    );
    let lib = format!(
        "{}pub mod im;\npub mod q;\n",
        read(dir.path(), "src/lib.rs")
    );
    write(dir.path(), "src/lib.rs", &lib);
    sync(dir.path(), None).unwrap();
    assert_eq!(
        callers(dir.path(), "g"),
        ["f"],
        "self.g() inside an inline mod"
    );
    assert_eq!(
        callers(dir.path(), "extra2"),
        ["extra"],
        "impl crate::a::Foo"
    );
}

#[test]
fn a_one_file_update_keeps_callers_and_resolves_waiting_calls() {
    let dir = crate_dir();
    write(
        dir.path(),
        "src/later.rs",
        "pub fn soon() {\n    crate::kind::Kind::make();\n}\n",
    );
    write(
        dir.path(),
        "src/kind.rs",
        "impl Kind {\n    pub fn make() {}\n}\n",
    );
    let lib = format!(
        "{}pub mod later;\npub mod kind;\n",
        read(dir.path(), "src/lib.rs")
    );
    write(dir.path(), "src/lib.rs", &lib);
    sync(dir.path(), None).unwrap();
    assert!(
        callers(dir.path(), "make").is_empty(),
        "Kind is not defined yet"
    );
    // Lines added at the top move every id in a.rs: its callers stay linked.
    let a = format!("// moved\n// down\n{}", read(dir.path(), "src/a.rs"));
    write(dir.path(), "src/a.rs", &a);
    elo_ctx::map::sync_file(dir.path(), Path::new("src/a.rs")).unwrap();
    let mut helper = callers(dir.path(), "helper");
    helper.sort();
    assert_eq!(helper, ["t", "top", "top"]);
    // Defining the type resolves the call that was waiting for it.
    let kind = format!("pub struct Kind;\n{}", read(dir.path(), "src/kind.rs"));
    write(dir.path(), "src/kind.rs", &kind);
    elo_ctx::map::sync_file(dir.path(), Path::new("src/kind.rs")).unwrap();
    assert_eq!(callers(dir.path(), "make"), ["soon"]);
}

#[test]
fn a_type_appearing_or_vanishing_elsewhere_updates_resolved_calls() {
    let dir = crate_dir();
    write(
        dir.path(),
        "src/k.rs",
        "pub struct Kit;\nimpl Kit {\n    pub fn make() {}\n}\n",
    );
    write(dir.path(), "src/other.rs", "pub fn nothing() {}\n");
    write(
        dir.path(),
        "src/user.rs",
        "pub fn uses() {\n    crate::k::Kit::make();\n}\n",
    );
    let lib = format!(
        "{}pub mod k;\npub mod other;\npub mod user;\n",
        read(dir.path(), "src/lib.rs")
    );
    write(dir.path(), "src/lib.rs", &lib);
    sync(dir.path(), None).unwrap();
    assert_eq!(callers(dir.path(), "make"), ["uses"]);
    // A second Kit in the same crate makes the call ambiguous: the edge goes away.
    write(
        dir.path(),
        "src/other.rs",
        "pub fn nothing() {}\npub struct Kit;\n",
    );
    elo_ctx::map::sync_file(dir.path(), Path::new("src/other.rs")).unwrap();
    assert!(callers(dir.path(), "make").is_empty(), "two Kit types");
    // Removing it makes the call certain again.
    write(dir.path(), "src/other.rs", "pub fn nothing() {}\n");
    elo_ctx::map::sync_file(dir.path(), Path::new("src/other.rs")).unwrap();
    assert_eq!(callers(dir.path(), "make"), ["uses"]);
}

#[test]
fn a_self_qualified_impl_in_an_inline_module_resolves() {
    let dir = crate_dir();
    write(
        dir.path(),
        "src/sq.rs",
        "mod m {\n    pub struct Inner;\n    impl self::Inner {\n        fn f(&self) {\n            self.g();\n        }\n        fn g(&self) {}\n    }\n}\n",
    );
    let lib = format!("{}pub mod sq;\n", read(dir.path(), "src/lib.rs"));
    write(dir.path(), "src/lib.rs", &lib);
    sync(dir.path(), None).unwrap();
    assert_eq!(callers(dir.path(), "g"), ["f"]);
}

#[test]
fn round_six_edges_stay_exact() {
    let dir = crate_dir();
    // An alias shadows the inline module's type for `impl self::Inner`.
    write(dir.path(), "src/other.rs", "pub struct Target;\n");
    write(
        dir.path(),
        "src/sh2.rs",
        "mod m {\n    pub struct Inner;\n    impl Inner {\n        pub fn g2(&self) {}\n    }\n}\nuse crate::other::Target as Inner;\nimpl self::Inner {\n    fn f2(&self) {\n        self.g2();\n    }\n}\n",
    );
    // cfg twins count twice.
    write(dir.path(), "src/a2.rs", "#[cfg(unix)]\npub struct Kit2;\n");
    write(
        dir.path(),
        "src/k2.rs",
        "impl crate::a2::Kit2 {\n    pub fn make2() {}\n}\n",
    );
    write(
        dir.path(),
        "src/user2.rs",
        "pub fn uses2() {\n    crate::a2::Kit2::make2();\n}\n",
    );
    // A helper module only a test declares.
    write(
        dir.path(),
        "tests/u.rs",
        "mod common;\n#[test]\nfn u() {}\n",
    );
    write(
        dir.path(),
        "tests/common/mod.rs",
        "pub fn shared() {\n    helper2();\n}\nfn helper2() {}\n",
    );
    let lib = format!(
        "{}pub mod other;\npub mod sh2;\npub mod a2;\npub mod k2;\npub mod user2;\n",
        read(dir.path(), "src/lib.rs")
    );
    write(dir.path(), "src/lib.rs", &lib);
    sync(dir.path(), None).unwrap();
    assert!(
        callers(dir.path(), "g2").is_empty(),
        "self::Inner is the alias"
    );
    assert_eq!(callers(dir.path(), "make2"), ["uses2"]);
    assert_eq!(callers(dir.path(), "helper2"), ["shared"]);
    let twins = "#[cfg(unix)]\npub struct Kit2;\n#[cfg(windows)]\npub struct Kit2;\n";
    write(dir.path(), "src/a2.rs", twins);
    elo_ctx::map::sync_file(dir.path(), Path::new("src/a2.rs")).unwrap();
    assert!(callers(dir.path(), "make2").is_empty(), "two Kit2 now");
    write(dir.path(), "src/a2.rs", "#[cfg(unix)]\npub struct Kit2;\n");
    elo_ctx::map::sync_file(dir.path(), Path::new("src/a2.rs")).unwrap();
    assert_eq!(callers(dir.path(), "make2"), ["uses2"], "one Kit2 again");
    // Deleting the test that declared `common` leaves it uncompiled, through the hook.
    fs::remove_file(dir.path().join("tests/u.rs")).unwrap();
    elo_ctx::map::sync_file(dir.path(), Path::new("tests/u.rs")).unwrap();
    assert!(
        callers(dir.path(), "helper2").is_empty(),
        "common is orphan now"
    );
}

#[test]
fn a_package_over_the_hook_limit_keeps_callers_linked() {
    let dir = crate_dir();
    let mut lib = read(dir.path(), "src/lib.rs");
    for n in 0..elo_ctx::map::resolve::RUST_HOOK_LIMIT + 1 {
        write(dir.path(), &format!("src/f{n}.rs"), "pub fn filler() {}\n");
        lib.push_str(&format!("pub mod f{n};\n"));
    }
    write(dir.path(), "src/lib.rs", &lib);
    sync(dir.path(), None).unwrap();
    // A structural edit (a new function at the top moves every id) through the hook.
    let a = format!("pub fn brand_new() {{}}\n{}", read(dir.path(), "src/a.rs"));
    write(dir.path(), "src/a.rs", &a);
    elo_ctx::map::sync_file(dir.path(), Path::new("src/a.rs")).unwrap();
    let mut helper = callers(dir.path(), "helper");
    helper.sort();
    assert_eq!(
        helper,
        ["t", "top", "top"],
        "callers re-linked to the moved ids"
    );
}

#[test]
fn round_seven_scopes_stay_exact() {
    let dir = crate_dir();
    // A `use` inside a function binds only there.
    write(
        dir.path(),
        "src/sc.rs",
        "pub fn p() {\n    use crate::a::helper;\n    helper();\n}\npub fn q() {\n    helper();\n}\n",
    );
    // An inner function and an inline module's own item hide the file's function.
    write(
        dir.path(),
        "src/nest.rs",
        "pub fn twin() {}\npub fn outer() {\n    fn twin() {}\n    twin();\n}\nmod m {\n    pub fn run() {\n        twin();\n    }\n    fn twin() {}\n}\n",
    );
    // `#[path]` loads another file: the module is not declared by it.
    write(
        dir.path(),
        "src/pa.rs",
        "#[path = \"elsewhere.rs\"]\nmod hidden;\npub fn via() {\n    hidden::far();\n}\n",
    );
    write(dir.path(), "src/pa/hidden.rs", "pub fn far() {}\n");
    // A generic parameter hides a type of the same name.
    write(
        dir.path(),
        "src/gen.rs",
        "use crate::a::Foo;\npub fn make_any<Foo: Default>() {\n    Foo::new();\n}\n",
    );
    // A glob `use` or the prelude may name the type of an `impl` at the top: the
    // inline module's type of the same name is not it.
    write(
        dir.path(),
        "src/gl.rs",
        "use crate::other2::*;\nmod m {\n    pub struct Inner;\n    impl Inner {\n        pub fn g7(&self) {}\n    }\n    pub struct String;\n    impl String {\n        pub fn len7(&self) {}\n    }\n}\nimpl self::Inner {\n    fn f7(&self) {\n        self.g7();\n    }\n}\nimpl String {\n    fn s7(&self) {\n        self.len7();\n    }\n}\n",
    );
    write(dir.path(), "src/other2.rs", "pub struct Inner;\n");
    let lib = format!(
        "{}pub mod sc;\npub mod nest;\npub mod pa;\npub mod gen;\npub mod gl;\npub mod other2;\n",
        read(dir.path(), "src/lib.rs")
    );
    write(dir.path(), "src/lib.rs", &lib);
    sync(dir.path(), None).unwrap();
    let helper = callers(dir.path(), "helper");
    assert!(!helper.contains(&"q".to_string()), "{helper:?}");
    assert!(callers(dir.path(), "twin").is_empty(), "inner twins");
    assert!(callers(dir.path(), "far").is_empty(), "#[path] module");
    let new = callers(dir.path(), "new");
    assert!(!new.contains(&"make_any".to_string()), "{new:?}");
    assert!(callers(dir.path(), "g7").is_empty(), "glob use");
    assert!(callers(dir.path(), "len7").is_empty(), "prelude String");
    // Deleting a file the map never had changes nothing.
    elo_ctx::map::sync_file(dir.path(), Path::new("src/never.rs")).unwrap();
}

#[test]
fn a_package_over_the_hook_limit_is_finished_by_the_next_sync() {
    let dir = crate_dir();
    let mut lib = read(dir.path(), "src/lib.rs");
    for n in 0..elo_ctx::map::resolve::RUST_HOOK_LIMIT + 1 {
        write(dir.path(), &format!("src/f{n}.rs"), "pub fn filler() {}\n");
        lib.push_str(&format!("pub mod f{n};\n"));
    }
    write(
        dir.path(),
        "src/k.rs",
        "pub struct Kit;\nimpl Kit {\n    pub fn make() {}\n}\n",
    );
    write(
        dir.path(),
        "src/user.rs",
        "pub fn uses() {\n    crate::k::Kit::make();\n}\npub fn calls_gone() {\n    crate::gone::bye();\n}\n",
    );
    write(dir.path(), "src/gone.rs", "pub fn bye() {}\n");
    lib.push_str("pub mod k;\npub mod user;\npub mod gone;\n");
    write(dir.path(), "src/lib.rs", &lib);
    sync(dir.path(), None).unwrap();
    assert_eq!(callers(dir.path(), "make"), ["uses"]);
    assert_eq!(callers(dir.path(), "bye"), ["calls_gone"]);
    // A second Kit elsewhere, through the hook: too large to resolve whole there; the
    // next sync, with nothing changed on disk, still finishes it.
    write(
        dir.path(),
        "src/f0.rs",
        "pub fn filler() {}\npub struct Kit;\n",
    );
    elo_ctx::map::sync_file(dir.path(), Path::new("src/f0.rs")).unwrap();
    sync(dir.path(), None).unwrap();
    assert!(callers(dir.path(), "make").is_empty(), "two Kit types");
    // A deleted file: its callers (by call, no `use`) resolve again in the hook.
    fs::remove_file(dir.path().join("src/gone.rs")).unwrap();
    elo_ctx::map::sync_file(dir.path(), Path::new("src/gone.rs")).unwrap();
    assert!(callers(dir.path(), "bye").is_empty());
}

#[test]
fn round_eight_local_uses_and_impl_identity() {
    let dir = crate_dir();
    // A `use` inside a function hides the file's function of the same name.
    write(
        dir.path(),
        "src/lu.rs",
        "pub fn f8() {}\npub mod outro;\npub fn g8() {\n    use outro::f8;\n    f8();\n}\npub fn h8() {\n    use outro::*;\n    f8();\n}\npub fn k8() {\n    f8();\n}\n",
    );
    write(dir.path(), "src/lu/outro.rs", "pub fn f8() {}\n");
    // An `impl` through an alias is not an `impl` of the type with the alias's name.
    write(
        dir.path(),
        "src/ta.rs",
        "pub struct Foo8;\npub trait Make8 {\n    fn make8() {}\n}\nimpl Make8 for Foo8 {}\n",
    );
    write(dir.path(), "src/tb.rs", "pub struct Bar8;\n");
    write(
        dir.path(),
        "src/tc.rs",
        "use crate::tb::Bar8 as Foo8;\nimpl Foo8 {\n    pub fn make8() {}\n}\n",
    );
    write(
        dir.path(),
        "src/td.rs",
        "use crate::ta::{Foo8, Make8};\npub fn calls8() {\n    Foo8::make8();\n}\n",
    );
    let lib = format!(
        "{}pub mod lu;\npub mod ta;\npub mod tb;\npub mod tc;\npub mod td;\n",
        read(dir.path(), "src/lib.rs")
    );
    write(dir.path(), "src/lib.rs", &lib);
    sync(dir.path(), None).unwrap();
    assert_eq!(
        callers(dir.path(), "f8"),
        ["k8"],
        "local use hides the top f8"
    );
    assert!(
        callers(dir.path(), "make8").is_empty(),
        "the impl in tc.rs is of Bar8"
    );
}

#[test]
fn round_eight_generics_inline_modules_and_path_attributes() {
    let dir = crate_dir();
    // `Self::` through a generic of the `impl`; a trait's own generic.
    write(
        dir.path(),
        "src/gs.rs",
        "use crate::a::Foo;\npub trait Tr9 {\n    fn make9();\n}\nimpl<Foo> Tr9 for Foo {\n    fn make9() {\n        Self::new();\n    }\n}\npub trait Tg9<Foo> {\n    fn go9(&self) {\n        Foo::new();\n    }\n}\n",
    );
    // An `impl` inside an inline `mod` does not see the file's `use`s.
    write(
        dir.path(),
        "src/o9.rs",
        "pub struct Foo9;\nimpl Foo9 {\n    pub fn ping9(&self) {}\n}\n",
    );
    write(
        dir.path(),
        "src/im9.rs",
        "use crate::o9::Foo9;\nmod m {\n    pub trait Tr {\n        fn run(&self);\n    }\n    impl Tr for Foo9 {\n        fn run(&self) {\n            self.ping9();\n        }\n    }\n}\n",
    );
    // A generic of an `impl` inside an inline `mod`.
    write(
        dir.path(),
        "src/ig9.rs",
        "mod m {\n    pub struct T;\n    impl T {\n        pub fn m9(&self) {}\n    }\n    pub trait Tr {\n        fn f9(&self);\n    }\n    impl<T> Tr for T {\n        fn f9(&self) {\n            self.m9();\n        }\n    }\n}\n",
    );
    // `#[path]` with a comment in between, and through `cfg_attr`.
    write(
        dir.path(),
        "src/pa9.rs",
        "#[path = \"elsewhere.rs\"]\n/// doc\nmod hidden;\n#[cfg_attr(unix, path = \"x.rs\")]\nmod other;\npub fn via9() {\n    hidden::far9();\n    other::near9();\n}\n",
    );
    write(dir.path(), "src/pa9/hidden.rs", "pub fn far9() {}\n");
    write(dir.path(), "src/pa9/other.rs", "pub fn near9() {}\n");
    let lib = format!(
        "{}pub mod gs;\npub mod o9;\npub mod im9;\npub mod ig9;\npub mod pa9;\n",
        read(dir.path(), "src/lib.rs")
    );
    write(dir.path(), "src/lib.rs", &lib);
    sync(dir.path(), None).unwrap();
    let new = callers(dir.path(), "new");
    assert!(
        !new.contains(&"make9".to_string()) && !new.contains(&"go9".to_string()),
        "{new:?}"
    );
    assert!(callers(dir.path(), "ping9").is_empty(), "inline mod use");
    assert!(
        callers(dir.path(), "m9").is_empty(),
        "generic T in inline mod"
    );
    assert!(
        callers(dir.path(), "far9").is_empty(),
        "#[path] after a comment"
    );
    assert!(callers(dir.path(), "near9").is_empty(), "cfg_attr path");
}

#[test]
fn round_nine_local_names_and_impl_paths() {
    let dir = crate_dir();
    // A local `use` hides the first segment of a longer path.
    write(
        dir.path(),
        "src/ln.rs",
        "pub mod sub9;\npub fn caller9() {\n    use crate::a as sub9;\n    sub9::deep9();\n}\npub fn plain9() {\n    sub9::deep9();\n}\n",
    );
    write(dir.path(), "src/ln/sub9.rs", "pub fn deep9() {}\n");
    // A local type alias or struct hides the file's type.
    write(
        dir.path(),
        "src/al.rs",
        "pub struct Foo10;\nimpl Foo10 {\n    pub fn m10() {}\n}\npub struct Bar10;\nimpl Bar10 {\n    pub fn m10() {}\n}\npub fn aliased10() {\n    type Foo10 = Bar10;\n    Foo10::m10();\n}\npub fn direct10() {\n    Foo10::m10();\n}\n",
    );
    // Changing only the `use` an `impl` goes through re-resolves its callers.
    write(dir.path(), "src/ia.rs", "pub struct Foo11;\n");
    write(dir.path(), "src/ib.rs", "pub struct Bar11;\n");
    write(
        dir.path(),
        "src/ic.rs",
        "use crate::ib::Bar11 as Foo11;\nimpl Foo11 {\n    pub fn m11() {}\n}\n",
    );
    write(
        dir.path(),
        "src/id.rs",
        "pub fn calls11() {\n    crate::ia::Foo11::m11();\n}\n",
    );
    let lib = format!(
        "{}pub mod ln;\npub mod al;\npub mod ia;\npub mod ib;\npub mod ic;\npub mod id;\n",
        read(dir.path(), "src/lib.rs")
    );
    write(dir.path(), "src/lib.rs", &lib);
    sync(dir.path(), None).unwrap();
    assert_eq!(callers(dir.path(), "deep9"), ["plain9"]);
    let m10 = callers(dir.path(), "m10");
    assert_eq!(m10, ["direct10"], "{m10:?}");
    assert!(callers(dir.path(), "m11").is_empty(), "impl of Bar11");
    write(
        dir.path(),
        "src/ic.rs",
        "use crate::ia::Foo11;\nimpl Foo11 {\n    pub fn m11() {}\n}\n",
    );
    elo_ctx::map::sync_file(dir.path(), Path::new("src/ic.rs")).unwrap();
    assert_eq!(callers(dir.path(), "m11"), ["calls11"], "impl of Foo11 now");
}

#[test]
fn round_ten_modules_impl_pairs_generic_impls_and_diff_callers() {
    let dir = crate_dir();
    // A module declared inside a function hides the file's module of that name.
    write(
        dir.path(),
        "src/fm.rs",
        "pub mod a12;\npub fn caller12() {\n    mod a12 {\n        pub fn f12() {}\n    }\n    a12::f12();\n}\npub fn outer12() {\n    a12::f12();\n}\n",
    );
    write(dir.path(), "src/fm/a12.rs", "pub fn f12() {}\n");
    // A generic named like a type does not make the impl a method of that type.
    write(
        dir.path(),
        "src/gi.rs",
        "use crate::a::Foo;\npub trait Tr13 {\n    fn make13();\n}\nimpl<Foo> Tr13 for Foo {\n    fn make13() {}\n}\npub fn calls13() {\n    Foo::make13();\n}\n",
    );
    // Swapping method names between impl blocks of different types is structural.
    write(dir.path(), "src/sa.rs", "pub struct Foo14;\n");
    write(dir.path(), "src/sb.rs", "pub struct Bar14;\n");
    write(
        dir.path(),
        "src/sw.rs",
        "use crate::sb::Bar14 as Foo14;\nimpl Foo14 {\n    pub fn m14() {}\n}\nimpl crate::sa::Foo14 {\n    pub fn n14() {}\n}\n",
    );
    write(
        dir.path(),
        "src/su.rs",
        "pub fn calls14() {\n    crate::sa::Foo14::m14();\n}\n",
    );
    let lib = format!(
        "{}pub mod fm;\npub mod gi;\npub mod sa;\npub mod sb;\npub mod sw;\npub mod su;\n",
        read(dir.path(), "src/lib.rs")
    );
    write(dir.path(), "src/lib.rs", &lib);
    sync(dir.path(), None).unwrap();
    assert_eq!(callers(dir.path(), "f12"), ["outer12"]);
    assert!(callers(dir.path(), "make13").is_empty(), "generic Foo");
    assert!(callers(dir.path(), "m14").is_empty());
    write(
        dir.path(),
        "src/sw.rs",
        "use crate::sb::Bar14 as Foo14;\nimpl Foo14 {\n    pub fn n14() {}\n}\nimpl crate::sa::Foo14 {\n    pub fn m14() {}\n}\n",
    );
    elo_ctx::map::sync_file(dir.path(), Path::new("src/sw.rs")).unwrap();
    assert_eq!(
        callers(dir.path(), "m14"),
        ["calls14"],
        "m14 is on sa::Foo14 now"
    );
}

#[test]
fn diff_keeps_a_caller_named_like_the_changed_method() {
    let dir = crate_dir();
    write(
        dir.path(),
        "src/two.rs",
        "pub struct A;\nimpl A {\n    pub fn run() {}\n}\npub struct B;\nimpl B {\n    pub fn run() {\n        A::run();\n    }\n}\n",
    );
    let lib = format!("{}pub mod two;\n", read(dir.path(), "src/lib.rs"));
    write(dir.path(), "src/lib.rs", &lib);
    git(dir.path(), &["init", "-q"]);
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "base"]);
    let two = read(dir.path(), "src/two.rs").replace(
        "    pub fn run() {}\n",
        "    pub fn run() {\n        let _x = 1;\n    }\n",
    );
    write(dir.path(), "src/two.rs", &two);
    sync(dir.path(), None).unwrap();
    let report = diff::diff(dir.path(), dir.path(), "HEAD", 1).unwrap();
    assert!(
        report
            .callers
            .iter()
            .any(|c| c.who.starts_with("run") && c.of == "run"),
        "B::run calls the changed A::run: {:?}",
        report.callers.iter().map(|c| &c.who).collect::<Vec<_>>()
    );
}

#[test]
fn round_ten_impls_inside_functions_and_moves_between_modules() {
    let dir = crate_dir();
    // An `impl` inside a function body: its methods are never targets, and its
    // `self`/`Self` calls stay unresolved.
    write(
        dir.path(),
        "src/fa.rs",
        "pub struct Foo15;\nimpl Foo15 {\n    pub fn new15() {}\n}\n",
    );
    write(
        dir.path(),
        "src/fb.rs",
        "use crate::fa::Foo15;\npub fn hidden15() {\n    use crate::fc::Bar15 as Foo15;\n    impl Foo15 {\n        pub fn m15() {}\n        pub fn n15() {\n            Self::new15();\n        }\n    }\n}\npub fn calls15() {\n    crate::fa::Foo15::m15();\n}\n",
    );
    write(dir.path(), "src/fc.rs", "pub struct Bar15;\n");
    // Moving an `impl` out of an inline module is structural.
    write(dir.path(), "src/ma.rs", "pub struct Foo16;\n");
    write(
        dir.path(),
        "src/mb.rs",
        "use crate::ma::Foo16;\nmod m {\n    impl Foo16 {\n        pub fn ping16() {}\n    }\n}\n",
    );
    write(
        dir.path(),
        "src/mc.rs",
        "pub fn calls16() {\n    crate::ma::Foo16::ping16();\n}\n",
    );
    let lib = format!(
        "{}pub mod fa;\npub mod fb;\npub mod fc;\npub mod ma;\npub mod mb;\npub mod mc;\n",
        read(dir.path(), "src/lib.rs")
    );
    write(dir.path(), "src/lib.rs", &lib);
    sync(dir.path(), None).unwrap();
    assert!(
        callers(dir.path(), "m15").is_empty(),
        "impl inside a function"
    );
    assert!(callers(dir.path(), "new15").is_empty(), "Self inside it");
    assert!(
        callers(dir.path(), "ping16").is_empty(),
        "inside the inline mod"
    );
    write(
        dir.path(),
        "src/mb.rs",
        "use crate::ma::Foo16;\nmod m {}\nimpl Foo16 {\n    pub fn ping16() {}\n}\n",
    );
    elo_ctx::map::sync_file(dir.path(), Path::new("src/mb.rs")).unwrap();
    assert_eq!(callers(dir.path(), "ping16"), ["calls16"], "at the top now");
}

#[test]
fn round_eleven_reference_impls_and_generic_changes() {
    let dir = crate_dir();
    // `impl Tr for &Foo` is not an impl of Foo.
    write(
        dir.path(),
        "src/rf.rs",
        "pub struct Foo17;\npub trait Tr17 {\n    fn make17() {}\n}\nimpl Tr17 for Foo17 {}\nimpl Tr17 for &Foo17 {\n    fn make17() {}\n}\npub fn caller17() {\n    Foo17::make17();\n}\n",
    );
    // Dropping the generic makes the impl one of Foo18: callers resolve again.
    write(
        dir.path(),
        "src/ga.rs",
        "pub struct Foo18;\npub trait Tr18 {\n    fn make18();\n}\n",
    );
    write(
        dir.path(),
        "src/gb.rs",
        "use crate::ga::{Foo18, Tr18};\nimpl<Foo18> Tr18 for Foo18 {\n    fn make18() {}\n}\n",
    );
    write(
        dir.path(),
        "src/gc.rs",
        "pub fn calls18() {\n    crate::ga::Foo18::make18();\n}\n",
    );
    let lib = format!(
        "{}pub mod rf;\npub mod ga;\npub mod gb;\npub mod gc;\n",
        read(dir.path(), "src/lib.rs")
    );
    write(dir.path(), "src/lib.rs", &lib);
    sync(dir.path(), None).unwrap();
    assert!(callers(dir.path(), "make17").is_empty(), "&Foo17 impl");
    assert!(callers(dir.path(), "make18").is_empty(), "generic impl");
    write(
        dir.path(),
        "src/gb.rs",
        "use crate::ga::{Foo18, Tr18};\nimpl Tr18 for Foo18 {\n    fn make18() {}\n}\n",
    );
    elo_ctx::map::sync_file(dir.path(), Path::new("src/gb.rs")).unwrap();
    assert_eq!(callers(dir.path(), "make18"), ["calls18"]);
}

#[test]
fn round_eleven_nested_impls_and_parameters_named_like_the_path() {
    let dir = crate_dir();
    // An `impl` inside a method of another `impl`: its `self` calls stay unresolved.
    write(
        dir.path(),
        "src/na.rs",
        "pub struct Foo19;\nimpl Foo19 {\n    pub fn real19(&self) {}\n}\n",
    );
    write(
        dir.path(),
        "src/nb.rs",
        "use crate::na::Foo19;\npub struct Outer19;\nimpl Outer19 {\n    pub fn run19(&self) {\n        use crate::nc::*;\n        impl Foo19 {\n            pub fn helper19(&self) {\n                self.real19();\n            }\n        }\n    }\n}\n",
    );
    write(dir.path(), "src/nc.rs", "pub struct Bar19;\n");
    // A parameter named like the first segment of the impl path does not hide it.
    write(dir.path(), "src/pt.rs", "pub struct Foo20;\n");
    write(
        dir.path(),
        "src/pu.rs",
        "use crate::pt;\nimpl pt::Foo20 {\n    pub fn run20(pt: i32) {}\n}\n",
    );
    write(
        dir.path(),
        "src/pv.rs",
        "pub fn calls20() {\n    crate::pt::Foo20::run20(1);\n}\n",
    );
    let lib = format!(
        "{}pub mod na;\npub mod nb;\npub mod nc;\npub mod pt;\npub mod pu;\npub mod pv;\n",
        read(dir.path(), "src/lib.rs")
    );
    write(dir.path(), "src/lib.rs", &lib);
    sync(dir.path(), None).unwrap();
    assert!(callers(dir.path(), "real19").is_empty(), "nested impl");
    assert_eq!(callers(dir.path(), "run20"), ["calls20"]);
}

#[test]
fn round_twelve_local_consts_and_concrete_instances() {
    let dir = crate_dir();
    write(
        dir.path(),
        "src/lc.rs",
        "pub fn f21() {}\npub fn other21() {}\npub fn run21() {\n    const f21: fn() = other21;\n    f21();\n}\n",
    );
    write(
        dir.path(),
        "src/ci.rs",
        "pub struct Foo22<T>(T);\npub trait Ping22 {\n    fn ping22(&self) {}\n}\nimpl Ping22 for Foo22<u16> {}\nimpl Foo22<u8> {\n    pub fn ping22(&self) {}\n}\nimpl Foo22<u16> {\n    pub fn go22(&self) {\n        self.ping22();\n    }\n}\nimpl<T> Foo22<T> {\n    pub fn any22(&self) {}\n    pub fn uses22(&self) {\n        self.any22();\n    }\n}\n",
    );
    let lib = format!(
        "{}pub mod lc;\npub mod ci;\n",
        read(dir.path(), "src/lib.rs")
    );
    write(dir.path(), "src/lib.rs", &lib);
    sync(dir.path(), None).unwrap();
    assert!(callers(dir.path(), "f21").is_empty(), "local const");
    assert!(
        callers(dir.path(), "ping22").is_empty(),
        "impl Foo22<u8> only"
    );
    assert_eq!(
        callers(dir.path(), "any22"),
        ["uses22"],
        "impl<T> covers all"
    );
}

#[test]
fn a_shorthand_field_pattern_hides_a_function() {
    let dir = crate_dir();
    write(
        dir.path(),
        "src/sf.rs",
        "pub fn run23() {}\npub struct Task23 {\n    pub run23: fn(),\n}\npub fn exec23(t: Task23) {\n    let Task23 { run23 } = t;\n    run23();\n}\npub fn plain23() {\n    run23();\n}\n",
    );
    let lib = format!("{}pub mod sf;\n", read(dir.path(), "src/lib.rs"));
    write(dir.path(), "src/lib.rs", &lib);
    sync(dir.path(), None).unwrap();
    assert_eq!(callers(dir.path(), "run23"), ["plain23"]);
}

#[test]
fn diff_memory_matches_active_items_and_is_read_only() {
    use elo_ctx::store::{NewItem, Store};
    let dir = crate_dir();
    git(dir.path(), &["init", "-q"]);
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "base"]);
    sync(dir.path(), None).unwrap();
    write(dir.path(), "src/a.rs", "pub fn parse_user() {}\npub fn fetchUser() {}\npub struct UserState;\npub fn helper() {}\n");
    let report = diff::diff(dir.path(), dir.path(), "HEAD", 1).unwrap();
    assert!(report.memory.is_none());
    assert!(report.memory_unavailable.is_some());
    assert!(!dir.path().join(".elo/elo.db").exists());
    let json = serde_json::to_value(&report).unwrap();
    assert!(json.get("memory").is_none());
    assert!(json["memory_unavailable"].is_string());

    let store = Store::create(dir.path()).unwrap();
    let empty = diff::diff(dir.path(), dir.path(), "HEAD", 1).unwrap();
    assert!(empty.memory.as_ref().unwrap().is_empty());
    for (id, kind, title, body) in [
        ("law", "law", "Path law", "Keep the invariant"),
        ("rule", "rule", "File rule", "See src/a.rs."),
        ("decision", "decision", "`parse_user`", "Keep the signature"),
        ("note", "note", "Type", "Check `UserState`"),
        ("pitfall", "pitfall", "Camel", "Check `fetchUser`"),
        ("unrelated", "note", "Elsewhere", "See src/other.rs"),
        ("common", "note", "Common", "Check `helper`"),
        ("unquoted", "note", "Bare", "parse_user"),
        ("unclosed", "note", "Unclosed", "`parse_user"),
        ("partial", "note", "Partial", "`parse_user_extra`"),
        ("bare", "note", "Bare file", "a.rs"),
        ("boundary", "note", "Boundary", "rc/a.rs"),
        ("url", "note", "URL", "https://host/src/a.rs"),
        ("archived", "note", "Archived", "src/a.rs"),
        ("expired", "note", "Expired", "src/a.rs"),
        ("elapsed", "note", "Elapsed", "src/a.rs"),
        ("superseded", "note", "Superseded", "src/a.rs"),
    ] {
        store
            .insert_item(&NewItem {
                id,
                kind,
                scope: "global",
                title,
                body,
                origin: "user",
            })
            .unwrap();
    }
    store.conn.execute(r#"UPDATE items SET triggers = '{"paths":["src/*"],"keywords":[],"always":false}' WHERE id = 'law'"#, []).unwrap();
    for status in ["archived", "expired", "superseded"] {
        store
            .conn
            .execute("UPDATE items SET status = ?1 WHERE id = ?1", [status])
            .unwrap();
    }
    store
        .conn
        .execute("UPDATE items SET expires_at = 1 WHERE id = 'elapsed'", [])
        .unwrap();
    let before = fs::read(store.path()).unwrap();
    let report = diff::diff(dir.path(), dir.path(), "HEAD", 1).unwrap();
    let items = report.memory.as_ref().unwrap();
    assert_eq!(
        items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
        ["law", "rule", "decision", "note", "pitfall"]
    );
    assert_eq!(items[0].reason, "path trigger: src/a.rs");
    assert_eq!(items[1].reason, "file citation: src/a.rs");
    assert!(items[2].reason.contains("parse_user"));
    let mut json = Vec::new();
    diff::print(&mut json, &report, true).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&json).unwrap();
    assert_eq!(json["memory"].as_array().unwrap().len(), 5);
    assert_eq!(fs::read(store.path()).unwrap(), before);

    for n in 0..25 {
        store
            .insert_item(&NewItem {
                id: &format!("extra{n}"),
                kind: "note",
                scope: "global",
                title: "Extra",
                body: "src/a.rs",
                origin: "user",
            })
            .unwrap();
    }
    let report = diff::diff(dir.path(), dir.path(), "HEAD", 1).unwrap();
    assert_eq!(report.memory.as_ref().unwrap().len(), 30);
    let mut text = Vec::new();
    diff::print(&mut text, &report, false).unwrap();
    let text = String::from_utf8(text).unwrap();
    assert!(text.contains("memory: 30 total (showing 20)"));
    assert_eq!(text.lines().filter(|l| l.contains(" — ")).count(), 20);

    store
        .conn
        .execute(
            "UPDATE meta SET value = '999' WHERE key = 'schema_version'",
            [],
        )
        .unwrap();
    let before = fs::read(store.path()).unwrap();
    let report = diff::diff(dir.path(), dir.path(), "HEAD", 1).unwrap();
    assert!(report.memory.is_none());
    assert!(report.memory_unavailable.is_some());
    assert!(!report.changed.is_empty());
    assert_eq!(fs::read(store.path()).unwrap(), before);
}
