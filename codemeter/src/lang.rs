//! Per-language tables. Everything language-specific lives here, so adding a
//! language means adding one `LangSpec` and a grammar crate. The rest of the
//! tool only sees the language-neutral facts in `facts.rs`.

use tree_sitter::{Language, Node};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Lang {
    Rust,
    Python,
    JavaScript,
    TypeScript,
    Tsx,
    Go,
    Java,
}

pub struct LangSpec {
    pub lang: Lang,
    pub name: &'static str,
    /// Nodes that start a named function with its own metrics.
    pub function_kinds: &'static [&'static str],
    /// Anonymous function nodes that count as a function only when bound to a
    /// name (e.g. `const f = () => {}`); otherwise they belong to the parent.
    pub bindable_fn_kinds: &'static [&'static str],
    /// Each occurrence adds 1 to cyclomatic complexity.
    pub decision_kinds: &'static [&'static str],
    /// Each occurrence subtracts 1 (a `match` with n arms adds n-1).
    pub decision_offset_kinds: &'static [&'static str],
    /// Binary expressions whose operator is a short-circuit boolean add 1.
    pub binary_kinds: &'static [&'static str],
    pub bool_ops: &'static [&'static str],
    /// Nodes that are a call; the callee is found from the `function` or
    /// `name` field.
    pub call_kinds: &'static [&'static str],
    /// Public type declarations, counted toward a module's interface.
    pub type_kinds: &'static [&'static str],
    /// Modules/blocks to skip entirely (e.g. Rust `mod tests`).
    pub skip_kinds: &'static [&'static str],
}

pub fn detect(path: &str) -> Option<Lang> {
    let ext = path.rsplit('.').next()?;
    Some(match ext {
        "rs" => Lang::Rust,
        "py" | "pyi" => Lang::Python,
        "js" | "mjs" | "cjs" | "jsx" => Lang::JavaScript,
        "ts" | "mts" | "cts" => Lang::TypeScript,
        "tsx" => Lang::Tsx,
        "go" => Lang::Go,
        "java" => Lang::Java,
        _ => return None,
    })
}

pub fn grammar(lang: Lang) -> Language {
    match lang {
        Lang::Rust => tree_sitter_rust::LANGUAGE.into(),
        Lang::Python => tree_sitter_python::LANGUAGE.into(),
        Lang::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
        Lang::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        Lang::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        Lang::Go => tree_sitter_go::LANGUAGE.into(),
        Lang::Java => tree_sitter_java::LANGUAGE.into(),
    }
}

const JS_DECISIONS: &[&str] = &[
    "if_statement",
    "for_statement",
    "for_in_statement",
    "while_statement",
    "do_statement",
    "switch_case",
    "catch_clause",
    "ternary_expression",
];

pub fn spec(lang: Lang) -> &'static LangSpec {
    match lang {
        Lang::Rust => &RUST,
        Lang::Python => &PYTHON,
        Lang::JavaScript => &JS,
        Lang::TypeScript | Lang::Tsx => &TS,
        Lang::Go => &GO,
        Lang::Java => &JAVA,
    }
}

static RUST: LangSpec = LangSpec {
    lang: Lang::Rust,
    name: "rust",
    function_kinds: &["function_item"],
    bindable_fn_kinds: &[],
    decision_kinds: &["if_expression", "while_expression", "for_expression", "match_arm"],
    decision_offset_kinds: &["match_expression"],
    binary_kinds: &["binary_expression"],
    bool_ops: &["&&", "||"],
    call_kinds: &["call_expression"],
    type_kinds: &["struct_item", "enum_item", "trait_item", "type_item", "union_item"],
    skip_kinds: &["mod_item"],
};

static PYTHON: LangSpec = LangSpec {
    lang: Lang::Python,
    name: "python",
    function_kinds: &["function_definition"],
    bindable_fn_kinds: &[],
    decision_kinds: &[
        "if_statement",
        "elif_clause",
        "for_statement",
        "while_statement",
        "except_clause",
        "conditional_expression",
        "for_in_clause",
        "if_clause",
        "case_clause",
        "boolean_operator",
    ],
    decision_offset_kinds: &["match_statement"],
    binary_kinds: &[],
    bool_ops: &[],
    call_kinds: &["call"],
    type_kinds: &["class_definition"],
    skip_kinds: &[],
};

static JS: LangSpec = LangSpec {
    lang: Lang::JavaScript,
    name: "javascript",
    function_kinds: &[
        "function_declaration",
        "generator_function_declaration",
        "method_definition",
    ],
    bindable_fn_kinds: &["arrow_function", "function_expression", "function", "generator_function"],
    decision_kinds: JS_DECISIONS,
    decision_offset_kinds: &[],
    binary_kinds: &["binary_expression"],
    bool_ops: &["&&", "||"],
    call_kinds: &["call_expression"],
    type_kinds: &["class_declaration"],
    skip_kinds: &[],
};

