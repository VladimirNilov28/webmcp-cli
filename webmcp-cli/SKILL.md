---
name: webmcp-cli
description: "Use when testing WebMCP tools with the brower CLI or MCP."
version: 1.0.0
author: Hermes Agent
license: MIT
metadata:
  hermes:
    tags: [webmcp, browser, cdp, testing, mcp]
    related_skills: [dogfood, systematic-debugging]
---

# webmcp-cli (brower)

brower is a Rust CLI and STDIO MCP server (repo: C:\Users\test\webmcp-cli, binary `brower` on PATH). It connects to a Chromium-family browser (Chrome 158+, Edge 159+) over DevTools, discovers the WebMCP tools a page registers, and invokes them. Hermes decides what to test; brower only discovers and invokes.

Registered in Hermes as the MCP server `brower` (`hermes mcp test brower`).

## When to Use

- The user asks to test, list, or call WebMCP tools on a web page.
- The user wants a browser's tool surface inspected (names, schemas, descriptions).
- Debugging why a page's WebMCP tools are missing or failing.

Do not use for general browser automation, screenshots, or DOM clicking; brower does none of that. When the task is a UI regression on a page that has no WebMCP tools, use `brower status` only to confirm the browser is attached, then drive the UI with `browser_exec` (see the dogfood skill). `tools=0` on such a page is expected and is not a failure.

## Commands (CLI)

```
brower status                       browser, tabs, webmcpDomain/pageApi flags, tool count
brower tabs                         numbered open pages
brower tools                        tools on the selected tab (name, args summary, description)
brower tools NAME                   full JSON Schema for one tool
brower call NAME '{"a":1}'          invoke; prints text result; exit 1 on failure
brower call NAME @args.json         arguments from a file; `-` reads stdin
brower launch --browser edge|chrome [--headless] [--url URL] [--port 9222]
brower mcp                          run the STDIO MCP server (Hermes starts this itself)
```

Global options: `--tab SEL` (1-based index, id prefix, or URL/title substring), `--json`, `--timeout-ms N` (call deadline, default 15000, max 120000), `--max-bytes N` (text cap, default 16384), `--cdp URL` (or env `BROWER_CDP_URL`, default http://127.0.0.1:9222), `--allow-remote` (required for non-loopback hosts).

## Commands (MCP, in Hermes)

Deferred tools. Load with `tool_search` using the keyword `brower`, not generic words.

- `mcp__brower__browser_status`
- `mcp__brower__webmcp_list` (args: `tab`, `tool` for one schema, `if_revision` to skip unchanged lists)
- `mcp__brower__webmcp_call` (args: `tool`, `arguments`, `timeout_ms`, `tab`)

## Workflow

1. `status`. If `pages` is 0, open a page (`launch --url` or open one in the browser). If `webmcpDomain` is false, the browser is not a WebMCP build; start one with `brower launch`.
2. If `pageApi` is false, the site does not use WebMCP, or the browser lacks the flags. `brower launch` sets the flags.
3. `tools` to see names and argument summaries; `tools NAME` only for the tool you will call.
4. `call` only for tools the user asked for. Report the tool, arguments, and returned text. Do not infer page state the tool did not return.

## Result shape

`call` and `webmcp_call` return `{ok, tool, ms, text | output, error?, status?, truncated?}`.
- `status: Completed` with `ok: true`: success.
- `status: Error`: an exception thrown in the page's `execute`; the message is in `error`.
- `status: Timeout`: brower cancelled at the deadline. Raise `timeout_ms` only if the tool is genuinely slow.
- `status: Canceled`: cancelled by the page or brower.
- Tool errors such as "not registered in the current page document" mean the page navigated or reloaded; re-list.

## Pitfalls

- Navigation or reload invalidates previously listed tools. Re-list after any page change.
- A new profile's first start can take several seconds; `launch` waits up to 20 s for DevTools.
- Chrome 136+ ignores remote debugging on the default profile. `launch` uses a separate profile dir, so do not point `--cdp` at your everyday browser unless it was started with `--remote-debugging-port` and a non-default profile.
- `launch` writes browser output to `<profile>.log` next to the profile dir; check it if a launch hangs.
- Blank tabs are not selectable; open a web page first.
- `status` shows `pageApi: false` for pages without WebMCP and for browsers missing the flags. Both look the same from brower; check the browser launch first.

## Verification

- Verified on Windows with Edge 159 and Chrome 158.
- Fixture page: `tests/fixtures/webmcp-basic.html` (tools `add_numbers`, `slow`, `boom`).
- Live test: `BROWER_TEST_CDP=<cdp url> BROWER_TEST_FIXTURE=<file url> cargo test --test live -- --ignored`.

## Known limits

- Tested only on Windows. Linux and macOS launch paths are untested.
- No active-tab notion; default is the last used tab, else the first web page.
- Tools only (no resources or prompts).
- The DevTools `WebMCP` domain is experimental and may change.
