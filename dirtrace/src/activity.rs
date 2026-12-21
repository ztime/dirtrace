//! Summaries over a recording: token use per agent session, per tool and per
//! file, next to the file changes. Shared by the MCP tools and the web page.

use crate::store::{Event, Kind, Tokens};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Which events to look at.
#[derive(Default, Clone)]
pub struct Window {
    /// Only events at or after this Unix ms.
    pub since: Option<u64>,
    /// Only events whose path contains this text (requests are always kept).
    pub path: Option<String>,
    /// Only this agent session.
    pub session: Option<String>,
}

impl Window {
    pub fn keep(&self, ev: &Event) -> bool {
        if self.since.is_some_and(|s| ev.at < s) {
            return false;
        }
        if let Some(s) = &self.session {
            if matches!(ev.kind, Kind::Tool | Kind::Request) && ev.session.as_deref() != Some(s) {
                return false;
            }
        }
        if let Some(p) = &self.path {
            if ev.kind == Kind::Request || ev.kind == Kind::Mark {
                return true;
            }
            return ev.path.as_deref().is_some_and(|x| x.contains(p.as_str()))
                || ev.from.as_deref().is_some_and(|x| x.contains(p.as_str()));
        }
        true
    }
}

/// Tool names that read a file's content into the context.
pub fn is_read(tool: &str) -> bool {
    matches!(tool.to_ascii_lowercase().as_str(), "read" | "view" | "notebookread" | "cat" | "read_file")
}

/// Tool names that change a file.
pub fn is_edit(tool: &str) -> bool {
    matches!(
        tool.to_ascii_lowercase().as_str(),
        "edit" | "write" | "multiedit" | "notebookedit" | "patch" | "apply_patch" | "str_replace_based_edit_tool"
    )
}

fn tokens_json(t: &Tokens) -> Value {
    json!({
        "context_total": t.context(), "input": t.input, "cache_read": t.cache_read,
        "cache_write": t.cache_write, "output": t.output, "reasoning": t.reasoning,
    })
}

#[derive(Default)]
struct FileStat {
    reads: u64,
    read_tokens: u64,
    other_tool_calls: u64,
    other_tool_tokens: u64,
    edits_by_agent: u64,
    changes: u64,
    added: u64,
    removed: u64,
    last: u64,
}

#[derive(Default)]
struct ToolStat {
    calls: u64,
    result_tokens: u64,
    errors: u64,
    ms: u64,
}

#[derive(Default)]
struct SessionStat {
    agent: String,
    models: BTreeMap<String, u64>,
    requests: u64,
    tokens: Tokens,
    last_context: u64,
    peak_context: u64,
    tool_calls: u64,
    tool_result_tokens: u64,
    first: u64,
    last: u64,
}

