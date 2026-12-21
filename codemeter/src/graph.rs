//! Call graph over the functions of one snapshot. Calls are matched by name,
//! which is approximate but language-agnostic and deterministic:
//! a call resolves to a function of that name in the same file, else in the
//! same module, else to the only function of that name anywhere. Calls that
//! stay ambiguous or leave the codebase add no edge.

use crate::facts::FileFacts;
use std::collections::{BTreeMap, BTreeSet};

pub struct CallGraph {
    /// Callees of each function, by global index (snapshot order).
    pub edges: Vec<BTreeSet<usize>>,
    pub callers: Vec<BTreeSet<usize>>,
    /// Strongly connected component of each function.
    pub comp: Vec<usize>,
    pub comp_size: Vec<usize>,
    /// Longest call chain starting at each function, counted in frames
    /// (a function that calls nothing local has depth 1). A recursive cycle
    /// counts as one frame.
    pub depth: Vec<usize>,
    /// Next function on the deepest chain, to explain a depth.
    pub next_on_chain: Vec<Option<usize>>,
    pub self_loops: usize,
    pub ambiguous_calls: usize,
    pub resolved_calls: usize,
    pub module_of: Vec<String>,
    pub names: Vec<String>,
}

impl CallGraph {
    pub fn build(files: &[FileFacts]) -> CallGraph {
        let mut by_name: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        let mut file_of = Vec::new();
        let mut module_of = Vec::new();
        let mut names = Vec::new();
        let mut is_method = Vec::new();
        let mut i = 0;
        for f in files {
            for func in &f.functions {
                by_name.entry(func.name.as_str()).or_default().push(i);
                file_of.push(f.path.as_str());
                module_of.push(f.module.clone());
                names.push(format!("{}:{}", f.path, func.qualname));
                is_method.push(func.method);
                i += 1;
            }
        }
        let n = i;
        let mut edges = vec![BTreeSet::new(); n];
        let mut ambiguous_calls = 0;
        let mut resolved_calls = 0;
        let mut self_loops = 0;
        let mut i = 0;
        for f in files {
            for func in &f.functions {
                for call in &func.calls {
                    let Some(all) = by_name.get(call.name.as_str()) else { continue };
                    let mut cands: Vec<usize> =
                        all.iter().copied().filter(|&c| !call.method_only || is_method[c]).collect();
                    if cands.is_empty() {
                        continue;
                    }
                    // `report::measure` prefers measure() in report.rs or in
                    // a type or folder named `report`. A call on some other
                    // receiver (`buf.end()`) is only linked when the name is
                    // unique, since the receiver's type is unknown.
                    let qualifier = call
                        .qualifier
                        .as_deref()
                        .filter(|q| !matches!(*q, "self" | "this" | "Self" | "super" | "crate" | "cls"));
                    if let Some(q) = qualifier {
                        let hits: Vec<usize> = cands.iter().copied().filter(|&c| owner_matches(&names[c], q)).collect();
                        if hits.is_empty() {
                            if cands.len() == 1 && !COMMON_METHODS.contains(&call.name.as_str()) {
                                resolved_calls += 1;
                                edges[i].insert(cands[0]);
                            } else {
                                ambiguous_calls += 1;
                            }
                            continue;
                        }
                        cands = hits;
                    }
                    let same_file: Vec<usize> =
                        cands.iter().copied().filter(|&c| file_of[c] == f.path).collect();
                    let same_mod: Vec<usize> =
                        cands.iter().copied().filter(|&c| module_of[c] == f.module).collect();
                    let target = if same_file.len() == 1 {
                        Some(same_file[0])
                    } else if same_file.is_empty() && same_mod.len() == 1 {
                        Some(same_mod[0])
                    } else if same_file.is_empty() && same_mod.is_empty() && cands.len() == 1 {
                        Some(cands[0])
                    } else {
                        None
                    };
                    match target {
                        Some(t) => {
                            resolved_calls += 1;
                            if t == i {
                                self_loops += 1;
                            }
                            edges[i].insert(t);
                        }
                        None => ambiguous_calls += 1,
                    }
                }
                i += 1;
            }
        }
        let mut callers = vec![BTreeSet::new(); n];
        for (a, outs) in edges.iter().enumerate() {
            for &b in outs {
                callers[b].insert(a);
            }
        }
        let (comp, comps) = tarjan(&edges);
        let mut comp_size = vec![0; comps.len()];
        for &c in &comp {
            comp_size[c] += 1;
        }
        // Tarjan yields components callees-first, so one pass is enough.
        let mut comp_depth = vec![1usize; comps.len()];
        let mut comp_next: Vec<Option<usize>> = vec![None; comps.len()];
        for (c, members) in comps.iter().enumerate() {
            for &m in members {
                for &t in &edges[m] {
                    let tc = comp[t];
                    if tc != c && comp_depth[tc] + 1 > comp_depth[c] {
                        comp_depth[c] = comp_depth[tc] + 1;
                        comp_next[c] = Some(t);
                    }
                }
            }
        }
        let depth = (0..n).map(|v| comp_depth[comp[v]]).collect();
        let next_on_chain = (0..n).map(|v| comp_next[comp[v]]).collect();
        CallGraph {
            edges,
            callers,
            comp,
            comp_size,
            depth,
            next_on_chain,
            self_loops,
            ambiguous_calls,
            resolved_calls,
            module_of,
            names,
        }
    }

