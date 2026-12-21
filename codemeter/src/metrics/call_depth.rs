//! Call graph depth: the longest chain of local calls starting from any
//! function, in frames. Entry points are functions no local code calls.
//! A recursive cycle counts as one frame and is reported separately.

use super::{percentile, round, Direction, Metric, MetricCtx, MetricValue};
use crate::snapshot::Snapshot;
use serde_json::json;

pub struct CallGraphDepth;

impl Metric for CallGraphDepth {
    fn id(&self) -> &str {
        "call_graph_depth"
    }
    fn description(&self) -> &str {
        "Longest chain of calls between functions in this codebase, in frames (a function that calls nothing local = 1). Calls are matched by name. Lower is better."
    }
    fn direction(&self) -> Direction {
        Direction::LowerIsBetter
    }
    fn compute(&self, snap: &Snapshot, ctx: &MetricCtx) -> anyhow::Result<MetricValue> {
        let g = &snap.graph;
        let n = g.depth.len();
        if n == 0 {
            return Ok(MetricValue { value: None, summary: "no functions found".into(), details: json!({}) });
        }
        // Entry points: one function per call-graph component that nothing
        // outside the component calls (a recursive pair is one entry).
        let mut called_from_outside = vec![false; g.comp_size.len()];
        for v in 0..n {
            if g.callers[v].iter().any(|&c| g.comp[c] != g.comp[v]) {
                called_from_outside[g.comp[v]] = true;
            }
        }
        let mut seen = vec![false; g.comp_size.len()];
        let entries: Vec<usize> = (0..n)
            .filter(|&v| {
                let c = g.comp[v];
                let first = !seen[c];
                seen[c] = true;
                first && !called_from_outside[c]
            })
            .collect();
        let mut entry_depths: Vec<f64> = entries.iter().map(|&v| g.depth[v] as f64).collect();
        entry_depths.sort_by(f64::total_cmp);
        let max = g.depth.iter().copied().max().unwrap_or(0);
        let mut ranked = entries.clone();
        ranked.sort_by(|&a, &b| g.depth[b].cmp(&g.depth[a]).then(g.names[a].cmp(&g.names[b])));
        let deepest: Vec<_> = ranked
            .iter()
            .take(ctx.top.min(5))
            .filter(|&&v| g.depth[v] > 1)
            .map(|&v| json!({"depth": g.depth[v], "chain": g.chain_from(v)}))
            .collect();
        let mean = entry_depths.iter().sum::<f64>() / entry_depths.len().max(1) as f64;
        Ok(MetricValue {
            value: Some(max as f64),
            summary: format!(
                "deepest call chain is {max} frames; p95 over {} entry points is {}; {} recursive cycles",
                entries.len(),
                percentile(&entry_depths, 95.0),
                g.cycle_count()
            ),
            details: json!({
                "max": max,
                "p95_entry": percentile(&entry_depths, 95.0),
                "mean_entry": round(mean),
                "entry_points": entries.len(),
                "cycles": g.cycle_count(),
                "cross_module_calls": g.cross_module_edges(),
                "resolved_calls": g.resolved_calls,
                "ambiguous_calls": g.ambiguous_calls,
                "deepest": deepest,
            }),
        })
    }
}
