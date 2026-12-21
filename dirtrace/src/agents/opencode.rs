//! opencode keeps sessions under `$XDG_DATA_HOME/opencode` (default
//! `~/.local/share/opencode`, override with `OPENCODE_DATA_DIR`), in one of
//! three layouts depending on its version:
//!
//! - JSON files: `storage/session/<project>/<session>.json`,
//!   `storage/message/<session>/<message>.json`, `storage/part/<message>/<part>.json`
//! - SQLite `opencode*.db` with `session`, `message` and `part` tables
//!   (JSON in a `data` column, same shapes as the files)
//! - SQLite 2.x with `session_v2`, `session_message` and `session_part`
//!
//! An assistant message carries `tokens {input, output, reasoning, cache {read, write}}`.
//! A tool call is a part with `type: "tool"`, a `tool` name, a `callID` and a
//! `state {status, input, output, time {start, end}}`. Messages and parts are
//! rewritten while they run, so we only emit them once they are complete.
//! Every read is defensive: unknown shapes are skipped, not errors.

use super::{est_tokens, new_event, tool_target, u, Scope, Source};
use crate::store::{Event, Kind, Tokens};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

const AGENT: &str = "opencode";
/// Re-read rows and files changed this long before the last poll.
const SLACK_MS: u64 = 15_000;

pub struct OpenCode {
    dir: Option<PathBuf>,
    /// Session id -> working directory, for sessions inside the root.
    sessions: HashMap<String, String>,
    /// Sessions seen and found to be outside the root.
    outside: HashSet<String>,
    last_poll: u64,
}

