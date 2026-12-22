//! Brower: a small WebMCP-first browser runtime. The library holds all logic;
//! `main.rs` only wires the CLI to the Tokio runtime.

pub mod browser;
pub mod cdp;
pub mod cli;
pub mod error;
pub mod format;
pub mod http;
pub mod launch;
pub mod mcp;
pub mod session;
pub mod webmcp;
