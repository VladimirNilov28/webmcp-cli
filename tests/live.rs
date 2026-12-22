//! Live tests against a real Chromium-family browser with WebMCP enabled.
//! Skipped unless BROWER_TEST_CDP is set. Example:
//!   brower launch --browser edge --port 9600 --headless --profile <dir>
//!   set BROWER_TEST_CDP=http://127.0.0.1:9600
//!   set BROWER_TEST_FIXTURE=file:///C:/path/to/tests/fixtures/webmcp-basic.html
//!   cargo test --test live

use std::time::Duration;

use brower::browser::{Browser, parse_endpoint};
use brower::error::Error;
use brower::session::Session;
use serde_json::json;

fn config() -> Option<(String, String)> {
    let cdp = std::env::var("BROWER_TEST_CDP").ok()?;
    let fixture = std::env::var("BROWER_TEST_FIXTURE").ok()?;
    Some((cdp, fixture))
}

/// Point the first page at the fixture so the test owns the document it talks to.
async fn navigate_to_fixture(cdp: &str, fixture: &str) {
    let ep = parse_endpoint(cdp, false).expect("endpoint");
    let browser = Browser::connect(&ep).await.expect("connect");
    let pages = browser.pages().await.expect("pages");
    let id = match pages.first() {
        Some(p) => p.id.clone(),
        // A fresh browser may only have a blank tab, which is not a "web page" for brower.
        None => {
            let res = browser
                .cdp
                .call(None, "Target.createTarget", json!({ "url": fixture }))
                .await
                .expect("createTarget");
            res["targetId"].as_str().expect("targetId").to_owned()
        }
    };
    let sess = browser.attach(&id).await.expect("attach");
    browser
        .cdp
        .call(Some(&sess), "Page.enable", json!({}))
        .await
        .expect("Page.enable");
    browser
        .cdp
        .call(Some(&sess), "Page.navigate", json!({ "url": fixture }))
        .await
        .expect("navigate");
    tokio::time::sleep(Duration::from_millis(1500)).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs BROWER_TEST_CDP and BROWER_TEST_FIXTURE; run with --ignored"]
async fn discovery_invocation_timeout_and_errors() {
    let (cdp, fixture) = config().expect("set BROWER_TEST_CDP and BROWER_TEST_FIXTURE");
    navigate_to_fixture(&cdp, &fixture).await;

    let ep = parse_endpoint(&cdp, false).expect("endpoint");
    let mut s = Session::connect(&ep).await.expect("session");

    // Discovery: all three tools, with compact summaries.
    let list = s.list(None, None, None).await.expect("list");
    let names: Vec<&str> = list["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    for expected in ["add_numbers", "slow", "boom"] {
        assert!(names.contains(&expected), "missing {expected} in {names:?}");
    }
    let rev = list["revision"].as_u64().unwrap();

    // Unchanged listing short-circuits.
    let again = s.list(None, None, Some(rev)).await.expect("list again");
    assert_eq!(again["unchanged"], true);

    // Full schema for one tool.
    let one = s
        .list(None, Some("add_numbers"), None)
        .await
        .expect("schema");
    assert_eq!(one["inputSchema"]["required"], json!(["a", "b"]));

    // Successful invocation.
    let ok = s
        .call(None, "add_numbers", json!({ "a": 2, "b": 3 }), 5000, 1000)
        .await
        .expect("call");
    assert_eq!(ok["ok"], true);
    assert_eq!(ok["text"], "5");

    // Deadline: cancelled and reported in the envelope, not as a transport error.
    let slow = s
        .call(None, "slow", json!({ "ms": 5000 }), 300, 1000)
        .await
        .expect("slow call");
    assert_eq!(slow["status"], "Timeout");
    assert_eq!(slow["ok"], false);

    // Page-side exception: structured error.
    let boom = s
        .call(None, "boom", json!({}), 5000, 1000)
        .await
        .expect("boom call");
    assert_eq!(boom["status"], "Error");
    assert!(boom["error"].as_str().unwrap().contains("kaboom"));

    // Unknown tool is a usage-level error with a clear message.
    match s.call(None, "no_such_tool", json!({}), 1000, 1000).await {
        Err(Error::ToolNotFound(_)) => {}
        other => panic!("expected ToolNotFound, got {other:?}"),
    }
}
