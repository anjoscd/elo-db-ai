//! Rust extraction: functions, methods (in `impl` and `trait` blocks), types, calls and
//! `use` paths. Resolution is by name inside the crate (see `resolve`).

use tree_sitter::Node;

use super::extract::{line_of, push, record, text, Binding, Ctx, Extracted, Local, RawImport};
use super::Kind;

/// Walk `node`. `owner` is the entity whose body holds the code (the file at the top);
/// `impl_type` is the type of the enclosing `impl` or `trait` block, for `self.m()`;
/// `in_impl` is true only for the items directly inside such a block.
pub(super) fn walk(
    src: &[u8],
    path: &str,
    node: Node<'_>,
    owner: &Ctx,
    impl_type: Option<&str>,
    in_impl: Option<&str>,
    out: &mut Extracted,
) {
    match node.kind() {
        "function_item" => {
            let Some(name) = node
                .child_by_field_name("name")
                .map(|n| text(src, n).to_string())
            else {
                return;
            };
            // A function inside another function hides an outer one of the same name.
            if in_impl.is_none() && !is_file_or_module(path, owner) {
                out.locals.push(Local {
                    scope_id: owner.id.clone(),
                    name: name.clone(),
                });
            }
            let ctx = item(path, node, &name, owner, in_impl, out);
            impl_of(&ctx, in_impl, impl_type, out);
            // Generic type parameters (`fn g<T>`) hide types of the same name.
            if let Some(generics) = node.child_by_field_name("type_parameters") {
                type_params(src, generics, &ctx, out);
            }
            if let Some(params) = node.child_by_field_name("parameters") {
                let mut cursor = params.walk();
                for param in params.named_children(&mut cursor) {
                    if let Some(pattern) = param.child_by_field_name("pattern") {
                        locals(src, pattern, &ctx, out);
                    }
                }
            }
            if let Some(body) = node.child_by_field_name("body") {
                walk_children(src, path, body, &ctx, impl_type, None, out);
            }
        }
        // A required trait method: a declaration without a body.
        "function_signature_item" => {
            if let (Some(name), Some(_)) = (node.child_by_field_name("name"), in_impl) {
                let name = text(src, name).to_string();
                let ctx = item(path, node, &name, owner, in_impl, out);
                impl_of(&ctx, in_impl, impl_type, out);
            }
        }
        "let_declaration" => {
            if let Some(pattern) = node.child_by_field_name("pattern") {
                locals(src, pattern, owner, out);
            }
            walk_children(src, path, node, owner, impl_type, None, out);
        }
        "closure_expression" => {
            if let Some(params) = node.child_by_field_name("parameters") {
                locals(src, params, owner, out);
            }
            walk_children(src, path, node, owner, impl_type, None, out);
        }
        // `mod x;` brings in the file of module x: an import of it.
        // `mod x;` at the top of a file declares the module file x: recorded as an import
        // with a `mod` binding (a `use self::x` is not a declaration). Inside an inline
        // `mod`, it declares a nested path, which is not followed.
        "mod_item" if node.child_by_field_name("body").is_none() => {
            // `#[path = "..."] mod x;` loads another file: not followed, so not declared.
            // Comments may sit between; `cfg_attr(..., path = ...)` counts too.
            let mut prev = node.prev_named_sibling();
            while let Some(sibling) = prev.filter(|p| {
                matches!(
                    p.kind(),
                    "attribute_item" | "line_comment" | "block_comment"
                )
            }) {
                let compact: String = text(src, sibling)
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect();
                if sibling.kind() == "attribute_item"
                    && (compact.starts_with("#[path=") || compact.contains(",path="))
                {
                    return;
                }
                prev = sibling.prev_named_sibling();
            }
            let top = is_top(path, owner, None);
            if let (Some(name), true) = (node.child_by_field_name("name"), top) {
                let name = text(src, name).to_string();
                out.imports.push(RawImport {
                    spec: format!("self::{name}"),
                    names: Vec::new(),
                    bindings: vec![Binding {
                        local: name.clone(),
                        imported: format!("self::{name}"),
                        kind: "mod",
                    }],
                    line: line_of(node),
                });
            }
        }
        "struct_item" | "enum_item" | "union_item" => {
            if let Some(name) = node.child_by_field_name("name") {
                hide_in_body(src, path, name, owner, out);
                push(out, path, Kind::Class, text(src, name), node, Some(owner));
            }
        }
        // A `const` or `static` inside a function hides a function of that name there.
        "const_item" | "static_item" => {
            if let Some(name) = node.child_by_field_name("name") {
                hide_in_body(src, path, name, owner, out);
            }
            walk_children(src, path, node, owner, impl_type, in_impl, out);
        }
        // A type alias inside a function hides a type of that name there.
        "type_item" => {
            if let Some(name) = node.child_by_field_name("name") {
                hide_in_body(src, path, name, owner, out);
            }
        }
        "trait_item" => {
            if let Some(name) = node.child_by_field_name("name") {
                hide_in_body(src, path, name, owner, out);
                let name = text(src, name).to_string();
                push(out, path, Kind::Class, &name, node, Some(owner));
                if let Some(body) = node.child_by_field_name("body") {
                    let before = out.entities.len();
                    walk_children(src, path, body, owner, Some(&name), Some(&name), out);
                    // `trait Tr<T>`: T hides any type named T in its methods.
                    block_generics(src, node, before, out);
                }
            }
        }
        // Methods take the short type name as container; calls through `self` and `Self`
        // carry the type's path as written (`crate::a::Foo`), to find the real type.
        "impl_item" => {
            let ty = node.child_by_field_name("type");
            if let (Some(ty), Some(body)) = (ty, node.child_by_field_name("body")) {
                let name = type_name(src, ty);
                let full = type_path(src, ty);
                let before = out.entities.len();
                walk_children(src, path, body, owner, Some(&full), Some(&name), out);
                // `impl<T>`: T hides any type named T in the block's methods.
                block_generics(src, node, before, out);
                // The block's generics and the type's arguments are part of its identity
                // (`impl<Foo> Tr for Foo` is not an impl of the type Foo; `impl Foo<u8>` is
                // not one of every Foo): recorded as `|<generics>|<arguments>`.
                let generics = node
                    .child_by_field_name("type_parameters")
                    .map(|g| compact(text(src, g)))
                    .unwrap_or_default();
                let arguments = (ty.kind() == "generic_type")
                    .then(|| ty.child_by_field_name("type_arguments"))
                    .flatten()
                    .map(|a| compact(text(src, a)))
                    .unwrap_or_default();
                if !generics.is_empty() || !arguments.is_empty() {
                    let ids: std::collections::HashSet<String> = out.entities[before..]
                        .iter()
                        .map(|e| e.id.clone())
                        .collect();
                    for local in out.locals.iter_mut() {
                        if ids.contains(&local.scope_id) && local.name.starts_with(IMPL_OF) {
                            local.name = format!("{}|{generics}|{arguments}", local.name);
                        }
                    }
                }
                // An `impl` inside a function body sees that body's names, which are not
                // tracked: its methods record no type path, so they are never targets.
                if !is_file_or_module(path, owner) {
                    let ids: std::collections::HashSet<String> = out.entities[before..]
                        .iter()
                        .map(|e| e.id.clone())
                        .collect();
                    out.locals
                        .retain(|l| !(ids.contains(&l.scope_id) && l.name.starts_with(IMPL_OF)));
                }
            }
        }
        "call_expression" => {
            if let Some(function) = node.child_by_field_name("function") {
                call(src, function, owner, impl_type, out);
            }
            walk_children(src, path, node, owner, impl_type, None, out);
        }
        // Only a `use` at the top of the file binds names for the whole file; one inside a
        // function or an inline module binds them only there, which is not tracked: its
        // names stay unbound (calls through them are left unresolved).
        // Still, the names it binds hide outer ones there (a glob hides every name).
        "use_declaration" if !is_top(path, owner, in_impl) => {
            if let Some(argument) = node.child_by_field_name("argument") {
                let mut specs = Vec::new();
                use_paths(src, argument, "", &mut specs);
                for (spec, local) in specs {
                    let name = if spec.ends_with("::*") {
                        "*".to_string()
                    } else {
                        local.unwrap_or_else(|| {
                            spec.rsplit("::").next().unwrap_or(&spec).to_string()
                        })
                    };
                    out.locals.push(Local {
                        scope_id: owner.id.clone(),
                        name,
                    });
                }
            }
        }
        "use_declaration" => {
            if let Some(argument) = node.child_by_field_name("argument") {
                let mut specs = Vec::new();
                use_paths(src, argument, "", &mut specs);
                for (spec, local) in specs {
                    // `a::b` binds `b`, `a::b as c` binds `c`, `a::*` binds every item of `a`.
                    let glob = spec.ends_with("::*");
                    let local = local
                        .unwrap_or_else(|| spec.rsplit("::").next().unwrap_or(&spec).to_string());
                    out.imports.push(RawImport {
                        spec: spec.clone(),
                        names: Vec::new(),
                        bindings: vec![Binding {
                            local: if glob { "*".to_string() } else { local },
                            imported: spec,
                            kind: if glob { "namespace" } else { "named" },
                        }],
                        line: line_of(node),
                    });
                }
            }
        }
        // Macro arguments are token trees, not code: nothing to extract.
        "macro_invocation" | "macro_definition" | "attribute_item" => {}
        // An inline `mod m { ... }`: its items belong to `m`, not to the file's top level.
        "mod_item" => {
            let name = node
                .child_by_field_name("name")
                .map(|n| text(src, n).to_string())
                .unwrap_or_default();
            // A module declared inside a function hides an outer one of that name there.
            if !is_file_or_module(path, owner) {
                out.locals.push(Local {
                    scope_id: owner.id.clone(),
                    name: name.clone(),
                });
            }
            let module = Ctx {
                id: format!("{}{MOD_SCOPE}{name}", owner.id),
                name,
            };
            walk_children(src, path, node, &module, None, None, out);
        }
        // Every pattern that binds a name makes it a local: `for x in`, `if let`,
        // `while let`, `match` arms.
        "for_expression" | "let_condition" | "match_arm" => {
            if let Some(pattern) = node.child_by_field_name("pattern") {
                locals(src, pattern, owner, out);
            }
            walk_children(src, path, node, owner, impl_type, None, out);
        }
        _ => walk_children(src, path, node, owner, impl_type, in_impl, out),
    }
}

