//! Turns one source file into language-neutral facts: functions with their
//! size, complexity, calls and visibility. Metrics never touch syntax trees.

use crate::lang::{self, Lang, LangSpec};
use serde::Serialize;
use std::collections::BTreeSet;
use tree_sitter::{Node, Parser};

#[derive(Clone, Debug, Serialize)]
pub struct Function {
    pub file: String,
    pub module: String,
    pub name: String,
    /// `Type::method`, `Class.method`, `outer.inner`: unique enough to match a
    /// function between base and head.
    pub qualname: String,
    pub start_line: usize,
    pub end_line: usize,
    pub sloc: usize,
    pub cc: i64,
    pub params: usize,
    pub public: bool,
    /// Defined inside a type, class or impl block.
    pub method: bool,
    /// Last segment of each called name, in source order, and whether the
    /// call can only target a method.
    #[serde(skip)]
    pub calls: Vec<lang::Callee>,
    /// FNV-1a of the whitespace-normalised body, to detect edits.
    #[serde(skip)]
    pub body_hash: u64,
    #[serde(skip)]
    parent: Option<usize>,
}

#[derive(Clone, Debug, Serialize)]
pub struct FileFacts {
    pub path: String,
    pub lang: &'static str,
    pub module: String,
    pub sloc: usize,
    pub public_types: usize,
    pub parse_errors: bool,
    pub functions: Vec<Function>,
}

struct Ctx<'a> {
    spec: &'static LangSpec,
    src: &'a [u8],
    path: &'a str,
    module: &'a str,
    code_rows: BTreeSet<usize>,
    functions: Vec<Function>,
    public_types: usize,
}

pub fn parse_file(path: &str, module: &str, lang: Lang, src: &[u8]) -> anyhow::Result<FileFacts> {
    let spec = lang::spec(lang);
    let mut parser = Parser::new();
    parser.set_language(&lang::grammar(lang))?;
    let tree = parser
        .parse(src, None)
        .ok_or_else(|| anyhow::anyhow!("parser gave up on {path}"))?;
    let mut ctx = Ctx {
        spec,
        src,
        path,
        module,
        code_rows: BTreeSet::new(),
        functions: Vec::new(),
        public_types: 0,
    };
    walk(tree.root_node(), &mut ctx, None, &[], false);

    // SLOC of a function excludes the lines of functions nested inside it.
    let spans: Vec<(usize, usize, Option<usize>)> = ctx
        .functions
        .iter()
        .map(|f| (f.start_line, f.end_line, f.parent))
        .collect();
    let rows_in = |a: usize, b: usize| ctx.code_rows.range(a..=b).count();
    for (i, f) in ctx.functions.iter_mut().enumerate() {
        let nested: usize = spans
            .iter()
            .filter(|s| s.2 == Some(i))
            .map(|s| rows_in(s.0, s.1))
            .sum();
        f.sloc = rows_in(f.start_line, f.end_line).saturating_sub(nested);
    }

    Ok(FileFacts {
        path: path.to_string(),
        lang: spec.name,
        module: module.to_string(),
        sloc: ctx.code_rows.len(),
        public_types: ctx.public_types,
        parse_errors: tree.root_node().has_error(),
        functions: ctx.functions,
    })
}

fn walk(node: Node, ctx: &mut Ctx, current: Option<usize>, scope: &[String], in_type: bool) {
    let kind = node.kind();
    if kind.contains("comment") || lang::is_skipped(ctx.spec, node, ctx.src) {
        return;
    }
    if node.child_count() == 0 {
        for row in node.start_position().row..=node.end_position().row {
            ctx.code_rows.insert(row + 1);
        }
        return;
    }

    if let Some(idx) = start_function(node, ctx, current, scope, in_type) {
        let mut inner_scope = scope.to_vec();
        inner_scope.push(ctx.functions[idx].name.clone());
        recurse(node, ctx, Some(idx), &inner_scope, false);
        return;
    }

    if let Some(cur) = current {
        let w = lang::decision_weight(ctx.spec, node, ctx.src);
        ctx.functions[cur].cc += w;
        if ctx.spec.call_kinds.contains(&kind)
            && let Some(callee) = lang::callee_name(ctx.spec, node, ctx.src) {
                ctx.functions[cur].calls.push(callee);
            }
    }
    if ctx.spec.type_kinds.contains(&kind) && lang::is_public_type(ctx.spec, node, ctx.src) {
        ctx.public_types += 1;
    }

    if let Some(name) = container_name(ctx.spec, node, ctx.src) {
        let mut inner_scope = scope.to_vec();
        inner_scope.push(name);
        recurse(node, ctx, current, &inner_scope, true);
    } else {
        recurse(node, ctx, current, scope, in_type);
    }
}

