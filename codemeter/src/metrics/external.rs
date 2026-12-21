//! External metrics: a command that prints a number. This is how
//! language-specific or test-running metrics plug in without code, and how
//! surviving mutants (the backup metric) is wired: the `cargo-mutants` preset
//! runs `cargo mutants --in-diff` and counts missed mutants.
//!
//! Other ecosystems can use `command`, for example
//!   mutmut:  "mutmut run >/dev/null; mutmut results | grep -c survived"
//!   stryker: "npx stryker run --incremental >/dev/null; jq '[.files[].mutants[]|select(.status==\"Survived\")]|length' reports/mutation/mutation.json"

use super::{Cost, Direction, Metric, MetricCtx, MetricValue};
use crate::config::ExternalDef;
use crate::snapshot::Snapshot;
use serde_json::{json, Value};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub struct External {
    id: String,
    def: ExternalDef,
    description: String,
}

impl External {
    pub fn new(id: String, def: ExternalDef) -> Self {
        let description = def.description.clone().unwrap_or_else(|| match def.preset.as_deref() {
            Some("cargo-mutants") => "Mutants that no test catches in the changed code (cargo mutants --in-diff). Backup metric: slow, needs a build. Lower is better.".into(),
            _ => format!("External metric `{id}` from codemeter.toml"),
        });
        External { id, def, description }
    }
}

impl Metric for External {
    fn id(&self) -> &str {
        &self.id
    }
    fn description(&self) -> &str {
        &self.description
    }
    fn direction(&self) -> Direction {
        if self.def.higher_is_better { Direction::HigherIsBetter } else { Direction::LowerIsBetter }
    }
    fn cost(&self) -> Cost {
        Cost::Dynamic
    }
    fn compute(&self, _snap: &Snapshot, ctx: &MetricCtx) -> anyhow::Result<MetricValue> {
        let out = tempfile::tempdir()?;
        let diff = ctx.diff_file.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
        match (self.def.preset.as_deref(), &self.def.command) {
            (Some("cargo-mutants"), None) => cargo_mutants(ctx, &diff, out.path(), self.timeout()),
            (Some(p), None) => anyhow::bail!("metric `{}`: unknown preset `{p}`", self.id),
            (None, Some(cmd)) => {
                let cmd = cmd
                    .replace("{root}", &shell_quote(&ctx.root.display().to_string()))
                    .replace("{diff}", &shell_quote(&diff))
                    .replace("{out}", &shell_quote(&out.path().display().to_string()));
                let stdout = run(&cmd, ctx, self.timeout())?.1;
                parse_output(&self.id, &stdout)
            }
            _ => anyhow::bail!("metric `{}`: set exactly one of `preset` or `command`", self.id),
        }
    }
}

impl External {
    fn timeout(&self) -> Duration {
        Duration::from_secs(self.def.timeout_secs.unwrap_or(3600))
    }
}

fn cargo_mutants(ctx: &MetricCtx, diff: &str, out: &std::path::Path, timeout: Duration) -> anyhow::Result<MetricValue> {
    if !diff.is_empty() && std::fs::metadata(diff).map(|m| m.len() == 0).unwrap_or(true) {
        return Ok(MetricValue { value: Some(0.0), summary: "no changes to mutate".into(), details: json!({}) });
    }
    let mut cmd = format!("cargo mutants --no-shuffle --output {}", shell_quote(&out.display().to_string()));
    if !diff.is_empty() {
        cmd.push_str(&format!(" --in-diff {}", shell_quote(diff)));
    }
    // cargo-mutants exits 2 when mutants are missed; that is a result, not an error.
    let (code, _stdout, stderr) = run_full(&cmd, ctx, timeout)?;
    let dir = out.join("mutants.out");
    let read = |name: &str| -> Vec<String> {
        std::fs::read_to_string(dir.join(name))
            .map(|s| s.lines().filter(|l| !l.trim().is_empty()).map(str::to_string).collect())
            .unwrap_or_default()
    };
    if !dir.exists() {
        anyhow::bail!("cargo mutants produced no output (exit {code:?}): {}", tail(&stderr));
    }
    let missed = read("missed.txt");
    let caught = read("caught.txt");
    let timeout_l = read("timeout.txt");
    let unviable = read("unviable.txt");
    let tested = missed.len() + caught.len() + timeout_l.len();
    Ok(MetricValue {
        value: Some(missed.len() as f64),
        summary: format!("{} of {} viable mutants survived (no test failed)", missed.len(), tested),
        details: json!({
            "missed": missed.len(),
            "caught": caught.len(),
            "timeout": timeout_l.len(),
            "unviable": unviable.len(),
            "survivors": missed.iter().take(ctx.top).collect::<Vec<_>>(),
        }),
    })
}

fn parse_output(id: &str, stdout: &str) -> anyhow::Result<MetricValue> {
    let last = stdout.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    if let Ok(v) = last.parse::<f64>() {
        return Ok(MetricValue { value: Some(v), summary: format!("{id} = {v}"), details: json!({}) });
    }
    let obj: Value = serde_json::from_str(last)
        .map_err(|_| anyhow::anyhow!("metric `{id}`: last line of output is neither a number nor JSON: {last:?}"))?;
    Ok(MetricValue {
        value: obj.get("value").and_then(Value::as_f64),
        summary: obj.get("summary").and_then(Value::as_str).unwrap_or("").to_string(),
        details: obj.get("details").cloned().unwrap_or(json!({})),
    })
}

fn run(cmd: &str, ctx: &MetricCtx, timeout: Duration) -> anyhow::Result<(Option<i32>, String)> {
    let (code, out, err) = run_full(cmd, ctx, timeout)?;
    if code != Some(0) {
        anyhow::bail!("`{cmd}` exited with {code:?}: {}", tail(&err));
    }
    Ok((code, out))
}

fn run_full(cmd: &str, ctx: &MetricCtx, timeout: Duration) -> anyhow::Result<(Option<i32>, String, String)> {
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .current_dir(&ctx.root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let start = Instant::now();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let out_h = std::thread::spawn(move || read_all(stdout));
    let err_h = std::thread::spawn(move || read_all(stderr));
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            anyhow::bail!("`{cmd}` timed out after {}s", timeout.as_secs());
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let out = out_h.join().unwrap_or_default();
    let err = err_h.join().unwrap_or_default();
    Ok((status.code(), out, err))
}

fn read_all<R: std::io::Read>(r: Option<R>) -> String {
    let mut s = String::new();
    if let Some(mut r) = r {
        let _ = r.read_to_string(&mut s);
    }
    s
}

fn tail(s: &str) -> String {
    let lines: Vec<&str> = s.lines().collect();
    lines[lines.len().saturating_sub(5)..].join("\n")
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
