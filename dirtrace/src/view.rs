//! Reading a recording: log, show, replay, checkout.

use crate::store::{self, Event, Kind, Store};
use anyhow::{bail, Context, Result};
use std::fs;
use std::io::{IsTerminal, Write};
use std::path::Path;
use std::time::Duration;

pub fn fmt_rel(ms: u64) -> String {
    let s = ms / 1000;
    let (h, m, sec, milli) = (s / 3600, (s / 60) % 60, s % 60, ms % 1000);
    if h > 0 {
        format!("{h}:{m:02}:{sec:02}.{milli:03}")
    } else {
        format!("{m:02}:{sec:02}.{milli:03}")
    }
}

fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::SessionStart => "start",
        Kind::SessionEnd => "stop",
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

fn color(k: Kind) -> &'static str {
    match k {
        Kind::Create | Kind::Init => "\x1b[32m",
        Kind::Modify => "\x1b[33m",
        Kind::Delete => "\x1b[31m",
        Kind::Rename => "\x1b[36m",
        Kind::Mark => "\x1b[35;1m",
        Kind::Request => "\x1b[34m",
        Kind::Tool => "\x1b[94m",
        _ => "\x1b[2m",
    }
}

/// One human-readable line for an event.
pub fn line(ev: &Event, start: u64, seq: Option<usize>) -> String {
    let tty = std::io::stderr().is_terminal() && std::io::stdout().is_terminal();
    let (c, r) = if tty { (color(ev.kind), "\x1b[0m") } else { ("", "") };
    let mut s = String::new();
    if let Some(n) = seq {
        s.push_str(&format!("#{n:<5} "));
    }
    s.push_str(&format!("+{} {c}{:<7}{r}", fmt_rel(ev.at.saturating_sub(start)), kind_name(ev.kind)));
    match ev.kind {
        Kind::Rename => s.push_str(&format!(
            "{} → {}",
            ev.from.as_deref().unwrap_or("?"),
            ev.path.as_deref().unwrap_or("?")
        )),
        Kind::Mark | Kind::SessionStart => {
            s.push_str(&format!("\"{}\"", ev.note.as_deref().unwrap_or("")))
        }
        Kind::Request => {
            let t = ev.tokens.unwrap_or_default();
            s.push_str(&format!(
                "{} {}  ctx {} out {}",
                ev.agent.as_deref().unwrap_or("?"),
                ev.model.as_deref().unwrap_or(""),
                fmt_tokens(t.context()),
                fmt_tokens(t.output + t.reasoning)
            ));
        }
        Kind::Tool => {
            s.push_str(&format!("{} {}", ev.tool.as_deref().unwrap_or("?"), ev.path.as_deref().unwrap_or("")));
            if let Some(n) = ev.result_tokens {
                s.push_str(&format!("  ~{} tok", fmt_tokens(n)));
            }
        }
        _ => s.push_str(ev.path.as_deref().unwrap_or("")),
    }
    if ev.added.is_some() || ev.removed.is_some() {
        s.push_str(&format!("  +{} -{}", ev.added.unwrap_or(0), ev.removed.unwrap_or(0)));
    } else if ev.binary {
        s.push_str(&format!("  (binary, {} bytes)", ev.size.unwrap_or(0)));
    }
    if ev.kind != Kind::Mark && ev.kind != Kind::SessionStart {
        if let Some(n) = &ev.note {
            s.push_str(&format!("  [{n}]"));
        }
    }
    s
}

/// 1234 -> "1234", 12345 -> "12.3k", 1234567 -> "1.23M".
pub fn fmt_tokens(n: u64) -> String {
    match n {
        0..10_000 => n.to_string(),
        10_000..1_000_000 => format!("{:.1}k", n as f64 / 1000.0),
        _ => format!("{:.2}M", n as f64 / 1e6),
    }
}

pub struct Filter {
    pub path: Option<String>,
    pub from: Option<usize>,
    pub to: Option<usize>,
    pub no_init: bool,
}

