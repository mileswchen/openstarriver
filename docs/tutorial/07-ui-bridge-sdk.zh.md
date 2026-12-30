# 7. UI 插件桥接 SDK（bridge.js）与迁移指南

[English](07-ui-bridge-sdk.md) | 中文

> 本页属于 **UI 插件（WebView） track**。教程 01–06 讲的是 Rust 内核插件系统
> （`cordis-rslite`）；本页讲插件 `ui/index.html` 与宿主通信的浏览器侧桥接。

UI 插件运行在沙箱 iframe 中，由 `starriver-plugin://<name>/` 提供服务。受宿主
CSP 约束，不能用 Node API、内联脚本或 `eval`，只能通过 `postMessage` 桥与宿主
通信。宿主统一内置一份 SDK——**bridge.js**，你不必把桥接样板复制进每个插件，
升级随宿主一起发布。

## 引入 SDK

在你自己的代码之前加一个 script 标签：

```html
<script src="starriver-plugin://__host__/bridge.js"></script>
<script src="app.js"></script>
```

宿主 CSP 的 `script-src` 已把 `starriver-plugin://__host__` 源加入白名单，因此
这个跨 host 脚本可以加载。SDK 挂载到 `window.starriverBridge`：

```js
var bridge = window.starriverBridge;
```

若页面被独立打开（没有宿主 frame），调用会以 `{code:'NO_BRIDGE'}` 拒绝。可检测
`window.starriverBridge` 是否缺失去显示降级提示。

## 三条通道——选对的那条

| 你想… | 用 | 方法 |
|---|---|---|
| 跑**单个工具**并读结果（bash、read、search…） | `bridge.callTool(name, args)` | `tools.call` |
| 把消息**发进当前 Chat 会话**（Chat 挂载组件） | `bridge.followUp(text)` | `sendFollowUpMessage` |
| 跑一个**自带会话的后台任务**（独立 Tab、批量） | `bridge.runTask(task)` | `pluginTask.run` |

决策树：

```
只要单个工具结果？                 → callTool
挂在 Chat 内、要和该会话对话？      → followUp（需要 sessionId）
独立 Tab / 长批量任务？            → runTask（宿主分配 runId）
```

`runTask` 是独立 Tab 的主力：宿主创建内部任务会话（**不**进 Chat 侧栏），run
忙碌时由宿主排队（WI-257），返回 `{runId, queued}`。复用 `runId` 即可带上下文
续跑同一任务。

## 跑一个后台任务

```js
var runId = null;
async function generate(task) {
  var res = await bridge.runTask(task, runId ? { runId: runId } : {});
  runId = res.runId;                 // 下次复用，保留上下文
  // 等回合结束（宿主长轮询），再读 transcript。
  for (;;) {
    var w = await bridge.waitTurn(runId, { timeoutMs: 4000 });
    if (w && w.ended) break;
  }
  var msgs = await bridge.invoke('pluginTask.messages', { runId: runId, limit: 60 });
  return lastAssistantText(msgs);    // 你自己的提取函数
}
```

审批（agent 命中高危工具时）以事件到达。iframe 重建后恢复待决审批、并中继实时
审批：

```js
bridge.onApproval(runId, function (ev) { showApprovalCard(ev); });
// 用户点允许：
bridge.approve(runId, requestId, 'allow');
```

## 出站网络

用 `bridge.fetch`——它走宿主代理（`pluginTask.proxyFetch`），仅放行 manifest
`net.allow` 声明的域。返回类 Response 对象（`ok`、`status`、`headers.get`、
`json()`、`text()`）：

```js
var res = await bridge.fetch('https://api.openalex.org/works?search=...', { timeoutMs: 30000 });
if (!res.ok) throw new Error('HTTP ' + res.status);
var data = await res.json();
```

插件页直接 `fetch()` 被 CSP（`connect-src 'none'`）拦截，不要依赖。失败时
`bridge.fetch` 以 `NET_*` 码拒绝；把它映射到你的兜底（如把检索转交 agent）。

