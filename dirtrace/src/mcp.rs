//! MCP tools served by `dirtrace serve` (JSON-RPC 2.0 over streamable HTTP).
//! Our own tools read the live recording: token use, tool calls and file
//! changes. The codemeter tools (structural code metrics) are passed through,
//! with paths resolved against the recorded folder.

use crate::activity::{self, Window};
use crate::store::{now_ms, Event, Kind, Store};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const CODEMETER_TOOLS: &[&str] = &["compare", "measure", "function_info", "list_metrics"];

pub struct Ctx {
    pub store_dir: PathBuf,
    pub root: PathBuf,
    /// Serialises `mark` appends from concurrent requests.
    pub write: Mutex<()>,
}

pub fn handle(msg: &Value, ctx: &Ctx) -> Option<Value> {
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
                "serverInfo": {"name": "dirtrace", "version": env!("CARGO_PKG_VERSION")},
                "instructions": format!(
                    "Live recording of {}: every file change, every coding-agent model request with its token counts, \
                     and every tool call with an estimate of the tokens its result added. `activity` gives totals and the \
                     costliest files and tools; `timeline` lists recent events; `file_history` shows one file's reads and \
                     changes. `compare` and `measure` are structural code metrics (codemeter); paths are relative to the \
                     recorded folder, so in a folder of repositories pass the repository, e.g. path=\"myrepo\".",
                    ctx.root.display()
                ),
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": tools()})),
        "tools/call" => Ok(call(params["name"].as_str().unwrap_or(""), &params["arguments"], ctx)),
        _ => Err(json!({"code": -32601, "message": format!("method not found: {method}")})),
    };
    Some(match result {
        Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
        Err(e) => json!({"jsonrpc": "2.0", "id": id, "error": e}),
    })
}

pub fn tools() -> Value {
    let since = json!({"type": "string", "description": "Only events in this recent span: \"30m\", \"2h\", \"90s\", \"1d\". Default: the whole recording."});
    let path = json!({"type": "string", "description": "Only events whose path contains this text."});
    let session = json!({"type": "string", "description": "Only this agent session id (see `activity`)."});
    let ro = json!({"readOnlyHint": true});
    let mut list = vec![
        json!({
            "name": "activity",
            "title": "Token use and file activity",
            "description": "Totals for the recording or a recent span: tokens per agent session (context sent, cache reads/writes, output), \
                            tool calls by tool with the estimated tokens their results added, the files that cost the most to read \
                            or changed most, file change counts and markers.",
            "inputSchema": {"type": "object", "properties": {
                "since": since, "path": path, "session": session,
                "top": {"type": "integer", "minimum": 1, "description": "How many files to list. Default 15."}
            }},
            "annotations": ro
        }),
        json!({
            "name": "timeline",
            "title": "Recent events",
            "description": "Events in order, newest last: file changes (create/modify/delete/rename with lines +/-), agent model requests \
                            with token counts, tool calls with estimated result tokens, and markers.",
            "inputSchema": {"type": "object", "properties": {
                "since": since, "path": path, "session": session,
                "kinds": {"type": "array", "items": {"type": "string", "enum": ["create", "modify", "delete", "rename", "init", "mark", "request", "tool", "session_start", "session_end"]},
                          "description": "Only these kinds. Default: all but init."},
                "after_seq": {"type": "integer", "description": "Only events after this sequence number."},
                "limit": {"type": "integer", "minimum": 1, "description": "Most recent N. Default 50."}
            }},
            "annotations": ro
        }),
        json!({
            "name": "file_history",
            "title": "One file's reads and changes",
            "description": "Every read, tool call and recorded change for paths containing `path`, with token estimates and line counts.",
            "inputSchema": {"type": "object", "required": ["path"], "properties": {
                "path": {"type": "string", "description": "Path or part of one, relative to the recorded folder."},
                "limit": {"type": "integer", "minimum": 1, "description": "Most recent N events. Default 100."}
            }},
            "annotations": ro
        }),
        json!({
            "name": "change",
            "title": "Show one change",
            "description": "One event by sequence number, with the unified diff for file changes.",
            "inputSchema": {"type": "object", "required": ["seq"], "properties": {"seq": {"type": "integer", "minimum": 0}}},
            "annotations": ro
        }),
        json!({
            "name": "mark",
            "title": "Add a marker",
            "description": "Put a labelled marker on the timeline, e.g. \"start: refactor parser\" or \"tests pass\".",
            "inputSchema": {"type": "object", "required": ["text"], "properties": {"text": {"type": "string"}}},
            "annotations": {"readOnlyHint": false, "idempotentHint": false}
        }),
    ];
    for mut t in codemeter::mcp::tools().as_array().cloned().unwrap_or_default() {
        if let Some(p) = t.pointer_mut("/inputSchema/properties/path/description") {
            *p = json!("Folder to scan, relative to the recorded folder (e.g. a repository name). Default: the recorded folder.");
        }
        list.push(t);
    }
    Value::Array(list)
}

