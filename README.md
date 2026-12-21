# dirtrace + codemeter

Two Rust tools for watching and measuring how coding agents change a codebase. dirtrace uses codemeter as a library through `path = "../codemeter"`, so keep both folders side by side.

## dirtrace

dirtrace records every file change in a directory over time so you can replay what an agent did, with its turns, token use and tool calls on the same timeline. Run `cd dirtrace && cargo install --path .`, then `dirtrace serve ~/code` on a repository or a folder of repositories. It records changes, imports token usage from Claude Code and opencode sessions, shows a live page at `http://127.0.0.1:7357/` with the full replay at `/replay`, and serves MCP tools at `http://127.0.0.1:7357/mcp` (add it with `claude mcp add --transport http dirtrace http://127.0.0.1:7357/mcp`). Those tools let the agent itself check its token use, file activity and codemeter metrics. See [dirtrace/README.md](dirtrace/README.md) for `record`, `replay`, `import` and the rest.

## codemeter

codemeter computes deterministic structural metrics for Rust, Python, JavaScript, TypeScript, Go and Java, so a change made by an agent can be gated on numbers rather than opinion. Run `cd codemeter && cargo install --path .`, then `codemeter measure path/to/repo` for current values or `codemeter compare path/to/repo --base main` for the change against `main`. `compare` exits 1 when a gate fails, and `--json` gives machine-readable output. It also runs as an MCP server, and inside `dirtrace serve`. See [codemeter/README.md](codemeter/README.md) for definitions and configuration.

### Metrics

- **Call graph depth** (`call_graph_depth`, lower is better): the longest chain of local function calls, in frames. A deep chain means an agent has to trace many functions to understand one behaviour. The details list the deepest chains with their full call paths.
- **Module depth** (`module_depth`, higher is better): lines of code divided by the size of the public interface, over modules that have one. It flags shallow modules whose interface grows faster than what sits behind it, the "deep modules" idea from *A Philosophy of Software Design*.
- **Structural erosion** (`structural_erosion`, lower is better): the share of code mass held by functions with cyclomatic complexity above 10, where mass is complexity × √lines. It catches complexity piling up in a few god functions over a series of changes.
- **Unused declarations added by a change**: planned, not built yet. It would count functions, types and fields that a change adds but nothing uses.
- **Surviving mutants** (`surviving_mutants`, lower is better): the backup metric. It counts mutants in the changed code that no test catches, which exposes tests that pass but assert nothing. It is slow and opt-in (`codemeter compare . -m surviving_mutants`), and the built-in preset runs `cargo mutants --in-diff`, so it covers Rust out of the box. Other languages need their own mutation tool configured in `codemeter.toml`.
