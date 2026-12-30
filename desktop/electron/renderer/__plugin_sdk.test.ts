// WI-260 bridge.js SDK unit tests: semantic API shapes, error normalization,
// timeout, capability degradation, event routing/reconnect, context, fetch shim.
// The SDK is loaded for its window.starriverBridge.__create test hook; each test
// builds a fresh instance over an injectable mock transport.

import { describe, it, expect, vi, beforeEach } from 'vitest';
import '../plugin-sdk/bridge.js';

declare global { interface Window { starriverBridge: any; } }

function mockTransport(available = true) {
  const posted: any[] = [];
  let handler: ((data: any) => void) | null = null;
  return {
    posted,
    post: (msg: any) => { posted.push(msg); },
    subscribe: (cb: (data: any) => void) => { handler = cb; return () => { handler = null; }; },
    available: () => available,
    receive: (data: any) => { if (handler) handler(data); },
    respond: (id: string, result: any) => { if (handler) handler({ kind: 'response', id, result }); },
    respondError: (id: string, code: string, message = '') => { if (handler) handler({ kind: 'response', id, error: { code, message } }); },
    lastId: () => posted[posted.length - 1]?.id,
  };
}

function create(available = true) {
  const t = mockTransport(available);
  const bridge = window.starriverBridge.__create(t);
  return { t, bridge };
}

describe('SDK invoke / error normalization', () => {
  it('posts kind:invoke and resolves on response', async () => {
    const { t, bridge } = create();
    const p = bridge.invoke('tools.call', { name: 'bash' });
    expect(t.posted[0]).toMatchObject({ kind: 'invoke', method: 'tools.call', params: { name: 'bash' } });
    expect(t.posted[0].id).toMatch(/^sdk_/);
    t.respond(t.lastId(), { ok: true });
    await expect(p).resolves.toEqual({ ok: true });
  });

  it('rejects with the host error code', async () => {
    const { t, bridge } = create();
    const p = bridge.invoke('x.y');
    t.respondError(t.lastId(), 'FORBIDDEN', 'nope');
    await expect(p).rejects.toMatchObject({ code: 'FORBIDDEN' });
  });

  it('normalizes METHOD_NOT_FOUND to HOST_TOO_OLD', async () => {
    const { t, bridge } = create();
    const p = bridge.invoke('pluginEngine.status');
    t.respondError(t.lastId(), 'METHOD_NOT_FOUND', 'unknown method');
    await expect(p).rejects.toMatchObject({ code: 'HOST_TOO_OLD' });
  });

  it('NO_BRIDGE when the transport is unavailable (standalone page)', async () => {
    const { bridge } = create(false);
    await expect(bridge.invoke('tools.call')).rejects.toMatchObject({ code: 'NO_BRIDGE' });
  });

  it('times out with TIMEOUT', async () => {
    const { bridge } = create();
    await expect(bridge.invoke('slow.method', {}, { timeoutMs: 10 })).rejects.toMatchObject({ code: 'TIMEOUT' });
  });
});

