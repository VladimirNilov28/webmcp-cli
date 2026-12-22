//! Session layer shared by the CLI and the MCP server: browser connection, tab
//! selection with per-tab WebMCP state cached, and the high-level operations
//! (status, list, call). Both front ends call these and render the JSON result.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::browser::{Browser, Endpoint, TargetInfo, select_tab};
use crate::error::{Error, Result};
use crate::webmcp::WebMcpPage;
use crate::webmcp::format;

pub const DEFAULT_TIMEOUT_MS: u64 = 15_000;
pub const MAX_TIMEOUT_MS: u64 = 120_000;
pub const DEFAULT_MAX_BYTES: usize = 16_384;

pub struct Session {
    browser: Browser,
    pages: HashMap<String, Arc<WebMcpPage>>,
    last: Option<String>,
}

/// The chosen tab together with its WebMCP state.
pub struct Selected {
    pub info: TargetInfo,
    pub page: Arc<WebMcpPage>,
}

impl Session {
    pub async fn connect(endpoint: &Endpoint) -> Result<Session> {
        Ok(Session {
            browser: Browser::connect(endpoint).await?,
            pages: HashMap::new(),
            last: None,
        })
    }

    pub fn is_alive(&self) -> bool {
        self.browser.cdp.is_alive()
    }

    /// Choose a tab (`selector`, or the last used tab, or the first web page) and make sure it is attached.
    pub async fn select(&mut self, selector: Option<&str>) -> Result<Selected> {
        let pages = self.browser.pages().await?;
        let remembered = match (selector, &self.last) {
            (None, Some(id)) => pages.iter().find(|t| &t.id == id).cloned(),
            _ => None,
        };
        let info = match remembered {
            Some(t) => t,
            None => select_tab(&pages, selector)?.clone(),
        };
        let page = match self.pages.get(&info.id) {
            Some(p) => p.clone(),
            None => {
                let session = self.browser.attach(&info.id).await?;
                let page = Arc::new(WebMcpPage::open(self.browser.cdp.clone(), session).await?);
                self.pages.insert(info.id.clone(), page.clone());
                page
            }
        };
        self.last = Some(info.id.clone());
        Ok(Selected { info, page })
    }

    /// Browser and tab overview, plus WebMCP availability at both levels.
    pub async fn status(&mut self, selector: Option<&str>) -> Result<Value> {
        let pages = self.browser.pages().await?;
        let tabs: Vec<Value> = pages
            .iter()
            .take(20)
            .enumerate()
            .map(|(i, t)| json!({ "n": i + 1, "id": short_id(&t.id), "title": t.title, "url": t.url }))
            .collect();
        if pages.is_empty() {
            return Ok(json!({ "pages": 0, "tabs": tabs, "selected": null }));
        }
        let sel = self.select(selector).await?;
        let page_api = sel.page.page_has_api().await?;
        let (webmcp, tools) = if sel.page.is_supported() {
            let (t, _) = sel.page.tools().await?;
            (true, t.len())
        } else {
            (false, 0)
        };
        Ok(json!({
            "pages": pages.len(),
            "tabs": tabs,
            "selected": { "n": pages.iter().position(|t| t.id == sel.info.id).map(|i| i + 1), "id": short_id(&sel.info.id), "url": sel.info.url },
            "webmcpDomain": webmcp,
            "pageApi": page_api,
            "tools": tools,
        }))
    }

    /// Open a new tab at `url` (about:blank when absent).
    pub async fn open_tab(&mut self, url: Option<&str>) -> Result<Value> {
        let url = url
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .unwrap_or("about:blank");
        let res = self
            .browser
            .cdp
            .call(None, "Target.createTarget", json!({ "url": url }))
            .await?;
        let id = res
            .get("targetId")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::Cdp {
                code: 0,
                message: "createTarget returned no targetId".into(),
            })?;
        Ok(tab_action("opened", id, url))
    }

    /// Bring a tab to the front and make it the last-used tab.
    pub async fn focus_tab(&mut self, selector: Option<&str>) -> Result<Value> {
        let info = match selector {
            Some(sel) => self.browser.find_tab(sel).await?,
            None => {
                let pages = self.browser.pages().await?;
                select_tab(&pages, None)?.clone()
            }
        };
        self.browser
            .cdp
            .call(
                None,
                "Target.activateTarget",
                json!({ "targetId": info.id }),
            )
            .await?;
        self.last = Some(info.id.clone());
        Ok(tab_action("focused", &info.id, &info.url))
    }

    /// Close a tab. The selector is required by the caller so a default tab is never closed by accident.
    pub async fn close_tab(&mut self, selector: &str) -> Result<Value> {
        let info = self.browser.find_tab(selector).await?;
        self.browser
            .cdp
            .call(None, "Target.closeTarget", json!({ "targetId": info.id }))
            .await?;
        self.pages.remove(&info.id);
        if self.last.as_deref() == Some(info.id.as_str()) {
            self.last = None;
        }
        Ok(tab_action("closed", &info.id, &info.url))
    }

    /// Tool listing (or one tool's full schema when `name` is given).
    pub async fn list(
        &mut self,
        selector: Option<&str>,
        name: Option<&str>,
        if_revision: Option<u64>,
    ) -> Result<Value> {
        let sel = self.select(selector).await?;
        let tab = short_id(&sel.info.id);
        if let Some(name) = name {
            let t = sel.page.resolve(name).await?;
            return Ok(format::tool_detail(&t));
        }
        let (tools, rev) = sel.page.tools().await?;
        let mut v = format::tools_listing(&tab, &tools, rev, if_revision);
        if tools.is_empty() && if_revision != Some(rev) {
            let note = if sel.page.page_has_api().await? {
                "page has document.modelContext but no tools are registered"
            } else {
                "document.modelContext is absent: the site does not use WebMCP, or the browser lacks the WebMCP flags (see brower launch)"
            };
            v["note"] = json!(note);
        }
        Ok(v)
    }

    /// Invoke a tool. Timeouts are reported in the envelope (`status: "Timeout"`), not as errors.
    pub async fn call(
        &mut self,
        selector: Option<&str>,
        name: &str,
        args: Value,
        timeout_ms: u64,
        max_bytes: usize,
    ) -> Result<Value> {
        let args = match args {
            Value::Null => json!({}),
            Value::Object(_) => args,
            _ => return Err(Error::Usage("tool arguments must be a JSON object".into())),
        };
        let timeout_ms = timeout_ms.clamp(1, MAX_TIMEOUT_MS);
        let sel = self.select(selector).await?;
        let tool = sel.page.resolve(name).await?;
        let t0 = Instant::now();
        match sel
            .page
            .invoke(&tool, args, Duration::from_millis(timeout_ms))
            .await
        {
            Ok(inv) => Ok(format::invocation_envelope(
                name,
                &inv,
                elapsed_ms(t0),
                max_bytes,
            )),
            Err(Error::Timeout { ms, .. }) => Ok(json!({
                "ok": false, "tool": name, "ms": elapsed_ms(t0), "status": "Timeout",
                "error": format!("no result within {ms} ms; invocation cancelled"),
            })),
            Err(e) => Err(e),
        }
    }
}

fn elapsed_ms(t0: Instant) -> u64 {
    t0.elapsed().as_millis() as u64
}

/// Short, human-usable tab id (first 8 chars of the CDP target id).
pub fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

fn tab_action(action: &str, target_id: &str, url: &str) -> Value {
    json!({
        "action": action,
        "id": short_id(target_id),
        "targetId": target_id,
        "url": url,
    })
}
