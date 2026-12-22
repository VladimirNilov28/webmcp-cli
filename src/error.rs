//! Crate-wide error type. Every failure mode that callers (CLI or MCP) need to
//! distinguish has its own variant; `Display` yields a short, token-cheap message.

use std::fmt;

#[derive(Debug)]
pub enum Error {
    /// Could not reach the browser endpoint (HTTP discovery or WebSocket connect).
    Connect(String),
    /// Connection to the browser was lost while a request was in flight.
    Disconnected,
    /// The browser answered a CDP request with an error object.
    Cdp { code: i64, message: String },
    /// The browser does not implement the DevTools `WebMCP` domain (wrong build or flag off).
    WebMcpUnsupported,
    /// No tab matched the selector, or no suitable page exists.
    NoTab(String),
    /// The tool id/name is not registered in the current document (stale or removed).
    ToolNotFound(String),
    /// The invocation did not finish within the deadline; it was cancelled.
    Timeout { tool: String, ms: u64 },
    /// Bad caller input (arguments, selectors, endpoint syntax).
    Usage(String),
    /// Local OS or I/O failure.
    Io(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Connect(m) => write!(f, "cannot connect to browser: {m}"),
            Error::Disconnected => write!(f, "browser connection closed"),
            Error::Cdp { code, message } => write!(f, "CDP error {code}: {message}"),
            Error::WebMcpUnsupported => write!(
                f,
                "browser has no WebMCP DevTools domain; use Chromium 158+/Edge 159+ started with \
                 --enable-features=WebMCP --enable-webmcp-testing (see `brower launch`)"
            ),
            Error::NoTab(m) => write!(f, "no matching tab: {m}"),
            Error::ToolNotFound(m) => write!(
                f,
                "tool '{m}' is not registered in the current page document (page navigated, \
                 reloaded, or tool removed); list tools again"
            ),
            Error::Timeout { tool, ms } => {
                write!(f, "tool '{tool}' did not finish within {ms} ms; cancelled")
            }
            Error::Usage(m) => write!(f, "{m}"),
            Error::Io(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e.to_string())
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::Io(format!("invalid JSON: {e}"))
    }
}
