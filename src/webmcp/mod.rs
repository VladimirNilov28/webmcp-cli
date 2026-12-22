//! WebMCP on one attached page.
//!
//! The browser's DevTools `WebMCP` domain is the source of truth. A background
//! pump keeps a registry current from `WebMCP.toolsAdded` / `toolsRemoved`
//! events and clears a frame's tools on `Page.frameNavigated`, because a new
//! document gets fresh tool ids and the old ones become stale. Invocations
//! complete asynchronously via `WebMCP.toolResponded`; the caller waits with a
//! deadline and cancels on timeout.

pub mod format;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::{broadcast, oneshot};

use crate::browser::cdp::{Cdp, Event};
use crate::error::{Error, Result};

/// A tool registered by the page, as reported by the browser.
#[derive(Clone, Debug)]
pub struct ToolInfo {
    pub tool_id: String,
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    pub frame_id: String,
}

/// Final outcome of one invocation.
#[derive(Clone, Debug)]
pub struct Invocation {
    /// `Completed`, `Error`, or `Canceled` as reported by the browser.
    pub status: String,
    pub output: Option<Value>,
    pub error: Option<String>,
}

enum Slot {
    Waiting(oneshot::Sender<Invocation>),
    Done(Invocation),
}

#[derive(Default)]
struct State {
    tools: Vec<ToolInfo>,
    revision: u64,
    responses: HashMap<String, Slot>,
    last_event: Option<Instant>,
    needs_resync: bool,
}

/// Process-wide monotonic revision source: revisions never repeat across pages or reconnects.
static REVISION: AtomicU64 = AtomicU64::new(1);

/// Lock helper that tolerates poisoning: state stays usable after a panic elsewhere.
fn lock(m: &Mutex<State>) -> std::sync::MutexGuard<'_, State> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A page attached with the WebMCP domain enabled.
pub struct WebMcpPage {
    cdp: Arc<Cdp>,
    session: String,
    state: Arc<Mutex<State>>,
    supported: bool,
}

impl WebMcpPage {
    /// Attach-time setup: enable Page events (for navigation) and the WebMCP domain.
    /// `supported == false` means the browser build lacks the domain.
    pub async fn open(cdp: Arc<Cdp>, session: String) -> Result<WebMcpPage> {
        let state = Arc::new(Mutex::new(State::default()));
        // Subscribe before enabling so the initial toolsAdded replay is not missed.
        tokio::spawn(pump(cdp.subscribe(), session.clone(), state.clone()));
        cdp.call(Some(&session), "Page.enable", json!({})).await?;
        let supported = match cdp.call(Some(&session), "WebMCP.enable", json!({})).await {
            Ok(_) => true,
            Err(Error::Cdp { code: -32601, .. }) => false,
            Err(e) => return Err(e),
        };
        let page = WebMcpPage {
            cdp,
            session,
            state,
            supported,
        };
        if supported {
            settle(
                &page.state,
                Duration::from_millis(150),
                Duration::from_millis(1500),
            )
            .await;
        }
        Ok(page)
    }

    pub fn is_supported(&self) -> bool {
        self.supported
    }

    /// Whether the page's JavaScript sees `document.modelContext` (the page opted in to WebMCP).
    pub async fn page_has_api(&self) -> Result<bool> {
        let res = self
            .cdp
            .call(
                Some(&self.session),
                "Runtime.evaluate",
                json!({ "expression": "typeof document.modelContext === 'object' && document.modelContext !== null",
                        "returnByValue": true }),
            )
            .await?;
        Ok(res
            .pointer("/result/value")
            .and_then(Value::as_bool)
            .unwrap_or(false))
    }

    /// Current tool list and its revision. Re-enables the domain once if events were lost.
    pub async fn tools(&self) -> Result<(Vec<ToolInfo>, u64)> {
        if !self.supported {
            return Err(Error::WebMcpUnsupported);
        }
        let resync = std::mem::take(&mut lock(&self.state).needs_resync);
        if resync {
            self.cdp
                .call(Some(&self.session), "WebMCP.enable", json!({}))
                .await?;
            settle(
                &self.state,
                Duration::from_millis(150),
                Duration::from_millis(1500),
            )
            .await;
        }
        let st = lock(&self.state);
        Ok((st.tools.clone(), st.revision))
    }

