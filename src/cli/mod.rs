//! Command-line interface. Hand-rolled parsing keeps dependencies minimal; the
//! command surface is small enough that a parser crate would add more than it saves.

use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;

use crate::browser::http;
use crate::browser::launch::{LaunchOpts, launch};
use crate::browser::parse_endpoint;
use crate::error::{Error, Result};
use crate::mcp;
use crate::session::{DEFAULT_MAX_BYTES, DEFAULT_TIMEOUT_MS, Session};

const DEFAULT_ENDPOINT: &str = "http://127.0.0.1:9222";

const USAGE: &str = "\
brower - WebMCP-first browser runtime for Hermes

USAGE:
  brower [global options] <command> [args]

COMMANDS:
  status                      browser, tabs, WebMCP availability
  tabs                        list open web pages (index, id, title, url)
  tabs new [URL]              open a new tab (about:blank if no URL)
  tabs focus                  bring the selected tab (--tab) to the front
  tabs close --tab SEL        close the tab matching SEL (--tab is required)
  tools [NAME]                list WebMCP tools on the selected tab, or one tool's full schema
  call NAME [JSON|@FILE|-]    invoke a tool with a JSON object of arguments
  launch [options]            start Chrome/Edge with remote debugging and WebMCP enabled
  mcp                         serve MCP over STDIO for Hermes

