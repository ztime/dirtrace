//! dirtrace: record every change in a directory, then replay it.

mod activity;
mod agents;
mod html;
mod mcp;
mod record;
mod serve;
mod store;
mod view;

use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Parser)]
#[command(name = "dirtrace", version, about = "Record every change in a directory over time, then replay it.")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(clap::Args)]
struct StoreArg {
    /// Recording store directory. Defaults to $DIRTRACE_STORE, or the only *.dirtrace in the current directory.
    #[arg(short, long, env = "DIRTRACE_STORE")]
    store: Option<PathBuf>,
}

#[derive(clap::Args)]
struct Select {
    /// Only events whose path contains this text (markers are always kept).
    #[arg(short, long)]
    path: Option<String>,
    /// First event number to include.
    #[arg(long)]
    from: Option<usize>,
    /// Last event number to include.
    #[arg(long)]
    to: Option<usize>,
    /// Hide the baseline `init` events for files that existed when recording began.
    #[arg(long)]
    no_init: bool,
}

#[derive(clap::Args)]
struct Point {
    /// Event number (default: the last event).
    seq: Option<usize>,
    /// Instead of an event number, a time from the start: 90, 90s, 1:30, 2m, 1500ms.
    #[arg(long, conflicts_with = "seq")]
    at: Option<String>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Watch a directory and record every change until Ctrl-C. Re-running on the same store resumes it.
    Record {
        /// Directory to watch.
        dir: PathBuf,
        /// Where to keep the recording (default: ./<dir name>.dirtrace). Put it outside the watched directory so the agent never sees it.
        #[arg(short, long, env = "DIRTRACE_STORE")]
        store: Option<PathBuf>,
        /// Glob to leave out (repeatable), e.g. -x 'target/**' -x '*.log'.
        #[arg(short = 'x', long = "exclude")]
        excludes: Vec<String>,
        /// Record files even if the directory's .gitignore excludes them.
        #[arg(long)]
        no_gitignore: bool,
        /// Quiet period that ends a batch of writes, in milliseconds.
        #[arg(long, default_value_t = 75)]
        debounce_ms: u64,
        /// Longest a batch may keep growing while writes continue, in milliseconds.
        #[arg(long, default_value_t = 300)]
        max_batch_ms: u64,
        /// Full rescan interval in seconds, to catch anything the OS watcher missed (0 = off).
        #[arg(long, default_value_t = 10)]
        rescan_secs: u64,
        /// Files bigger than this many bytes are logged but their content is not stored.
        #[arg(long, default_value_t = 20 * 1024 * 1024)]
        max_size: u64,
        /// Don't print events as they are recorded.
        #[arg(short, long)]
        quiet: bool,
    },
    /// Record a folder (one repository or a folder of them), import Claude Code and opencode
    /// token usage as it happens, and serve MCP tools and a live web overview until Ctrl-C.
    Serve {
        /// Folder to watch, e.g. ~/code with all your repositories in it.
        #[arg(default_value = ".")]
        dir: PathBuf,
        /// Where to keep the recording (default: ./<dir name>.dirtrace). Keep it outside the watched folder.
        #[arg(short, long, env = "DIRTRACE_STORE")]
        store: Option<PathBuf>,
        /// Address for the web page and MCP endpoint. Keep it on localhost.
        #[arg(long, default_value = "127.0.0.1:7357")]
        addr: String,
        /// Glob to leave out (repeatable). Each repository's .gitignore is honoured already.
        #[arg(short = 'x', long = "exclude")]
        excludes: Vec<String>,
        /// Record files even if a .gitignore excludes them.
        #[arg(long)]
        no_gitignore: bool,
        /// Don't import token usage from Claude Code and opencode.
        #[arg(long)]
        no_agents: bool,
        /// How often to look for new agent activity, in seconds.
        #[arg(long, default_value_t = 2.0)]
        poll_secs: f64,
        /// Full rescan interval in seconds (0 = off).
        #[arg(long, default_value_t = 10)]
        rescan_secs: u64,
        /// Print every event as it is recorded.
        #[arg(short, long)]
        verbose: bool,
    },
    /// Import Claude Code and opencode token usage and tool calls into an existing recording
    /// (sessions run inside its folder since it was created, or since --since).
    Import {
        #[command(flatten)]
        store: StoreArg,
        /// Look this far back instead: 30m, 2h, 7d.
        #[arg(long)]
        since: Option<String>,
    },
    /// Add a marker to the timeline, e.g. `dirtrace mark "turn 3: fix tests"`. Safe while recording.
    Mark {
        text: String,
        #[command(flatten)]
        store: StoreArg,
    },
    /// List the timeline.
    Log {
        #[command(flatten)]
        store: StoreArg,
        #[command(flatten)]
        select: Select,
        /// One JSON object per line (with seq and t_ms), for scripts and models.
        #[arg(long)]
        json: bool,
    },
    /// Show one event and its diff.
    Show {
        seq: usize,
        #[command(flatten)]
        store: StoreArg,
    },
    /// Play the timeline back in the terminal with its original pacing.
    Replay {
        #[command(flatten)]
        store: StoreArg,
        #[command(flatten)]
        select: Select,
        /// Playback speed multiplier.
        #[arg(long, default_value_t = 10.0)]
        speed: f64,
        /// Longest pause between two events, in seconds.
        #[arg(long, default_value_t = 2.0)]
        max_gap: f64,
        /// Print each change's diff as it plays.
        #[arg(short, long)]
        diff: bool,
    },
    /// Rebuild the directory as it was at an event or time.
    Checkout {
        #[command(flatten)]
        point: Point,
        /// Destination directory (must be empty unless --force).
        #[arg(short, long)]
        out: PathBuf,
        #[arg(long)]
        force: bool,
        #[command(flatten)]
        store: StoreArg,
    },
    /// List the files that existed at an event or time.
    Files {
        #[command(flatten)]
        point: Point,
        #[command(flatten)]
        store: StoreArg,
    },
    /// Print a file's content at an event or time.
    Cat {
        path: String,
        #[command(flatten)]
        point: Point,
        #[command(flatten)]
        store: StoreArg,
    },
    /// Write a self-contained HTML replay with a time graph, scrubber and diffs.
    Html {
        /// Output file.
        #[arg(short, long, default_value = "replay.html")]
        out: PathBuf,
        /// Don't embed file contents (diffs only); keeps the file small.
        #[arg(long)]
        no_content: bool,
        /// Skip embedding content and diffs for files larger than this many bytes.
        #[arg(long, default_value_t = 1024 * 1024)]
        max_blob: u64,
        #[command(flatten)]
        store: StoreArg,
    },
}

