# 7. UI 插件桥接 SDK（bridge.js）与迁移指南

English | [中文](07-ui-bridge-sdk.zh.md)

> This is the **UI-plugin (WebView) track**. Tutorials 01–06 cover the Rust
> kernel plugin system (`cordis-rslite`); this page covers the browser-side
> bridge that a plugin's `ui/index.html` uses to talk to the host.

A UI plugin runs in a sandboxed iframe served at `starriver-plugin://<name>/`.
It cannot use Node APIs, inline scripts, or `eval` (host CSP). It talks to the
host over a `postMessage` bridge. The host ships a shared SDK, **bridge.js**, so
you do not copy bridge boilerplate into every plugin — upgrades ship with the
host.

## Load the SDK

Add one script tag before your own code:

```html
<script src="starriver-plugin://__host__/bridge.js"></script>
<script src="app.js"></script>
```

The host CSP allowlists the `starriver-plugin://__host__` origin in `script-src`,
so this cross-host script loads. The SDK attaches `window.starriverBridge`:

```js
var bridge = window.starriverBridge;
```

If the page is opened standalone (no host frame), calls reject with
`{code:'NO_BRIDGE'}`. Detect `window.starriverBridge` missing to show a fallback.

## Three channels — pick the right one

| You want to… | Use | Method |
|---|---|---|
| Run **one tool** and read its result (bash, read, search…) | `bridge.callTool(name, args)` | `tools.call` |
| Send a message **into the current Chat session** (Chat-mounted widget) | `bridge.followUp(text)` | `sendFollowUpMessage` |
| Run a **background task** with its own session (independent Tab, batch) | `bridge.runTask(task)` | `pluginTask.run` |

Decision tree:

```
Need a single tool result?            → callTool
Mounted inside Chat, talk to that session? → followUp  (needs a sessionId)
Independent Tab / long batch job?     → runTask   (host allocates a runId)
```

`runTask` is the workhorse for independent Tabs: the host creates an internal
task session (it does **not** appear in the Chat sidebar), queues it if the run
is busy (WI-257), and returns `{runId, queued}`. Reuse the `runId` to continue
the same task with context.

## Run a background task

```js
var runId = null;
async function generate(task) {
  var res = await bridge.runTask(task, runId ? { runId: runId } : {});
  runId = res.runId;                 // reuse next time to keep context
  // Wait for the turn to end (host long-poll), then read the transcript.
  for (;;) {
    var w = await bridge.waitTurn(runId, { timeoutMs: 4000 });
    if (w && w.ended) break;
  }
  var msgs = await bridge.invoke('pluginTask.messages', { runId: runId, limit: 60 });
  return lastAssistantText(msgs);    // your extraction helper
}
```

Approvals (when the agent hits a high-risk tool) arrive as events. Recover
pending ones after an iframe rebuild and relay live ones:

```js
bridge.onApproval(runId, function (ev) { showApprovalCard(ev); });
// user clicks allow:
bridge.approve(runId, requestId, 'allow');
```

## Outbound network

Use `bridge.fetch` — it goes through the host proxy (`pluginTask.proxyFetch`),
which is allowed for the domains in your manifest `net.allow`. It returns a
Response-like object (`ok`, `status`, `headers.get`, `json()`, `text()`):

```js
var res = await bridge.fetch('https://api.openalex.org/works?search=...', { timeoutMs: 30000 });
if (!res.ok) throw new Error('HTTP ' + res.status);
var data = await res.json();
```

Direct `fetch()` from the plugin page is blocked by CSP (`connect-src 'none'`);
do not rely on it. On failure `bridge.fetch` rejects with a `NET_*` code; map it
to your fallback (e.g. hand the search to the agent).

## Persistent widget state

`bridge.state` (WI-258) stores per-plugin state on the host — it survives iframe
rebuilds, unlike `localStorage` (unavailable in the opaque-origin frame):

```js
await bridge.state.set('mode', 'rigorous', { surface: 'tab' });
var s = await bridge.state.get('mode');   // { value, updatedAt }
```

## Context (Chat-mounted widgets)

```js
var ctx = await bridge.getContext();      // { sessionId, theme, locale }
bridge.onContextChange(function (ctx) { /* re-render */ });
```

In an independent Tab `sessionId` is `null` — there is no "current Chat session",
so `followUp` has nothing to target; use `runTask` instead.

## Errors and old hosts

Every call rejects with `{code, message}`; nothing is swallowed. If the host is
too old to implement a method (`METHOD_NOT_FOUND`), the SDK normalizes it to
`HOST_TOO_OLD` so you can degrade explicitly:

```js
try { await bridge.engine.start(); }
catch (e) { if (e.code === 'HOST_TOO_OLD') showUpgradeHint(); }
```

`bridge.engine.start/stop/status` and `bridge.openExternal` are not landed yet
(WI-255 S2/S3) and currently reject `HOST_TOO_OLD`. `bridge.engine.fetch(path)`
(WI-255 S1 local-engine proxy) works for plugins that declare a local engine.

## Migration map (old glue → SDK)

| Old pattern | Replace with |
|---|---|
| `invoke()` + `pending` map + `setTimeout` boilerplate | `bridge.invoke(method, params)` (raw channel preserved) |
| bare `session.execute{task}` (no sessionId) + `session.list` diff to find the session | `bridge.runTask(task)` → `runId` (host allocates; bare execute is denied) |
| `session.waitTurn` / `session.messages` / `session.cancel` | `bridge.waitTurn(runId)` / `pluginTask.messages` / `pluginTask.cancel` |
| `fetchT` three-tier (proxyFetch + direct fallback + circuit breaker) + Response shim | `bridge.fetch(url, {timeoutMs})` |
| `drainTurn` / `executeWhenIdle` drain-then-retry on `SESSION_BUSY` | `bridge.runTask` (host queues, WI-257) |
| `lsGet` / `lsSet` (localStorage) | `bridge.state.get/set` (async) |
| guess approval state by polling | `bridge.onApproval` + `pluginTask.pendingApprovals` (WI-256) |

### Why the old xhs path broke

`xhs-seeding` generated copy with a bare `session.execute{task}` (no sessionId)
and discovered the new session via a `session.list` diff. The host's
`sessionSpawnDenied` gate forbids a plugin without a `background` declaration
from spawning sessions, so the first call returned `FORBIDDEN`. The fix is the
`pluginTask` channel: declare `task:run` / `task:read` (+ `maxPermissionPreset`)
and call `bridge.runTask`. See `xhs-seeding/ui/app.js` for the migrated flow.

### starpaper before/after

```js
// before: ~70 lines of fetchT three-tier + shim + NET backoff
// after:
async function fetchT(url, ms) {
  try { return await bridge.fetch(url, { timeoutMs: Math.min(ms || 30000, 120000) }); }
  catch (e) { throw { code: 'SOURCE_BLOCKED', host: urlHost(url), message: errText(e) }; }
}
```

The search layer still catches `SOURCE_BLOCKED` and hands blocked sources to the
agent — behavior unchanged, glue removed.

## Compatibility

The raw `postMessage` invoke channel is unchanged, so old plugins that do not
load the SDK keep working. Loading the SDK is additive; `bridge.invoke` is the
same call with the boilerplate handled for you.