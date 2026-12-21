//! Minimal MCP server (JSON-RPC 2.0, one message per line on stdio).
//! Hand-written instead of an SDK: four tools, no async, no extra deps.

use crate::metrics::{self, erosion::mass, round, Cost};
use crate::report::{self, CompareRequest, Request};
use crate::snapshot;
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

const VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

pub fn serve() -> anyhow::Result<()> {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => handle(&msg),
            Err(e) => Some(json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": e.to_string()}})),
        };
        if let Some(r) = reply {
            writeln!(stdout, "{}", serde_json::to_string(&r)?)?;
            stdout.flush()?;
        }
    }
    Ok(())
}

fn handle(msg: &Value) -> Option<Value> {
    let id = msg.get("id")?.clone(); // notifications get no reply
    let method = msg["method"].as_str().unwrap_or("");
    let params = &msg["params"];
    let result = match method {
        "initialize" => {
            let asked = params["protocolVersion"].as_str().unwrap_or("");
            let version = if VERSIONS.contains(&asked) { asked } else { VERSIONS[0] };
            Ok(json!({
                "protocolVersion": version,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "codemeter", "version": env!("CARGO_PKG_VERSION")},
                "instructions": "Structural code metrics. Call `compare` with base=\"main\" after editing to see whether your change made the code worse (exit gates included). Use the numbers to choose between candidate changes or to find what to simplify; do not game them.",
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": tools()})),
        "tools/call" => Ok(call_tool(params["name"].as_str().unwrap_or(""), &params["arguments"])),
        _ => Err(json!({"code": -32601, "message": format!("method not found: {method}")})),
    };
    Some(match result {
        Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
        Err(e) => json!({"jsonrpc": "2.0", "id": id, "error": e}),
    })
}

/// The tool definitions, for servers that embed these tools.
pub fn tools() -> Value {
    let path = json!({"type": "string", "description": "Folder to scan, absolute or relative to the server's working directory. Default \".\"."});
    let metrics = json!({"type": "array", "items": {"type": "string"}, "description": "Metric ids. Default: all static metrics. See list_metrics."});
    let top = json!({"type": "integer", "minimum": 0, "description": "How many worst items to list per section. Default 5."});
    json!([
        {
            "name": "compare",
            "title": "Compare a change against a base",
            "description": "Metric deltas between a git base and the working tree (or a head revision), the functions added/modified/removed with their complexity, and gate results. Use after editing code to check that the change did not make structure worse.",
            "inputSchema": {"type": "object", "properties": {
                "path": path, "metrics": metrics, "top": top,
                "base": {"type": "string", "description": "Base git revision. Default \"main\"."},
                "head": {"type": "string", "description": "Head git revision. Default: working tree with uncommitted edits."}
            }},
            "annotations": {"readOnlyHint": true, "idempotentHint": true}
        },
        {
            "name": "measure",
            "title": "Measure a folder",
            "description": "Current metric values for a folder: call graph depth, module depth, structural erosion, plus any metrics configured in codemeter.toml.",
            "inputSchema": {"type": "object", "properties": {"path": path, "metrics": metrics, "top": top}},
            "annotations": {"readOnlyHint": true, "idempotentHint": true}
        },
        {
            "name": "function_info",
            "title": "Inspect functions",
            "description": "Complexity, size, call depth, deepest call chain, callers and callees for functions whose qualified name contains `name`.",
            "inputSchema": {"type": "object", "required": ["name"], "properties": {
                "path": path,
                "name": {"type": "string", "description": "Substring of a qualified name such as `Parser::parse` or `Client.send`."},
                "limit": {"type": "integer", "minimum": 1, "description": "Max functions to return. Default 10."}
            }},
            "annotations": {"readOnlyHint": true, "idempotentHint": true}
        },
        {
            "name": "list_metrics",
            "title": "List metrics",
            "description": "The metrics this server can compute, with direction and cost.",
            "inputSchema": {"type": "object", "properties": {"path": path}},
            "annotations": {"readOnlyHint": true, "idempotentHint": true}
        }
    ])
}

/// Run one tool and wrap the result as an MCP `tools/call` result.
pub fn call_tool(name: &str, args: &Value) -> Value {
    let res = match name {
        "measure" => report::measure(&req(args)),
        "compare" => report::compare(&CompareRequest {
            req: req(args),
            base: args["base"].as_str().unwrap_or("main").to_string(),
            head: args["head"].as_str().map(str::to_string),
        })
        .map(|r| r.report),
        "function_info" => function_info(
            &path_arg(args),
            args["name"].as_str().unwrap_or(""),
            args["limit"].as_u64().unwrap_or(10) as usize,
        ),
        "list_metrics" => list_metrics(&path_arg(args)),
        _ => Err(anyhow::anyhow!("unknown tool `{name}`")),
    };
    match res {
        Ok(v) => json!({
            "content": [{"type": "text", "text": serde_json::to_string(&v).unwrap_or_default()}],
            "structuredContent": v,
            "isError": false,
        }),
        Err(e) => json!({"content": [{"type": "text", "text": format!("{e:#}")}], "isError": true}),
    }
}

fn path_arg(args: &Value) -> PathBuf {
    PathBuf::from(args["path"].as_str().unwrap_or("."))
}

fn req(args: &Value) -> Request {
    Request {
        root: path_arg(args),
        metrics: args["metrics"]
            .as_array()
            .map(|a| a.iter().filter_map(|m| m.as_str().map(str::to_string)).collect())
            .unwrap_or_default(),
        top: args["top"].as_u64().unwrap_or(5) as usize,
        config_path: None,
    }
}

pub fn list_metrics(root: &Path) -> anyhow::Result<Value> {
    let config = crate::config::load(root, None)?;
    let all = metrics::registry(&config);
    let default_ids: Vec<String> =
        metrics::select(&all, &[], &config)?.iter().map(|m| m.id().to_string()).collect();
    let list: Vec<Value> = all
        .iter()
        .map(|m| {
            json!({
                "id": m.id(),
                "description": m.description(),
                "direction": m.direction(),
                "cost": if m.cost() == Cost::Static { "static" } else { "dynamic" },
                "enabled_by_default": default_ids.iter().any(|d| d == m.id()),
            })
        })
        .collect();
    Ok(json!({"metrics": list}))
}

pub fn function_info(root: &Path, name: &str, limit: usize) -> anyhow::Result<Value> {
    if name.is_empty() {
        anyhow::bail!("`name` is required");
    }
    let config = crate::config::load(root, None)?;
    let snap = snapshot::scan_big_stack(root.to_path_buf(), "worktree".into(), config.scan.clone())?;
    let g = &snap.graph;
    let mut out = Vec::new();
    let mut total = 0;
    for (i, f) in snap.functions().enumerate() {
        if !f.qualname.contains(name) {
            continue;
        }
        total += 1;
        if out.len() >= limit {
            continue;
        }
        let names = |set: &std::collections::BTreeSet<usize>| set.iter().map(|&j| g.names[j].clone()).collect::<Vec<_>>();
        out.push(json!({
            "function": g.names[i],
            "lines": [f.start_line, f.end_line],
            "cc": f.cc,
            "sloc": f.sloc,
            "mass": round(mass(f.cc, f.sloc)),
            "params": f.params,
            "public": f.public,
            "call_depth": g.depth[i],
            "in_cycle": g.comp_size[g.comp[i]] > 1 || g.edges[i].contains(&i),
            "deepest_chain": g.chain_from(i),
            "callers": names(&g.callers[i]),
            "callees": names(&g.edges[i]),
        }));
    }
    Ok(json!({"matches": total, "functions": out}))
}