GLOBAL OPTIONS:
  --cdp URL          DevTools endpoint (default $BROWER_CDP_URL or http://127.0.0.1:9222)
  --tab SEL          tab: 1-based index, id prefix, or URL/title substring
  --allow-remote     permit a non-loopback --cdp host (privileged; off by default)
  --json             print machine-readable JSON instead of text
  --timeout-ms N     call deadline (default 15000, max 120000)
  --max-bytes N      cap on returned text (default 16384)

LAUNCH OPTIONS:
  --browser NAME     chrome | edge | path (default edge)
  --port N           remote debugging port (default 9222)
  --profile DIR      user-data dir (default %LOCALAPPDATA%\\brower\\profile)
  --headless         start headless
  --url URL          initial page
";

#[derive(Default)]
struct Globals {
    cdp: Option<String>,
    tab: Option<String>,
    allow_remote: bool,
    json: bool,
    timeout_ms: Option<u64>,
    max_bytes: Option<usize>,
}

/// Entry point: parse args, run the command, return the process exit code.
pub async fn run(argv: Vec<String>) -> i32 {
    match dispatch(argv).await {
        Ok(code) => code,
        Err(e) => {
            eprintln!("brower: {e}");
            1
        }
    }
}

async fn dispatch(argv: Vec<String>) -> Result<i32> {
    let mut g = Globals::default();
    let mut pos: Vec<String> = Vec::new();
    let mut launch_opts = LaunchOpts {
        browser: "edge".into(),
        port: 9222,
        profile: None,
        headless: false,
        disable_gpu: false,
        url: None,
    };
    let mut it = argv.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-h" | "--help" => pos.insert(0, "help".to_owned()),
            "--cdp" => g.cdp = Some(value(&mut it, "--cdp")?),
            "--tab" => g.tab = Some(value(&mut it, "--tab")?),
            "--allow-remote" => g.allow_remote = true,
            "--json" => g.json = true,
            "--timeout-ms" => g.timeout_ms = Some(number(&value(&mut it, "--timeout-ms")?)? as u64),
            "--max-bytes" => g.max_bytes = Some(number(&value(&mut it, "--max-bytes")?)?),
            "--browser" => launch_opts.browser = value(&mut it, "--browser")?,
            "--port" => launch_opts.port = number(&value(&mut it, "--port")?)? as u16,
            "--profile" => launch_opts.profile = Some(PathBuf::from(value(&mut it, "--profile")?)),
            "--headless" => launch_opts.headless = true,
            "--disable-gpu" => launch_opts.disable_gpu = true,
            "--url" => launch_opts.url = Some(value(&mut it, "--url")?),
            s if s.starts_with("--") && s.len() > 2 => {
                return Err(Error::Usage(format!("unknown option {s}; see --help")));
            }
            _ => pos.push(a),
        }
    }
    let cmd = if pos.is_empty() {
        None
    } else {
        Some(pos.remove(0))
    };

    let Some(cmd) = cmd else {
        print!("{USAGE}");
        return Ok(2);
    };
    let endpoint_raw = g
        .cdp
        .clone()
        .or_else(|| std::env::var("BROWER_CDP_URL").ok())
        .unwrap_or_else(|| DEFAULT_ENDPOINT.into());
    let max_bytes = g.max_bytes.unwrap_or(DEFAULT_MAX_BYTES);

    match cmd.as_str() {
        "help" => {
            print!("{USAGE}");
            Ok(0)
        }
        "launch" => {
            let (exe, profile) = launch(&launch_opts)?;
            let port = launch_opts.port;
            println!(
                "started {} with profile {}",
                exe.display(),
                profile.display()
            );
            wait_ready(port).await?;
            println!("DevTools ready at http://127.0.0.1:{port} (WebMCP enabled)");
            Ok(0)
        }
        "mcp" => {
            let endpoint = parse_endpoint(&endpoint_raw, g.allow_remote)?;
            mcp::serve(mcp::Config {
                endpoint,
                max_bytes,
            })
            .await?;
            Ok(0)
        }
        "tabs" if !pos.is_empty() => {
            let endpoint = parse_endpoint(&endpoint_raw, g.allow_remote)?;
            let mut s = Session::connect(&endpoint).await?;
            let v = match pos[0].as_str() {
                "new" => s.open_tab(pos.get(1).map(String::as_str)).await?,
                "focus" => s.focus_tab(g.tab.as_deref()).await?,
                "close" => {
                    let sel = g.tab.as_deref().ok_or_else(|| {
                        Error::Usage("tabs close needs --tab SEL (no default tab is closed)".into())
                    })?;
                    s.close_tab(sel).await?
                }
                other => {
                    return Err(Error::Usage(format!(
                        "unknown tabs subcommand '{other}'; use new, focus or close"
                    )));
                }
            };
            if g.json {
                println!("{v}");
            } else {
                println!(
                    "{} [{}] {}",
                    v["action"].as_str().unwrap_or(""),
                    v["id"].as_str().unwrap_or(""),
                    v["url"].as_str().unwrap_or("")
                );
            }
            Ok(0)
        }
        "status" | "tabs" | "tools" | "call" => {
            let endpoint = parse_endpoint(&endpoint_raw, g.allow_remote)?;
            let mut s = Session::connect(&endpoint).await?;
            let tab = g.tab.as_deref();
            match cmd.as_str() {
                "status" => {
                    let v = s.status(tab).await?;
                    if g.json {
                        println!("{v}")
                    } else {
                        print_status(&v)
                    }
                    Ok(0)
                }
                "tabs" => {
                    let v = s.status(tab).await?;
                    if g.json {
                        println!("{}", v["tabs"]);
                    } else {
                        print_tabs(&v["tabs"]);
                    }
                    Ok(0)
                }
                "tools" => {
                    let name = pos.first().map(String::as_str);
                    let v = s.list(tab, name, None).await?;
                    if g.json || name.is_some() {
                        println!(
                            "{}",
                            if name.is_some() {
                                serde_json::to_string_pretty(&v)?
                            } else {
                                v.to_string()
                            }
                        );
                    } else {
                        print_tools(&v);
                    }
                    Ok(0)
                }
                _ => {
                    let name = pos
                        .first()
                        .ok_or_else(|| Error::Usage("usage: brower call NAME [JSON]".into()))?;
                    let args = read_args(pos.get(1).map(String::as_str))?;
                    let timeout = g.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
                    let v = s.call(tab, name, args, timeout, max_bytes).await?;
                    print_call(&v, g.json)
                }
            }
        }
        other => Err(Error::Usage(format!(
            "unknown command '{other}'; see --help"
        ))),
    }
}

