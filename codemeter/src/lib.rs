//! codemeter as a library: the same metrics and MCP tools the CLI uses, for
//! embedding in other tools (dirtrace's `serve` exposes them over HTTP MCP).

pub mod config;
pub mod facts;
pub mod graph;
pub mod lang;
pub mod mcp;
pub mod metrics;
pub mod report;
pub mod snapshot;
pub mod text;
#[cfg(test)]
mod tests;