impl Filter {
    fn keep(&self, i: usize, ev: &Event) -> bool {
        if self.from.is_some_and(|f| i < f) || self.to.is_some_and(|t| i > t) {
            return false;
        }
        if self.no_init && ev.kind == Kind::Init {
            return false;
        }
        if let Some(p) = &self.path {
            let hit = ev.path.as_deref().is_some_and(|x| x.contains(p.as_str()))
                || ev.from.as_deref().is_some_and(|x| x.contains(p.as_str()));
            return hit || ev.kind == Kind::Mark;
        }
        true
    }
}

pub fn log(store: &Store, f: &Filter, json: bool) -> Result<()> {
    let events = store.read_events()?;
    let start = events.first().map(|e| e.at).unwrap_or(0);
    let mut out = std::io::stdout().lock();
    for (i, ev) in events.iter().enumerate() {
        if !f.keep(i, ev) {
            continue;
        }
        if json {
            let mut v = serde_json::to_value(ev)?;
            v["seq"] = i.into();
            v["t_ms"] = ev.at.saturating_sub(start).into();
            writeln!(out, "{}", serde_json::to_string(&v)?)?;
        } else {
            writeln!(out, "{}", line(ev, start, Some(i)))?;
        }
    }
    Ok(())
}

/// Unified diff text for one event (empty for non-file events).
pub fn diff_for(store: &Store, ev: &Event, color_out: bool) -> Result<String> {
    let load = |h: &Option<String>| -> Result<Option<Vec<u8>>> {
        match h {
            Some(h) => Ok(Some(store.get_blob(h)?)),
            None => Ok(None),
        }
    };
    let old = load(&ev.prev)?;
    let new = load(&ev.hash)?;
    let (old_name, new_name) = match ev.kind {
        Kind::Rename => (ev.from.clone().unwrap_or_default(), ev.path.clone().unwrap_or_default()),
        _ => {
            let p = ev.path.clone().unwrap_or_default();
            (p.clone(), p)
        }
    };
    if ev.kind == Kind::Rename && ev.prev.is_none() {
        return Ok(format!("renamed {old_name} → {new_name} (content unchanged)\n"));
    }
    let o = old.unwrap_or_default();
    let n = new.unwrap_or_default();
    if !store::is_text(&o) || !store::is_text(&n) {
        return Ok(format!(
            "binary content ({} → {} bytes)\n",
            o.len(),
            ev.size.unwrap_or(n.len() as u64)
        ));
    }
    let o = String::from_utf8_lossy(&o);
    let n = String::from_utf8_lossy(&n);
    let diff = similar::TextDiff::configure()
        .timeout(Duration::from_secs(5))
        .diff_lines(o.as_ref(), n.as_ref());
    let a = if ev.prev.is_some() { format!("a/{old_name}") } else { "/dev/null".into() };
    let b = if ev.hash.is_some() { format!("b/{new_name}") } else { "/dev/null".into() };
    let text = diff.unified_diff().context_radius(3).header(&a, &b).to_string();
    if !color_out {
        return Ok(text);
    }
    let mut s = String::new();
    for l in text.lines() {
        let c = if l.starts_with("+++") || l.starts_with("---") {
            "\x1b[1m"
        } else if l.starts_with('+') {
            "\x1b[32m"
        } else if l.starts_with('-') {
            "\x1b[31m"
        } else if l.starts_with("@@") {
            "\x1b[36m"
        } else {
            ""
        };
        s.push_str(&format!("{c}{l}\x1b[0m\n"));
    }
    Ok(s)
}

pub fn show(store: &Store, seq: usize) -> Result<()> {
    let events = store.read_events()?;
    let Some(ev) = events.get(seq) else {
        bail!("no event #{seq} (log has {} events)", events.len());
    };
    let start = events.first().map(|e| e.at).unwrap_or(0);
    let tty = std::io::stdout().is_terminal();
    println!("{}", line(ev, start, Some(seq)));
    if ev.path.is_some() && ev.note.as_deref().map_or(true, |n| !n.starts_with("not stored")) {
        print!("{}", diff_for(store, ev, tty)?);
    }
    Ok(())
}

pub struct ReplayOpts {
    pub speed: f64,
    pub max_gap: Duration,
    pub diffs: bool,
}

