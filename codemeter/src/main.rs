use codemeter::{mcp, report, text};

use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::process::ExitCode;

/// Deterministic, language-agnostic structural code metrics.
/// Built for gates on agent-written changes and for models to call as a tool.
#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(clap::Args, Clone)]
struct Common {
    /// Folder to scan (a repo or a subfolder of one).
    #[arg(default_value = ".")]
    path: PathBuf,
    /// Metric ids to compute (repeatable). Default: all static metrics.
    #[arg(short, long = "metric")]
    metrics: Vec<String>,
    /// How many worst items to list per metric.
    #[arg(long, default_value_t = 5)]
    top: usize,
    /// Config file. Default: codemeter.toml in the scanned folder, if any.
    #[arg(long)]
    config: Option<PathBuf>,
    /// Print JSON instead of text.
    #[arg(long)]
    json: bool,
}

#[derive(Subcommand)]
enum Cmd {
    /// Measure the folder as it is now.
    Measure(Common),
    /// Compare against a git base: metric deltas, changed functions, gates.
    /// Exit code 1 when a gate fails.
    Compare {
        #[command(flatten)]
        common: Common,
        /// Base revision.
        #[arg(long, default_value = "main")]
        base: String,
        /// Head revision. Default: the working tree, uncommitted edits included.
        #[arg(long)]
        head: Option<String>,
    },
    /// List the available metrics.
    Metrics {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Run as an MCP server on stdio.
    Mcp,
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("codemeter: {e:#}");
            ExitCode::from(2)
        }
    }
}

fn run() -> anyhow::Result<ExitCode> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Measure(c) => {
            let v = report::measure(&request(&c))?;
            print(&v, c.json, text::measure);
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Compare { common, base, head } => {
            let r = report::compare(&report::CompareRequest { req: request(&common), base, head })?;
            print(&r.report, common.json, text::compare);
            Ok(if r.passed { ExitCode::SUCCESS } else { ExitCode::from(1) })
        }
        Cmd::Metrics { path, json } => {
            let v = mcp::list_metrics(&path)?;
            print(&v, json, text::metric_list);
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Mcp => {
            mcp::serve()?;
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn request(c: &Common) -> report::Request {
    report::Request { root: c.path.clone(), metrics: c.metrics.clone(), top: c.top, config_path: c.config.clone() }
}

fn print(v: &serde_json::Value, json: bool, render: fn(&serde_json::Value) -> String) {
    if json {
        println!("{}", serde_json::to_string_pretty(v).expect("json"));
    } else {
        print!("{}", render(v));
    }
}