static TS: LangSpec = LangSpec {
    lang: Lang::TypeScript,
    name: "typescript",
    function_kinds: &[
        "function_declaration",
        "generator_function_declaration",
        "method_definition",
    ],
    bindable_fn_kinds: &["arrow_function", "function_expression", "function", "generator_function"],
    decision_kinds: JS_DECISIONS,
    decision_offset_kinds: &[],
    binary_kinds: &["binary_expression"],
    bool_ops: &["&&", "||"],
    call_kinds: &["call_expression"],
    type_kinds: &[
        "class_declaration",
        "abstract_class_declaration",
        "interface_declaration",
        "type_alias_declaration",
        "enum_declaration",
    ],
    skip_kinds: &[],
};

static GO: LangSpec = LangSpec {
    lang: Lang::Go,
    name: "go",
    function_kinds: &["function_declaration", "method_declaration"],
    bindable_fn_kinds: &[],
    decision_kinds: &[
        "if_statement",
        "for_statement",
        "expression_case",
        "type_case",
        "communication_case",
    ],
    decision_offset_kinds: &[],
    binary_kinds: &["binary_expression"],
    bool_ops: &["&&", "||"],
    call_kinds: &["call_expression"],
    type_kinds: &["type_spec"],
    skip_kinds: &[],
};

static JAVA: LangSpec = LangSpec {
    lang: Lang::Java,
    name: "java",
    function_kinds: &["method_declaration", "constructor_declaration"],
    bindable_fn_kinds: &[],
    decision_kinds: &[
        "if_statement",
        "for_statement",
        "enhanced_for_statement",
        "while_statement",
        "do_statement",
        "catch_clause",
        "ternary_expression",
        "switch_label",
    ],
    decision_offset_kinds: &[],
    binary_kinds: &["binary_expression"],
    bool_ops: &["&&", "||"],
    call_kinds: &["method_invocation"],
    type_kinds: &[
        "class_declaration",
        "interface_declaration",
        "enum_declaration",
        "record_declaration",
    ],
    skip_kinds: &[],
};

pub fn text<'a>(node: Node, src: &'a [u8]) -> &'a str {
    node.utf8_text(src).unwrap_or("")
}

/// Should this whole subtree be ignored (test code inside a source file)?
pub fn is_skipped(spec: &LangSpec, node: Node, src: &[u8]) -> bool {
    if !spec.skip_kinds.contains(&node.kind()) {
        return false;
    }
    match spec.lang {
        Lang::Rust => {
            // `mod tests { ... }` or a module preceded by #[cfg(test)].
            let name = node
                .child_by_field_name("name")
                .map(|n| text(n, src))
                .unwrap_or("");
            if node.child_by_field_name("body").is_none() {
                return false;
            }
            let mut prev = node.prev_named_sibling();
            while let Some(p) = prev {
                if p.kind() != "attribute_item" {
                    break;
                }
                if text(p, src).replace(' ', "").contains("cfg(test)") {
                    return true;
                }
                prev = p.prev_named_sibling();
            }
            name == "tests"
        }
        _ => false,
    }
}

/// Extra decision count for nodes that need a closer look.
pub fn decision_weight(spec: &LangSpec, node: Node, src: &[u8]) -> i64 {
    let kind = node.kind();
    if spec.decision_kinds.contains(&kind) {
        // Java: `default:` labels do not add a path.
        if spec.lang == Lang::Java && kind == "switch_label" && text(node, src).starts_with("default") {
            return 0;
        }
        return 1;
    }
    if spec.decision_offset_kinds.contains(&kind) {
        return -1;
    }
    if spec.binary_kinds.contains(&kind)
        && let Some(op) = node.child_by_field_name("operator")
            && spec.bool_ops.contains(&text(op, src)) {
                return 1;
            }
    0
}

/// The name of the called function, reduced to its last segment
/// (`self.store.save(x)` -> `save`, `crate::a::b(x)` -> `b`), and whether it
/// can only be a method (`x.save()` in Rust, `self.save()` / `this.save()`).
pub fn callee_name(spec: &LangSpec, call: Node, src: &[u8]) -> Option<Callee> {
    let target = match spec.lang {
        Lang::Java => {
            let qualifier = call.child_by_field_name("object").and_then(|o| last_segment(o, src));
            return call.child_by_field_name("name").map(|n| Callee {
                name: text(n, src).to_string(),
                method_only: true,
                qualifier,
            });
        }
        _ => call.child_by_field_name("function")?,
    };
    let method_only = match target.kind() {
        "field_expression" => true,
        "attribute" | "member_expression" => target
            .child_by_field_name("object")
            .is_some_and(|o| matches!(text(o, src), "self" | "this" | "cls")),
        _ => false,
    };
    let qualifier = ["path", "value", "object", "operand"]
        .iter()
        .find_map(|f| target.child_by_field_name(f))
        .and_then(|q| last_segment(q, src));
    last_segment(target, src).map(|name| Callee { name, method_only, qualifier })
}

/// A call site, reduced to what name matching needs.
#[derive(Clone, Debug)]
pub struct Callee {
    pub name: String,
    pub method_only: bool,
    /// The segment before the name: `report` in `report::measure`, `store`
    /// in `self.store.save`. Used to break ties between same-named functions.
    pub qualifier: Option<String>,
}

