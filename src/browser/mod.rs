//! Browser discovery and tab selection. Works against any Chromium that exposes
//! the standard remote-debugging endpoint.

pub mod cdp;
pub mod http;
pub mod launch;

use std::sync::Arc;

use serde_json::{Value, json};

use crate::browser::cdp::Cdp;
use crate::error::{Error, Result};

/// Where the browser's DevTools endpoint lives.
#[derive(Debug, PartialEq, Eq)]
pub enum Endpoint {
    /// `http://host:port` — discovered via `/json/version`.
    Http { host: String, port: u16 },
    /// Direct `ws://` or `wss://` browser WebSocket URL.
    Ws(String),
}

/// Parse `http://127.0.0.1:9222`, `127.0.0.1:9222`, `localhost:9222`, or `ws://...`.
/// Non-loopback hosts are refused unless `allow_remote` is set.
pub fn parse_endpoint(raw: &str, allow_remote: bool) -> Result<Endpoint> {
    let raw = raw.trim();
    if raw.starts_with("ws://") || raw.starts_with("wss://") {
        let host = raw
            .split("://")
            .nth(1)
            .unwrap_or("")
            .split(['/', ':'])
            .next()
            .unwrap_or("");
        check_host(host, allow_remote)?;
        return Ok(Endpoint::Ws(raw.to_owned()));
    }
    let rest = raw
        .strip_prefix("http://")
        .unwrap_or(raw)
        .trim_end_matches('/');
    let (host, port) = match rest.rsplit_once(':') {
        Some((h, p)) => (
            h,
            p.parse::<u16>()
                .map_err(|_| Error::Usage(format!("bad port in '{raw}'")))?,
        ),
        None => {
            return Err(Error::Usage(format!(
                "endpoint '{raw}' needs a port, e.g. http://127.0.0.1:9222"
            )));
        }
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    check_host(host, allow_remote)?;
    Ok(Endpoint::Http {
        host: host.to_owned(),
        port,
    })
}

fn check_host(host: &str, allow_remote: bool) -> Result<()> {
    let loopback = host == "localhost" || host.starts_with("127.") || host == "::1";
    if loopback || allow_remote {
        Ok(())
    } else {
        Err(Error::Usage(format!(
            "refusing remote debugging host '{host}': browser access is privileged; \
             pass --allow-remote to override"
        )))
    }
}

/// One entry from `Target.getTargets`.
#[derive(Clone, Debug)]
pub struct TargetInfo {
    pub id: String,
    pub url: String,
    pub title: String,
}

impl TargetInfo {
    /// Pages a user actually browses; excludes devtools, extensions, and internal `edge://` pages.
    fn is_web_page(&self) -> bool {
        self.url.starts_with("http://")
            || self.url.starts_with("https://")
            || self.url.starts_with("file://")
    }
}

/// A connected browser (browser-level CDP WebSocket).
pub struct Browser {
    pub cdp: Arc<Cdp>,
}

impl Browser {
    pub async fn connect(endpoint: &Endpoint) -> Result<Browser> {
        let ws_url = match endpoint {
            Endpoint::Ws(u) => u.clone(),
            Endpoint::Http { host, port } => {
                let v = http::get_json(host, *port, "/json/version").await?;
                v.get("webSocketDebuggerUrl")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .ok_or_else(|| {
                        Error::Connect("/json/version has no webSocketDebuggerUrl".into())
                    })?
            }
        };
        Ok(Browser {
            cdp: Cdp::connect(&ws_url).await?,
        })
    }

    /// All web-page targets, in the order the browser reports them.
    pub async fn pages(&self) -> Result<Vec<TargetInfo>> {
        Ok(self
            .page_targets()
            .await?
            .into_iter()
            .filter(TargetInfo::is_web_page)
            .collect())
    }

    /// Resolve a selector for tab-management commands. Unlike `select_tab`, this also
    /// matches blank tabs (about:blank, which `pages` hides), by id prefix only, so a
    /// tab created with `tabs new` can be focused or closed.
    pub async fn find_tab(&self, selector: &str) -> Result<TargetInfo> {
        let sel = selector.trim().to_lowercase();
        if !sel.is_empty()
            && sel.parse::<usize>().is_err()
            && let Some(t) = self
                .page_targets()
                .await?
                .into_iter()
                .find(|t| t.id.to_lowercase().starts_with(&sel))
        {
            return Ok(t);
        }
        let pages = self.pages().await?;
        Ok(select_tab(&pages, Some(selector))?.clone())
    }

    /// Every `page`-type target, including blank ones.
    async fn page_targets(&self) -> Result<Vec<TargetInfo>> {
        let res = self.cdp.call(None, "Target.getTargets", json!({})).await?;
        let infos = res
            .get("targetInfos")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(infos
            .iter()
            .filter(|t| t.get("type").and_then(Value::as_str) == Some("page"))
            .map(|t| TargetInfo {
                id: t
                    .get("targetId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                url: t
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                title: t
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
            })
            .collect())
    }

    /// Attach to a target with flattened sessions; returns the session id.
    pub async fn attach(&self, target_id: &str) -> Result<String> {
        let res = self
            .cdp
            .call(
                None,
                "Target.attachToTarget",
                json!({ "targetId": target_id, "flatten": true }),
            )
            .await?;
        res.get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| Error::Cdp {
                code: 0,
                message: "attach returned no sessionId".into(),
            })
    }
}

/// Choose a page. `selector` is `None` (first web page), a 1-based index from
/// `brower tabs`, a target-id prefix, or a case-insensitive URL/title substring.
pub fn select_tab<'a>(pages: &'a [TargetInfo], selector: Option<&str>) -> Result<&'a TargetInfo> {
    let Some(sel) = selector.map(str::trim).filter(|s| !s.is_empty()) else {
        return pages
            .first()
            .ok_or_else(|| Error::NoTab("browser has no web pages open".into()));
    };
    if let Ok(n) = sel.parse::<usize>() {
        return n
            .checked_sub(1)
            .and_then(|i| pages.get(i))
            .ok_or_else(|| Error::NoTab(format!("index {n} out of range (1..={})", pages.len())));
    }
    let needle = sel.to_lowercase();
    if let Some(t) = pages
        .iter()
        .find(|t| t.id.to_lowercase().starts_with(&needle))
    {
        return Ok(t);
    }
    pages
        .iter()
        .find(|t| {
            t.url.to_lowercase().contains(&needle) || t.title.to_lowercase().contains(&needle)
        })
        .ok_or_else(|| Error::NoTab(format!("'{sel}' matches no tab id, index, URL or title")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pages() -> Vec<TargetInfo> {
        vec![
            TargetInfo {
                id: "AB12".into(),
                url: "https://example.com/a".into(),
                title: "Alpha".into(),
            },
            TargetInfo {
                id: "CD34".into(),
                url: "file:///tmp/Probe.html".into(),
                title: "Beta".into(),
            },
        ]
    }

    #[test]
    fn endpoint_forms() {
        assert_eq!(
            parse_endpoint("http://127.0.0.1:9222", false).unwrap(),
            Endpoint::Http {
                host: "127.0.0.1".into(),
                port: 9222
            }
        );
        assert_eq!(
            parse_endpoint("localhost:9333/", false).unwrap(),
            Endpoint::Http {
                host: "localhost".into(),
                port: 9333
            }
        );
        assert!(matches!(
            parse_endpoint("ws://127.0.0.1:1/devtools/browser/x", false),
            Ok(Endpoint::Ws(_))
        ));
    }

    #[test]
    fn remote_hosts_need_opt_in() {
        assert!(parse_endpoint("http://10.0.0.5:9222", false).is_err());
        assert!(parse_endpoint("http://10.0.0.5:9222", true).is_ok());
        assert!(
            parse_endpoint("http://127.0.0.1", false).is_err(),
            "port is required"
        );
    }

    #[test]
    fn tab_selection() {
        let p = pages();
        assert_eq!(select_tab(&p, None).unwrap().id, "AB12");
        assert_eq!(select_tab(&p, Some("2")).unwrap().id, "CD34");
        assert_eq!(select_tab(&p, Some("ab")).unwrap().id, "AB12");
        assert_eq!(select_tab(&p, Some("probe")).unwrap().id, "CD34");
        assert!(select_tab(&p, Some("3")).is_err());
        assert!(select_tab(&p, Some("nothing")).is_err());
    }
}
