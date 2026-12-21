//! Structural erosion (SlopCodeBench, Orlanski et al., arXiv 2603.24755):
//! mass(f) = CC(f) * sqrt(SLOC(f));
//! erosion = mass of functions with CC > 10 / mass of all functions.
//! Shows how much of the complexity sits in a few god-functions.
//! Agents averaged 0.68 in the paper, well-kept human repos 0.31.

use super::{round, Direction, Metric, MetricCtx, MetricValue};
use crate::snapshot::Snapshot;
use serde_json::json;

pub const CC_THRESHOLD: i64 = 10;

pub fn mass(cc: i64, sloc: usize) -> f64 {
    cc as f64 * (sloc as f64).sqrt()
}

pub struct StructuralErosion;

impl Metric for StructuralErosion {
    fn id(&self) -> &str {
        "structural_erosion"
    }
    fn description(&self) -> &str {
        "Share of complexity mass (CC*sqrt(SLOC)) in functions with CC > 10. 0 = complexity spread out, 1 = all in god-functions. Lower is better."
    }
    fn direction(&self) -> Direction {
        Direction::LowerIsBetter
    }
    fn compute(&self, snap: &Snapshot, ctx: &MetricCtx) -> anyhow::Result<MetricValue> {
        let mut total = 0.0;
        let mut eroded = 0.0;
        let mut high: Vec<(f64, &crate::facts::Function)> = Vec::new();
        for f in snap.functions() {
            let m = mass(f.cc, f.sloc);
            total += m;
            if f.cc > CC_THRESHOLD {
                eroded += m;
                high.push((m, f));
            }
        }
        high.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.file.cmp(&b.1.file)).then(a.1.start_line.cmp(&b.1.start_line)));
        let value = if total > 0.0 { Some(round(eroded / total)) } else { None };
        let worst: Vec<_> = high
            .iter()
            .take(ctx.top)
            .map(|(m, f)| json!({"function": format!("{}:{}", f.file, f.qualname), "line": f.start_line, "cc": f.cc, "sloc": f.sloc, "mass": round(*m)}))
            .collect();
        Ok(MetricValue {
            value,
            summary: format!(
                "{} of {} functions have CC > {CC_THRESHOLD}; they hold {:.0}% of complexity mass",
                high.len(),
                snap.function_count(),
                value.unwrap_or(0.0) * 100.0
            ),
            details: json!({
                "high_cc_functions": high.len(),
                "functions": snap.function_count(),
                "total_mass": round(total),
                "eroded_mass": round(eroded),
                "worst": worst,
            }),
        })
    }
}
