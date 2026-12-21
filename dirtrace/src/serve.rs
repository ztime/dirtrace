//! `dirtrace serve`: one process that records a folder, imports agent token
//! usage, and serves MCP tools and a live web overview over HTTP on localhost.

use crate::{activity, agents, html, mcp, record, store};
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tiny_http::{Header, Method, Request, Response, Server};

const DASHBOARD: &str = include_str!("dashboard.html");

pub struct Options {
    pub record: record::Options,
    pub addr: String,
    pub agents: bool,
    pub poll: Duration,
}

pub fn run(opts: Options) -> Result<()> {
    let root = opts
        .record
        .root
        .canonicalize()
        .with_context(|| format!("cannot open {}", opts.record.root.display()))?;
    // Create the store up front so the importer and the web side can open it.
    let (st, _) = store::Store::open_or_create(&opts.record.store, &root)?;
    let store_dir = st.dir.clone();
    let since = st.meta()?.created;
    drop(st);

    let server = Server::http(&opts.addr).map_err(|e| anyhow::anyhow!("cannot listen on {}: {e}", opts.addr))?;
    let url = format!("http://{}", server.server_addr());
    let stop = Arc::new(AtomicBool::new(false));
    {
        let stop = stop.clone();
        ctrlc::set_handler(move || stop.store(true, Ordering::SeqCst))?;
    }
    eprintln!("dirtrace serving {}", root.display());
    eprintln!("  store   {}", store_dir.display());
    eprintln!("  web     {url}/");
    eprintln!("  mcp     {url}/mcp");
    eprintln!("  Claude Code:  claude mcp add --transport http dirtrace {url}/mcp");
    eprintln!("  opencode:     \"mcp\": {{\"dirtrace\": {{\"type\": \"remote\", \"url\": \"{url}/mcp\"}}}}");
    eprintln!("Ctrl-C to stop.");

    let quiet = opts.record.quiet;
    let mut threads = Vec::new();
    {
        let stop = stop.clone();
        let mut ro = opts.record;
        ro.store = store_dir.clone();
        threads.push(std::thread::spawn(move || {
            if let Err(e) = record::run_until(ro, stop.clone()) {
                eprintln!("dirtrace: recorder stopped: {e:#}");
                stop.store(true, Ordering::SeqCst);
            }
        }));
    }
    if opts.agents {
        let stop = stop.clone();
        let scope = agents::Scope { root: root.clone(), since };
        let dir = store_dir.clone();
        let poll = opts.poll;
        threads.push(std::thread::spawn(move || {
            if let Err(e) = agents::run(dir, scope, poll, stop, quiet) {
                eprintln!("dirtrace: agent import stopped: {e:#}");
            }
        }));
    }

    let ctx = Arc::new(mcp::Ctx { store_dir, root, write: Mutex::new(()) });
    while !stop.load(Ordering::SeqCst) {
        match server.recv_timeout(Duration::from_millis(200)) {
            Ok(Some(req)) => {
                let ctx = ctx.clone();
                std::thread::spawn(move || handle(req, &ctx));
            }
            Ok(None) => {}
            Err(e) => {
                eprintln!("dirtrace: http: {e}");
                break;
            }
        }
    }
    stop.store(true, Ordering::SeqCst);
    for t in threads {
        let _ = t.join();
    }
    Ok(())
}

fn header(k: &str, v: &str) -> Header {
    Header::from_bytes(k.as_bytes(), v.as_bytes()).expect("header")
}

fn respond(req: Request, code: u16, ctype: &str, body: impl Into<Vec<u8>>) {
    let r = Response::from_data(body.into()).with_status_code(code).with_header(header("Content-Type", ctype));
    let _ = req.respond(r);
}

fn json_resp(req: Request, code: u16, v: &Value) {
    respond(req, code, "application/json", serde_json::to_vec(v).unwrap_or_default());
}

