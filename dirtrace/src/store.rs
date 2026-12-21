//! On-disk store: an append-only event log plus content-addressed blobs.
//!
//! Layout of a store directory:
//!   meta.json        root path and creation time
//!   events.jsonl     one JSON event per line, append-only; line number = seq
//!   blobs/ab/cdef…   zstd-compressed file contents, named by blake3 hash

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Recording started (or resumed).
    SessionStart,
    /// Recording stopped cleanly.
    SessionEnd,
    /// A file that already existed when the first recording started.
    Init,
    Create,
    Modify,
    Delete,
    /// Content moved from `from` to `path` (same hash, detected within one batch).
    Rename,
    /// A free-text marker, e.g. "agent turn 3" written by `dirtrace mark`.
    Mark,
    /// One model request by a coding agent, with its token usage (imported).
    Request,
    /// One tool call by a coding agent (a read, edit, search, shell command...),
    /// with an estimate of the tokens its result added to the context (imported).
    Tool,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// Token counts of one model request, as the agent recorded them.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tokens {
    /// Uncached input tokens.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub input: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub output: u64,
    /// Input tokens read from the prompt cache.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cache_read: u64,
    /// Input tokens written to the prompt cache.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cache_write: u64,
    /// Reasoning tokens, when the agent reports them apart from output.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub reasoning: u64,
}

