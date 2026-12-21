//! Module depth, after Ousterhout (A Philosophy of Software Design):
//! implementation size / interface size. A deep module hides a lot behind a
//! small interface; a shallow one exposes nearly as much as it implements.
//!
//! implementation = code lines (SLOC) in the module
//! interface      = for each public function: 1 + its parameter count,
//!                  plus 1 for each public type
//! Public means: `pub` (Rust), exported (JS/TS), capitalised (Go),
//! `public` (Java), no leading underscore (Python).
//!
//! The headline is the ratio of sums over modules that have an interface, so
//! big modules weigh more. Modules with no interface (binaries, scripts) are
//! listed but left out of the headline.

use super::{round, Direction, Metric, MetricCtx, MetricValue};
use crate::snapshot::Snapshot;
use serde::Serialize;
use serde_json::json;
use std::collections::BTreeMap;

#[derive(Default, Clone, Serialize)]
pub struct ModuleStats {
    pub module: String,
    pub sloc: usize,
    pub public_functions: usize,
    pub public_types: usize,
    pub interface: usize,
    pub depth: Option<f64>,
}

pub fn per_module(snap: &Snapshot) -> BTreeMap<String, ModuleStats> {
    let mut out: BTreeMap<String, ModuleStats> = BTreeMap::new();
    for file in &snap.files {
        let m = out.entry(file.module.clone()).or_insert_with(|| ModuleStats { module: file.module.clone(), ..Default::default() });
        m.sloc += file.sloc;
        m.public_types += file.public_types;
        m.interface += file.public_types;
        for f in file.functions.iter().filter(|f| f.public) {
            m.public_functions += 1;
            m.interface += 1 + f.params;
        }
    }
    for m in out.values_mut() {
        m.depth = (m.interface > 0).then(|| round(m.sloc as f64 / m.interface as f64));
    }
    out
}

pub struct ModuleDepth;

impl Metric for ModuleDepth {
    fn id(&self) -> &str {
        "module_depth"
    }
    fn description(&self) -> &str {
        "Implementation size / interface size (SLOC per unit of public surface: 1 per public function plus its parameters, 1 per public type). Higher is better."
    }
    fn direction(&self) -> Direction {
        Direction::HigherIsBetter
    }
    fn compute(&self, snap: &Snapshot, ctx: &MetricCtx) -> anyhow::Result<MetricValue> {
        let mods = per_module(snap);
        let with_iface: Vec<&ModuleStats> = mods.values().filter(|m| m.interface > 0).collect();
        let sloc: usize = with_iface.iter().map(|m| m.sloc).sum();
        let iface: usize = with_iface.iter().map(|m| m.interface).sum();
        let value = (iface > 0).then(|| round(sloc as f64 / iface as f64));
        let mut shallow = with_iface.clone();
        shallow.sort_by(|a, b| a.depth.unwrap_or(0.0).total_cmp(&b.depth.unwrap_or(0.0)).then(a.module.cmp(&b.module)));
        let shallowest: Vec<_> = shallow.iter().take(ctx.top).map(|m| json!(m)).collect();
        Ok(MetricValue {
            value,
            summary: match value {
                Some(v) => format!(
                    "{v:.1} SLOC per unit of interface across {} modules; shallowest is {} at {:.1}",
                    with_iface.len(),
                    shallow[0].module,
                    shallow[0].depth.unwrap_or(0.0)
                ),
                None => "no module exposes a public interface".into(),
            },
            details: json!({
                "modules": mods.len(),
                "modules_with_interface": with_iface.len(),
                "interface_units": iface,
                "sloc_behind_interface": sloc,
                "shallowest": shallowest,
            }),
        })
    }
}
