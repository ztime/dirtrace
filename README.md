# dirtrace + codemeter

Two Rust tools for watching and measuring agent-driven software work.

- [`dirtrace/`](dirtrace/) records every change in a directory over time and replays it, with agent turns on the timeline. `dirtrace serve` runs the recorder, dashboard and MCP server in one command.
- [`codemeter/`](codemeter/) measures structural metrics (call depth, module depth, external coupling, erosion) on a codebase. dirtrace uses it as a library.

dirtrace depends on codemeter through `path = "../codemeter"`, so keep both folders side by side.

```sh
cd dirtrace && cargo install --path .
cd ../codemeter && cargo install --path .
```