fn value(it: &mut impl Iterator<Item = String>, flag: &str) -> Result<String> {
    it.next()
        .ok_or_else(|| Error::Usage(format!("{flag} needs a value")))
}

fn number(s: &str) -> Result<usize> {
    s.parse()
        .map_err(|_| Error::Usage(format!("expected a number, got '{s}'")))
}

/// `JSON` literal, `@file`, or `-` for stdin. Absent means no arguments.
fn read_args(raw: Option<&str>) -> Result<Value> {
    let text = match raw {
        None => return Ok(Value::Object(Default::default())),
        Some("-") => {
            let mut s = String::new();
            std::io::stdin().read_to_string(&mut s)?;
            s
        }
        Some(s) if s.starts_with('@') => std::fs::read_to_string(&s[1..])
            .map_err(|e| Error::Usage(format!("cannot read {}: {e}", &s[1..])))?,
        Some(s) => s.to_owned(),
    };
    serde_json::from_str(&text)
        .map_err(|e| Error::Usage(format!("arguments are not valid JSON: {e}")))
}

/// Poll the DevTools endpoint until the freshly launched browser answers, within a total deadline.
async fn wait_ready(port: u16) -> Result<()> {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        if http::get_json("127.0.0.1", port, "/json/version")
            .await
            .is_ok()
        {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            return Err(Error::Connect(format!(
                "browser did not answer on port {port} within 20 s"
            )));
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

fn print_status(v: &Value) {
    println!("pages: {}", v["pages"]);
    if let Some(sel) = v.get("selected").filter(|s| !s.is_null()) {
        println!(
            "selected: [{}] {} {}",
            sel["n"],
            sel["id"].as_str().unwrap_or(""),
            sel["url"].as_str().unwrap_or("")
        );
        println!(
            "webmcp: domain={} page_api={} tools={}",
            yes_no(&v["webmcpDomain"]),
            yes_no(&v["pageApi"]),
            v["tools"]
        );
    }
    print_tabs(&v["tabs"]);
}

fn yes_no(v: &Value) -> &'static str {
    if v.as_bool().unwrap_or(false) {
        "yes"
    } else {
        "no"
    }
}

fn print_tabs(tabs: &Value) {
    for t in tabs.as_array().into_iter().flatten() {
        println!(
            "  {:>2}  {:<8}  {}  {}",
            t["n"],
            t["id"].as_str().unwrap_or(""),
            t["title"].as_str().unwrap_or(""),
            t["url"].as_str().unwrap_or("")
        );
    }
}

fn print_tools(v: &Value) {
    if v.get("unchanged") == Some(&Value::Bool(true)) {
        println!("unchanged (revision {})", v["revision"]);
        return;
    }
    println!(
        "tab {} · revision {} · {} tool(s)",
        v["tab"].as_str().unwrap_or(""),
        v["revision"],
        v["count"]
    );
    for t in v["tools"].as_array().into_iter().flatten() {
        println!(
            "  {}({})  {}",
            t["name"].as_str().unwrap_or(""),
            t["args"].as_str().unwrap_or(""),
            t["description"].as_str().unwrap_or("")
        );
    }
    if let Some(note) = v.get("note").and_then(Value::as_str) {
        println!("  note: {note}");
    }
}

fn print_call(v: &Value, json: bool) -> Result<i32> {
    let ok = v["ok"] == Value::Bool(true);
    if json {
        println!("{v}");
    } else if ok {
        match v.get("text").and_then(Value::as_str) {
            Some(t) => println!("{t}"),
            None => println!("{}", v.get("output").cloned().unwrap_or(Value::Null)),
        }
    } else {
        let msg = v["error"]
            .as_str()
            .unwrap_or(v["status"].as_str().unwrap_or("failed"));
        eprintln!(
            "brower: {} {}: {msg}",
            v["tool"].as_str().unwrap_or("tool"),
            v["status"].as_str().unwrap_or("failed")
        );
    }
    Ok(if ok { 0 } else { 1 })
}
