# brower

A small, WebMCP-first browser runtime for Hermes Agent. It connects to an existing
Chromium-family browser (Chrome 158+, Edge 159+) over the DevTools Protocol, discovers
WebMCP tools registered by the page, and invokes them with structured arguments.

It is not a test framework, a visual agent, or a general browser automation library.
Hermes decides what to test; brower provides efficient, correct access to the page's tools.

## Quick start

```
cargo install --path .                      # installs `brower` to ~/.cargo/bin

brower launch --browser edge --url https://example.com/app   # Chrome/Edge with
                                                             # remote debugging + WebMCP
brower status                               # browser, tabs, WebMCP availability
brower tools                                # tool names, descriptions, argument summaries
brower tools add_numbers                    # one tool's full JSON Schema
brower call add_numbers '{"a":2,"b":40}'    # invoke; prints the text result
brower --tab 2 call slow '{"ms":500}' --timeout-ms 2000 --json
```

Connecting to a browser you started yourself: it must expose remote debugging and have the
WebMCP switches (`--enable-features=WebMCP --enable-webmcp-testing`). Chrome 136+ ignores
`--remote-debugging-port` on the default profile, so use a separate `--user-data-dir`
(`brower launch` does this for you).

Endpoint: `--cdp URL` or `BROWER_CDP_URL`, default `http://127.0.0.1:9222`. Non-loopback hosts
are refused unless `--allow-remote` is given.

## Hermes integration

Register the STDIO server (run once; then start a new Hermes session):

```
printf 'y\n' | hermes mcp add brower --command brower --args mcp
hermes mcp test brower
```

Exposed MCP tools (three, deliberately):

| Tool | Purpose |
|---|---|
| `browser_status` | browser, tabs, selected tab, `webmcpDomain`, `pageApi`, tool count |
| `webmcp_list` | tools on the selected tab (name, description, arg summary); `tool` returns full schema; `if_revision` returns `unchanged` when nothing changed |
| `webmcp_call` | invoke `tool` with `arguments`; optional `timeout_ms` (default 15000, max 120000); returns `{ok, tool, ms, text \| output, error?, status?}` |

All three accept `tab` (1-based index, id prefix, or URL/title substring). STDIO carries protocol
frames only; diagnostics go to stderr when `BROWER_LOG` is set.

## Verified behaviour

Verified on this machine (Windows 11) with Edge 159.0.4402.72 and Chrome 158.0.8127.88, headless
and with the fixture page `tests/fixtures/webmcp-basic.html`:

- Discovery of three tools with schemas; `unchanged` short-circuit on the same revision.
- Successful invocation (`text: "5"`), page-side exception (`status: Error`, message preserved).
- Deadline: a 5 s tool with `timeout_ms: 500` returns `status: Timeout` after ~500 ms and the
  invocation is cancelled in the browser.
- Dynamic registration after load is picked up; tool removal via `AbortSignal` is reported.
- Navigation: tools from the old document disappear and invoking them returns "not registered";
  reload gives the new document's tools.
- Page without WebMCP: `pageApi: false`. Browser without the flags: `pageApi: false` with the DevTools
  domain still present (so the page-API flag is what matters for page tools).
- Hermes: `hermes mcp test brower` discovers the three tools; a Hermes chat session called
  `mcp__brower__webmcp_list` and `mcp__brower__webmcp_call` and returned the correct result.
- Automated: 19 unit tests, plus `tests/live.rs` (run with `BROWER_TEST_CDP` and `BROWER_TEST_FIXTURE`).

## WebMCP surface this relies on

Findings from probing the real browsers (not from the docs alone):

- The page API is `document.modelContext` with `registerTool(tool, {signal?})` (returns a Promise
  since Chrome 151), `getTools()`, and `executeTool(tool, inputObject)`. `navigator.modelContext`
  was removed in Chrome 152. `navigator.modelContextTesting`, mentioned in some third-party docs,
  was not present in these builds.
