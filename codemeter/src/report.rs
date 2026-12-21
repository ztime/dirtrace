//! `measure` (one snapshot) and `compare` (base vs head, with gates).

use crate::config::Config;
use crate::facts::Function;
use crate::metrics::{self, erosion::mass, module_depth, round, Direction, Metric, MetricCtx};
use crate::snapshot::{self, Snapshot};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

pub struct Request {
    pub root: PathBuf,
    pub metrics: Vec<String>,
    pub top: usize,
    pub config_path: Option<PathBuf>,
}

pub fn measure(req: &Request) -> anyhow::Result<Value> {
    let config = crate::config::load(&req.root, req.config_path.as_deref())?;
    let all = metrics::registry(&config);
    let chosen = metrics::select(&all, &req.metrics, &config)?;
    let snap = snapshot::scan_big_stack(req.root.clone(), "worktree".into(), config.scan.clone())?;
    let ctx = MetricCtx { root: req.root.canonicalize()?, diff_file: None, top: req.top };
    let mut out = Vec::new();
    for m in chosen {
        out.push(run_metric(m, &snap, &ctx));
    }
    Ok(json!({
        "root": req.root.display().to_string(),
        "scan": scan_summary(&snap),
        "metrics": out,
    }))
}

fn run_metric(m: &dyn Metric, snap: &Snapshot, ctx: &MetricCtx) -> Value {
    match m.compute(snap, ctx) {
        Ok(v) => json!({
            "id": m.id(),
            "direction": m.direction(),
            "value": v.value,
            "summary": v.summary,
            "details": v.details,
        }),
        Err(e) => json!({"id": m.id(), "direction": m.direction(), "value": null, "error": e.to_string()}),
    }
}

fn scan_summary(snap: &Snapshot) -> Value {
    let mut langs: BTreeMap<&str, usize> = BTreeMap::new();
    for f in &snap.files {
        *langs.entry(f.lang).or_default() += 1;
    }
    let parse_errors: Vec<&str> = snap.files.iter().filter(|f| f.parse_errors).map(|f| f.path.as_str()).collect();
    json!({
        "files": snap.files.len(),
        "functions": snap.function_count(),
        "sloc": snap.files.iter().map(|f| f.sloc).sum::<usize>(),
        "languages": langs,
        "files_with_parse_errors": parse_errors,
    })
}

pub struct CompareRequest {
    pub req: Request,
    pub base: String,
    /// None = the working tree, uncommitted changes included.
    pub head: Option<String>,
}

pub struct CompareResult {
    pub report: Value,
    pub passed: bool,
}

pub fn compare(cr: &CompareRequest) -> anyhow::Result<CompareResult> {
    let root = cr.req.root.canonicalize()?;
    let config = crate::config::load(&root, cr.req.config_path.as_deref())?;
    let all = metrics::registry(&config);
    let chosen = metrics::select(&all, &cr.req.metrics, &config)?;

    let base_dir = tempfile::tempdir()?;
    export_tree(&root, &cr.base, base_dir.path())?;
    let base = snapshot::scan_big_stack(base_dir.path().to_path_buf(), cr.base.clone(), config.scan.clone())?;
    let head_dir = tempfile::tempdir()?;
    let (head, head_label) = match &cr.head {
        Some(h) => {
            export_tree(&root, h, head_dir.path())?;
            (snapshot::scan_big_stack(head_dir.path().to_path_buf(), h.clone(), config.scan.clone())?, h.clone())
        }
        None => (snapshot::scan_big_stack(root.clone(), "worktree".into(), config.scan.clone())?, "worktree".to_string()),
    };

    let diff_file = tempfile::NamedTempFile::new()?;
    let diff = git(&root, &diff_args(&cr.base, cr.head.as_deref()))?;
    std::fs::write(diff_file.path(), diff)?;

    let base_ctx = MetricCtx { root: base_dir.path().to_path_buf(), diff_file: None, top: cr.req.top };
    let head_ctx = MetricCtx { root: root.clone(), diff_file: Some(diff_file.path().to_path_buf()), top: cr.req.top };

    let mut rows = Vec::new();
    let mut failures = Vec::new();
    for m in chosen {
        let h = m.compute(&head, &head_ctx);
        let b = if m.head_only() { None } else { Some(m.compute(&base, &base_ctx)) };
        let hv = h.as_ref().ok().and_then(|v| v.value);
        let bv = b.as_ref().and_then(|r| r.as_ref().ok()).and_then(|v| v.value);
        let delta = match (bv, hv) {
            (Some(b), Some(h)) => Some(round(h - b)),
            _ => None,
        };
        let verdict = verdict(m.direction(), delta, config.gates.epsilon);
        check_metric_gates(m, &config, bv, hv, delta, verdict, &mut failures);
        let mut row = json!({
            "id": m.id(),
            "direction": m.direction(),
            "base": bv,
            "head": hv,
            "delta": delta,
            "verdict": verdict,
        });
        match &h {
            Ok(v) => {
                row["summary"] = json!(v.summary);
                row["details"] = v.details.clone();
            }
            Err(e) => row["error"] = json!(e.to_string()),
        }
        if let Some(Err(e)) = &b {
            row["base_error"] = json!(e.to_string());
        }
        rows.push(row);
    }

    let changes = changed_functions(&base, &head);
    check_function_gates(&changes, &config, &mut failures);
    let modules = changed_modules(&base, &head);

    let passed = failures.is_empty();
    let report = json!({
        "root": root.display().to_string(),
        "base": cr.base,
        "head": head_label,
        "scan": {"base": scan_summary(&base), "head": scan_summary(&head)},
        "metrics": rows,
        "functions": changes.to_json(cr.req.top),
        "modules": modules,
        "gates": {"passed": passed, "failures": failures},
    });
    Ok(CompareResult { report, passed })
}

