//! Claude Code keeps one JSONL transcript per session under
//! `~/.claude/projects/<encoded cwd>/<session>.jsonl` (subagents in a
//! `subagents/` folder beside it). Assistant lines carry the API `usage`;
//! a streamed message is written as several lines with the same `message.id`
//! and growing usage, so we keep the field-wise maximum and emit the request
//! once the next message starts or the file goes quiet. Tool calls are
//! `tool_use` blocks; their results arrive later in user lines as
//! `tool_result` blocks with the same id.

use super::{est_tokens, new_event, parse_iso, result_chars, tool_target, u, Scope, Source};
use crate::store::{Event, Kind, Tokens};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const AGENT: &str = "claude-code";
/// A message with no new lines for this long is complete.
const QUIET_MS: u64 = 3000;

struct PendingReq {
    id: String,
    at: u64,
    last: u64,
    session: Option<String>,
    model: Option<String>,
    tokens: Tokens,
    sidechain: bool,
}

struct PendingTool {
    at: u64,
    name: String,
    input: Value,
    cwd: Option<String>,
    session: Option<String>,
}

#[derive(Default)]
struct FileState {
    offset: u64,
    partial: Vec<u8>,
    pending: Option<PendingReq>,
}

pub struct Claude {
    dirs: Vec<PathBuf>,
    files: HashMap<PathBuf, FileState>,
    tools: HashMap<String, PendingTool>,
}

impl Claude {
    pub fn new() -> Self {
        let mut dirs = Vec::new();
        if let Some(c) = std::env::var_os("CLAUDE_CONFIG_DIR") {
            for d in std::env::split_paths(&c) {
                dirs.push(d.join("projects"));
            }
        } else if let Some(h) = super::home() {
            dirs.push(h.join(".claude/projects"));
            dirs.push(h.join(".config/claude/projects"));
        }
        Claude { dirs, files: HashMap::new(), tools: HashMap::new() }
    }

    fn transcripts(&self, since: u64) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for d in &self.dirs {
            walk(d, 0, since, &mut out);
        }
        out.sort();
        out
    }

    fn read_new(st: &mut FileState, path: &Path) -> Vec<Vec<u8>> {
        let Ok(mut f) = File::open(path) else { return vec![] };
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        if len < st.offset {
            // Truncated or replaced: start over.
            st.offset = 0;
            st.partial.clear();
        }
        if len == st.offset || f.seek(SeekFrom::Start(st.offset)).is_err() {
            return vec![];
        }
        let mut buf = Vec::new();
        if f.take(len - st.offset).read_to_end(&mut buf).is_err() {
            return vec![];
        }
        st.offset += buf.len() as u64;
        st.partial.extend_from_slice(&buf);
        let mut lines = Vec::new();
        while let Some(i) = st.partial.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = st.partial.drain(..=i).collect();
            lines.push(line);
        }
        lines
    }

    fn line(&mut self, st: &mut FileState, scope: &Scope, v: &Value, out: &mut Vec<Event>) {
        let Some(at) = v.get("timestamp").and_then(Value::as_str).and_then(parse_iso) else { return };
        if at < scope.since {
            return;
        }
        let cwd = v.get("cwd").and_then(Value::as_str);
        if !cwd.is_some_and(|c| scope.contains(c)) {
            return;
        }
        let session = v.get("sessionId").and_then(Value::as_str).map(str::to_string);
        let msg = &v["message"];
        match v.get("type").and_then(Value::as_str) {
            Some("assistant") => {
                let Some(id) = msg.get("id").and_then(Value::as_str) else { return };
                let usage = &msg["usage"];
                let tokens = Tokens {
                    input: u(usage, "input_tokens"),
                    output: u(usage, "output_tokens"),
                    cache_read: u(usage, "cache_read_input_tokens"),
                    cache_write: u(usage, "cache_creation_input_tokens"),
                    reasoning: 0,
                };
                if st.pending.as_ref().is_some_and(|p| p.id != id) {
                    out.extend(flush(st.pending.take()));
                }
                let model = msg.get("model").and_then(Value::as_str).filter(|m| !m.starts_with('<'));
                let p = st.pending.get_or_insert_with(|| PendingReq {
                    id: id.to_string(),
                    at,
                    last: at,
                    session: session.clone(),
                    model: model.map(str::to_string),
                    tokens: Tokens::default(),
                    sidechain: v.get("isSidechain").and_then(Value::as_bool).unwrap_or(false),
                });
                p.tokens = p.tokens.max(&tokens);
                p.last = crate::store::now_ms();
                for block in msg["content"].as_array().into_iter().flatten() {
                    if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                        if let Some(tid) = block.get("id").and_then(Value::as_str) {
                            self.tools.insert(
                                tid.to_string(),
                                PendingTool {
                                    at,
                                    name: block.get("name").and_then(Value::as_str).unwrap_or("?").to_string(),
                                    input: block.get("input").cloned().unwrap_or(Value::Null),
                                    cwd: cwd.map(str::to_string),
                                    session: session.clone(),
                                },
                            );
                        }
                    }
                }
            }
            Some("user") => {
                for block in msg["content"].as_array().into_iter().flatten() {
                    if block.get("type").and_then(Value::as_str) != Some("tool_result") {
                        continue;
                    }
                    let Some(tid) = block.get("tool_use_id").and_then(Value::as_str) else { continue };
                    let Some(t) = self.tools.remove(tid) else { continue };
                    let mut ev = new_event(Kind::Tool, t.at, AGENT);
                    let (path, note) = tool_target(scope, &t.input, t.cwd.as_deref());
                    ev.path = path;
                    ev.note = note;
                    if block.get("is_error").and_then(Value::as_bool) == Some(true) {
                        ev.note = Some(format!("error{}", ev.note.map(|n| format!(": {n}")).unwrap_or_default()));
                    }
                    ev.tool = Some(t.name);
                    ev.session = t.session;
                    ev.result_tokens = Some(est_tokens(result_chars(&block["content"])));
                    ev.ms = Some(at.saturating_sub(t.at));
                    ev.ext = Some(format!("cc:{tid}"));
                    out.push(ev);
                }
            }
            _ => {}
        }
    }
}

