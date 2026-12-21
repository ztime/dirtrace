//! The recorder: watch a directory and append every change to the store.
//!
//! Watcher events are used only as hints ("something under this path changed").
//! For each hinted path we stat and hash the file and compare with what we last
//! recorded, so the log reflects real content changes regardless of how the OS
//! reports them. A periodic rescan catches anything the watcher dropped.

use crate::store::{self, Event, Kind, Store};
use anyhow::{Context, Result};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use ignore::overrides::{Override, OverrideBuilder};
use notify::{RecursiveMode, Watcher};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

pub struct Options {
    pub root: PathBuf,
    pub store: PathBuf,
    pub excludes: Vec<String>,
    pub gitignore: bool,
    pub debounce: Duration,
    pub max_batch: Duration,
    pub rescan: Duration,
    pub max_size: u64,
    pub quiet: bool,
}

/// Decides which paths are recorded.
///
/// `.gitignore` files are honoured at every level, so a folder of several
/// repositories works: each repository's own `.gitignore` and
/// `.git/info/exclude` apply below it. Matchers are loaded on first use and
/// reloaded when a `.gitignore` changes.
struct Filter {
    root: PathBuf,
    store_rel: Option<String>,
    gitignore: bool,
    ignores: Mutex<HashMap<String, Option<Arc<Gitignore>>>>,
    excludes: Option<Override>,
}

impl Filter {
    fn new(root: &Path, store: &Path, opts: &Options) -> Result<Filter> {
        let store_rel = store
            .strip_prefix(root)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"));
        let excludes = if opts.excludes.is_empty() {
            None
        } else {
            let mut b = OverrideBuilder::new(root);
            for g in &opts.excludes {
                b.add(&format!("!{g}"))?;
            }
            Some(b.build()?)
        };
        Ok(Filter {
            root: root.to_path_buf(),
            store_rel,
            gitignore: opts.gitignore,
            ignores: Mutex::new(HashMap::new()),
            excludes,
        })
    }

    /// The ignore rules defined in directory `dir` ("" = root), if any.
    fn matcher(&self, dir: &str) -> Option<Arc<Gitignore>> {
        let mut cache = self.ignores.lock().unwrap();
        cache
            .entry(dir.to_string())
            .or_insert_with(|| {
                let abs = if dir.is_empty() { self.root.clone() } else { self.root.join(dir) };
                let files: Vec<PathBuf> = [abs.join(".gitignore"), abs.join(".git/info/exclude")]
                    .into_iter()
                    .filter(|f| f.is_file())
                    .collect();
                if files.is_empty() {
                    return None;
                }
                let mut b = GitignoreBuilder::new(&abs);
                for f in files {
                    b.add(f);
                }
                b.build().ok().map(Arc::new)
            })
            .clone()
    }

    /// Drop cached rules for a directory whose `.gitignore` changed.
    fn forget(&self, dir: &str) {
        self.ignores.lock().unwrap().remove(dir);
    }

    /// `rel` uses forward slashes and is relative to the root ("" = root).
    fn ignored(&self, rel: &str, is_dir: bool) -> bool {
        if rel.is_empty() {
            return false;
        }
        if rel.split('/').any(|c| c == ".git") {
            return true;
        }
        if let Some(s) = &self.store_rel {
            if s.is_empty() || rel == s || rel.starts_with(&format!("{s}/")) {
                return true;
            }
        }
        if let Some(ov) = &self.excludes {
            if ov.matched(rel, is_dir).is_ignore() {
                return true;
            }
        }
        if self.gitignore {
            // Deeper rules win, as in git.
            let parts: Vec<&str> = rel.split('/').collect();
            let mut ignored = false;
            for i in 0..parts.len() {
                if let Some(gi) = self.matcher(&parts[..i].join("/")) {
                    let m = gi.matched_path_or_any_parents(parts[i..].join("/"), is_dir);
                    if m.is_ignore() {
                        ignored = true;
                    } else if m.is_whitelist() {
                        ignored = false;
                    }
                }
            }
            return ignored;
        }
        false
    }
}

