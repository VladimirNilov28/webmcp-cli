//! Brower: a small WebMCP-first browser runtime. The library holds all logic;
//! `main.rs` only wires the CLI to the Tokio runtime.
//!
//! Layout:
//!   browser/  DevTools transport (cdp, http), tab discovery, browser launch
//!   webmcp/   page-side WebMCP registry and output formatting
//!   session   shared operations (status, list, call, tab management)
//!   cli/      command-line parsing and output
//!   mcp/      STDIO MCP server
//!   error     shared error type

pub mod browser;
pub mod cli;
pub mod error;
pub mod mcp;
pub mod session;
pub mod webmcp;
