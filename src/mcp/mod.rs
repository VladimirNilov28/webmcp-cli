//! MCP server over STDIO (newline-delimited JSON-RPC 2.0), protocol 2025-06-18
//! with fallback negotiation. Exposes three tools:
//!   browser_status  - browser, tabs, and WebMCP availability
//!   webmcp_list     - tool names/descriptions/arg summaries, or one tool's schema
//!   webmcp_call     - invoke one tool and get a compact, size-capped result
//! stdout carries protocol frames only; diagnostics go to stderr when BROWER_LOG is set.

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::browser::Endpoint;
use crate::error::{Error, Result};
use crate::session::{DEFAULT_TIMEOUT_MS, Session};

const SUPPORTED_PROTOCOLS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

/// How the server reaches the browser.
pub struct Config {
    pub endpoint: Endpoint,
    pub max_bytes: usize,
}

struct Server {
    cfg: Config,
    session: Option<Session>,
}

/// Run the server until stdin closes.
pub async fn serve(cfg: Config) -> Result<()> {
    let mut server = Server { cfg, session: None };
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut out = tokio::io::stdout();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => server.handle(msg).await,
            Err(e) => Some(error_reply(
                Value::Null,
                -32700,
                &format!("parse error: {e}"),
            )),
        };
        if let Some(reply) = reply {
            let mut frame = reply.to_string();
            frame.push('\n');
            out.write_all(frame.as_bytes()).await?;
            out.flush().await?;
        }
    }
    Ok(())
}

fn error_reply(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

impl Server {
    /// Handle one JSON-RPC message. Notifications (no `id`) get no reply.
    async fn handle(&mut self, msg: Value) -> Option<Value> {
        let id = msg.get("id").cloned()?;
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let result = match method {
            "initialize" => Ok(initialize(&params)),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tool_definitions() })),
            "tools/call" => Ok(self.call_tool(&params).await),
            other => Err((-32601, format!("method not found: {other}"))),
        };
        Some(match result {
            Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
            Err((code, message)) => error_reply(id, code, &message),
        })
    }

    /// Run a tool call. Always returns a `CallToolResult`; failures set `isError`.
    async fn call_tool(&mut self, params: &Value) -> Value {
        let name = params.get("name").and_then(Value::as_str).unwrap_or("");
        let args = params.get("arguments").cloned().unwrap_or(Value::Null);
        let outcome = match name {
            "browser_status" | "webmcp_list" | "webmcp_call" => self.run(name, &args).await,
            other => Err(Error::Usage(format!("unknown tool '{other}'"))),
        };
        match outcome {
            Ok(v) => {
                let is_error = name == "webmcp_call" && v.get("ok") == Some(&Value::Bool(false));
                json!({ "content": [{ "type": "text", "text": v.to_string() }], "isError": is_error })
            }
            Err(e) => {
                json!({ "content": [{ "type": "text", "text": e.to_string() }], "isError": true })
            }
        }
    }

    /// Execute an operation, reconnecting once if the browser connection was lost.
    async fn run(&mut self, name: &str, args: &Value) -> Result<Value> {
        for attempt in 0..2 {
            if self.session.as_ref().is_none_or(|s| !s.is_alive()) {
                self.session = Some(Session::connect(&self.cfg.endpoint).await?);
            }
            let session = self.session.as_mut().expect("session just ensured");
            let r = dispatch(session, name, args, self.cfg.max_bytes).await;
            match r {
                Err(Error::Disconnected) if attempt == 0 => self.session = None,
                other => return other,
            }
        }
        Err(Error::Disconnected)
    }
}

async fn dispatch(s: &mut Session, name: &str, a: &Value, max_bytes: usize) -> Result<Value> {
    let tab = a.get("tab").and_then(Value::as_str);
    match name {
        "browser_status" => s.status(tab).await,
        "webmcp_list" => {
            let tool = a.get("tool").and_then(Value::as_str);
            let if_rev = a.get("if_revision").and_then(Value::as_u64);
            s.list(tab, tool, if_rev).await
        }
        "webmcp_call" => {
            let tool = a
                .get("tool")
                .and_then(Value::as_str)
                .ok_or_else(|| Error::Usage("webmcp_call needs 'tool'".into()))?;
            let timeout = a
                .get("timeout_ms")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_TIMEOUT_MS);
            let args = a.get("arguments").cloned().unwrap_or(Value::Null);
            s.call(tab, tool, args, timeout, max_bytes).await
        }
        _ => Err(Error::Usage(format!("unknown operation '{name}'"))),
    }
}