impl Tokens {
    /// Everything the model was sent: the context size of this request.
    pub fn context(&self) -> u64 {
        self.input + self.cache_read + self.cache_write
    }
    pub fn add(&mut self, o: &Tokens) {
        self.input += o.input;
        self.output += o.output;
        self.cache_read += o.cache_read;
        self.cache_write += o.cache_write;
        self.reasoning += o.reasoning;
    }
    /// Field-wise maximum (streamed transcript lines repeat a message's usage as it grows).
    pub fn max(&self, o: &Tokens) -> Tokens {
        Tokens {
            input: self.input.max(o.input),
            output: self.output.max(o.output),
            cache_read: self.cache_read.max(o.cache_read),
            cache_write: self.cache_write.max(o.cache_write),
            reasoning: self.reasoning.max(o.reasoning),
        }
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Event {
    /// Wall clock, milliseconds since the Unix epoch.
    pub at: u64,
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Previous path, for renames.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// Content hash after the event. None for deletes and for files too large to store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// Content hash before the event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub binary: bool,
    /// Lines added / removed versus `prev` (text files only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Imported agent events: which agent ("claude-code", "opencode").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The agent's session id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Source id of an imported event, so re-imports skip it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ext: Option<String>,
    /// Tool name, for `tool` events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Token usage, for `request` events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<Tokens>,
    /// Estimated tokens a tool result added to the context (result characters / 4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_tokens: Option<u64>,
    /// Duration in milliseconds (tool calls).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ms: Option<u64>,
}

impl Event {
    pub fn new(kind: Kind) -> Self {
        Event {
            at: now_ms(),
            kind,
            path: None,
            from: None,
            hash: None,
            prev: None,
            size: None,
            binary: false,
            added: None,
            removed: None,
            note: None,
            agent: None,
            session: None,
            ext: None,
            tool: None,
            model: None,
            tokens: None,
            result_tokens: None,
            ms: None,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Meta {
    pub version: u32,
    pub root: String,
    pub created: u64,
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub struct Store {
    pub dir: PathBuf,
    log: Option<File>,
}

impl Store {
    /// Open an existing store, or create one for `root`.
    pub fn open_or_create(dir: &Path, root: &Path) -> Result<(Store, bool)> {
        let created = !dir.join("events.jsonl").exists();
        fs::create_dir_all(dir.join("blobs"))
            .with_context(|| format!("creating store {}", dir.display()))?;
        if created {
            let meta = Meta {
                version: 1,
                root: root.display().to_string(),
                created: now_ms(),
            };
            fs::write(dir.join("meta.json"), serde_json::to_vec_pretty(&meta)?)?;
        }
        let dir = dir.canonicalize()?;
        Ok((Store { dir, log: None }, created))
    }

    /// Open an existing store read-only (appends still allowed for marks).
    pub fn open(dir: &Path) -> Result<Store> {
        if !dir.join("events.jsonl").exists() && !dir.join("meta.json").exists() {
            bail!("{} is not a dirtrace store (no events.jsonl)", dir.display());
        }
        Ok(Store {
            dir: dir.to_path_buf(),
            log: None,
        })
    }

    pub fn meta(&self) -> Result<Meta> {
        let bytes = fs::read(self.dir.join("meta.json")).context("reading meta.json")?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    /// Append one event. Each event is written with a single write() on an
    /// O_APPEND handle, so a concurrent `dirtrace mark` cannot interleave bytes.
    pub fn append(&mut self, ev: &Event) -> Result<()> {
        if self.log.is_none() {
            self.log = Some(
                OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(self.dir.join("events.jsonl"))?,
            );
        }
        let mut line = serde_json::to_vec(ev)?;
        line.push(b'\n');
        let f = self.log.as_mut().unwrap();
        f.write_all(&line)?;
        Ok(())
    }

    pub fn sync(&mut self) {
        if let Some(f) = self.log.as_mut() {
            let _ = f.sync_data();
        }
    }

    pub fn read_events(&self) -> Result<Vec<Event>> {
        let path = self.dir.join("events.jsonl");
        if !path.exists() {
            return Ok(vec![]);
        }
        let reader = BufReader::new(File::open(&path)?);
        let mut out = Vec::new();
        for (i, line) in reader.lines().enumerate() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<Event>(&line) {
                Ok(ev) => out.push(ev),
                // A torn last line (crash mid-write) is skipped, not fatal.
                Err(e) => eprintln!("dirtrace: skipping bad log line {}: {e}", i + 1),
            }
        }
        Ok(out)
    }

    fn blob_path(&self, hash: &str) -> PathBuf {
        self.dir.join("blobs").join(&hash[..2]).join(&hash[2..])
    }

    /// Store content, returning its hash. Identical content is stored once.
    pub fn put_blob(&self, bytes: &[u8]) -> Result<String> {
        let hash = blake3::hash(bytes).to_hex().to_string();
        let path = self.blob_path(&hash);
        if !path.exists() {
            fs::create_dir_all(path.parent().unwrap())?;
            let compressed = zstd::encode_all(bytes, 3)?;
            let tmp = path.with_extension("tmp");
            fs::write(&tmp, compressed)?;
            fs::rename(&tmp, &path)?;
        }
        Ok(hash)
    }

    pub fn get_blob(&self, hash: &str) -> Result<Vec<u8>> {
        let path = self.blob_path(hash);
        let compressed =
            fs::read(&path).with_context(|| format!("missing blob {hash}"))?;
        Ok(zstd::decode_all(&compressed[..])?)
    }
}

/// What a file looks like at some point in the timeline.
#[derive(Clone, Debug, PartialEq)]
pub struct FileState {
    pub hash: Option<String>,
    pub size: Option<u64>,
}

/// Apply one event to a path → state map.
pub fn apply(state: &mut BTreeMap<String, FileState>, ev: &Event) {
    let fs_of = |ev: &Event| FileState {
        hash: ev.hash.clone(),
        size: ev.size,
    };
    match ev.kind {
        Kind::Init | Kind::Create | Kind::Modify => {
            if let Some(p) = &ev.path {
                state.insert(p.clone(), fs_of(ev));
            }
        }
        Kind::Delete => {
            if let Some(p) = &ev.path {
                state.remove(p);
            }
        }
        Kind::Rename => {
            if let Some(f) = &ev.from {
                state.remove(f);
            }
            if let Some(p) = &ev.path {
                state.insert(p.clone(), fs_of(ev));
            }
        }
        Kind::SessionStart | Kind::SessionEnd | Kind::Mark | Kind::Request | Kind::Tool => {}
    }
}

/// Directory state after applying events[0..=upto].
pub fn state_at(events: &[Event], upto: usize) -> BTreeMap<String, FileState> {
    let mut state = BTreeMap::new();
    for ev in events.iter().take(upto + 1) {
        apply(&mut state, ev);
    }
    state
}

pub fn is_text(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(8192)];
    !head.contains(&0) && std::str::from_utf8(bytes).is_ok()
}