#[derive(Clone)]
struct Known {
    hash: Option<String>,
    size: u64,
    mtime: Option<SystemTime>,
}

struct Recorder {
    root: PathBuf,
    store: Store,
    filter: Filter,
    known: HashMap<String, Known>,
    max_size: u64,
    quiet: bool,
    /// True during the very first scan of a new store: files become `init`.
    initial: bool,
    /// Time of the first event in the store, for relative timestamps.
    start_ms: u64,
}

fn rel_of(root: &Path, abs: &Path) -> Option<String> {
    abs.strip_prefix(root)
        .ok()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
}

impl Recorder {
    /// Check one path (file, directory or vanished) and return change events.
    fn check(&mut self, rel: &str, out: &mut Vec<Event>) {
        let abs = if rel.is_empty() {
            self.root.clone()
        } else {
            self.root.join(rel)
        };
        match fs::symlink_metadata(&abs) {
            Ok(m) if m.is_file() => {
                if !self.filter.ignored(rel, false) {
                    self.check_file(rel, &abs, &m, out);
                }
                // A directory may have been replaced by a file.
                self.delete_under(rel, &BTreeSet::new(), out);
            }
            Ok(m) if m.is_dir() => {
                if self.filter.ignored(rel, true) {
                    return;
                }
                let mut seen = BTreeSet::new();
                self.walk(&abs, &mut seen, out);
                if self.known.contains_key(rel) {
                    self.delete(rel, out);
                }
                self.delete_under(rel, &seen, out);
            }
            // Gone, or a symlink / special file (not recorded).
            _ => {
                if self.known.contains_key(rel) {
                    self.delete(rel, out);
                }
                self.delete_under(rel, &BTreeSet::new(), out);
            }
        }
    }

