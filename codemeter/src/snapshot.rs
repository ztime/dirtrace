//! A snapshot is every source file under a root, parsed into facts, plus the
//! call graph built from them. Metrics read snapshots; they never read files.

use crate::facts::{self, FileFacts, Function};
use crate::graph::CallGraph;
use crate::lang;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum ModuleBy {
    /// A module is a directory (Go packages, Python packages, JS folders).
    #[default]
    Dir,
    /// A module is a file (Rust modules, Python modules).
    File,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ScanOptions {
    pub module_by: ModuleBy,
    pub include_tests: bool,
    /// Path substrings to leave out, on top of .gitignore.
    pub exclude: Vec<String>,
}

pub struct Snapshot {
    pub files: Vec<FileFacts>,
    pub graph: CallGraph,
}

impl Snapshot {
    pub fn functions(&self) -> impl Iterator<Item = &Function> {
        self.files.iter().flat_map(|f| f.functions.iter())
    }

    pub fn function_count(&self) -> usize {
        self.files.iter().map(|f| f.functions.len()).sum()
    }
}

pub fn scan(root: &Path, _label: &str, opts: &ScanOptions) -> anyhow::Result<Snapshot> {
    let root = root.canonicalize()?;
    let mut paths: Vec<PathBuf> = Vec::new();
    let walker = ignore::WalkBuilder::new(&root)
        .hidden(true)
        .git_ignore(true)
        .require_git(false)
        .sort_by_file_path(|a, b| a.cmp(b))
        .build();
    for entry in walker {
        let entry = entry?;
        if entry.file_type().is_some_and(|t| t.is_file()) {
            paths.push(entry.into_path());
        }
    }

    let mut files = Vec::new();
    for path in paths {
        let rel = rel_path(&root, &path);
        let Some(lang) = lang::detect(&rel) else { continue };
        if rel.ends_with(".d.ts") || is_vendored(&rel) {
            continue;
        }
        if !opts.include_tests && is_test_path(&rel) {
            continue;
        }
        if opts.exclude.iter().any(|x| rel.contains(x.as_str())) {
            continue;
        }
        let src = std::fs::read(&path)?;
        let module = module_of(&rel, opts.module_by);
        files.push(facts::parse_file(&rel, &module, lang, &src)?);
    }
    let graph = CallGraph::build(&files);
    Ok(Snapshot {
        files,
        graph,
    })
}

/// Runs the scan on a thread with a large stack: syntax trees of generated
/// code can be very deep and the walk is recursive.
pub fn scan_big_stack(root: PathBuf, label: String, opts: ScanOptions) -> anyhow::Result<Snapshot> {
    std::thread::Builder::new()
        .stack_size(256 * 1024 * 1024)
        .spawn(move || scan(&root, &label, &opts))?
        .join()
        .map_err(|_| anyhow::anyhow!("scanner thread panicked"))?
}

fn rel_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn module_of(rel: &str, by: ModuleBy) -> String {
    match by {
        ModuleBy::File => rel.to_string(),
        ModuleBy::Dir => match rel.rfind('/') {
            Some(i) => rel[..i].to_string(),
            None => ".".to_string(),
        },
    }
}

fn is_vendored(rel: &str) -> bool {
    rel.split('/').any(|seg| {
        matches!(
            seg,
            "node_modules" | "vendor" | "target" | "dist" | "build" | "__pycache__" | ".venv" | "venv"
        )
    })
}

pub fn is_test_path(rel: &str) -> bool {
    let file = rel.rsplit('/').next().unwrap_or(rel);
    let in_test_dir = rel
        .split('/')
        .any(|seg| matches!(seg, "tests" | "test" | "__tests__" | "testdata" | "benches" | "spec"));
    in_test_dir
        || file.starts_with("test_")
        || file.ends_with("_test.go")
        || file.ends_with("_test.py")
        || file.ends_with("Test.java")
        || file.contains(".test.")
        || file.contains(".spec.")
        || file == "conftest.py"
        || file == "tests.rs"
}