impl OpenCode {
    pub fn new() -> Self {
        let dir = std::env::var_os("OPENCODE_DATA_DIR")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("XDG_DATA_HOME").map(|x| PathBuf::from(x).join("opencode")))
            .or_else(|| super::home().map(|h| h.join(".local/share/opencode")));
        OpenCode::at(dir)
    }

    pub fn at(dir: Option<PathBuf>) -> Self {
        OpenCode { dir, sessions: HashMap::new(), outside: HashSet::new(), last_poll: 0 }
    }

    fn note_session(&mut self, scope: &Scope, id: &str, dir: &str) {
        if self.sessions.contains_key(id) || self.outside.contains(id) {
            return;
        }
        if scope.contains(dir) {
            self.sessions.insert(id.to_string(), dir.to_string());
        } else {
            self.outside.insert(id.to_string());
        }
    }

    // ---------- shared shapes ----------

    /// An assistant message, once complete, as a `request` event.
    fn message(&self, scope: &Scope, session: &str, id: &str, created: u64, d: &Value) -> Option<Event> {
        let role = d.get("role").and_then(Value::as_str);
        if role.is_some_and(|r| r != "assistant") {
            return None;
        }
        let t = d.get("tokens")?;
        let tokens = Tokens {
            input: u(t, "input"),
            output: u(t, "output"),
            reasoning: u(t, "reasoning"),
            cache_read: u(&t["cache"], "read"),
            cache_write: u(&t["cache"], "write"),
        };
        if tokens == Tokens::default() {
            return None;
        }
        let time = &d["time"];
        if time.is_object() && time.get("completed").is_none_or(Value::is_null) {
            return None; // still running
        }
        let at = time.get("created").and_then(Value::as_u64).unwrap_or(created);
        if at < scope.since {
            return None;
        }
        let mut ev = new_event(Kind::Request, at, AGENT);
        ev.session = Some(session.to_string());
        ev.model = d
            .get("modelID")
            .and_then(Value::as_str)
            .or_else(|| d["model"].get("id").and_then(Value::as_str))
            .or_else(|| d.get("model").and_then(Value::as_str))
            .map(str::to_string);
        ev.tokens = Some(tokens);
        ev.ext = Some(format!("oc:{id}"));
        if d.get("mode").and_then(Value::as_str) == Some("compaction") || d.get("summary").and_then(Value::as_bool) == Some(true) {
            ev.note = Some("compaction".into());
        }
        Some(ev)
    }

    /// A finished tool part as a `tool` event.
    fn part(&self, scope: &Scope, session: &str, id: &str, created: u64, d: &Value) -> Option<Event> {
        if d.get("type").and_then(Value::as_str) != Some("tool") {
            return None;
        }
        let state = &d["state"];
        let status = state.get("status").and_then(Value::as_str).unwrap_or("completed");
        if status != "completed" && status != "error" {
            return None;
        }
        let tool = d.get("tool").or_else(|| d.get("name")).and_then(Value::as_str).unwrap_or("?");
        let call = d.get("callID").or_else(|| d.get("id")).and_then(Value::as_str).unwrap_or(id);
        let start = state["time"].get("start").and_then(Value::as_u64).unwrap_or(created);
        if start < scope.since {
            return None;
        }
        let cwd = self.sessions.get(session).map(String::as_str);
        let mut ev = new_event(Kind::Tool, start, AGENT);
        let (path, note) = tool_target(scope, &state["input"], cwd);
        ev.path = path;
        ev.note = if status == "error" {
            Some(format!("error{}", note.map(|n| format!(": {n}")).unwrap_or_default()))
        } else {
            note
        };
        ev.tool = Some(tool.to_string());
        ev.session = Some(session.to_string());
        let output = state.get("output").or_else(|| state.get("error")).or_else(|| state.get("result"));
        ev.result_tokens = Some(est_tokens(output.map_or(0, super::result_chars)));
        ev.ms = state["time"].get("end").and_then(Value::as_u64).map(|e| e.saturating_sub(start));
        ev.ext = Some(format!("oc:{call}"));
        Some(ev)
    }

    // ---------- JSON file storage ----------

    fn poll_files(&mut self, scope: &Scope, since: u64, out: &mut Vec<Event>) {
        let Some(base) = self.dir.as_ref().map(|d| d.join("storage")) else { return };
        if !base.is_dir() {
            return;
        }
        for proj in read_dir(&base.join("session")) {
            for f in read_dir(&proj) {
                if f.extension().is_none_or(|x| x != "json") {
                    continue;
                }
                let Some(v) = read_json(&f) else { continue };
                if let (Some(id), Some(dir)) = (v.get("id").and_then(Value::as_str), v.get("directory").and_then(Value::as_str)) {
                    self.note_session(scope, id, dir);
                }
            }
        }
        let sessions: Vec<String> = self.sessions.keys().cloned().collect();
        for sid in sessions {
            for mf in read_dir(&base.join("message").join(&sid)) {
                let Some(mid) = mf.file_stem().map(|s| s.to_string_lossy().into_owned()) else { continue };
                if mtime(&mf) + SLACK_MS >= since {
                    if let Some(d) = read_json(&mf) {
                        let created = d["time"].get("created").and_then(Value::as_u64).unwrap_or(0);
                        out.extend(self.message(scope, &sid, &mid, created, &d));
                    }
                }
                for pf in read_dir(&base.join("part").join(&mid)) {
                    if mtime(&pf) + SLACK_MS < since {
                        continue;
                    }
                    let pid = pf.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                    if let Some(d) = read_json(&pf) {
                        out.extend(self.part(scope, &sid, &pid, 0, &d));
                    }
                }
            }
        }
    }

    // ---------- SQLite storage ----------

    fn poll_db(&mut self, scope: &Scope, db: &Path, since: u64, out: &mut Vec<Event>) {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let Ok(conn) = Connection::open_with_flags(db, flags) else { return };
        let _ = conn.busy_timeout(std::time::Duration::from_millis(500));
        for table in ["session", "session_v2"] {
            let rows = query(&conn, &format!("SELECT id, CAST(directory AS TEXT), 0, NULL FROM {table}"), None);
            for r in rows {
                self.note_session(scope, &r.0, &r.1);
            }
        }
        // Legacy tables: message(id, session_id, time_created, data), part(..., message_id, session_id, data).
        let changed = |cols: &str, table: &str| {
            [
                format!("SELECT {cols} FROM {table} WHERE time_updated >= ?1"),
                format!("SELECT {cols} FROM {table} WHERE time_created >= ?1"),
                format!("SELECT {cols} FROM {table}"),
            ]
        };
        for sql in changed("id, session_id, time_created, CAST(data AS TEXT)", "message") {
            if let Some(rows) = try_query(&conn, &sql, since) {
                for (id, sid, created, data) in rows {
                    if let (true, Some(d)) = (self.sessions.contains_key(&sid), data) {
                        out.extend(self.message(scope, &sid, &id, created, &d));
                    }
                }
                break;
            }
        }
        for sql in changed("id, session_id, time_created, CAST(data AS TEXT)", "part") {
            if let Some(rows) = try_query(&conn, &sql, since) {
                for (id, sid, created, data) in rows {
                    if let (true, Some(d)) = (self.sessions.contains_key(&sid), data) {
                        out.extend(self.part(scope, &sid, &id, created, &d));
                    }
                }
                break;
            }
        }
        // 2.x: session_message(id, session_id, type, time_created, data), session_part(message_id, session_id, data).
        for sql in changed("id, session_id, time_created, CAST(data AS TEXT)", "session_message") {
            if let Some(rows) = try_query(&conn, &sql, since) {
                for (id, sid, created, data) in rows {
                    let (true, Some(mut d)) = (self.sessions.contains_key(&sid), data) else { continue };
                    if d.get("role").is_none() {
                        d["role"] = Value::from("assistant");
                    }
                    out.extend(self.message(scope, &sid, &id, created, &d));
                    // Older 2.x keeps tool calls inline in `content`.
                    for (i, c) in d["content"].as_array().into_iter().flatten().enumerate() {
                        out.extend(self.part(scope, &sid, &format!("{id}:{i}"), created, c));
                    }
                }
                break;
            }
        }
        for sql in changed("rowid, session_id, time_created, CAST(data AS TEXT)", "session_part")
            .into_iter()
            .chain([String::from("SELECT rowid, session_id, 0, CAST(data AS TEXT) FROM session_part")])
        {
            if let Some(rows) = try_query(&conn, &sql, since) {
                for (id, sid, created, data) in rows {
                    if let (true, Some(d)) = (self.sessions.contains_key(&sid), data) {
                        out.extend(self.part(scope, &sid, &format!("sp{id}"), created, &d));
                    }
                }
                break;
            }
        }
    }
}