/// Records a function or method entity; its span starts at the attributes above it, so
/// a change to `#[cfg(...)]` or `#[test]` touches the item.
fn item(
    path: &str,
    node: Node<'_>,
    name: &str,
    owner: &Ctx,
    in_impl: Option<&str>,
    out: &mut Extracted,
) -> Ctx {
    let ctx = match in_impl {
        Some(ty) => {
            let container = Ctx {
                name: ty.to_string(),
                id: owner.id.clone(),
            };
            push(out, path, Kind::Method, name, node, Some(&container))
        }
        None => push(out, path, Kind::Function, name, node, Some(owner)),
    };
    let mut first = node;
    while let Some(prev) = first.prev_named_sibling() {
        if prev.kind() != "attribute_item" {
            break;
        }
        first = prev;
    }
    if let Some(span) = out.spans.last_mut() {
        span.1 = line_of(first);
    }
    ctx
}

/// Every name a pattern binds becomes a local of `scope` (it shadows functions).
fn locals(src: &[u8], pattern: Node<'_>, scope: &Ctx, out: &mut Extracted) {
    // `Task { run }` binds `run` (a shorthand field pattern).
    if matches!(pattern.kind(), "identifier" | "shorthand_field_identifier") {
        out.locals.push(Local {
            scope_id: scope.id.clone(),
            name: text(src, pattern).to_string(),
        });
        return;
    }
    // A path or type inside a pattern (`Some(x)`, `Point { x, .. }`) is not a binding;
    // its identifiers in field and tuple positions are.
    if matches!(pattern.kind(), "scoped_identifier" | "type_identifier") {
        return;
    }
    let mut cursor = pattern.walk();
    for child in pattern.named_children(&mut cursor) {
        locals(src, child, scope, out);
    }
}