    pub fn chain_from(&self, start: usize) -> Vec<String> {
        let mut out = vec![self.names[start].clone()];
        let mut cur = start;
        while let Some(next) = self.next_on_chain[cur] {
            out.push(self.names[next].clone());
            cur = next;
        }
        out
    }

    /// Recursive cycles: components with more than one function, plus
    /// functions that call themselves.
    pub fn cycle_count(&self) -> usize {
        self.comp_size.iter().filter(|&&s| s > 1).count() + self.self_loops
    }

    pub fn cross_module_edges(&self) -> usize {
        self.edges
            .iter()
            .enumerate()
            .map(|(a, outs)| outs.iter().filter(|&&b| self.module_of[a] != self.module_of[b]).count())
            .sum()
    }
}

/// Method names so common in standard libraries that a call on an unknown
/// receiver almost never means the one local function of that name.
const COMMON_METHODS: &[&str] = &[
    "new", "get", "set", "len", "push", "pop", "next", "end", "begin", "start", "stop", "write", "read",
    "close", "open", "map", "iter", "into", "from", "clone", "insert", "remove", "contains", "append",
    "add", "update", "reset", "run", "call", "apply", "send", "flush", "finish", "build", "parse",
    "format", "join", "split", "is_empty", "unwrap", "as_ref", "as_str", "to_string", "fmt", "eq",
    "cmp", "hash", "drop", "default", "keys", "values", "items", "filter", "find", "sort", "clear",
    "copy", "toString", "equals", "hashCode", "forEach", "then", "catch", "emit", "on", "off", "size",
    "count", "match", "matched", "replace", "load", "save", "init", "handle", "process", "execute",
];

/// Does `path:Owner::name` belong to something called `q` (file stem, folder
/// or enclosing type)?
fn owner_matches(full: &str, q: &str) -> bool {
    let (path, qual) = full.split_once(':').unwrap_or((full, ""));
    let mut parts = path.trim_end_matches(|c| c != '.').trim_end_matches('.').split('/').rev();
    let stem = parts.next().unwrap_or("");
    let dir = parts.next().unwrap_or("");
    let qual = qual.replace("::", ".");
    let owner = qual.rsplit('.').nth(1).unwrap_or("");
    stem == q || dir == q || owner == q
}

/// Iterative Tarjan SCC. Returns the component of each vertex and the
/// members of each component, in reverse topological order.
fn tarjan(edges: &[BTreeSet<usize>]) -> (Vec<usize>, Vec<Vec<usize>>) {
    let n = edges.len();
    let mut index = vec![usize::MAX; n];
    let mut low = vec![0; n];
    let mut on_stack = vec![false; n];
    let mut stack = Vec::new();
    let mut comp = vec![usize::MAX; n];
    let mut comps: Vec<Vec<usize>> = Vec::new();
    let mut counter = 0;
    let adj: Vec<Vec<usize>> = edges.iter().map(|s| s.iter().copied().collect()).collect();

    for root in 0..n {
        if index[root] != usize::MAX {
            continue;
        }
        let mut call: Vec<(usize, usize)> = vec![(root, 0)];
        index[root] = counter;
        low[root] = counter;
        counter += 1;
        stack.push(root);
        on_stack[root] = true;
        while let Some(&mut (v, ref mut pos)) = call.last_mut() {
            if *pos < adj[v].len() {
                let w = adj[v][*pos];
                *pos += 1;
                if index[w] == usize::MAX {
                    index[w] = counter;
                    low[w] = counter;
                    counter += 1;
                    stack.push(w);
                    on_stack[w] = true;
                    call.push((w, 0));
                } else if on_stack[w] {
                    low[v] = low[v].min(index[w]);
                }
            } else {
                call.pop();
                if let Some(&(parent, _)) = call.last() {
                    low[parent] = low[parent].min(low[v]);
                }
                if low[v] == index[v] {
                    let id = comps.len();
                    let mut members = Vec::new();
                    loop {
                        let w = stack.pop().expect("tarjan stack");
                        on_stack[w] = false;
                        comp[w] = id;
                        members.push(w);
                        if w == v {
                            break;
                        }
                    }
                    members.sort_unstable();
                    comps.push(members);
                }
            }
        }
    }
    (comp, comps)
}