type Row = (String, String, u64, Option<Value>);

fn try_query(conn: &Connection, sql: &str, since: u64) -> Option<Vec<Row>> {
    let p = if sql.contains("?1") { Some(since) } else { None };
    let mut stmt = conn.prepare(sql).ok()?;
    let map = |r: &rusqlite::Row| -> rusqlite::Result<Row> {
        let id: String = match r.get::<_, rusqlite::types::Value>(0)? {
            rusqlite::types::Value::Integer(i) => i.to_string(),
            rusqlite::types::Value::Text(t) => t,
            _ => String::new(),
        };
        let data: Option<String> = r.get(3).ok();
        Ok((
            id,
            r.get::<_, Option<String>>(1)?.unwrap_or_default(),
            r.get::<_, Option<i64>>(2)?.unwrap_or(0).max(0) as u64,
            data.and_then(|s| serde_json::from_str(&s).ok()),
        ))
    };
    let rows = match p {
        Some(s) => stmt.query_map([s as i64], map).ok()?.flatten().collect(),
        None => stmt.query_map([], map).ok()?.flatten().collect(),
    };
    Some(rows)
}

fn query(conn: &Connection, sql: &str, since: Option<u64>) -> Vec<Row> {
    try_query(conn, sql, since.unwrap_or(0)).unwrap_or_default()
}

fn read_dir(d: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path()).collect();
    v.sort();
    v
}

fn read_json(p: &Path) -> Option<Value> {
    serde_json::from_slice(&fs::read(p).ok()?).ok()
}

fn mtime(p: &Path) -> u64 {
    fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(u64::MAX, |d| d.as_millis() as u64)
}