    /// Resolve a tool by name. Errors if the name is absent or ambiguous across frames.
    pub async fn resolve(&self, name: &str) -> Result<ToolInfo> {
        let (tools, _) = self.tools().await?;
        let mut matches = tools.into_iter().filter(|t| t.name == name);
        let first = matches
            .next()
            .ok_or_else(|| Error::ToolNotFound(name.to_owned()))?;
        if matches.next().is_some() {
            return Err(Error::Usage(format!(
                "tool '{name}' is registered in several frames; ambiguous"
            )));
        }
        Ok(first)
    }

    /// Invoke a tool and wait for its result, up to `timeout`. On timeout the
    /// invocation is cancelled in the browser before returning `Error::Timeout`.
    pub async fn invoke(
        &self,
        tool: &ToolInfo,
        input: Value,
        timeout: Duration,
    ) -> Result<Invocation> {
        let reply = self
            .cdp
            .call(
                Some(&self.session),
                "WebMCP.invokeTool",
                json!({ "frameId": tool.frame_id, "toolId": tool.tool_id, "input": input }),
            )
            .await;
        let inv_id = match reply {
            Ok(v) => v
                .get("invocationId")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| Error::Cdp {
                    code: 0,
                    message: "invokeTool returned no invocationId".into(),
                })?,
            Err(Error::Cdp { message, .. })
                if message.contains("not found") || message.contains("No frame") =>
            {
                // Frame or tool vanished between listing and invoking.
                return Err(Error::ToolNotFound(tool.name.clone()));
            }
            Err(e) => return Err(e),
        };

        // The result may already have arrived (events can overtake the reply).
        let rx = {
            let mut st = lock(&self.state);
            if let Some(Slot::Done(inv)) = st.responses.remove(&inv_id) {
                return Ok(inv);
            }
            let (tx, rx) = oneshot::channel();
            st.responses.insert(inv_id.clone(), Slot::Waiting(tx));
            rx
        };

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(inv)) => Ok(inv),
            Ok(Err(_)) => Err(Error::Disconnected),
            Err(_) => {
                lock(&self.state).responses.remove(&inv_id);
                // Best effort: the invocation may have finished in the meantime.
                let _ = self
                    .cdp
                    .call(
                        Some(&self.session),
                        "WebMCP.cancelInvocation",
                        json!({ "invocationId": inv_id }),
                    )
                    .await;
                Err(Error::Timeout {
                    tool: tool.name.clone(),
                    ms: timeout.as_millis() as u64,
                })
            }
        }
    }
}

/// Background task: applies this session's events to the state until the connection closes.
async fn pump(mut rx: broadcast::Receiver<Event>, session: String, state: Arc<Mutex<State>>) {
    loop {
        match rx.recv().await {
            Ok(ev) => {
                if ev.session_id.as_deref() == Some(session.as_str()) {
                    apply(&state, &ev);
                }
            }
            Err(broadcast::error::RecvError::Lagged(n)) => {
                if std::env::var_os("BROWER_LOG").is_some() {
                    eprintln!("brower: dropped {n} events; will resync WebMCP tools");
                }
                lock(&state).needs_resync = true;
            }
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
}

/// Fold one event into the state. Pure apart from the mutex, so it is unit-testable.
fn apply(state: &Mutex<State>, ev: &Event) {
    let mut st = lock(state);
    st.last_event = Some(Instant::now());
    let mut changed = false;
    match ev.method.as_str() {
        "WebMCP.toolsAdded" => {
            for t in ev
                .params
                .get("tools")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(info) = parse_tool(t) {
                    st.tools.retain(|x| x.tool_id != info.tool_id);
                    st.tools.push(info);
                    changed = true;
                }
            }
        }
        "WebMCP.toolsRemoved" => {
            for t in ev
                .params
                .get("tools")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(id) = t.get("toolId").and_then(Value::as_str) {
                    let before = st.tools.len();
                    st.tools.retain(|x| x.tool_id != id);
                    changed |= st.tools.len() != before;
                }
            }
        }
        "Page.frameNavigated" => {
            // A new document in this frame: all its tool ids are now invalid.
            if let Some(frame_id) = ev.params.pointer("/frame/id").and_then(Value::as_str) {
                let before = st.tools.len();
                st.tools.retain(|x| x.frame_id != frame_id);
                changed |= st.tools.len() != before;
            }
        }
        "WebMCP.toolResponded" => {
            if let Some(inv_id) = ev.params.get("invocationId").and_then(Value::as_str) {
                let inv = parse_invocation(&ev.params);
                match st.responses.remove(inv_id) {
                    Some(Slot::Waiting(tx)) => {
                        let _ = tx.send(inv);
                    }
                    _ => {
                        // Nobody is waiting yet (or anymore); keep a bounded buffer.
                        if st.responses.len() >= 256 {
                            st.responses.clear();
                        }
                        st.responses.insert(inv_id.to_owned(), Slot::Done(inv));
                    }
                }
            }
        }
        _ => {}
    }
    if changed {
        st.revision = REVISION.fetch_add(1, Ordering::Relaxed);
    }
}