/// A type declared inside a function body hides the outer one of that name there.
fn hide_in_body(src: &[u8], path: &str, name: Node<'_>, owner: &Ctx, out: &mut Extracted) {
    if !is_file_or_module(path, owner) {
        out.locals.push(Local {
            scope_id: owner.id.clone(),
            name: text(src, name).to_string(),
        });
    }
}

/// Prefix of the local that records, for a method, the type path its `impl` (or
/// `trait`) block names: `#impl:crate::a::Foo`.
pub(super) const IMPL_OF: &str = "#impl:";

fn impl_of(ctx: &Ctx, in_impl: Option<&str>, impl_type: Option<&str>, out: &mut Extracted) {
    if let (Some(_), Some(full)) = (in_impl, impl_type) {
        out.locals.push(Local {
            scope_id: ctx.id.clone(),
            name: format!("{IMPL_OF}{full}"),
        });
    }
}

/// Marks the scope id of an inline `mod`: its items are not the file's top level.
pub(super) const MOD_SCOPE: &str = "#mod:";

/// The file's own scope (its top level), not a function or an inline module.
fn is_top(path: &str, owner: &Ctx, in_impl: Option<&str>) -> bool {
    in_impl.is_none()
        && owner.name == path.rsplit('/').next().unwrap_or(path)
        && !owner.id.contains(MOD_SCOPE)
}