fn last_segment(node: Node, src: &[u8]) -> Option<String> {
    let kind = node.kind();
    if (kind.ends_with("identifier") && !kind.starts_with("scoped_")) || kind == "self" {
        return Some(text(node, src).to_string());
    }
    for field in ["name", "field", "property", "attribute", "function"] {
        if let Some(child) = node.child_by_field_name(field) {
            return last_segment(child, src);
        }
    }
    None
}

/// Name of a function node. For bindable anonymous functions, the name of the
/// variable or field it is bound to.
pub fn function_name(spec: &LangSpec, node: Node, src: &[u8]) -> Option<String> {
    if spec.function_kinds.contains(&node.kind()) {
        return node.child_by_field_name("name").map(|n| text(n, src).to_string());
    }
    if spec.bindable_fn_kinds.contains(&node.kind()) {
        let parent = node.parent()?;
        let bound = match parent.kind() {
            "variable_declarator" => parent.child_by_field_name("name"),
            "public_field_definition" | "field_definition" => parent
                .child_by_field_name("name")
                .or_else(|| parent.child_by_field_name("property")),
            "pair" => parent.child_by_field_name("key"),
            _ => None,
        }?;
        if bound.kind().ends_with("identifier") {
            return Some(text(bound, src).to_string());
        }
    }
    None
}

pub fn param_count(spec: &LangSpec, func: Node, src: &[u8]) -> usize {
    let params = func
        .child_by_field_name("parameters")
        .or_else(|| func.child_by_field_name("parameter"));
    let Some(params) = params else {
        // Arrow function with a single bare parameter.
        return usize::from(func.child_by_field_name("parameter").is_some());
    };
    if params.kind().ends_with("identifier") {
        return 1;
    }
    let mut cursor = params.walk();
    params
        .named_children(&mut cursor)
        .filter(|p| !p.kind().contains("comment"))
        .filter(|p| p.kind() != "self_parameter")
        .filter(|p| {
            if spec.lang == Lang::Python {
                let t = text(*p, src);
                t != "self" && t != "cls"
            } else {
                true
            }
        })
        .count()
}

/// Is this function part of its module's public interface?
pub fn is_public_fn(spec: &LangSpec, func: Node, name: &str, src: &[u8]) -> bool {
    match spec.lang {
        Lang::Rust => has_child_kind(func, "visibility_modifier"),
        Lang::Python => {
            let private = name.starts_with('_') && !(name.starts_with("__") && name.ends_with("__"));
            // Nested functions are never interface.
            !private && !has_ancestor_kind(func, "function_definition")
        }
        Lang::Go => name.chars().next().is_some_and(|c| c.is_uppercase()),
        Lang::Java => modifiers_contain(func, src, "public"),
        Lang::JavaScript | Lang::TypeScript | Lang::Tsx => {
            if func.kind() == "method_definition" {
                if name.starts_with('#') {
                    return false;
                }
                let mut c = func.walk();
                for ch in func.children(&mut c) {
                    if ch.kind() == "accessibility_modifier" && text(ch, src) != "public" {
                        return false;
                    }
                }
                // Public if its class is exported.
                return func
                    .parent()
                    .and_then(|body| body.parent())
                    .is_some_and(is_exported);
            }
            // `export function f` or `export const f = () => {}`.
            is_exported(func)
                || func
                    .parent()
                    .filter(|p| p.kind() == "variable_declarator")
                    .and_then(|p| p.parent())
                    .is_some_and(is_exported)
        }
    }
}

pub fn is_public_type(spec: &LangSpec, node: Node, src: &[u8]) -> bool {
    match spec.lang {
        Lang::Rust => has_child_kind(node, "visibility_modifier"),
        Lang::Python => {
            let name = node.child_by_field_name("name").map(|n| text(n, src)).unwrap_or("_");
            !name.starts_with('_') && !has_ancestor_kind(node, "function_definition")
        }
        Lang::Go => node
            .child_by_field_name("name")
            .map(|n| text(n, src))
            .and_then(|n| n.chars().next())
            .is_some_and(|c| c.is_uppercase()),
        Lang::Java => modifiers_contain(node, src, "public"),
        Lang::JavaScript | Lang::TypeScript | Lang::Tsx => is_exported(node),
    }
}

fn is_exported(node: Node) -> bool {
    node.parent().is_some_and(|p| p.kind() == "export_statement")
}

fn has_child_kind(node: Node, kind: &str) -> bool {
    let mut c = node.walk();
    node.children(&mut c).any(|ch| ch.kind() == kind)
}

fn has_ancestor_kind(node: Node, kind: &str) -> bool {
    let mut p = node.parent();
    while let Some(n) = p {
        if n.kind() == kind {
            return true;
        }
        p = n.parent();
    }
    false
}

fn modifiers_contain(node: Node, src: &[u8], word: &str) -> bool {
    let mut c = node.walk();
    node.children(&mut c)
        .any(|ch| ch.kind() == "modifiers" && text(ch, src).split_whitespace().any(|w| w == word))
}