fn window(args: &Value) -> Result<Window, String> {
    let since = match args["since"].as_str() {
        Some(s) => Some(now_ms().saturating_sub(activity::parse_ago(s).ok_or(format!("bad `since`: {s}"))?)),
        None => None,
    };
    Ok(Window {
        since,
        path: args["path"].as_str().filter(|s| !s.is_empty()).map(str::to_string),
        session: args["session"].as_str().filter(|s| !s.is_empty()).map(str::to_string),
    })
}

fn events(ctx: &Ctx) -> Result<Vec<Event>, String> {
    Store::open(&ctx.store_dir).and_then(|s| s.read_events()).map_err(|e| format!("{e:#}"))
}

pub fn call(name: &str, args: &Value, ctx: &Ctx) -> Value {
    if CODEMETER_TOOLS.contains(&name) {
        let mut a = if args.is_object() { args.clone() } else { json!({}) };
        let rel = a["path"].as_str().unwrap_or(".").to_string();
        let abs = resolve(&ctx.root, &rel);
        a["path"] = json!(abs.to_string_lossy());
        return codemeter::mcp::call_tool(name, &a);
    }
    let res: Result<Value, String> = (|| match name {
        "activity" => {
            let ev = events(ctx)?;
            let top = args["top"].as_u64().unwrap_or(15) as usize;
            Ok(activity::summary(&ev, &window(args)?, top))
        }
        "timeline" => {
            let ev = events(ctx)?;
            let mut kinds: Vec<String> = args["kinds"]
                .as_array()
                .map(|a| a.iter().filter_map(|k| k.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            if kinds.is_empty() {
                kinds = ["create", "modify", "delete", "rename", "mark", "request", "tool", "session_start", "session_end"]
                    .map(String::from)
                    .to_vec();
            }
            let after = args["after_seq"].as_u64().map(|n| n as usize);
            let limit = args["limit"].as_u64().unwrap_or(50) as usize;
            Ok(json!({"events": activity::timeline(&ev, &window(args)?, &kinds, after, limit)}))
        }
        "file_history" => {
            let p = args["path"].as_str().filter(|s| !s.is_empty()).ok_or("`path` is required")?;
            let ev = events(ctx)?;
            let w = Window { path: Some(p.to_string()), ..Default::default() };
            let kinds: Vec<String> = ["init", "create", "modify", "delete", "rename", "tool"].map(String::from).to_vec();
            let limit = args["limit"].as_u64().unwrap_or(100) as usize;
            let s = activity::summary(&ev, &w, 20);
            Ok(json!({"files": s["files"], "events": activity::timeline(&ev, &w, &kinds, None, limit)}))
        }
        "change" => {
            let seq = args["seq"].as_u64().ok_or("`seq` is required")? as usize;
            let store = Store::open(&ctx.store_dir).map_err(|e| e.to_string())?;
            let ev = store.read_events().map_err(|e| e.to_string())?;
            let e = ev.get(seq).ok_or(format!("no event #{seq} (last is #{})", ev.len().saturating_sub(1)))?;
            let mut v = activity::timeline(&ev[seq..=seq], &Window::default(), &[], None, 1).pop().unwrap_or(Value::Null);
            v["seq"] = seq.into();
            v["t_ms"] = e.at.saturating_sub(ev[0].at).into();
            if matches!(e.kind, Kind::Create | Kind::Modify | Kind::Delete | Kind::Rename | Kind::Init) {
                let mut d = crate::view::diff_for(&store, e, false).map_err(|e| e.to_string())?;
                if d.len() > 20_000 {
                    let cut = (0..=20_000).rev().find(|&i| d.is_char_boundary(i)).unwrap_or(0);
                    d.truncate(cut);
                    d.push_str("\n… (diff cut at 20,000 bytes)");
                }
                v["diff"] = d.into();
            }
            Ok(v)
        }
        "mark" => {
            let text = args["text"].as_str().filter(|s| !s.is_empty()).ok_or("`text` is required")?;
            let _g = ctx.write.lock().unwrap();
            let mut store = Store::open(&ctx.store_dir).map_err(|e| e.to_string())?;
            let mut ev = Event::new(Kind::Mark);
            ev.note = Some(text.to_string());
            store.append(&ev).map_err(|e| e.to_string())?;
            Ok(json!({"marked": text, "at": ev.at}))
        }
        _ => Err(format!("unknown tool `{name}`")),
    })();
    match res {
        Ok(v) => json!({
            "content": [{"type": "text", "text": serde_json::to_string(&v).unwrap_or_default()}],
            "structuredContent": v,
            "isError": false,
        }),
        Err(e) => json!({"content": [{"type": "text", "text": e}], "isError": true}),
    }
}

/// A tool's path argument, relative to the recorded folder unless absolute.
fn resolve(root: &Path, rel: &str) -> PathBuf {
    let p = Path::new(rel);
    if p.is_absolute() { p.to_path_buf() } else { root.join(p) }
}