fn verdict(dir: Direction, delta: Option<f64>, eps: f64) -> &'static str {
    match delta {
        None => "n/a",
        Some(d) if d.abs() <= eps => "unchanged",
        Some(d) => {
            let worse = match dir {
                Direction::LowerIsBetter => d > 0.0,
                Direction::HigherIsBetter => d < 0.0,
            };
            if worse { "regressed" } else { "improved" }
        }
    }
}

fn check_metric_gates(
    m: &dyn Metric,
    config: &Config,
    _base: Option<f64>,
    head: Option<f64>,
    delta: Option<f64>,
    verdict: &str,
    failures: &mut Vec<String>,
) {
    let id = m.id();
    let gate = config.gates.metrics.get(id).cloned().unwrap_or_default();
    let ratchet = config.gates.ratchet && !gate.no_ratchet && !m.head_only();
    if ratchet && verdict == "regressed" {
        failures.push(format!("{id}: got worse by {} (ratchet)", delta.unwrap_or(0.0).abs()));
    }
    if let Some(h) = head {
        if let Some(max) = gate.max.filter(|&max| h > max) {
            failures.push(format!("{id}: {h} is above the max of {max}"));
        }
        if let Some(min) = gate.min.filter(|&min| h < min) {
            failures.push(format!("{id}: {h} is below the min of {min}"));
        }
    }
    if let Some(d) = delta {
        if let Some(mi) = gate.max_increase.filter(|&mi| d > mi) {
            failures.push(format!("{id}: rose by {d}, more than the allowed {mi}"));
        }
        if let Some(md) = gate.max_decrease.filter(|&md| -d > md) {
            failures.push(format!("{id}: fell by {}, more than the allowed {md}", -d));
        }
    }
}

#[derive(Clone)]
struct FnRow {
    key: String,
    line: usize,
    cc: i64,
    sloc: usize,
    depth: usize,
    hash: u64,
}

impl FnRow {
    fn json(&self) -> Value {
        json!({"function": self.key, "line": self.line, "cc": self.cc, "sloc": self.sloc, "mass": round(mass(self.cc, self.sloc)), "call_depth": self.depth})
    }
}

fn index(snap: &Snapshot) -> BTreeMap<String, FnRow> {
    let mut out = BTreeMap::new();
    for (i, f) in snap.functions().enumerate() {
        let mut key = format!("{}:{}", f.file, f.qualname);
        let mut n = 2;
        while out.contains_key(&key) {
            key = format!("{}:{}#{n}", f.file, f.qualname);
            n += 1;
        }
        out.insert(key.clone(), row(f, key, snap.graph.depth[i]));
    }
    out
}

fn row(f: &Function, key: String, depth: usize) -> FnRow {
    FnRow { key, line: f.start_line, cc: f.cc, sloc: f.sloc, depth, hash: f.body_hash }
}

struct Changes {
    added: Vec<FnRow>,
    modified: Vec<(FnRow, FnRow)>,
    removed: Vec<FnRow>,
}