fn parse_tool(t: &Value) -> Option<ToolInfo> {
    let schema = match t.get("inputSchema") {
        Some(Value::String(s)) => serde_json::from_str(s).unwrap_or(Value::Null),
        Some(v) => v.clone(),
        None => Value::Null,
    };
    Some(ToolInfo {
        tool_id: t.get("toolId")?.as_str()?.to_owned(),
        name: t.get("name")?.as_str()?.to_owned(),
        description: t
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        input_schema: schema,
        frame_id: t
            .get("frameId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
    })
}

fn parse_invocation(p: &Value) -> Invocation {
    let status = p
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("Unknown")
        .to_owned();
    let error = p
        .get("errorText")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            p.pointer("/exception/description")
                .and_then(Value::as_str)
                .map(first_line)
        });
    Invocation {
        status,
        output: p.get("output").cloned(),
        error,
    }
}

fn first_line(s: &str) -> String {
    s.lines().next().unwrap_or("").to_owned()
}

/// Wait until no session event has arrived for `quiet`, bounded by `max`.
async fn settle(state: &Mutex<State>, quiet: Duration, max: Duration) {
    let start = Instant::now();
    loop {
        tokio::time::sleep(Duration::from_millis(25)).await;
        let last = lock(state).last_event;
        let quiet_now = last.is_none_or(|t| t.elapsed() >= quiet);
        if (start.elapsed() >= quiet && quiet_now) || start.elapsed() >= max {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(method: &str, params: Value) -> Event {
        Event {
            session_id: Some("S".into()),
            method: method.into(),
            params,
        }
    }

    fn added(id: &str, name: &str, frame: &str) -> Event {
        ev(
            "WebMCP.toolsAdded",
            json!({ "tools": [{ "toolId": id, "name": name, "description": "d",
                                "inputSchema": { "type": "object" }, "frameId": frame }] }),
        )
    }

    #[test]
    fn registry_add_remove_and_navigation() {
        let st = Mutex::new(State::default());
        apply(&st, &added("t1", "a", "F1"));
        apply(&st, &added("t2", "b", "F1"));
        apply(&st, &added("t3", "c", "F2"));
        assert_eq!(lock(&st).tools.len(), 3);
        let r1 = lock(&st).revision;

        apply(
            &st,
            &ev(
                "WebMCP.toolsRemoved",
                json!({ "tools": [{ "toolId": "t2", "name": "b", "frameId": "F1" }] }),
            ),
        );
        assert_eq!(lock(&st).tools.len(), 2);
        assert!(lock(&st).revision > r1, "revision bumps on change");

        apply(
            &st,
            &ev("Page.frameNavigated", json!({ "frame": { "id": "F1" } })),
        );
        let names: Vec<String> = lock(&st).tools.iter().map(|t| t.name.clone()).collect();
        assert_eq!(names, vec!["c"], "navigating F1 drops its tools only");
    }

    #[test]
    fn unchanged_events_keep_revision() {
        let st = Mutex::new(State::default());
        apply(&st, &added("t1", "a", "F1"));
        let r = lock(&st).revision;
        apply(
            &st,
            &ev("Page.frameNavigated", json!({ "frame": { "id": "OTHER" } })),
        );
        assert_eq!(lock(&st).revision, r);
    }

    #[test]
    fn parses_string_schema_and_errors() {
        let t = json!({ "toolId": "x", "name": "n", "inputSchema": "{\"type\":\"object\"}", "frameId": "F" });
        assert_eq!(
            parse_tool(&t).unwrap().input_schema,
            json!({ "type": "object" })
        );
        let inv = parse_invocation(&json!({ "status": "Error", "errorText": "",
            "exception": { "description": "Error: kaboom\n    at x" } }));
        assert_eq!(inv.status, "Error");
        assert_eq!(inv.error.as_deref(), Some("Error: kaboom"));
    }

    #[tokio::test]
    async fn settle_returns_quickly_when_idle() {
        let st = Mutex::new(State::default());
        let t0 = Instant::now();
        settle(&st, Duration::from_millis(50), Duration::from_millis(500)).await;
        assert!(t0.elapsed() < Duration::from_millis(400));
    }
}
