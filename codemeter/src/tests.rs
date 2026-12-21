//! Same program in six languages; the metrics must agree.

use crate::facts::{parse_file, FileFacts};
use crate::graph::CallGraph;
use crate::lang;

fn load(name: &str) -> FileFacts {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    let src = std::fs::read(&path).unwrap();
    parse_file(name, ".", lang::detect(name).unwrap(), &src).unwrap()
}

fn cc(f: &FileFacts, name: &str) -> i64 {
    f.functions.iter().find(|x| x.name.eq_ignore_ascii_case(name)).unwrap_or_else(|| panic!("{name} missing")).cc
}

fn depth(f: &FileFacts, name: &str) -> usize {
    let g = CallGraph::build(std::slice::from_ref(f));
    let i = f.functions.iter().position(|x| x.name.eq_ignore_ascii_case(name)).unwrap();
    g.depth[i]
}

#[test]
fn cyclomatic_complexity() {
    // if, &&, else-if, two loops, two non-default cases, ternary.
    assert_eq!(cc(&load("sample.py"), "classify"), 7); // python has no switch here
    assert_eq!(cc(&load("sample.js"), "classify"), 9);
    assert_eq!(cc(&load("sample.ts"), "classify"), 9);
    assert_eq!(cc(&load("Sample.java"), "classify"), 9);
    assert_eq!(cc(&load("sample.rs"), "classify"), 9); // 3 arms = +2, inner if +1
    assert_eq!(cc(&load("sample.go"), "classify"), 8); // no ternary in Go
}

#[test]
fn call_chain_depth() {
    for (file, entry) in [
        ("sample.py", "_private"),
        ("sample.js", "d"),
        ("sample.ts", "d"),
        ("Sample.java", "d"),
        ("sample.rs", "d"),
        ("sample.go", "d"),
    ] {
        let f = load(file);
        assert_eq!(depth(&f, entry), 4, "{file}");
        assert_eq!(depth(&f, "save"), 2, "{file}: method call resolves to sibling method");
    }
}

#[test]
fn visibility() {
    let public = |file: &str| -> Vec<String> {
        let mut v: Vec<String> = load(file).functions.iter().filter(|f| f.public).map(|f| f.name.to_lowercase()).collect();
        v.sort();
        v
    };
    assert_eq!(public("sample.py"), ["a", "b", "c", "check", "classify", "save"]);
    assert_eq!(public("sample.js"), ["check", "classify", "d", "save"]);
    assert_eq!(public("sample.ts"), ["classify", "d", "save"]);
    assert_eq!(public("Sample.java"), ["classify", "d", "save"]);
    assert_eq!(public("sample.rs"), ["classify", "d", "save"]);
    assert_eq!(public("sample.go"), ["classify", "d", "save"]);
}

#[test]
fn test_code_and_closures_excluded() {
    let rs = load("sample.rs");
    assert!(rs.functions.iter().all(|f| f.name != "ignored"), "cfg(test) module skipped");
    let js = load("sample.js");
    // The arrow passed to map() belongs to check(), not a function of its own.
    assert!(js.functions.iter().all(|f| !f.name.is_empty()));
    assert_eq!(js.functions.len(), 8);
}

#[test]
fn sloc_skips_comments_and_blanks() {
    let py = load("sample.py");
    let f = py.functions.iter().find(|f| f.name == "classify").unwrap();
    assert_eq!(f.sloc, 9);
}

#[test]
fn erosion_formula() {
    use crate::metrics::erosion::mass;
    assert_eq!(mass(4, 16), 16.0);
}