describe('SDK semantic wrappers', () => {
  it('callTool maps to tools.call with arguments', async () => {
    const { t, bridge } = create();
    const p = bridge.callTool('bash', { command: 'ls' });
    expect(t.posted[0]).toMatchObject({ method: 'tools.call', params: { name: 'bash', arguments: { command: 'ls' } } });
    t.respond(t.lastId(), { stdout: 'ok' });
    await expect(p).resolves.toEqual({ stdout: 'ok' });
  });

  it('runTask maps to pluginTask.run and records the subscription', async () => {
    const { t, bridge } = create();
    const p = bridge.runTask('do it', { runId: 'r1', preset: 'auto' });
    expect(t.posted[0]).toMatchObject({ method: 'pluginTask.run', params: { task: 'do it', runId: 'r1', permissionPreset: 'auto' } });
    t.respond(t.lastId(), { runId: 'r1', subscription: 'sub-1', queued: false });
    await expect(p).resolves.toMatchObject({ runId: 'r1', queued: false });
  });

  it('waitTurn maps to pluginTask.wait', async () => {
    const { t, bridge } = create();
    const p = bridge.waitTurn('r1', { timeoutMs: 1000 });
    expect(t.posted[0]).toMatchObject({ method: 'pluginTask.wait', params: { runId: 'r1', timeoutMs: 1000 } });
    t.respond(t.lastId(), { ended: true });
    await expect(p).resolves.toEqual({ ended: true });
  });

  it('approve maps to pluginTask.approve', async () => {
    const { t, bridge } = create();
    const p = bridge.approve('r1', 'a1', 'allow');
    expect(t.posted[0]).toMatchObject({ method: 'pluginTask.approve', params: { runId: 'r1', requestId: 'a1', decision: 'allow' } });
    t.respond(t.lastId(), { ok: true });
    await expect(p).resolves.toEqual({ ok: true });
  });

  it('followUp maps to sendFollowUpMessage', async () => {
    const { t, bridge } = create();
    const p = bridge.followUp('hello', { sessionId: 's1' });
    expect(t.posted[0]).toMatchObject({ method: 'sendFollowUpMessage', params: { text: 'hello', sessionId: 's1' } });
    t.respond(t.lastId(), { queued: false, sessionId: 's1' });
    await expect(p).resolves.toEqual({ queued: false, sessionId: 's1' });
  });

  it('state.set/get carry key/value/scope', async () => {
    const { t, bridge } = create();
    const ps = bridge.state.set('mode', 'rigorous', { surface: 'tab', sessionId: 's1' });
    expect(t.posted[0]).toMatchObject({ method: 'widgetState.set', params: { key: 'mode', value: 'rigorous', surface: 'tab', sessionId: 's1' } });
    t.respond(t.lastId(), { ok: true, bytes: 10 });
    await ps;
    const pg = bridge.state.get('mode');
    expect(t.posted[1]).toMatchObject({ method: 'widgetState.get', params: { key: 'mode' } });
    t.respond(t.lastId(), { value: 'rigorous', updatedAt: 1 });
    await expect(pg).resolves.toMatchObject({ value: 'rigorous' });
  });
});

describe('SDK fetch shim (proxyFetch)', () => {
  it('adapts {status,headers,bodyText} to a Response-like object', async () => {
    const { t, bridge } = create();
    const p = bridge.fetch('https://api.example/x', { timeoutMs: 5000 });
    expect(t.posted[0]).toMatchObject({ method: 'pluginTask.proxyFetch', params: { url: 'https://api.example/x', timeoutMs: 5000 } });
    t.respond(t.lastId(), { status: 200, headers: { 'Content-Type': 'application/json' }, bodyText: '{"x":1}' });
    const res = await p;
    expect(res.ok).toBe(true);
    expect(res.status).toBe(200);
    expect(res.headers.get('content-type')).toBe('application/json');
    expect(res.headers.get('missing')).toBeNull();
    await expect(res.json()).resolves.toEqual({ x: 1 });
    await expect(res.text()).resolves.toBe('{"x":1}');
  });

  it('propagates NET_* error codes for plugin-side policy', async () => {
    const { t, bridge } = create();
    const p = bridge.fetch('https://blocked/x');
    t.respondError(t.lastId(), 'NET_NOT_ALLOWED');
    await expect(p).rejects.toMatchObject({ code: 'NET_NOT_ALLOWED' });
  });
});