fn recurse(node: Node, ctx: &mut Ctx, current: Option<usize>, scope: &[String], in_type: bool) {
    let mut cursor = node.walk();
    let children: Vec<Node> = node.children(&mut cursor).collect();
    for child in children {
        walk(child, ctx, current, scope, in_type);
    }
}

fn start_function(
    node: Node,
    ctx: &mut Ctx,
    current: Option<usize>,
    scope: &[String],
    in_type: bool,
) -> Option<usize> {
    let spec = ctx.spec;
    let kind = node.kind();
    let is_fn = spec.function_kinds.contains(&kind) || spec.bindable_fn_kinds.contains(&kind);
    if !is_fn || node.child_by_field_name("body").is_none() {
        return None;
    }
    let name = lang::function_name(spec, node, ctx.src)?;
    let sep = if spec.lang == Lang::Rust { "::" } else { "." };
    let mut parts: Vec<String> = scope.to_vec();
    let mut method = in_type;
    if spec.lang == Lang::Go
        && let Some(recv) = go_receiver(node, ctx.src) {
            parts.push(recv);
            method = true;
        }
    parts.push(name.clone());
    let text = lang::text(node, ctx.src);
    let func = Function {
        file: ctx.path.to_string(),
        module: ctx.module.to_string(),
        public: lang::is_public_fn(spec, node, &name, ctx.src),
        params: lang::param_count(spec, node, ctx.src),
        name,
        qualname: parts.join(sep),
        start_line: node.start_position().row + 1,
        end_line: node.end_position().row + 1,
        sloc: 0,
        cc: 1,
        method,
        calls: Vec::new(),
        body_hash: fnv1a(text.split_whitespace()),
        parent: current,
    };
    ctx.functions.push(func);
    Some(ctx.functions.len() - 1)
}

/// Types and impl blocks name a scope for the functions inside them.
fn container_name(spec: &LangSpec, node: Node, src: &[u8]) -> Option<String> {
    let field = match (spec.lang, node.kind()) {
        (Lang::Rust, "impl_item") => "type",
        (Lang::Rust, "trait_item") => "name",
        (Lang::Python, "class_definition") => "name",
        (
            Lang::JavaScript | Lang::TypeScript | Lang::Tsx,
            "class_declaration" | "class" | "abstract_class_declaration",
        ) => "name",
        (
            Lang::Java,
            "class_declaration" | "interface_declaration" | "enum_declaration" | "record_declaration",
        ) => "name",
        _ => return None,
    };
    // `impl<T> Foo<T>` -> `Foo`
    node.child_by_field_name(field).map(|n| {
        let t = lang::text(n, src);
        t.split('<').next().unwrap_or(t).trim().to_string()
    })
}

fn go_receiver(node: Node, src: &[u8]) -> Option<String> {
    let recv = node.child_by_field_name("receiver")?;
    let t = lang::text(recv, src);
    // `(s *Server)` -> `Server`
    let ty = t
        .trim_matches(|c| c == '(' || c == ')')
        .split_whitespace()
        .last()?
        .trim_start_matches('*');
    let ty = ty.split('[').next().unwrap_or(ty);
    Some(ty.to_string())
}

fn fnv1a<'a>(words: impl Iterator<Item = &'a str>) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for w in words {
        for b in w.bytes().chain(std::iter::once(b' ')) {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
    }
    h
}
