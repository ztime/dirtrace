//! `codemeter.toml` at the scanned root. Every section is optional.
//!
//! ```toml
//! [scan]
//! module_by = "dir"        # or "file"
//! include_tests = false
//! exclude = ["generated/"]
//!
//! [gates]
//! ratchet = true           # any static metric getting worse fails `check`
//! [gates.metrics.structural_erosion]
//! max = 0.5
//! max_increase = 0.02
//! [gates.metrics.call_graph_depth]
//! max = 8
//! [gates.functions]        # applies to added and modified functions
//! max_cc = 10
//! max_sloc = 80
//!
//! [metrics.surviving_mutants]   # an external metric
//! preset = "cargo-mutants"
//! enabled = false               # true = run on every measure/compare
//! ```

use crate::snapshot::ScanOptions;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub scan: ScanOptions,
    pub gates: Gates,
    pub metrics: BTreeMap<String, ExternalDef>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Gates {
    pub ratchet: bool,
    /// Tolerance before a change counts as a regression under the ratchet.
    pub epsilon: f64,
    pub metrics: BTreeMap<String, MetricGate>,
    pub functions: FunctionGate,
}

impl Default for Gates {
    fn default() -> Self {
        Gates { ratchet: true, epsilon: 1e-4, metrics: BTreeMap::new(), functions: FunctionGate::default() }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MetricGate {
    pub max: Option<f64>,
    pub min: Option<f64>,
    pub max_increase: Option<f64>,
    pub max_decrease: Option<f64>,
    /// Exempt this metric from the ratchet.
    pub no_ratchet: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FunctionGate {
    pub max_cc: Option<i64>,
    pub max_sloc: Option<usize>,
    pub max_depth: Option<usize>,
}

impl Default for FunctionGate {
    fn default() -> Self {
        // Matches the erosion threshold: a new or edited function should not
        // join the god-function set.
        FunctionGate { max_cc: Some(10), max_sloc: None, max_depth: None }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExternalDef {
    /// Built-in recipe, e.g. "cargo-mutants". Either this or `command`.
    pub preset: Option<String>,
    /// Shell command. Placeholders: {root}, {diff} (unified diff vs base, or
    /// empty), {out} (an empty temp dir). It must print either a number or a
    /// JSON object {"value": n, "summary": "...", "details": {...}} as the
    /// last line of stdout.
    pub command: Option<String>,
    pub description: Option<String>,
    pub higher_is_better: bool,
    pub enabled: bool,
    pub timeout_secs: Option<u64>,
}

pub fn load(root: &Path, explicit: Option<&Path>) -> anyhow::Result<Config> {
    let path = match explicit {
        Some(p) => p.to_path_buf(),
        None => root.join("codemeter.toml"),
    };
    if !path.exists() {
        if explicit.is_some() {
            anyhow::bail!("config file {} not found", path.display());
        }
        return Ok(Config::default());
    }
    let text = std::fs::read_to_string(&path)?;
    toml::from_str(&text).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))
}