impl Changes {
    fn to_json(&self, top: usize) -> Value {
        let mut added = self.added.clone();
        added.sort_by(|a, b| mass(b.cc, b.sloc).total_cmp(&mass(a.cc, a.sloc)).then(a.key.cmp(&b.key)));
        let mut modified = self.modified.clone();
        modified.sort_by(|a, b| {
            let da = mass(a.1.cc, a.1.sloc) - mass(a.0.cc, a.0.sloc);
            let db = mass(b.1.cc, b.1.sloc) - mass(b.0.cc, b.0.sloc);
            db.total_cmp(&da).then(a.1.key.cmp(&b.1.key))
        });
        json!({
            "added_count": self.added.len(),
            "modified_count": self.modified.len(),
            "removed_count": self.removed.len(),
            "added": added.iter().take(top).map(FnRow::json).collect::<Vec<_>>(),
            "modified": modified.iter().take(top).map(|(b, h)| {
                let mut v = h.json();
                v["base"] = json!({"cc": b.cc, "sloc": b.sloc, "mass": round(mass(b.cc, b.sloc)), "call_depth": b.depth});
                v
            }).collect::<Vec<_>>(),
            "removed": self.removed.iter().take(top).map(|r| r.key.clone()).collect::<Vec<_>>(),
        })
    }
}

fn changed_functions(base: &Snapshot, head: &Snapshot) -> Changes {
    let b = index(base);
    let h = index(head);
    let mut c = Changes { added: vec![], modified: vec![], removed: vec![] };
    for (k, hr) in &h {
        match b.get(k) {
            None => c.added.push(hr.clone()),
            Some(br) if br.hash != hr.hash => c.modified.push((br.clone(), hr.clone())),
            _ => {}
        }
    }
    for (k, br) in &b {
        if !h.contains_key(k) {
            c.removed.push(br.clone());
        }
    }
    c
}

fn check_function_gates(c: &Changes, config: &Config, failures: &mut Vec<String>) {
    let g = &config.gates.functions;
    let touched = c.added.iter().chain(c.modified.iter().map(|(_, h)| h));
    for f in touched {
        if let Some(max) = g.max_cc.filter(|&m| f.cc > m) {
            failures.push(format!("{} (line {}): CC {} is above {max}", f.key, f.line, f.cc));
        }
        if let Some(max) = g.max_sloc.filter(|&m| f.sloc > m) {
            failures.push(format!("{} (line {}): {} SLOC is above {max}", f.key, f.line, f.sloc));
        }
        if let Some(max) = g.max_depth.filter(|&m| f.depth > m) {
            failures.push(format!("{} (line {}): call depth {} is above {max}", f.key, f.line, f.depth));
        }
    }
}

fn changed_modules(base: &Snapshot, head: &Snapshot) -> Value {
    let b = module_depth::per_module(base);
    let h = module_depth::per_module(head);
    let mut keys: Vec<&String> = b.keys().chain(h.keys()).collect();
    keys.sort();
    keys.dedup();
    let mut out = Vec::new();
    for k in keys {
        let (bm, hm) = (b.get(k), h.get(k));
        let same = match (bm, hm) {
            (Some(x), Some(y)) => x.sloc == y.sloc && x.interface == y.interface,
            _ => false,
        };
        if same {
            continue;
        }
        out.push(json!({
            "module": k,
            "base": bm.map(|m| json!({"sloc": m.sloc, "interface": m.interface, "depth": m.depth})),
            "head": hm.map(|m| json!({"sloc": m.sloc, "interface": m.interface, "depth": m.depth})),
        }));
    }
    json!(out)
}

/// Writes the tree of `rev` under `root` (root may be a subfolder of the repo)
/// into `dest`, so the base is scanned exactly like the head.
fn export_tree(root: &Path, rev: &str, dest: &Path) -> anyhow::Result<()> {
    let prefix = git(root, &["rev-parse", "--show-prefix"])?.trim().to_string();
    let top = git(root, &["rev-parse", "--show-toplevel"])?.trim().to_string();
    let spec = if prefix.is_empty() { rev.to_string() } else { format!("{rev}:{prefix}") };
    let tar = Command::new("git")
        .args(["-C", &top, "archive", "--format=tar", &spec])
        .output()?;
    if !tar.status.success() {
        anyhow::bail!("git archive {spec}: {}", String::from_utf8_lossy(&tar.stderr).trim());
    }
    let mut child = Command::new("tar")
        .args(["-x", "-C"])
        .arg(dest)
        .stdin(std::process::Stdio::piped())
        .spawn()?;
    {
        use std::io::Write;
        child.stdin.take().expect("tar stdin").write_all(&tar.stdout)?;
    }
    if !child.wait()?.success() {
        anyhow::bail!("tar failed to unpack {spec}");
    }
    Ok(())
}

fn diff_args<'a>(base: &'a str, head: Option<&'a str>) -> Vec<&'a str> {
    let mut v = vec!["diff", "--relative", "--no-color", "--no-ext-diff", base];
    if let Some(h) = head {
        v.push(h);
    }
    v
}

fn git(dir: &Path, args: &[&str]) -> anyhow::Result<String> {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output()?;
    if !out.status.success() {
        anyhow::bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}