impl Source for OpenCode {
    fn poll(&mut self, scope: &Scope, now: u64) -> Vec<Event> {
        let mut out = Vec::new();
        let Some(dir) = self.dir.clone() else { return out };
        // Rows and files changed since the last poll, with slack; everything on the first.
        let since = if self.last_poll == 0 { 0 } else { self.last_poll.saturating_sub(SLACK_MS) };
        self.poll_files(scope, since, &mut out);
        let prefix = std::env::var("OPENCODE_DB_PREFIX").ok().filter(|p| !p.is_empty()).unwrap_or("opencode".into());
        for db in read_dir(&dir) {
            let name = db.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if name.starts_with(&prefix) && name.ends_with(".db") {
                self.poll_db(scope, &db, since, &mut out);
            }
        }
        self.last_poll = now;
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn setup(name: &str) -> (PathBuf, PathBuf, Scope) {
        let tmp = std::env::temp_dir().join(format!("dt-oc-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("repos/b")).unwrap();
        fs::create_dir_all(tmp.join("data")).unwrap();
        let root = tmp.join("repos").canonicalize().unwrap();
        (tmp.clone(), tmp.join("data"), Scope { root, since: 0 })
    }

    fn msg(done: bool) -> Value {
        json!({"id":"msg_1","sessionID":"ses_1","role":"assistant","modelID":"m1",
            "time":{"created": 1000, "completed": if done { json!(2000) } else { Value::Null }},
            "tokens":{"input":10,"output":20,"reasoning":5,"cache":{"read":300,"write":40}}})
    }

    fn part(file: &str) -> Value {
        json!({"id":"prt_1","messageID":"msg_1","sessionID":"ses_1","type":"tool","tool":"read","callID":"call_1",
            "state":{"status":"completed","input":{"filePath":file},"output":"y".repeat(80),"time":{"start":1500,"end":1700}}})
    }

    #[test]
    fn json_files() {
        let (tmp, data, scope) = setup("files");
        let dir = scope.root.join("b").to_string_lossy().into_owned();
        let s = data.join("storage");
        fs::create_dir_all(s.join("session/p1")).unwrap();
        fs::create_dir_all(s.join("message/ses_1")).unwrap();
        fs::create_dir_all(s.join("part/msg_1")).unwrap();
        fs::write(s.join("session/p1/ses_1.json"), json!({"id":"ses_1","directory":dir}).to_string()).unwrap();
        fs::write(s.join("session/p1/ses_2.json"), json!({"id":"ses_2","directory":"/elsewhere"}).to_string()).unwrap();
        fs::write(s.join("message/ses_1/msg_1.json"), msg(false).to_string()).unwrap();
        fs::write(s.join("part/msg_1/prt_1.json"), part(&format!("{dir}/main.go")).to_string()).unwrap();
        let mut oc = OpenCode::at(Some(data.clone()));
        let evs = oc.poll(&scope, 10);
        assert_eq!(evs.len(), 1, "running message is not emitted yet");
        assert_eq!(evs[0].path.as_deref(), Some("b/main.go"));
        assert_eq!(evs[0].result_tokens, Some(20));
        assert_eq!(evs[0].ms, Some(200));
        fs::write(s.join("message/ses_1/msg_1.json"), msg(true).to_string()).unwrap();
        let evs = oc.poll(&scope, 20);
        let req = evs.iter().find(|e| e.kind == Kind::Request).unwrap();
        assert_eq!(req.tokens.unwrap().context(), 350);
        assert_eq!(req.model.as_deref(), Some("m1"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn sqlite_legacy_and_v2() {
        let (tmp, data, scope) = setup("db");
        let dir = scope.root.join("b").to_string_lossy().into_owned();
        let c = Connection::open(data.join("opencode.db")).unwrap();
        c.execute_batch(
            "CREATE TABLE session (id TEXT PRIMARY KEY, directory TEXT, parent_id TEXT, time_created INT, time_updated INT);
             CREATE TABLE message (id TEXT, session_id TEXT, time_created INT, time_updated INT, data TEXT);
             CREATE TABLE part (id TEXT, message_id TEXT, session_id TEXT, time_created INT, time_updated INT, data TEXT);
             CREATE TABLE session_v2 (id TEXT PRIMARY KEY, directory TEXT, parent_id TEXT, time_created INT);
             CREATE TABLE session_message (id TEXT, session_id TEXT, type TEXT, seq INT, time_created INT, data TEXT);
             CREATE TABLE session_part (message_id TEXT, session_id TEXT, ordinal INT, data TEXT);",
        )
        .unwrap();
        c.execute("INSERT INTO session VALUES ('ses_1', ?1, NULL, 1, 1)", [&dir]).unwrap();
        c.execute("INSERT INTO message VALUES ('msg_1','ses_1',1000,2000,?1)", [msg(true).to_string()]).unwrap();
        c.execute("INSERT INTO part VALUES ('prt_1','msg_1','ses_1',1500,1700,?1)", [part(&format!("{dir}/x.go")).to_string()]).unwrap();
        c.execute("INSERT INTO session_v2 VALUES ('ses_9', ?1, NULL, 1)", [&dir]).unwrap();
        let v2 = json!({"model":{"id":"m2","providerID":"p"},"time":{"created":3000,"completed":3500},
            "tokens":{"input":1,"output":2,"cache":{"read":3,"write":4}}});
        c.execute("INSERT INTO session_message VALUES ('m9','ses_9','assistant',1,3000,?1)", [v2.to_string()]).unwrap();
        let p2 = json!({"type":"tool","tool":"edit","callID":"call_9","state":{"status":"completed","input":{"filePath":"y.go"},"output":"ok","time":{"start":3100,"end":3200}}});
        c.execute("INSERT INTO session_part VALUES ('m9','ses_9',0,?1)", [p2.to_string()]).unwrap();
        drop(c);
        let mut oc = OpenCode::at(Some(data.clone()));
        let mut evs = oc.poll(&scope, 10);
        evs.sort_by_key(|e| e.at);
        let got: Vec<_> = evs.iter().map(|e| (e.kind, e.ext.clone().unwrap(), e.path.clone())).collect();
        assert_eq!(
            got,
            vec![
                (Kind::Request, "oc:msg_1".into(), None),
                (Kind::Tool, "oc:call_1".into(), Some("b/x.go".into())),
                (Kind::Request, "oc:m9".into(), None),
                (Kind::Tool, "oc:call_9".into(), Some("b/y.go".into())),
            ]
        );
        assert_eq!(evs[2].model.as_deref(), Some("m2"));
        let _ = fs::remove_dir_all(&tmp);
    }
}