    fn walk(&mut self, dir: &Path, seen: &mut BTreeSet<String>, out: &mut Vec<Event>) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let abs = e.path();
            let Some(rel) = rel_of(&self.root, &abs) else { continue };
            let Ok(m) = fs::symlink_metadata(&abs) else { continue };
            if m.is_dir() {
                if !self.filter.ignored(&rel, true) {
                    self.walk(&abs, seen, out);
                }
            } else if m.is_file() && !self.filter.ignored(&rel, false) {
                seen.insert(rel.clone());
                self.check_file(&rel, &abs, &m, out);
            }
        }
    }

    /// Delete every known file below `prefix` that is not in `keep`.
    fn delete_under(&mut self, prefix: &str, keep: &BTreeSet<String>, out: &mut Vec<Event>) {
        let pre = if prefix.is_empty() {
            String::new()
        } else {
            format!("{prefix}/")
        };
        let mut gone: Vec<String> = self
            .known
            .keys()
            .filter(|k| k.starts_with(&pre) && !keep.contains(*k))
            .cloned()
            .collect();
        gone.sort();
        for k in gone {
            self.delete(&k, out);
        }
    }

    fn delete(&mut self, rel: &str, out: &mut Vec<Event>) {
        if let Some(k) = self.known.remove(rel) {
            let mut ev = Event::new(Kind::Delete);
            ev.path = Some(rel.to_string());
            ev.prev = k.hash.clone();
            if let Some(h) = &k.hash {
                if let Ok(bytes) = self.store.get_blob(h) {
                    if store::is_text(&bytes) {
                        ev.removed = Some(line_count(&bytes));
                    }
                }
            }
            out.push(ev);
        }
    }

    fn check_file(&mut self, rel: &str, abs: &Path, m: &fs::Metadata, out: &mut Vec<Event>) {
        if rel == ".gitignore" || rel.ends_with("/.gitignore") {
            self.filter.forget(rel.rsplit_once('/').map_or("", |(d, _)| d));
        }
        let mtime = m.modified().ok();
        let size = m.len();
        let prev = self.known.get(rel).cloned();
        if let Some(p) = &prev {
            if p.size == size && p.mtime.is_some() && p.mtime == mtime {
                return; // unchanged, skip hashing
            }
        }
        let kind = match (&prev, self.initial) {
            (None, true) => Kind::Init,
            (None, false) => Kind::Create,
            (Some(_), _) => Kind::Modify,
        };
        let mut ev = Event::new(kind);
        ev.path = Some(rel.to_string());
        ev.size = Some(size);
        ev.prev = prev.as_ref().and_then(|p| p.hash.clone());

        if size > self.max_size {
            ev.note = Some(format!("not stored: larger than {} bytes", self.max_size));
            self.known.insert(rel.to_string(), Known { hash: None, size, mtime });
            out.push(ev);
            return;
        }
        let bytes = match fs::read(abs) {
            Ok(b) => b,
            Err(_) => return, // vanished between stat and read; a later event will tell
        };
        let hash = match self.store.put_blob(&bytes) {
            Ok(h) => h,
            Err(e) => {
                eprintln!("dirtrace: could not store {rel}: {e}");
                return;
            }
        };
        if prev.as_ref().and_then(|p| p.hash.as_ref()) == Some(&hash) {
            // Touched but content identical: remember mtime, record nothing.
            self.known.insert(rel.to_string(), Known { hash: Some(hash), size, mtime });
            return;
        }
        let text = store::is_text(&bytes);
        ev.binary = !text;
        if text {
            let old = ev
                .prev
                .as_ref()
                .and_then(|h| self.store.get_blob(h).ok())
                .unwrap_or_default();
            if store::is_text(&old) {
                let (a, r) = line_delta(&old, &bytes);
                ev.added = Some(a);
                ev.removed = Some(r);
            }
        }
        ev.size = Some(bytes.len() as u64);
        ev.hash = Some(hash.clone());
        self.known.insert(
            rel.to_string(),
            Known { hash: Some(hash), size: bytes.len() as u64, mtime },
        );
        out.push(ev);
    }

    /// Turn delete+create pairs with identical content into renames, then append.
    fn commit(&mut self, mut evs: Vec<Event>) -> Result<()> {
        let mut i = 0;
        while i < evs.len() {
            if evs[i].kind == Kind::Delete && evs[i].prev.is_some() {
                let h = evs[i].prev.clone();
                if let Some(j) = evs.iter().position(|e| {
                    matches!(e.kind, Kind::Create) && e.prev.is_none() && e.hash == h
                }) {
                    let from = evs[i].path.clone();
                    evs[j].kind = Kind::Rename;
                    evs[j].from = from;
                    evs[j].added = None;
                    evs[j].removed = None;
                    evs.remove(i);
                    continue;
                }
            }
            i += 1;
        }
        let rel_start = self.start_ms;
        for ev in &evs {
            self.store.append(ev)?;
            if !self.quiet {
                eprintln!("{}", crate::view::line(ev, rel_start, None));
            }
        }
        if !evs.is_empty() {
            self.store.sync();
        }
        Ok(())
    }
}

pub fn line_count(bytes: &[u8]) -> u32 {
    let s = String::from_utf8_lossy(bytes);
    s.lines().count() as u32
}

pub fn line_delta(old: &[u8], new: &[u8]) -> (u32, u32) {
    let old = String::from_utf8_lossy(old);
    let new = String::from_utf8_lossy(new);
    let diff = similar::TextDiff::configure()
        .timeout(Duration::from_secs(2))
        .diff_lines(old.as_ref(), new.as_ref());
    let (mut a, mut r) = (0, 0);
    for c in diff.iter_all_changes() {
        match c.tag() {
            similar::ChangeTag::Insert => a += 1,
            similar::ChangeTag::Delete => r += 1,
            similar::ChangeTag::Equal => {}
        }
    }
    (a, r)
}

/// Record until Ctrl-C.
pub fn run(opts: Options) -> Result<()> {
    let stop = Arc::new(AtomicBool::new(false));
    {
        let stop = stop.clone();
        ctrlc::set_handler(move || stop.store(true, Ordering::SeqCst))?;
    }
    run_until(opts, stop)
}

