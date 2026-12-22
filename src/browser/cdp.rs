//! Single-WebSocket CDP client. One reader task routes responses to waiting
//! callers and broadcasts events (tagged with their flattened `sessionId`) to
//! subscribers. One writer task serialises outgoing frames.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;

use crate::error::{Error, Result};

/// A CDP event. `session_id` is set for events from attached (flattened) targets.
#[derive(Clone, Debug)]
pub struct Event {
    pub session_id: Option<String>,
    pub method: String,
    pub params: Value,
}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>>;

pub struct Cdp {
    out: mpsc::UnboundedSender<String>,
    pending: Pending,
    next_id: AtomicU64,
    alive: Arc<AtomicBool>,
    events: broadcast::Sender<Event>,
}

impl Cdp {
    /// Open the browser-level WebSocket and start the reader/writer tasks.
    pub async fn connect(ws_url: &str) -> Result<Arc<Cdp>> {
        let (ws, _) = tokio_tungstenite::connect_async(ws_url)
            .await
            .map_err(|e| Error::Connect(format!("{ws_url}: {e}")))?;
        let (mut sink, mut stream) = ws.split();
        let (out, mut out_rx) = mpsc::unbounded_channel::<String>();
        let pending: Pending = Arc::default();
        let (events, _) = broadcast::channel(2048);
        let alive = Arc::new(AtomicBool::new(true));

        tokio::spawn(async move {
            while let Some(text) = out_rx.recv().await {
                if sink.send(Message::Text(text.into())).await.is_err() {
                    break;
                }
            }
            let _ = sink.close().await;
        });

        let (pend, ev, alive_r) = (pending.clone(), events.clone(), alive.clone());
        tokio::spawn(async move {
            while let Some(msg) = stream.next().await {
                let text = match msg {
                    Ok(Message::Text(t)) => t,
                    Ok(Message::Close(_)) | Err(_) => break,
                    Ok(_) => continue,
                };
                let Ok(v) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                if let Some(id) = v.get("id").and_then(Value::as_u64) {
                    let res = match v.get("error") {
                        Some(e) => Err(Error::Cdp {
                            code: e.get("code").and_then(Value::as_i64).unwrap_or(0),
                            message: e
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_owned(),
                        }),
                        None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
                    };
                    let tx = pend.lock().expect("pending lock").remove(&id);
                    if let Some(tx) = tx {
                        let _ = tx.send(res);
                    }
                } else if let Some(method) = v.get("method").and_then(Value::as_str) {
                    let _ = ev.send(Event {
                        session_id: v
                            .get("sessionId")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        method: method.to_owned(),
                        params: v.get("params").cloned().unwrap_or(Value::Null),
                    });
                }
            }
            // Mark dead before draining so a concurrent `call` either sees the flag or is drained.
            alive_r.store(false, Ordering::SeqCst);
            for (_, tx) in pend.lock().expect("pending lock").drain() {
                let _ = tx.send(Err(Error::Disconnected));
            }
        });

        Ok(Arc::new(Cdp {
            out,
            pending,
            next_id: AtomicU64::new(1),
            alive,
            events,
        }))
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    /// Subscribe to all events on this connection (filter by `session_id` yourself).
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    /// Send a CDP command and await its result. `session` routes to an attached target.
    pub async fn call(&self, session: Option<&str>, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().expect("pending lock").insert(id, tx);
        if !self.is_alive() {
            self.pending.lock().expect("pending lock").remove(&id);
            return Err(Error::Disconnected);
        }
        let mut msg = json!({ "id": id, "method": method, "params": params });
        if let Some(s) = session {
            msg["sessionId"] = Value::String(s.to_owned());
        }
        self.out
            .send(msg.to_string())
            .map_err(|_| Error::Disconnected)?;
        rx.await.map_err(|_| Error::Disconnected)?
    }
}
