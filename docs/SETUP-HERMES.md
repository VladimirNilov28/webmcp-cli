# webmcp-cli (brower) setup for Hermes

Everything needed to run the `brower` WebMCP CLI and its Hermes MCP server on this machine.

## Files in this repo

- `webmcp-cli/SKILL.md`: the Hermes skill (copy of `hermes skills`/software-development/webmcp-cli).
- `webmcp-cli/hermes-config-snippet.yaml`: the `mcp_servers` entry for Hermes.
- `docs/SETUP-HERMES.md`: this file.

The Target QA regression workflow is a separate skill: `target-ui-bug-regression` (in the Hermes skills directory, not in this repo).

## 1. Hermes MCP server

Current entry in `~/.hermes/config.yaml` (do not hand-edit; use `hermes mcp add` or `hermes config set`):

```yaml
mcp_servers:
  brower:
    command: brower
    args:
      - mcp
    enabled: true
```

Verify: `hermes mcp list` should show `brower  brower mcp  all  enabled`, and `hermes mcp test brower` should pass.

## 2. Browser endpoint

`brower` reads the DevTools endpoint in this order:

1. `--cdp URL` global option
2. `BROWER_CDP_URL` environment variable
3. Default `http://127.0.0.1:9222`

Global options go before the subcommand, e.g. `brower --cdp http://127.0.0.1:9222 status`.

The `--cdp` form inside MCP `args` is not tested yet. Use the default config above unless you need a different port.

## 3. Start the browser

Option A (brower launches it, separate profile):

```
brower launch --browser edge --url https://experience-qa.adobe.com/#/@taasqa1/target/activities/activityLibrary --port 9222
```

Option B (your own browser, started with remote debugging):

```
msedge --remote-debugging-port=9222 --user-data-dir="C:\Users\test\AppData\Local\hermes\cache\scratch\edge-profile"
```

Requirements:
- Chrome 158+ or Edge 159+.
- Never point at the default profile. Chrome 136+ ignores remote debugging there.
- Log in to Target QA yourself. Hermes never types credentials.

## 4. Verify

```
brower status
```

Expected: `pages: 1` or more, `webmcp: domain=yes page_api=yes`. `tools=0` means the page exposes no WebMCP tools (true for Target QA); the browser tool still works.

Hermes-side: `hermes mcp test brower`.

## 5. Troubleshooting

- `cannot connect to browser: 127.0.0.1:9222 ... refused`: the browser isn't running with remote debugging on that port. Start it with step 3.
- `webmcp: domain=no`: browser is not a WebMCP build (wrong version or flags). Use `brower launch`.
- `pageApi: false`: the page doesn't use WebMCP. Expected for UI-only pages.
- Tool errors after navigation: re-list tools (`brower tools`); page changes invalidate them.

## Limits

- `brower` only discovers and calls WebMCP tools. It does not click, type, or take screenshots. UI tests use the browser automation tool on the same port.
- Tested on Windows only (Edge 159, Chrome 158).