fn initialize(params: &Value) -> Value {
    let requested = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or("");
    let version = if SUPPORTED_PROTOCOLS.contains(&requested) {
        requested
    } else {
        SUPPORTED_PROTOCOLS[0]
    };
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": {} },
        "serverInfo": { "name": "brower", "version": env!("CARGO_PKG_VERSION") },
        "instructions": "Use webmcp_list to see the page's WebMCP tools (names and argument summaries), \
                         then webmcp_call to invoke one. Pass tab to select a tab (index, id prefix, or URL substring).",
    })
}

fn tool_definitions() -> Value {
    let tab = json!({ "type": "string", "description": "Tab: 1-based index, id prefix, or URL/title substring. Default: last used or first web page." });
    json!([
        {
            "name": "browser_status",
            "description": "Connected browser status: open tabs, selected tab, and whether the page exposes WebMCP tools.",
            "inputSchema": { "type": "object", "properties": { "tab": tab }, "additionalProperties": false },
            "annotations": { "readOnlyHint": true }
        },
        {
            "name": "webmcp_list",
            "description": "List WebMCP tools on the selected page (name, description, argument summary). Pass tool to get one tool's full JSON Schema. Pass if_revision from a previous call to skip unchanged lists.",
            "inputSchema": { "type": "object", "properties": {
                "tab": tab,
                "tool": { "type": "string", "description": "Return full schema for this tool only." },
                "if_revision": { "type": "integer", "description": "Revision from a previous listing." }
            }, "additionalProperties": false },
            "annotations": { "readOnlyHint": true }
        },
        {
            "name": "webmcp_call",
            "description": "Invoke a WebMCP tool on the selected page with structured arguments. Returns {ok, tool, ms, text|output, error?}. Only call tools the user asked for; the page may change state.",
            "inputSchema": { "type": "object", "properties": {
                "tab": tab,
                "tool": { "type": "string", "description": "Tool name from webmcp_list." },
                "arguments": { "type": "object", "description": "Arguments matching the tool's inputSchema." },
                "timeout_ms": { "type": "integer", "description": "Deadline before cancellation (default 15000, max 120000)." }
            }, "required": ["tool"], "additionalProperties": false },
            "annotations": { "readOnlyHint": false }
        }
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negotiates_protocol_version() {
        assert_eq!(
            initialize(&json!({"protocolVersion":"2024-11-05"}))["protocolVersion"],
            "2024-11-05"
        );
        assert_eq!(
            initialize(&json!({"protocolVersion":"1999-01-01"}))["protocolVersion"],
            "2025-06-18"
        );
    }

    #[test]
    fn tool_schemas_are_objects() {
        let defs = tool_definitions();
        let names: Vec<&str> = defs
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["browser_status", "webmcp_list", "webmcp_call"]);
        for t in defs.as_array().unwrap() {
            assert_eq!(t["inputSchema"]["type"], "object");
        }
    }

    #[tokio::test]
    async fn notifications_get_no_reply_and_unknown_methods_error() {
        let mut s = Server {
            cfg: Config {
                endpoint: Endpoint::Http {
                    host: "127.0.0.1".into(),
                    port: 1,
                },
                max_bytes: 1000,
            },
            session: None,
        };
        assert!(
            s.handle(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
                .await
                .is_none()
        );
        let r = s
            .handle(json!({"jsonrpc":"2.0","id":3,"method":"nope"}))
            .await
            .unwrap();
        assert_eq!(r["error"]["code"], -32601);
        let p = s
            .handle(json!({"jsonrpc":"2.0","id":4,"method":"ping"}))
            .await
            .unwrap();
        assert_eq!(p["result"], json!({}));
    }

    #[tokio::test]
    async fn unreachable_browser_is_a_tool_error_not_a_protocol_error() {
        let mut s = Server {
            cfg: Config {
                endpoint: Endpoint::Http {
                    host: "127.0.0.1".into(),
                    port: 1,
                },
                max_bytes: 1000,
            },
            session: None,
        };
        let r = s
            .handle(json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"browser_status","arguments":{}}}))
            .await
            .unwrap();
        assert_eq!(r["result"]["isError"], true);
        assert!(
            r["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("cannot connect")
        );
    }
}
