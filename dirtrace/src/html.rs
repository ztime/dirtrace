//! Export a recording as one self-contained HTML file with a time graph and a scrubber.

use crate::store::{self, Kind, Store};
use crate::view;
use anyhow::Result;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::path::Path;

const TEMPLATE: &str = include_str!("viewer.html");

pub fn export(store: &Store, out: &Path, max_blob: u64, with_content: bool) -> Result<()> {
    std::fs::write(out, render(store, max_blob, with_content)?)?;
    Ok(())
}

/// The replay page as a string.
pub fn render(store: &Store, max_blob: u64, with_content: bool) -> Result<String> {
    let events = store.read_events()?;
    let start = events.first().map(|e| e.at).unwrap_or(0);
    let root = store.meta().map(|m| m.root).unwrap_or_default();

    let mut evs = Vec::with_capacity(events.len());
    let mut diffs = Map::new();
    let mut blobs = Map::new();
    let mut seen: HashSet<String> = HashSet::new();
    for (i, ev) in events.iter().enumerate() {
        evs.push(json!({
            "t": ev.at.saturating_sub(start),
            "k": format!("{:?}", ev.kind).to_lowercase().replace("sessionstart", "start").replace("sessionend", "stop"),
            "p": ev.path, "f": ev.from, "h": ev.hash,
            "a": ev.added, "r": ev.removed, "n": ev.note, "b": ev.binary, "s": ev.size,
        }));
        if matches!(ev.kind, Kind::Tool | Kind::Request) {
            let o = evs.last_mut().unwrap().as_object_mut().unwrap();
            let t = ev.tokens.unwrap_or_default();
            for (k, v) in [
                ("ag", json!(ev.agent)), ("tl", json!(ev.tool)), ("rt", json!(ev.result_tokens)), ("ms", json!(ev.ms)),
                ("md", json!(ev.model)), ("ctx", json!(t.context())), ("o", json!(t.output + t.reasoning)),
                ("in", json!(t.input)), ("cr", json!(t.cache_read)), ("cw", json!(t.cache_write)),
            ] {
                o.insert(k.into(), v);
            }
        }
        let file_ev = matches!(ev.kind, Kind::Create | Kind::Modify | Kind::Delete | Kind::Rename | Kind::Init);
        let stored = ev.note.as_deref().map_or(true, |n| !n.starts_with("not stored"));
        if file_ev && stored && ev.size.unwrap_or(0) <= max_blob {
            if let Ok(d) = view::diff_for(store, ev, false) {
                diffs.insert(i.to_string(), Value::String(d));
            }
        }
        if with_content {
            if let Some(h) = &ev.hash {
                if ev.size.unwrap_or(0) <= max_blob && seen.insert(h.clone()) {
                    if let Ok(b) = store.get_blob(h) {
                        if store::is_text(&b) {
                            blobs.insert(h.clone(), Value::String(String::from_utf8_lossy(&b).into()));
                        }
                    }
                }
            }
        }
    }
    let data = json!({ "root": root, "start": start, "events": evs, "diffs": diffs, "blobs": blobs });
    // Keep the JSON from closing the <script> tag.
    let data = serde_json::to_string(&data)?.replace("</", "<\\/");
    Ok(TEMPLATE.replace("/*__DATA__*/null", &data))
}