/// The file or an inline module (as opposed to a function body).
fn is_file_or_module(path: &str, owner: &Ctx) -> bool {
    owner.id.contains(MOD_SCOPE) || owner.name == path.rsplit('/').next().unwrap_or(path)
}

/// The generic parameters of an `impl` or `trait` block become locals of every method
/// recorded in it (entities from index `before` on).
fn block_generics(src: &[u8], node: Node<'_>, before: usize, out: &mut Extracted) {
    let Some(generics) = node.child_by_field_name("type_parameters") else {
        return;
    };
    let methods: Vec<String> = out.entities[before..]
        .iter()
        .filter(|e| e.kind == Kind::Method)
        .map(|e| e.id.clone())
        .collect();
    for id in methods {
        let scope = Ctx {
            id,
            name: String::new(),
        };
        type_params(src, generics, &scope, out);
    }
}

/// Names of generic type parameters: `<T, U: Bound, const N: usize>`.
fn type_params(src: &[u8], generics: Node<'_>, scope: &Ctx, out: &mut Extracted) {
    let mut cursor = generics.walk();
    for param in generics.named_children(&mut cursor) {
        let name = param
            .child_by_field_name("name")
            .or_else(|| (param.kind() == "type_identifier").then_some(param))
            .or_else(|| {
                let mut inner = param.walk();
                let found = param
                    .named_children(&mut inner)
                    .find(|c| c.kind() == "type_identifier");
                found
            });
        if let Some(name) = name {
            out.locals.push(Local {
                scope_id: scope.id.clone(),
                name: text(src, name).to_string(),
            });
        }
    }
}

fn walk_children(
    src: &[u8],
    path: &str,
    node: Node<'_>,
    owner: &Ctx,
    impl_type: Option<&str>,
    in_impl: Option<&str>,
    out: &mut Extracted,
) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        walk(src, path, child, owner, impl_type, in_impl, out);
    }
}