/// The whole picture for a window: totals, sessions, tools, files.
pub fn summary(events: &[Event], w: &Window, top: usize) -> Value {
    let start = events.first().map(|e| e.at).unwrap_or(0);
    let mut total = Tokens::default();
    let mut requests = 0u64;
    let mut sessions: BTreeMap<String, SessionStat> = BTreeMap::new();
    let mut tools: BTreeMap<String, ToolStat> = BTreeMap::new();
    let mut files: BTreeMap<String, FileStat> = BTreeMap::new();
    let (mut created, mut modified, mut deleted, mut renamed, mut added, mut removed) = (0, 0, 0, 0, 0, 0);
    let mut marks = Vec::new();
    let (mut first, mut last) = (u64::MAX, 0u64);
    for (seq, ev) in events.iter().enumerate() {
        if ev.kind == Kind::Init || ev.kind == Kind::SessionStart || ev.kind == Kind::SessionEnd || !w.keep(ev) {
            continue;
        }
        first = first.min(ev.at);
        last = last.max(ev.at);
        match ev.kind {
            Kind::Request => {
                let t = ev.tokens.unwrap_or_default();
                total.add(&t);
                requests += 1;
                let s = sessions.entry(ev.session.clone().unwrap_or_default()).or_default();
                s.agent = ev.agent.clone().unwrap_or_default();
                if let Some(m) = &ev.model {
                    *s.models.entry(m.clone()).or_default() += 1;
                }
                s.requests += 1;
                s.tokens.add(&t);
                s.last_context = t.context();
                s.peak_context = s.peak_context.max(t.context());
                s.first = if s.first == 0 { ev.at } else { s.first.min(ev.at) };
                s.last = s.last.max(ev.at);
            }
            Kind::Tool => {
                let name = ev.tool.clone().unwrap_or_default();
                let rt = ev.result_tokens.unwrap_or(0);
                let t = tools.entry(name.clone()).or_default();
                t.calls += 1;
                t.result_tokens += rt;
                t.ms += ev.ms.unwrap_or(0);
                if ev.note.as_deref().is_some_and(|n| n.starts_with("error")) {
                    t.errors += 1;
                }
                let s = sessions.entry(ev.session.clone().unwrap_or_default()).or_default();
                s.agent = ev.agent.clone().unwrap_or_default();
                s.tool_calls += 1;
                s.tool_result_tokens += rt;
                if let Some(p) = &ev.path {
                    let f = files.entry(p.clone()).or_default();
                    if is_read(&name) {
                        f.reads += 1;
                        f.read_tokens += rt;
                    } else if is_edit(&name) {
                        f.edits_by_agent += 1;
                    } else {
                        f.other_tool_calls += 1;
                        f.other_tool_tokens += rt;
                    }
                    f.last = f.last.max(ev.at);
                }
            }
            Kind::Create | Kind::Modify | Kind::Delete | Kind::Rename => {
                match ev.kind {
                    Kind::Create => created += 1,
                    Kind::Modify => modified += 1,
                    Kind::Delete => deleted += 1,
                    _ => renamed += 1,
                }
                let (a, r) = (ev.added.unwrap_or(0) as u64, ev.removed.unwrap_or(0) as u64);
                added += a;
                removed += r;
                if let Some(p) = &ev.path {
                    let f = files.entry(p.clone()).or_default();
                    f.changes += 1;
                    f.added += a;
                    f.removed += r;
                    f.last = f.last.max(ev.at);
                }
            }
            Kind::Mark => marks.push(json!({"seq": seq, "t_ms": ev.at - start, "at": ev.at, "text": ev.note})),
            _ => {}
        }
    }
    let mut file_list: Vec<(String, FileStat)> = files.into_iter().collect();
    file_list.sort_by(|a, b| {
        let score = |f: &FileStat| f.read_tokens + f.other_tool_tokens + 50 * (f.changes + f.edits_by_agent);
        score(&b.1).cmp(&score(&a.1)).then(a.0.cmp(&b.0))
    });
    let n_files = file_list.len();
    let file_rows: Vec<Value> = file_list
        .into_iter()
        .take(top)
        .map(|(p, f)| {
            json!({
                "path": p, "reads": f.reads, "read_tokens_est": f.read_tokens,
                "other_tool_calls": f.other_tool_calls, "other_tool_tokens_est": f.other_tool_tokens,
                "agent_edits": f.edits_by_agent, "changes_recorded": f.changes,
                "lines_added": f.added, "lines_removed": f.removed, "last_t_ms": f.last.saturating_sub(start),
            })
        })
        .collect();
    let mut tool_rows: Vec<(String, ToolStat)> = tools.into_iter().collect();
    tool_rows.sort_by(|a, b| b.1.result_tokens.cmp(&a.1.result_tokens).then(a.0.cmp(&b.0)));
    let tool_rows: Vec<Value> = tool_rows
        .into_iter()
        .map(|(n, t)| json!({"tool": n, "calls": t.calls, "result_tokens_est": t.result_tokens, "errors": t.errors, "total_ms": t.ms}))
        .collect();
    let mut sess: Vec<(String, SessionStat)> = sessions.into_iter().collect();
    sess.sort_by(|a, b| b.1.last.cmp(&a.1.last));
    let sess_rows: Vec<Value> = sess
        .into_iter()
        .map(|(id, s)| {
            json!({
                "session": id, "agent": s.agent, "models": s.models, "requests": s.requests,
                "tokens": tokens_json(&s.tokens), "last_context": s.last_context, "peak_context": s.peak_context,
                "tool_calls": s.tool_calls, "tool_result_tokens_est": s.tool_result_tokens,
                "first_t_ms": s.first.saturating_sub(start), "last_t_ms": s.last.saturating_sub(start),
            })
        })
        .collect();
    json!({
        "window": {
            "recording_start": start,
            "from_t_ms": if first == u64::MAX { 0 } else { first - start },
            "to_t_ms": last.saturating_sub(start),
        },
        "tokens": tokens_json(&total),
        "requests": requests,
        "sessions": sess_rows,
        "tools": tool_rows,
        "file_changes": {"created": created, "modified": modified, "deleted": deleted, "renamed": renamed,
                         "lines_added": added, "lines_removed": removed},
        "files": file_rows,
        "files_total": n_files,
        "marks": marks,
        "notes": "context_total is what each request sent (uncached input + cache read + cache write), summed over requests. \
                  *_tokens_est are tool result characters / 4: what a tool call added to the context once; it is then re-sent, \
                  mostly from cache, with every later request in the session.",
    })
}

/// Events as JSON objects with `seq` and `t_ms`, newest last.
pub fn timeline(events: &[Event], w: &Window, kinds: &[String], after: Option<usize>, limit: usize) -> Vec<Value> {
    let start = events.first().map(|e| e.at).unwrap_or(0);
    let mut out: Vec<Value> = events
        .iter()
        .enumerate()
        .filter(|(i, e)| {
            after.is_none_or(|a| *i > a)
                && w.keep(e)
                && (kinds.is_empty() || kinds.iter().any(|k| *k == kind_str(e.kind)))
        })
        .map(|(i, e)| {
            let mut v = serde_json::to_value(e).unwrap_or(Value::Null);
            v["seq"] = i.into();
            v["kind"] = kind_str(e.kind).into();
            v["t_ms"] = e.at.saturating_sub(start).into();
            if let Some(t) = e.tokens {
                v["tokens"]["context_total"] = t.context().into();
            }
            v
        })
        .collect();
    if out.len() > limit {
        out.drain(..out.len() - limit);
    }
    out
}

pub fn kind_str(k: Kind) -> &'static str {
    match k {
        Kind::SessionStart => "session_start",
        Kind::SessionEnd => "session_end",
        Kind::Init => "init",
        Kind::Create => "create",
        Kind::Modify => "modify",
        Kind::Delete => "delete",
        Kind::Rename => "rename",
        Kind::Mark => "mark",
        Kind::Request => "request",
        Kind::Tool => "tool",
    }
}

/// Parse "30m", "2h", "90s", "1d" or plain minutes into milliseconds.
pub fn parse_ago(s: &str) -> Option<u64> {
    let s = s.trim();
    let (num, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(s.len()));
    let n: f64 = num.parse().ok()?;
    let mult = match unit.trim() {
        "" | "m" | "min" => 60_000.0,
        "s" => 1000.0,
        "h" => 3_600_000.0,
        "d" => 86_400_000.0,
        _ => return None,
    };
    Some((n * mult) as u64)
}