fn find_store(arg: &StoreArg) -> Result<store::Store> {
    if let Some(s) = &arg.store {
        return store::Store::open(s);
    }
    let found: Vec<PathBuf> = std::fs::read_dir(".")?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir() && p.extension().is_some_and(|e| e == "dirtrace"))
        .collect();
    match found.len() {
        1 => store::Store::open(&found[0]),
        0 => bail!("no store given: pass --store or set DIRTRACE_STORE"),
        _ => bail!("several *.dirtrace stores here; pick one with --store"),
    }
}

fn default_store(dir: &Path) -> PathBuf {
    let name = dir
        .canonicalize()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "recording".into());
    PathBuf::from(format!("{name}.dirtrace"))
}

fn sel(s: Select) -> view::Filter {
    view::Filter { path: s.path, from: s.from, to: s.to, no_init: s.no_init }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Record { dir, store, excludes, no_gitignore, debounce_ms, max_batch_ms, rescan_secs, max_size, quiet } => {
            let store = store.unwrap_or_else(|| default_store(&dir));
            record::run(record::Options {
                root: dir,
                store,
                excludes,
                gitignore: !no_gitignore,
                debounce: Duration::from_millis(debounce_ms),
                max_batch: Duration::from_millis(max_batch_ms),
                rescan: Duration::from_secs(rescan_secs),
                max_size,
                quiet,
            })
        }
        Cmd::Serve { dir, store, addr, excludes, no_gitignore, no_agents, poll_secs, rescan_secs, verbose } => {
            let store = store.unwrap_or_else(|| default_store(&dir));
            serve::run(serve::Options {
                record: record::Options {
                    root: dir,
                    store,
                    excludes,
                    gitignore: !no_gitignore,
                    debounce: Duration::from_millis(75),
                    max_batch: Duration::from_millis(300),
                    rescan: Duration::from_secs(rescan_secs),
                    max_size: 20 * 1024 * 1024,
                    quiet: !verbose,
                },
                addr,
                agents: !no_agents,
                poll: Duration::from_secs_f64(poll_secs.max(0.2)),
            })
        }
        Cmd::Import { store, since } => {
            let mut s = find_store(&store)?;
            let meta = s.meta()?;
            let since = match since {
                Some(x) => store::now_ms().saturating_sub(
                    activity::parse_ago(&x).ok_or_else(|| anyhow::anyhow!("bad --since: {x}"))?,
                ),
                None => meta.created,
            };
            let root = PathBuf::from(&meta.root);
            let n = agents::import_once(&mut s, &agents::Scope { root, since })?;
            eprintln!("dirtrace: imported {n} agent event(s) for {}", meta.root);
            Ok(())
        }
        Cmd::Mark { text, store } => {
            let mut s = find_store(&store)?;
            let mut ev = store::Event::new(store::Kind::Mark);
            ev.note = Some(text);
            s.append(&ev)
        }
        Cmd::Log { store, select, json } => view::log(&find_store(&store)?, &sel(select), json),
        Cmd::Show { seq, store } => view::show(&find_store(&store)?, seq),
        Cmd::Replay { store, select, speed, max_gap, diff } => view::replay(
            &find_store(&store)?,
            &sel(select),
            &view::ReplayOpts { speed, max_gap: Duration::from_secs_f64(max_gap), diffs: diff },
        ),
        Cmd::Checkout { point, out, force, store } => {
            let s = find_store(&store)?;
            let idx = view::resolve(&s.read_events()?, point.seq, point.at.as_deref())?;
            let n = view::checkout(&s, idx, &out, force)?;
            eprintln!("dirtrace: wrote {n} files as of event #{idx} to {}", out.display());
            Ok(())
        }
        Cmd::Files { point, store } => {
            let s = find_store(&store)?;
            let idx = view::resolve(&s.read_events()?, point.seq, point.at.as_deref())?;
            view::files(&s, idx)
        }
        Cmd::Cat { path, point, store } => {
            let s = find_store(&store)?;
            let idx = view::resolve(&s.read_events()?, point.seq, point.at.as_deref())?;
            view::cat(&s, idx, &path)
        }
        Cmd::Html { out, no_content, max_blob, store } => {
            let s = find_store(&store)?;
            html::export(&s, &out, max_blob, !no_content)?;
            eprintln!("dirtrace: wrote {}", out.display());
            Ok(())
        }
    }
}
