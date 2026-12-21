//! Compact human-readable rendering of the JSON reports.

use serde_json::Value;
use std::fmt::Write;

fn num(v: &Value) -> String {
    match v.as_f64() {
        Some(x) if x.fract() == 0.0 => format!("{x:.0}"),
        Some(x) => format!("{x:.4}").trim_end_matches('0').to_string(),
        None => "-".into(),
    }
}

pub fn measure(v: &Value) -> String {
    let mut s = String::new();
    let scan = &v["scan"];
    let _ = writeln!(s, "{} files, {} functions, {} SLOC {}", scan["files"], scan["functions"], scan["sloc"], scan["languages"]);
    for m in v["metrics"].as_array().into_iter().flatten() {
        let _ = writeln!(s, "{:<20} {:>8}  {}", m["id"].as_str().unwrap_or(""), num(&m["value"]), m["summary"].as_str().or(m["error"].as_str()).unwrap_or(""));
    }
    s
}

pub fn compare(v: &Value) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "{} -> {}", v["base"].as_str().unwrap_or(""), v["head"].as_str().unwrap_or(""));
    let _ = writeln!(s, "{:<20} {:>8} {:>8} {:>8}  verdict", "metric", "base", "head", "delta");
    for m in v["metrics"].as_array().into_iter().flatten() {
        let _ = writeln!(
            s,
            "{:<20} {:>8} {:>8} {:>8}  {}{}",
            m["id"].as_str().unwrap_or(""),
            num(&m["base"]),
            num(&m["head"]),
            num(&m["delta"]),
            m["verdict"].as_str().unwrap_or(""),
            m["error"].as_str().map(|e| format!(" (error: {e})")).unwrap_or_default()
        );
    }
    let f = &v["functions"];
    let _ = writeln!(s, "functions: {} added, {} modified, {} removed", f["added_count"], f["modified_count"], f["removed_count"]);
    for a in f["added"].as_array().into_iter().flatten() {
        let _ = writeln!(s, "  + {} cc={} sloc={} depth={}", a["function"].as_str().unwrap_or(""), a["cc"], a["sloc"], a["call_depth"]);
    }
    for m in f["modified"].as_array().into_iter().flatten() {
        let _ = writeln!(
            s,
            "  ~ {} cc {}->{} sloc {}->{} depth {}->{}",
            m["function"].as_str().unwrap_or(""),
            m["base"]["cc"], m["cc"], m["base"]["sloc"], m["sloc"], m["base"]["call_depth"], m["call_depth"]
        );
    }
    let g = &v["gates"];
    if g["passed"].as_bool() == Some(true) {
        let _ = writeln!(s, "gates: passed");
    } else {
        let _ = writeln!(s, "gates: FAILED");
        for e in g["failures"].as_array().into_iter().flatten() {
            let _ = writeln!(s, "  - {}", e.as_str().unwrap_or(""));
        }
    }
    s
}

pub fn metric_list(v: &Value) -> String {
    let mut s = String::new();
    for m in v["metrics"].as_array().into_iter().flatten() {
        let _ = writeln!(s, "{} [{}{}]\n  {}", m["id"].as_str().unwrap_or(""), m["cost"].as_str().unwrap_or(""), if m["enabled_by_default"].as_bool() == Some(true) { ", default" } else { "" }, m["description"].as_str().unwrap_or(""));
    }
    s
}