/// Record until `stop` is set.
pub fn run_until(opts: Options, stop: Arc<AtomicBool>) -> Result<()> {
    let root = opts
        .root
        .canonicalize()
        .with_context(|| format!("cannot open {}", opts.root.display()))?;
    let (mut store, created) = Store::open_or_create(&opts.store, &root)?;
    if !created {
        let meta = store.meta()?;
        if Path::new(&meta.root) != root {
            eprintln!(
                "dirtrace: warning: store was recorded from {}, now watching {}",
                meta.root,
                root.display()
            );
        }
    }
    let filter = Filter::new(&root, &store.dir, &opts)?;

    // Resume: rebuild what we knew from the log. mtime is unknown, so the first
    // scan re-hashes everything and records changes made while not recording.
    let past = store.read_events()?;
    let start_ms = past.first().map(|e| e.at).unwrap_or_else(store::now_ms);
    let mut known = HashMap::new();
    for (path, st) in store::state_at(&past, past.len().saturating_sub(1)) {
        known.insert(path, Known { hash: st.hash, size: st.size.unwrap_or(0), mtime: None });
    }
    let mut ev = Event::new(Kind::SessionStart);
    ev.note = Some(root.display().to_string());
    store.append(&ev)?;

    let mut rec = Recorder {
        root: root.clone(),
        store,
        filter,
        known,
        max_size: opts.max_size,
        quiet: opts.quiet,
        initial: created,
        start_ms,
    };
    let mut out = Vec::new();
    rec.check("", &mut out);
    let n = out.len();
    rec.commit(out)?;
    rec.initial = false;
    eprintln!(
        "dirtrace: recording {} → {} ({} files tracked, {} change(s) on start).",
        root.display(),
        rec.store.dir.display(),
        rec.known.len(),
        n
    );

    let (tx, rx) = mpsc::channel::<notify::Result<notify::Event>>();
    let mut watcher = notify::recommended_watcher(tx)?;
    watcher.watch(&root, RecursiveMode::Recursive)?;

    let tick = Duration::from_millis(200);
    let mut last_rescan = Instant::now();
    while !stop.load(Ordering::SeqCst) {
        let first = match rx.recv_timeout(tick) {
            Ok(ev) => Some(ev),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        let mut dirty: BTreeSet<String> = BTreeSet::new();
        let mut full = false;
        let mut take = |res: notify::Result<notify::Event>, dirty: &mut BTreeSet<String>| match res {
            Ok(ev) => {
                if ev.need_rescan() {
                    full = true;
                }
                for p in ev.paths {
                    if let Some(rel) = rel_of(&root, &p) {
                        if !rec.filter.ignored(&rel, false) || rel.is_empty() {
                            dirty.insert(rel);
                        }
                    }
                }
            }
            Err(_) => full = true,
        };
        if let Some(ev) = first {
            take(ev, &mut dirty);
            // Debounce: keep collecting until quiet, but never longer than max_batch,
            // so a file written continuously still shows its intermediate states.
            let batch_start = Instant::now();
            while batch_start.elapsed() < opts.max_batch {
                match rx.recv_timeout(opts.debounce) {
                    Ok(ev) => take(ev, &mut dirty),
                    Err(_) => break,
                }
            }
        }
        if !opts.rescan.is_zero() && last_rescan.elapsed() >= opts.rescan {
            full = true;
        }
        let mut out = Vec::new();
        if full {
            rec.check("", &mut out);
            last_rescan = Instant::now();
        } else {
            // Drop paths covered by a dirty ancestor directory.
            let mut last: Option<String> = None;
            for rel in dirty {
                if let Some(l) = &last {
                    if rel.starts_with(&format!("{l}/")) {
                        continue;
                    }
                }
                rec.check(&rel, &mut out);
                last = Some(rel);
            }
        }
        rec.commit(out)?;
    }

    // Final sweep so nothing written just before Ctrl-C is lost.
    let mut out = Vec::new();
    rec.check("", &mut out);
    rec.commit(out)?;
    rec.store.append(&Event::new(Kind::SessionEnd))?;
    rec.store.sync();
    eprintln!("dirtrace: stopped.");
    Ok(())
}