describe('SDK download (WI-262 proxyFetch downloadTo)', () => {
  it('posts downloadTo with the 120s default tier and passes the landing result through', async () => {
    const { t, bridge } = create();
    const p = bridge.download('https://arxiv.org/pdf/2401.0001', 'paper.pdf');
    expect(t.posted[0]).toMatchObject({
      method: 'pluginTask.proxyFetch',
      params: { url: 'https://arxiv.org/pdf/2401.0001', downloadTo: 'paper.pdf', timeoutMs: 120000 },
    });
    const landing = { mode: 'download', status: 200, path: '/home/u/.starriver/plugins/p/downloads/paper.pdf', bytes: 3145735, sha256: 'ab'.repeat(32), url: 'https://arxiv.org/pdf/2401.0001', durationMs: 900 };
    t.respond(t.lastId(), landing);
    await expect(p).resolves.toEqual(landing);
  });

  it('forwards maxBytes/headers/timeoutMs options', async () => {
    const { t, bridge } = create();
    const p = bridge.download('https://x/y', 'batch/a.pdf', { maxBytes: 1048576, timeoutMs: 300000, headers: { Accept: 'application/pdf' } });
    expect(t.posted[0].params).toMatchObject({ downloadTo: 'batch/a.pdf', maxBytes: 1048576, timeoutMs: 300000, headers: { Accept: 'application/pdf' } });
    t.respond(t.lastId(), { mode: 'download', status: 200, path: '/p', bytes: 1, sha256: 'x', url: 'https://x/y', durationMs: 1 });
    await p;
  });

  it('propagates cap/escape error codes unchanged', async () => {
    const { t, bridge } = create();
    const p = bridge.download('https://x/y', '../evil.pdf');
    t.respondError(t.lastId(), 'NET_INVALID_PARAMS', 'downloadTo escapes');
    await expect(p).rejects.toMatchObject({ code: 'NET_INVALID_PARAMS' });
  });
});

describe('SDK widget context (WI-263 inline widgets)', () => {
  it('onWidgetContext replays the cached payload, fires on every push, and unsubscribe stops it', async () => {
    const { t, bridge } = create();
    const seen: any[] = [];
    const off = bridge.onWidgetContext((w: any) => seen.push(w));
    expect(seen).toEqual([]); // nothing pushed yet
    t.receive({ kind: 'widgetContext', widget: { toolName: 'bash', toolInput: 'cmd', toolOutput: null, meta: null } });
    t.receive({ kind: 'widgetContext', widget: { toolName: 'bash', toolInput: 'cmd', toolOutput: '{"done":1}', meta: null } });
    expect(seen.map((w) => w.toolOutput)).toEqual([null, '{"done":1}']);
    await expect(bridge.getWidgetContext()).resolves.toEqual({ toolName: 'bash', toolInput: 'cmd', toolOutput: '{"done":1}', meta: null });
    // A late subscriber gets the latest payload immediately.
    const late: any[] = [];
    bridge.onWidgetContext((w: any) => late.push(w));
    expect(late).toHaveLength(1);
    off();
    t.receive({ kind: 'widgetContext', widget: { toolName: 'x', toolInput: '', toolOutput: '', meta: null } });
    expect(seen).toHaveLength(2);
  });

  it('getWidgetContext asks the shell (getContext) when no payload arrived yet and resolves on push', async () => {
    const { t, bridge } = create();
    const p = bridge.getWidgetContext();
    expect(t.posted[0]).toMatchObject({ kind: 'getContext' });
    t.receive({ kind: 'widgetContext', widget: { toolName: 'bash', toolInput: 'a', toolOutput: 'b', meta: { ui: 1 } } });
    await expect(p).resolves.toMatchObject({ toolName: 'bash', toolInput: 'a', toolOutput: 'b', meta: { ui: 1 } });
  });

  it('a handler that throws is isolated (other handlers still run)', () => {
    const { t, bridge } = create();
    const ok: any[] = [];
    bridge.onWidgetContext(() => { throw new Error('boom'); });
    bridge.onWidgetContext((w: any) => ok.push(w));
    t.receive({ kind: 'widgetContext', widget: { toolName: 'bash', toolInput: '', toolOutput: '', meta: null } });
    expect(ok).toHaveLength(1);
  });
});

