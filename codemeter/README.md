# codemeter

Deterministic, language-agnostic structural code metrics, built to gate
agent-written changes and to be called by models as a tool (CLI with JSON, or
an MCP server). No model is involved in any number it reports.

Languages: Rust, Python, JavaScript, TypeScript/TSX, Go, Java.

## Metrics

| id | headline | better | what it catches |
|---|---|---|---|
| `call_graph_depth` | longest local call chain, in frames | lower | deep call stacks an agent must trace |
| `module_depth` | SLOC / interface size, over modules with a public interface | higher | shallow modules, interface growing faster than the body (APOSD) |
| `structural_erosion` | mass of functions with CC > 10 / total mass, mass = CC·√SLOC | lower | complexity piling into god-functions (SlopCodeBench) |
| `surviving_mutants` | mutants in the diff that no test kills | lower | tests that pass but assert nothing. Opt-in backup, runs `cargo mutants --in-diff` |

Details for each metric name the worst offenders (deepest chains with the full
call path, shallowest modules, heaviest functions).

`compare` also lists added, modified and removed functions with CC, SLOC,
mass and call depth, base vs head, and the modules whose size or interface
changed.

Definitions:
- **CC**: 1 + branches (`if`, `elif`/`else if`, loops, `case`/match arms
  beyond the first, `catch`/`except`, ternaries, `&&`/`||`/`and`/`or`,
  comprehension `for`/`if`). Closures and lambdas count toward the enclosing
  function; named nested functions are measured on their own.
- **SLOC**: lines holding code, so no blanks or comments.
  Nested named functions are excluded from their parent.
- **Call graph**: calls are matched by name. `foo()` resolves to `foo` in the same
  file, then the same module, then the only `foo` anywhere. `report::measure`
  or `self.check()` uses the qualifier (file, folder or type name) to pick.
  A call on another receiver (`buf.end()`) is linked only if the name is
  unique and not a common library method name. Recursion is a cycle and
  counts as one frame. Entry points are functions that nothing else calls.
- **Interface**: per public function 1 + parameter count, plus 1 per public type.
  Public is `pub` (Rust), `export` (JS/TS), capitalised (Go), `public` (Java),
  no leading underscore (Python).
- Test files (`tests/`, `*_test.go`, `test_*.py`, `*.spec.ts`, ...) and Rust
  `#[cfg(test)]` modules are left out unless `include_tests = true`. So are
  `.gitignore`d paths, `vendor`, `node_modules`, `target`, `dist`, `build`.

All output is sorted and rounded to four decimals, so the same input gives
byte-identical JSON.

## Use

```sh
cargo install --path .

codemeter measure path/to/repo            # current values
codemeter compare path/to/repo --base main  # deltas vs main, working tree incl. uncommitted edits
codemeter compare . --base main --head HEAD --json
codemeter compare . -m surviving_mutants  # opt-in slow metric
codemeter metrics .                       # list metrics
```

`compare` exits 0 when gates pass, 1 when a gate fails, 2 on error.
Default gates: no static metric may get worse than on base (the ratchet), and
no added or modified function may have CC above 10.

### As an MCP server

```sh
claude mcp add codemeter -- codemeter mcp
```

or in `.mcp.json`:

```json
{ "mcpServers": { "codemeter": { "command": "codemeter", "args": ["mcp"] } } }
```

It is also a library: `dirtrace serve` (in `../dirtrace`) serves the same tools over HTTP next to its recording.

Tools: `compare`, `measure`, `function_info` (CC, size, depth, deepest chain,
callers and callees of a function), `list_metrics`. All are read-only. Results
come as compact JSON text plus `structuredContent`.

## Config: `codemeter.toml` in the scanned folder

```toml
[scan]
module_by = "dir"            # "file" suits Rust and Python modules
include_tests = false
exclude = ["generated/"]

[gates]
ratchet = true
[gates.metrics.structural_erosion]
max = 0.5
max_increase = 0.02
[gates.metrics.call_graph_depth]
max = 8
[gates.metrics.surviving_mutants]
max = 0
[gates.functions]           # added and modified functions
max_cc = 10
max_sloc = 80
max_depth = 6

[metrics.surviving_mutants]
preset = "cargo-mutants"
enabled = false              # true = run on every compare

[metrics.py_mutants]         # any command that prints a number or {"value": n, ...}
command = "mutmut run >/dev/null; mutmut results | grep -c survived"
```

## Adding a metric (the fourth one)

Either:
1. **Static**: add `src/metrics/<name>.rs` implementing `Metric`
   (`id`, `description`, `direction`, `compute(&Snapshot, &MetricCtx)`), and
   list it in `metrics::builtin()`. A `Snapshot` gives you every file and
   function (CC, SLOC, params, visibility, calls) and the resolved call graph.
   Deltas, gates, text/JSON output and the MCP tools pick it up
   automatically.
2. **External**: add a `[metrics.<id>]` table with a `command`. Placeholders
   `{root}`, `{diff}` (unified diff vs base) and `{out}` (temp dir). External
   metrics are measured on head only and are opt-in.

## Why Rust + tree-sitter

- tree-sitter gives one concrete syntax tree API for every language, tolerant
  of broken code, with maintained grammars as Rust crates. All language
  knowledge is one table per language in `src/lang.rs` (node kinds for
  functions, branches, calls, visibility); everything else works on neutral
  facts. Adding a language takes a grammar crate and about 30 lines.
- It is a single static binary with no runtime, which fits gates in CI and
  model tool calls. It scans ripgrep (27k SLOC) in about 0.25 s. The project's
  other code is Rust too.
- Rejected: Lizard (Python; CC and length only, no call graph or
  visibility), language servers or SCIP (precise call graphs but one server per
  language and slow startup), and compiler-based tools such as
  rust-code-analysis or syn (one language each).

## Limits

- Name-based call matching is approximate. It misses calls through traits,
  interfaces, function values and dynamic dispatch, and can link a call to the
  wrong function when names collide. It is the same on base and head, so
  deltas stay meaningful. `ambiguous_calls` in the details shows how much
  was left unlinked.
- Macros (Rust `macro_rules!` bodies, decorators) are not expanded.
- New untracked files are measured in the working tree but are not in the diff
  passed to external metrics until they are `git add`ed.

## How to use the numbers (from the research)

Use them as gates, ratchets and a ranker between candidate changes, or show
them to a read-only reviewer. Don't hand them to the coding agent as a score to
minimise: in studies, analyzer feedback loops lowered the counts but made the
code worse.