pub fn replay(store: &Store, f: &Filter, o: &ReplayOpts) -> Result<()> {
    let events = store.read_events()?;
    let start = events.first().map(|e| e.at).unwrap_or(0);
    let tty = std::io::stdout().is_terminal();
    let mut prev_at: Option<u64> = None;
    for (i, ev) in events.iter().enumerate() {
        if !f.keep(i, ev) {
            continue;
        }
        if let Some(p) = prev_at {
            let gap = Duration::from_millis(ev.at.saturating_sub(p));
            let wait = gap.div_f64(o.speed.max(0.001)).min(o.max_gap);
            if wait > Duration::ZERO {
                std::thread::sleep(wait);
            }
        }
        prev_at = Some(ev.at);
        println!("{}", line(ev, start, Some(i)));
        if o.diffs && matches!(ev.kind, Kind::Create | Kind::Modify | Kind::Delete | Kind::Rename) {
            if ev.note.as_deref().map_or(true, |n| !n.starts_with("not stored")) {
                print!("{}", diff_for(store, ev, tty)?);
            }
        }
        std::io::stdout().flush()?;
    }
    Ok(())
}

/// Parse "90", "90s", "1:30", "1:02:03", "1500ms" into milliseconds.
pub fn parse_time(s: &str) -> Result<u64> {
    let s = s.trim();
    if let Some(ms) = s.strip_suffix("ms") {
        return Ok(ms.parse()?);
    }
    if let Some(m) = s.strip_suffix('m') {
        return Ok((m.parse::<f64>()? * 60_000.0) as u64);
    }
    let s = s.strip_suffix('s').unwrap_or(s);
    let mut total = 0.0;
    for part in s.split(':') {
        total = total * 60.0 + part.parse::<f64>().with_context(|| format!("bad time {s}"))?;
    }
    Ok((total * 1000.0) as u64)
}

/// Resolve a seq number or a relative time to an event index.
pub fn resolve(events: &[Event], seq: Option<usize>, at: Option<&str>) -> Result<usize> {
    if events.is_empty() {
        bail!("the log is empty");
    }
    match (seq, at) {
        (Some(n), _) => {
            if n >= events.len() {
                bail!("no event #{n} (log has {} events)", events.len());
            }
            Ok(n)
        }
        (None, Some(t)) => {
            let t = parse_time(t)?;
            let start = events[0].at;
            Ok(events.iter().rposition(|e| e.at - start <= t).unwrap_or(0))
        }
        (None, None) => Ok(events.len() - 1),
    }
}

pub fn checkout(store: &Store, idx: usize, dest: &Path, force: bool) -> Result<usize> {
    let events = store.read_events()?;
    let state = store::state_at(&events, idx);
    if dest.exists() && fs::read_dir(dest)?.next().is_some() && !force {
        bail!("{} is not empty (use --force to write into it)", dest.display());
    }
    fs::create_dir_all(dest)?;
    let mut n = 0;
    for (path, st) in &state {
        let target = dest.join(path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        match &st.hash {
            Some(h) => fs::write(&target, store.get_blob(h)?)?,
            None => eprintln!("dirtrace: {path} was too large to store; skipped"),
        }
        n += 1;
    }
    Ok(n)
}

/// Print the file list (with sizes) at a point in time.
pub fn files(store: &Store, idx: usize) -> Result<()> {
    let events = store.read_events()?;
    let state = store::state_at(&events, idx);
    for (path, st) in state {
        println!("{:>10}  {}", st.size.map(|s| s.to_string()).unwrap_or("?".into()), path);
    }
    Ok(())
}

/// Print a file's content at a point in time.
pub fn cat(store: &Store, idx: usize, path: &str) -> Result<()> {
    let events = store.read_events()?;
    let state = store::state_at(&events, idx);
    let Some(st) = state.get(path) else { bail!("{path} does not exist at #{idx}") };
    let Some(h) = &st.hash else { bail!("{path} was too large to store") };
    std::io::stdout().write_all(&store.get_blob(h)?)?;
    Ok(())
}
