//! Import token usage and tool calls from coding agents' own session logs,
//! and put them on the same timeline as the file changes.
//!
//! Nothing has to be installed in the agents: Claude Code and opencode both
//! keep every model request (with token counts) and every tool call (with its
//! input and result) on disk. We poll those files, keep the sessions whose
//! working directory is inside the recorded root, and append `request` and
//! `tool` events to the store.

pub mod claude;
pub mod opencode;

use crate::store::{Event, Kind, Store};
use anyhow::Result;
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// What every source needs to know.
pub struct Scope {
    /// Canonical root of the recording.
    pub root: PathBuf,
    /// Ignore anything older than this (Unix ms).
    pub since: u64,
}

impl Scope {
    /// Path relative to the root, if `p` is inside it.
    pub fn rel(&self, p: &str) -> Option<String> {
        let path = Path::new(p);
        let strip = |q: &Path| {
            q.strip_prefix(&self.root).ok().map(|r| r.to_string_lossy().replace('\\', "/"))
        };
        strip(path).or_else(|| path.canonicalize().ok().and_then(|c| strip(&c)))
    }

    pub fn contains(&self, dir: &str) -> bool {
        !dir.is_empty() && self.rel(dir).is_some()
    }
}

pub trait Source {
    /// New events since the last poll. `now` is Unix ms.
    fn poll(&mut self, scope: &Scope, now: u64) -> Vec<Event>;
}

/// Characters / 4: the usual rough token estimate for English text and code.
pub fn est_tokens(chars: usize) -> u64 {
    (chars as u64).div_ceil(4)
}

/// The file a tool call is about, and a short note (command, pattern) for the rest.
pub fn tool_target(scope: &Scope, input: &Value, cwd: Option<&str>) -> (Option<String>, Option<String>) {
    let s = |k: &str| input.get(k).and_then(Value::as_str);
    let file = s("file_path").or(s("filePath")).or(s("notebook_path")).or(s("path"));
    let mut note = s("command")
        .or(s("pattern"))
        .or(s("query"))
        .or(s("url"))
        .or(s("description"))
        .map(|t| t.chars().take(120).collect::<String>());
    let mut path = None;
    if let Some(f) = file {
        let abs = if Path::new(f).is_absolute() {
            PathBuf::from(f)
        } else {
            cwd.map(|c| Path::new(c).join(f)).unwrap_or_else(|| PathBuf::from(f))
        };
        match scope.rel(&abs.to_string_lossy()) {
            Some(r) => path = Some(if r.is_empty() { ".".into() } else { r }),
            None => {
                let shown = abs.to_string_lossy().into_owned();
                note = Some(match note {
                    Some(n) => format!("{shown}: {n}"),
                    None => shown,
                })
            }
        }
    }
    (path, note)
}

/// Total length of the text in a tool result (a string, or an array of blocks).
pub fn result_chars(v: &Value) -> usize {
    match v {
        Value::String(s) => s.chars().count(),
        Value::Array(a) => a.iter().map(result_chars).sum(),
        Value::Object(o) => {
            if let Some(t) = o.get("text") {
                result_chars(t)
            } else if let Some(c) = o.get("content") {
                result_chars(c)
            } else if o.get("type").and_then(Value::as_str) == Some("image") {
                // Images are billed by size; a typical screenshot is around 1,500 tokens.
                6000
            } else {
                0
            }
        }
        _ => 0,
    }
}

pub fn u(v: &Value, k: &str) -> u64 {
    v.get(k).and_then(Value::as_u64).unwrap_or(0)
}

pub fn new_event(kind: Kind, at: u64, agent: &str) -> Event {
    let mut ev = Event::new(kind);
    ev.at = at;
    ev.agent = Some(agent.to_string());
    ev
}

/// Parse an RFC 3339 UTC timestamp such as `2025-12-07T04:18:24.082Z` to Unix ms.
pub fn parse_iso(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[10] != b'T' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, se) = (num(11..13)?, num(14..16)?, num(17..19)?);
    let mut rest = &s[19..];
    let mut ms = 0i64;
    if let Some(frac) = rest.strip_prefix('.') {
        let digits: String = frac.chars().take_while(|c| c.is_ascii_digit()).collect();
        let padded = format!("{:0<3}", &digits[..digits.len().min(3)]);
        ms = padded.parse().ok()?;
        rest = &frac[digits.len()..];
    }
    let offset_min = match rest {
        "" | "Z" | "z" => 0,
        _ => {
            let sign = if rest.starts_with('-') { -1 } else { 1 };
            let oh: i64 = rest.get(1..3)?.parse().ok()?;
            let om: i64 = rest.get(4..6).and_then(|x| x.parse().ok()).unwrap_or(0);
            sign * (oh * 60 + om)
        }
    };
    // Days from civil (Howard Hinnant).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let secs = days * 86400 + h * 3600 + mi * 60 + se - offset_min * 60;
    u64::try_from(secs * 1000 + ms).ok()
}

/// Poll all sources every `interval` until `stop`, appending new events to the store.
pub fn run(store_dir: PathBuf, scope: Scope, interval: Duration, stop: Arc<AtomicBool>, quiet: bool) -> Result<()> {
    let mut store = Store::open(&store_dir)?;
    let mut seen: HashSet<String> = store.read_events()?.into_iter().filter_map(|e| e.ext).collect();
    let mut sources: Vec<Box<dyn Source + Send>> =
        vec![Box::new(claude::Claude::new()), Box::new(opencode::OpenCode::new())];
    let start = scope.since;
    loop {
        let now = crate::store::now_ms();
        for src in sources.iter_mut() {
            let mut evs = src.poll(&scope, now);
            evs.sort_by_key(|e| e.at);
            for ev in evs {
                if let Some(x) = &ev.ext {
                    if !seen.insert(x.clone()) {
                        continue;
                    }
                }
                store.append(&ev)?;
                if !quiet {
                    eprintln!("{}", crate::view::line(&ev, start, None));
                }
            }
        }
        store.sync();
        // Sleep in small steps so Ctrl-C is quick.
        let mut slept = Duration::ZERO;
        while slept < interval {
            if stop.load(Ordering::SeqCst) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
            slept += Duration::from_millis(100);
        }
    }
}

/// One pass over all sources, appending what is not in the store yet. Returns the count added.
pub fn import_once(store: &mut Store, scope: &Scope) -> Result<usize> {
    let mut seen: HashSet<String> = store.read_events()?.into_iter().filter_map(|e| e.ext).collect();
    let mut sources: Vec<Box<dyn Source>> = vec![Box::new(claude::Claude::new()), Box::new(opencode::OpenCode::new())];
    let mut evs: Vec<Event> = Vec::new();
    for src in sources.iter_mut() {
        // A "now" far ahead flushes requests still waiting for their last line.
        evs.extend(src.poll(scope, u64::MAX / 2));
    }
    evs.sort_by_key(|e| e.at);
    let mut n = 0;
    for ev in evs {
        if ev.ext.as_ref().is_some_and(|x| !seen.insert(x.clone())) {
            continue;
        }
        store.append(&ev)?;
        n += 1;
    }
    store.sync();
    Ok(n)
}

pub fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso() {
        assert_eq!(parse_iso("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso("2025-12-07T04:18:24.082Z"), Some(1765081104082));
        assert_eq!(parse_iso("2025-12-07T05:18:24.082+01:00"), Some(1765081104082));
        assert_eq!(parse_iso("2025-12-07T04:18:24.5Z"), Some(1765081104500));
        assert_eq!(parse_iso("nope"), None);
    }
}