- brower uses the DevTools domain `WebMCP`: `enable` (replays current tools as `toolsAdded`),
  `invokeTool {frameId, toolId, input}` → `{invocationId}`, the async `toolResponded` event
  (`status`: `Completed` | `Error` | `Canceled`, plus `output` or `errorText`/`exception`), and
  `cancelInvocation`. Tool events carry `toolId`, `name`, `description`, `inputSchema`, `frameId`.
- Tool ids are per document. A reload issues new ids and does not always send `toolsRemoved`,
  so brower clears a frame's tools on `Page.frameNavigated`.
- Enabling the page API needs `--enable-features=WebMCP --enable-webmcp-testing`. We passed both
  and did not test each alone.

## Architecture and decisions

- **CDP client: own minimal implementation** on `tokio-tungstenite` (no TLS), not `chromiumoxide`.
  chromiumoxide's generated protocol predates the `WebMCP` domain, so we need raw methods anyway,
  and its ~60k lines of generated code add compile time. Trade-off: we own protocol correctness
  for the handful of methods we use.
- **WebMCP via the DevTools domain, not JavaScript injection.** No page scripts are injected; events
  keep a live tool registry per page; invocations get IDs and can be cancelled; frames are explicit.
  Trade-off: the `WebMCP` domain is experimental and may change. A page-JS fallback is not implemented.
- **Registry kept by an event pump** with a process-wide monotonically increasing revision.
  Listings take `if_revision`, so unchanged discovery costs a few bytes. On event loss (broadcast
  lag) the pump requests a resync.
- **Invocation** waits on `toolResponded` with a deadline; results that arrive before the reply are
  buffered. A timeout cancels in the browser and returns a structured `Timeout` envelope, not a
  transport error.
- **MCP over STDIO, hand-written** (JSON-RPC 2.0, newline-delimited). The surface is four methods and
  three tools; the official SDK would add more dependency weight than it saves. Protocol versions
  2025-06-18, 2025-03-26, 2024-11-05 are negotiated.
- **Token economy:** listings give `name`, short description and an argument summary such as
  `layer:enum(sauce|cheese)?`; full schema on request; text-only results return plain `text`;
  text is capped at `--max-bytes`/16 KB with `truncated: true`.
- **Launch:** Chrome/Edge are started with a dedicated profile, the WebMCP switches and remote
  debugging, and their output is written next to the profile (`<profile>.log`).
- **Dependencies:** `tokio`, `tokio-tungstenite` (connect only), `futures-util`, `serde_json`.
  No HTTP client, no CLI parser, no MCP SDK.

## Security

- Browser access is privileged. Default endpoint is loopback; remote hosts need `--allow-remote`.
- Discovered tools are never invoked automatically; only `call` or `webmcp_call` invokes them.
- No credentials are stored or printed. The Hermes entry carries no secrets.

## Limitations

- Tested on Windows with Edge 159 and Chrome 158 only. The Linux/macOS launch paths are written but
  not run.
- No "active tab" from CDP: the default is the last used tab, else the first web page. Use `--tab`.
- A tool name registered in several frames is reported as ambiguous.
- Only tools (no resources or prompts), as per WebMCP today.
- Input validation is left to the page (brower only requires a JSON object).
- The MCP server handles one request at a time; a long call delays other requests.
- Blank tabs are not "web pages" and are not selectable; open a page first.

## Development

```
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
BROWER_TEST_CDP=http://127.0.0.1:9600 BROWER_TEST_FIXTURE=file:///ABS/tests/fixtures/webmcp-basic.html cargo test --test live
```

Layout: `cdp.rs` (WebSocket client), `http.rs` (discovery GET), `browser.rs` (endpoints, targets,
tab selection), `webmcp.rs` (registry, invocation), `session.rs` (operations shared by CLI and MCP),
`format.rs` (envelopes and summaries), `mcp.rs` (STDIO server), `cli.rs`, `launch.rs`.