/// Only pages served from this machine may call us (blocks DNS rebinding).
fn origin_ok(req: &Request) -> bool {
    let Some(o) = req.headers().iter().find(|h| h.field.equiv("Origin")) else { return true };
    let o = o.value.as_str();
    let host = o.split("://").nth(1).unwrap_or("").split(['/', ':']).next().unwrap_or("");
    o == "null" || matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

fn query(url: &str) -> HashMap<String, String> {
    let q = url.split_once('?').map(|x| x.1).unwrap_or("");
    q.split('&')
        .filter_map(|kv| kv.split_once('=').or(Some((kv, ""))))
        .filter(|(k, _)| !k.is_empty())
        .map(|(k, v)| (k.to_string(), decode(v)))
        .collect()
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                match u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or(""), 16) {
                    Ok(v) => {
                        out.push(v);
                        i += 2;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn handle(mut req: Request, ctx: &mcp::Ctx) {
    if !origin_ok(&req) {
        return respond(req, 403, "text/plain", "forbidden origin");
    }
    let url = req.url().to_string();
    let path = url.split('?').next().unwrap_or("/").to_string();
    let q = query(&url);
    match (req.method().clone(), path.as_str()) {
        (Method::Post, "/mcp") => {
            let mut body = String::new();
            if req.as_reader().read_to_string(&mut body).is_err() {
                return respond(req, 400, "text/plain", "bad body");
            }
            let msg: Value = match serde_json::from_str(&body) {
                Ok(v) => v,
                Err(e) => {
                    let err = json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": e.to_string()}});
                    return json_resp(req, 400, &err);
                }
            };
            let replies: Vec<Value> = match &msg {
                Value::Array(batch) => batch.iter().filter_map(|m| mcp::handle(m, ctx)).collect(),
                m => mcp::handle(m, ctx).into_iter().collect(),
            };
            if replies.is_empty() {
                return respond(req, 202, "text/plain", "");
            }
            let out = if msg.is_array() { Value::Array(replies) } else { replies.into_iter().next().unwrap() };
            json_resp(req, 200, &out)
        }
        (Method::Get, "/mcp") | (Method::Delete, "/mcp") => respond(req, 405, "text/plain", "use POST"),
        (Method::Get, "/") => respond(req, 200, "text/html; charset=utf-8", DASHBOARD),
        (Method::Get, "/replay") => match store::Store::open(&ctx.store_dir).and_then(|s| html::render(&s, 1024 * 1024, true)) {
            Ok(h) => respond(req, 200, "text/html; charset=utf-8", h),
            Err(e) => respond(req, 500, "text/plain", format!("{e:#}")),
        },
        (Method::Get, "/api/summary") => {
            let args = json!({"since": q.get("since"), "path": q.get("path"), "session": q.get("session"),
                              "top": q.get("top").and_then(|t| t.parse::<u64>().ok()).unwrap_or(25)});
            let v = mcp::call("activity", &args, ctx);
            let mut s = v["structuredContent"].clone();
            if !s.is_null() {
                s["root"] = json!(ctx.root.display().to_string());
            }
            json_resp(req, if s.is_null() { 400 } else { 200 }, &if s.is_null() { v } else { s })
        }
        (Method::Get, "/api/events") => {
            let ev = match store::Store::open(&ctx.store_dir).and_then(|s| s.read_events()) {
                Ok(e) => e,
                Err(e) => return json_resp(req, 500, &json!({"error": format!("{e:#}")})),
            };
            let after = q.get("after").and_then(|a| a.parse::<usize>().ok());
            let limit = q.get("limit").and_then(|a| a.parse::<usize>().ok()).unwrap_or(5000);
            let kinds: Vec<String> = q
                .get("kinds")
                .map(|k| k.split(',').map(str::to_string).collect())
                .unwrap_or_else(|| ["create", "modify", "delete", "rename", "mark", "request", "tool", "session_start", "session_end"].map(String::from).to_vec());
            let list = activity::timeline(&ev, &activity::Window::default(), &kinds, after, limit);
            json_resp(req, 200, &json!({"events": list, "last_seq": ev.len().saturating_sub(1), "start": ev.first().map(|e| e.at)}))
        }
        (Method::Get, p) if p.starts_with("/api/change/") => {
            let seq = p.trim_start_matches("/api/change/").parse::<u64>().unwrap_or(u64::MAX);
            let v = mcp::call("change", &json!({"seq": seq}), ctx);
            json_resp(req, 200, &v["structuredContent"])
        }
        _ => respond(req, 404, "text/plain", "not found"),
    }
}