describe('SDK event routing / reconnect (WI-256)', () => {
  it('routes events by the run subscription recorded at runTask', async () => {
    const { t, bridge } = create();
    const pr = bridge.runTask('t');
    t.respond(t.lastId(), { runId: 'r1', subscription: 'sub-1', queued: false });
    await pr;
    const seen: any[] = [];
    bridge.onEvent('r1', (env: any) => seen.push(env));
    t.receive({ kind: 'event', envelope: { subscription: 'sub-1', type: 'turnEnd', seq: 1, payload: {} } });
    expect(seen).toHaveLength(1);
    expect(seen[0].type).toBe('turnEnd');
  });

  it('onEvent for an unknown run subscribes (reattach) then routes', async () => {
    const { t, bridge } = create();
    const seen: any[] = [];
    bridge.onEvent('r2', (env: any) => seen.push(env));
    // ensureSubscription posts pluginTask.subscribe
    await vi.waitFor(() => expect(t.posted.some((m) => m.method === 'pluginTask.subscribe')).toBe(true));
    const sub = t.posted.find((m) => m.method === 'pluginTask.subscribe');
    t.respond(sub.id, { active: true, subscription: 'sub-2' });
    await vi.waitFor(() => {
      t.receive({ kind: 'event', envelope: { subscription: 'sub-2', type: 'toolResult', seq: 1, payload: {} } });
      expect(seen).toHaveLength(1);
    });
  });

  it('onApproval replays pending then relays live approvalRequested', async () => {
    const { t, bridge } = create();
    const seen: any[] = [];
    bridge.onApproval('r3', (ev: any) => seen.push(ev));
    await vi.waitFor(() => expect(t.posted.some((m) => m.method === 'pluginTask.pendingApprovals')).toBe(true));
    const pa = t.posted.find((m) => m.method === 'pluginTask.pendingApprovals');
    t.respond(pa.id, { pending: [{ requestId: 'a1', toolName: 'write' }] });
    await vi.waitFor(() => expect(seen.some((e) => e.recovered)).toBe(true));
    expect(seen.find((e) => e.recovered).payload.requestId).toBe('a1');
  });
});

describe('SDK context (WI-259)', () => {
  it('getContext requests and resolves on the pushed context', async () => {
    const { t, bridge } = create();
    const p = bridge.getContext();
    expect(t.posted[0]).toMatchObject({ kind: 'getContext' });
    t.receive({ kind: 'context', context: { sessionId: 's1', theme: null, locale: 'en' } });
    await expect(p).resolves.toEqual({ sessionId: 's1', theme: null, locale: 'en' });
  });

  it('onContextChange fires on each push and returns an unsubscribe', async () => {
    const { t, bridge } = create();
    const seen: any[] = [];
    const off = bridge.onContextChange((ctx: any) => seen.push(ctx));
    t.receive({ kind: 'context', context: { sessionId: null, theme: 'dark', locale: 'zh' } });
    expect(seen).toHaveLength(1);
    off();
    t.receive({ kind: 'context', context: { sessionId: 's2', theme: null, locale: 'en' } });
    expect(seen).toHaveLength(1);
  });
});

describe('SDK local methods (WI-255 S2/S3): engine lifecycle + openExternal route through invoke', () => {
  it('engine.start/stop/status post the bridge-local methods; openExternal carries the url', async () => {
    const { t, bridge } = create();
    bridge.engine.status();
    bridge.engine.start();
    bridge.engine.stop();
    bridge.openExternal('https://example.com/paper');
    await new Promise((r) => setTimeout(r, 0));
    const invokes = t.posted.filter((m) => m.kind === 'invoke');
    expect(invokes.map((m) => m.method)).toEqual(['engine.status', 'engine.start', 'engine.stop', 'shell.openExternal']);
    expect(invokes[0].params).toEqual({});
    expect(invokes[3].params).toEqual({ url: 'https://example.com/paper' });
    // Permission/confirm/IPC all live in the plugin host: the bridge only relays.
    for (const m of invokes) t.respond(m.id, { ok: true });
    await new Promise((r) => setTimeout(r, 0));
  });

  it('a host error code (CANCELLED / FORBIDDEN) propagates unchanged to the plugin', async () => {
    const { t, bridge } = create();
    const p = bridge.engine.start();
    await new Promise((r) => setTimeout(r, 0));
    t.respondError(t.lastId(), 'CANCELLED', 'engine start cancelled by the user');
    await expect(p).rejects.toMatchObject({ code: 'CANCELLED' });
  });
});