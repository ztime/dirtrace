//! Metric plug-in point. A metric is anything that implements `Metric`.
//! Built-in metrics read the parsed snapshot. External metrics run a command
//! (for language-specific tools such as mutation testers) and are opt-in
//! because they are slow.
//!
//! To add a metric: implement `Metric` in a new file in this folder and add
//! it to `builtin()`. Or, without code, declare an external metric in
//! `codemeter.toml` (see `external.rs`).

pub mod call_depth;
pub mod erosion;
pub mod external;
pub mod module_depth;

use crate::config::Config;
use crate::snapshot::Snapshot;
use serde::Serialize;
use serde_json::Value;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    LowerIsBetter,
    HigherIsBetter,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Cost {
    /// Computed from the parsed snapshot in milliseconds. On by default.
    Static,
    /// Runs builds or tests. Only when asked for by id or enabled in config.
    Dynamic,
}

#[derive(Clone, Debug, Serialize)]
pub struct MetricValue {
    /// The headline number. `None` when the metric does not apply (e.g. no
    /// module has a public interface).
    pub value: Option<f64>,
    pub summary: String,
    pub details: Value,
}

pub struct MetricCtx {
    pub root: PathBuf,
    /// Unified diff of the change against the base, when comparing.
    pub diff_file: Option<PathBuf>,
    /// How many items to list in details (worst first).
    pub top: usize,
}

pub trait Metric: Send + Sync {
    fn id(&self) -> &str;
    fn description(&self) -> &str;
    fn direction(&self) -> Direction;
    fn cost(&self) -> Cost {
        Cost::Static
    }
    /// Dynamic metrics usually measure the change itself (e.g. mutants in the
    /// diff), so they are computed once, on the head, not on the base.
    fn head_only(&self) -> bool {
        self.cost() == Cost::Dynamic
    }
    fn compute(&self, snap: &Snapshot, ctx: &MetricCtx) -> anyhow::Result<MetricValue>;
}

pub fn builtin() -> Vec<Box<dyn Metric>> {
    vec![
        Box::new(call_depth::CallGraphDepth),
        Box::new(module_depth::ModuleDepth),
        Box::new(erosion::StructuralErosion),
    ]
}

pub fn registry(config: &Config) -> Vec<Box<dyn Metric>> {
    let mut all = builtin();
    for (id, def) in &config.metrics {
        all.push(Box::new(external::External::new(id.clone(), def.clone())));
    }
    all
}

/// Picks metrics: the ones named, or else every static metric plus dynamic
/// ones enabled in config.
pub fn select<'a>(
    all: &'a [Box<dyn Metric>],
    wanted: &[String],
    config: &Config,
) -> anyhow::Result<Vec<&'a dyn Metric>> {
    if wanted.is_empty() {
        return Ok(all
            .iter()
            .filter(|m| m.cost() == Cost::Static || config.metrics.get(m.id()).is_some_and(|d| d.enabled))
            .map(|m| m.as_ref())
            .collect());
    }
    let mut out = Vec::new();
    for w in wanted {
        let m = all
            .iter()
            .find(|m| m.id() == w)
            .ok_or_else(|| anyhow::anyhow!("unknown metric `{w}`; run `codemeter metrics` to list them"))?;
        out.push(m.as_ref());
    }
    Ok(out)
}

pub fn round(x: f64) -> f64 {
    (x * 10_000.0).round() / 10_000.0
}

pub fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    // Nearest-rank, deterministic.
    let rank = ((p / 100.0) * sorted.len() as f64).ceil().max(1.0) as usize;
    sorted[rank.min(sorted.len()) - 1]
}