fn flush(p: Option<PendingReq>) -> Option<Event> {
    let p = p?;
    if p.tokens == Tokens::default() {
        return None;
    }
    let mut ev = new_event(Kind::Request, p.at, AGENT);
    ev.session = p.session;
    ev.model = p.model;
    ev.tokens = Some(p.tokens);
    ev.ext = Some(format!("cc:{}", p.id));
    if p.sidechain {
        ev.note = Some("subagent".into());
    }
    Some(ev)
}

/// JSONL files below `dir` modified at or after `since` (minus a minute of slack).
fn walk(dir: &Path, depth: usize, since: u64, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(m) = e.metadata() else { continue };
        if m.is_dir() && depth < 4 {
            walk(&p, depth + 1, since, out);
        } else if m.is_file() && p.extension().is_some_and(|x| x == "jsonl") {
            let mtime = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(u64::MAX, |d| d.as_millis() as u64);
            if mtime + 60_000 >= since {
                out.push(p);
            }
        }
    }
}

impl Source for Claude {
    fn poll(&mut self, scope: &Scope, now: u64) -> Vec<Event> {
        let mut out = Vec::new();
        for path in self.transcripts(scope.since) {
            let mut st = self.files.remove(&path).unwrap_or_default();
            for line in Self::read_new(&mut st, &path) {
                if let Ok(v) = serde_json::from_slice::<Value>(&line) {
                    self.line(&mut st, scope, &v, &mut out);
                }
            }
            if st.pending.as_ref().is_some_and(|p| now.saturating_sub(p.last) >= QUIET_MS) {
                out.extend(flush(st.pending.take()));
            }
            self.files.insert(path, st);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn line(v: Value) -> String {
        format!("{}\n", v)
    }

    #[test]
    fn transcript() {
        let tmp = std::env::temp_dir().join(format!("dt-cc-{}", std::process::id()));
        let root = tmp.join("repos");
        let proj = tmp.join("claude/projects/-repos-a");
        fs::create_dir_all(root.join("a/src")).unwrap();
        fs::create_dir_all(&proj).unwrap();
        let root = root.canonicalize().unwrap();
        let cwd = root.join("a").to_string_lossy().into_owned();
        let file = root.join("a/src/lib.rs").to_string_lossy().into_owned();
        let usage = |o: u64| json!({"input_tokens": 3, "output_tokens": o, "cache_read_input_tokens": 1000, "cache_creation_input_tokens": 200});
        let mut text = String::new();
        // Streamed: two lines of the same message, usage grows.
        text += &line(json!({"type":"assistant","timestamp":"2030-01-01T00:00:00.000Z","cwd":cwd,"sessionId":"s1",
            "message":{"id":"msg_1","model":"claude-x","usage":usage(1),"content":[{"type":"text","text":"hi"}]}}));
        text += &line(json!({"type":"assistant","timestamp":"2030-01-01T00:00:00.500Z","cwd":cwd,"sessionId":"s1",
            "message":{"id":"msg_1","model":"claude-x","usage":usage(40),"content":[{"type":"tool_use","id":"tu_1","name":"Read","input":{"file_path":file}}]}}));
        text += &line(json!({"type":"user","timestamp":"2030-01-01T00:00:01.000Z","cwd":cwd,"sessionId":"s1",
            "message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu_1","content":"x".repeat(400)}]}}));
        // A session outside the root is ignored.
        text += &line(json!({"type":"assistant","timestamp":"2030-01-01T00:00:02.000Z","cwd":"/elsewhere","sessionId":"s2",
            "message":{"id":"msg_9","usage":usage(5),"content":[]}}));
        text += &line(json!({"type":"assistant","timestamp":"2030-01-01T00:00:03.000Z","cwd":cwd,"sessionId":"s1",
            "message":{"id":"msg_2","model":"claude-x","usage":usage(7),"content":[]}}));
        fs::write(proj.join("s1.jsonl"), text).unwrap();

        let mut c = Claude { dirs: vec![tmp.join("claude/projects")], files: HashMap::new(), tools: HashMap::new() };
        let scope = Scope { root: root.clone(), since: 0 };
        let mut evs = c.poll(&scope, crate::store::now_ms());
        evs.sort_by_key(|e| e.at);
        // msg_1 flushed when msg_2 started; the tool; msg_2 still pending (just seen).
        let kinds: Vec<_> = evs.iter().map(|e| (e.kind, e.ext.clone().unwrap())).collect();
        assert_eq!(kinds, vec![(Kind::Request, "cc:msg_1".into()), (Kind::Tool, "cc:tu_1".into())]);
        assert_eq!(evs[0].tokens.unwrap().output, 40);
        assert_eq!(evs[0].tokens.unwrap().context(), 1203);
        assert_eq!(evs[1].path.as_deref(), Some("a/src/lib.rs"));
        assert_eq!(evs[1].result_tokens, Some(100));
        assert_eq!(evs[1].ms, Some(500));
        // Later, once quiet, msg_2 is flushed.
        let evs = c.poll(&scope, crate::store::now_ms() + QUIET_MS);
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].tokens.unwrap().output, 7);
        let _ = fs::remove_dir_all(&tmp);
    }
}