/// `Foo`, `Foo<T>`, `crate::a::Foo`, `&Foo` -> `Foo`.
fn type_name(src: &[u8], node: Node<'_>) -> String {
    match node.kind() {
        "generic_type" => node
            .child_by_field_name("type")
            .map(|t| type_name(src, t))
            .unwrap_or_default(),
        "scoped_type_identifier" => node
            .child_by_field_name("name")
            .map(|t| text(src, t).to_string())
            .unwrap_or_default(),
        "reference_type" => node
            .child_by_field_name("type")
            .map(|t| type_name(src, t))
            .unwrap_or_default(),
        _ => text(src, node).to_string(),
    }
}

/// `crate::a::Foo<T>` -> `crate::a::Foo`; `&Foo` -> `Foo`.
fn type_path(src: &[u8], node: Node<'_>) -> String {
    match node.kind() {
        "generic_type" => node
            .child_by_field_name("type")
            .map(|t| type_path(src, t))
            .unwrap_or_default(),
        // `&Foo` is not `Foo`: kept apart so it never names the type itself.
        "reference_type" => format!(
            "&{}",
            node.child_by_field_name("type")
                .map(|t| type_path(src, t))
                .unwrap_or_default()
        ),
        _ => compact(text(src, node)),
    }
}

/// Records one call: `foo()` and `a::b::foo()` as `rust_path`, `self.m()` as
/// `rust_self`, `value.m()` as `rust_method`.
fn call(src: &[u8], function: Node<'_>, owner: &Ctx, impl_type: Option<&str>, out: &mut Extracted) {
    let line = line_of(function);
    match function.kind() {
        "identifier" | "scoped_identifier" => {
            let name: String = text(src, function)
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect();
            record(out, name, "rust_path", line, Some(owner), impl_type);
        }
        "generic_function" => {
            if let Some(inner) = function.child_by_field_name("function") {
                call(src, inner, owner, impl_type, out);
            }
        }
        "field_expression" => {
            let Some(field) = function.child_by_field_name("field") else {
                return;
            };
            let field = text(src, field).to_string();
            let is_self = function
                .child_by_field_name("value")
                .is_some_and(|v| v.kind() == "self");
            let shape = if is_self { "rust_self" } else { "rust_method" };
            record(out, field, shape, line_of(function), Some(owner), impl_type);
        }
        _ => record(
            out,
            "(expr)".to_string(),
            "other",
            line,
            Some(owner),
            impl_type,
        ),
    }
}

/// Every path a `use` argument brings in, with its alias: `a::{b, c::d as e}` ->
/// (`a::b`, None), (`a::c::d`, Some("e")); a glob keeps its `::*`.
fn use_paths(src: &[u8], node: Node<'_>, prefix: &str, out: &mut Vec<(String, Option<String>)>) {
    let join = |tail: &str| {
        if prefix.is_empty() {
            tail.to_string()
        } else if tail.is_empty() {
            prefix.to_string()
        } else {
            format!("{prefix}::{tail}")
        }
    };
    match node.kind() {
        "scoped_use_list" => {
            let path = node
                .child_by_field_name("path")
                .map(|p| join(&compact(text(src, p))))
                .unwrap_or_else(|| prefix.to_string());
            if let Some(list) = node.child_by_field_name("list") {
                use_paths(src, list, &path, out);
            }
        }
        "use_list" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                use_paths(src, child, prefix, out);
            }
        }
        "use_as_clause" => {
            let alias = node
                .child_by_field_name("alias")
                .map(|a| text(src, a).to_string());
            if let Some(path) = node.child_by_field_name("path") {
                let mut inner = Vec::new();
                use_paths(src, path, prefix, &mut inner);
                for (spec, _) in inner {
                    out.push((spec, alias.clone()));
                }
            }
        }
        "use_wildcard" => {
            let inner = compact(text(src, node));
            let base = inner.trim_end_matches('*').trim_end_matches("::");
            out.push((format!("{}::*", join(base)), None));
        }
        "self" => out.push((prefix.to_string(), None)),
        _ => out.push((join(&compact(text(src, node))), None)),
    }
}

fn compact(value: &str) -> String {
    value.chars().filter(|c| !c.is_whitespace()).collect()
}