## 持久化组件状态

`bridge.state`（WI-258）把按插件隔离的状态存在宿主侧——iframe 重建后仍在，不像
`localStorage`（opaque-origin frame 中不可用）：

```js
await bridge.state.set('mode', 'rigorous', { surface: 'tab' });
var s = await bridge.state.get('mode');   // { value, updatedAt }
```

## 上下文（Chat 挂载组件）

```js
var ctx = await bridge.getContext();      // { sessionId, theme, locale }
bridge.onContextChange(function (ctx) { /* 重渲染 */ });
```

独立 Tab 中 `sessionId` 为 `null`——没有「当前 Chat 会话」，`followUp` 无目标，
改用 `runTask`。

## 错误与旧宿主

每个调用都以 `{code, message}` 拒绝，不吞错。若宿主过旧、未实现某方法
（`METHOD_NOT_FOUND`），SDK 归一化为 `HOST_TOO_OLD`，便于你显式降级：

```js
try { await bridge.engine.start(); }
catch (e) { if (e.code === 'HOST_TOO_OLD') showUpgradeHint(); }
```

`bridge.engine.start/stop/status` 与 `bridge.openExternal` 尚未落地（WI-255
S2/S3），当前以 `HOST_TOO_OLD` 拒绝。`bridge.engine.fetch(path)`（WI-255 S1
本地引擎反代）对声明了本地引擎的插件可用。

## 迁移对照（旧胶水 → SDK）

| 旧写法 | 替换为 |
|---|---|
| `invoke()` + `pending` map + `setTimeout` 样板 | `bridge.invoke(method, params)`（裸通道保留） |
| 裸 `session.execute{task}`（无 sessionId）+ `session.list` 差集找会话 | `bridge.runTask(task)` → `runId`（宿主分配；裸 execute 被拒） |
| `session.waitTurn` / `session.messages` / `session.cancel` | `bridge.waitTurn(runId)` / `pluginTask.messages` / `pluginTask.cancel` |
| `fetchT` 三层（proxyFetch + direct 兜底 + 断路器）+ Response shim | `bridge.fetch(url, {timeoutMs})` |
| `drainTurn` / `executeWhenIdle` 遇 `SESSION_BUSY` 先排空再重试 | `bridge.runTask`（宿主排队，WI-257） |
| `lsGet` / `lsSet`（localStorage） | `bridge.state.get/set`（异步） |
| 靠轮询猜测审批状态 | `bridge.onApproval` + `pluginTask.pendingApprovals`（WI-256） |

### 旧 xhs 路径为什么断

`xhs-seeding` 用裸 `session.execute{task}`（无 sessionId）生成文案，再靠
`session.list` 差集发现新会话。宿主的 `sessionSpawnDenied` 闸门禁止未声明
`background` 的插件新建会话，因此首轮调用返回 `FORBIDDEN`。修法是走 `pluginTask`
通道：声明 `task:run` / `task:read`（+ `maxPermissionPreset`），调用
`bridge.runTask`。迁移后的流程见 `xhs-seeding/ui/app.js`。

### starpaper 前后对比

```js
// 之前：约 70 行 fetchT 三层 + shim + NET 退避
// 之后：
async function fetchT(url, ms) {
  try { return await bridge.fetch(url, { timeoutMs: Math.min(ms || 30000, 120000) }); }
  catch (e) { throw { code: 'SOURCE_BLOCKED', host: urlHost(url), message: errText(e) }; }
}
```

检索层仍捕获 `SOURCE_BLOCKED` 并把被阻断源转交 agent——行为不变，胶水删除。

## 兼容性

裸 `postMessage` invoke 通道不变，未引入 SDK 的老插件照常工作。引入 SDK 是增量
的；`bridge.invoke` 就是同一调用，只是样板由 SDK 代劳。