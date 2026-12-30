// WI-255 真机冒烟前置契约（env 门控：STARPLUGINS_VIDEOCUT_UI 指向 starplugins/videocut/ui，
// 不在本机则跳过）：在 jsdom 里加载插件页真实的 index.html + app.js，用假的宿主桥
// （window.parent.postMessage）和按 URL 分派的 fetch 脚本，锁定：
//   ① 出站顺序 宿主引擎通道(starriver-engine://) → 直连 → Agent 中转；
//   ② ENGINE_UPSTREAM 是引擎侧失败，不触发直连降级；
//   ③ 一键启动走桥本地 engine.start（零 LLM）；取消不启动；旧宿主(HOST_TOO_OLD) 退回 agent。
import { describe, it, expect, beforeAll, afterEach, vi } from 'vitest';
import * as fs from 'fs';
import * as path from 'path';

const UI = process.env.STARPLUGINS_VIDEOCUT_UI;

function jsonResponse(status: number, body: unknown) {
  return new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } });
}

function respond(id: string, result?: unknown, error?: unknown) {
  window.dispatchEvent(new MessageEvent('message', { data: { kind: 'response', id, ...(error !== undefined ? { error } : { result }) } }));
}

// Loads the real page. `autoStatus` is what the fake host answers to engine.status
// (the page asks for it after a successful probe to show the managed-pid note).
function loadPage(autoStatus?: unknown) {
  const html = fs.readFileSync(path.join(UI!, 'index.html'), 'utf8');
  const body = html.match(/<body[^>]*>([\s\S]*)<\/body>/i)![1].replace(/<script[^>]*><\/script>/g, '');
  document.body.innerHTML = body;
  const posted: any[] = [];
  const fakeParent = {
    postMessage: (msg: any) => {
      posted.push(msg);
      if (msg && msg.method === 'engine.status' && autoStatus !== undefined) {
        setTimeout(() => respond(msg.id, autoStatus), 0);
      }
    },
  };
  Object.defineProperty(window, 'parent', { value: fakeParent, configurable: true });
  (window as any).localStorage.clear();
  (0, eval)(fs.readFileSync(path.join(UI!, 'app.js'), 'utf8'));
  return { posted };
}

const text = (id: string) => document.getElementById(id)!.textContent || '';
const wait = (ms: number) => new Promise((r) => setTimeout(r, ms));
async function until(check: () => boolean, ms = 4000) {
  const end = Date.now() + ms;
  while (Date.now() < end) { if (check()) return; await wait(20); }
  throw new Error('condition not met in time: ' + document.getElementById('engineStatus')!.textContent);
}

describe('videocut ui ↔ host engine channel (WI-255, env-gated)', () => {
  beforeAll(() => {
    if (!UI) return;
    if (!(AbortSignal as any).timeout) {
      (AbortSignal as any).timeout = (ms: number) => { const c = new AbortController(); setTimeout(() => c.abort(), ms); return c.signal; };
    }
  });
  afterEach(() => { document.body.innerHTML = ''; });

  it('① host channel first: starriver-engine://<host>/api/health, badge online, managed pid note', async () => {
    if (!UI) return;
    const calls: string[] = [];
    (window as any).fetch = vi.fn(async (url: string) => {
      calls.push(String(url));
      return jsonResponse(200, { ok: true, version: '1.2.3', ffmpeg: 'ok', jobs: 0 });
    });
    loadPage({ declared: true, running: true, managed: true, pid: 42 });
    await until(() => text('channelBadge') === '引擎在线');
    expect(calls[0]).toMatch(/^starriver-engine:\/\/[^/]+\/api\/health$/);
    expect(text('engineStatus')).toContain('宿主引擎通道');
    expect(text('engineStatus')).toContain('v1.2.3');
    await until(() => text('engineStatus').includes('pid 42'));
    // Online verdict was written before the managed note arrived (note is additive).
    expect(text('engineStatus')).toContain('宿主引擎通道');
  });

  it('② CSP-blocked host channel (TypeError) falls back to direct http://127.0.0.1:8765', async () => {
    if (!UI) return;
    const calls: string[] = [];
    (window as any).fetch = vi.fn(async (url: string) => {
      calls.push(String(url));
      if (String(url).startsWith('starriver-engine:')) throw new TypeError('Failed to fetch');
      return jsonResponse(200, { ok: true, version: '0.9', ffmpeg: 'ok', jobs: 0 });
    });
    loadPage({ declared: true, running: true, managed: false });
    await until(() => text('channelBadge') === '引擎在线');
    expect(calls[0]).toMatch(/^starriver-engine:\/\//);
    expect(calls[1]).toBe('http://127.0.0.1:8765/api/health');
    expect(text('engineStatus')).toContain('直连');
  });

  it('③ ENGINE_UPSTREAM (engine down) is an engine reply: no direct fallback, badge offline', async () => {
    if (!UI) return;
    const calls: string[] = [];
    (window as any).fetch = vi.fn(async (url: string) => {
      calls.push(String(url));
      return new Response('ENGINE_UPSTREAM: connect ECONNREFUSED 127.0.0.1:8765', { status: 502 });
    });
    loadPage();
    await until(() => text('channelBadge') === '引擎离线');
    expect(calls).toHaveLength(1);
    expect(text('engineStatus')).toContain('ENGINE_UPSTREAM');
  });

  it('④ both channels blocked → agent relay (pluginTask.run curl) parses the reported JSON', async () => {
    if (!UI) return;
    (window as any).fetch = vi.fn(async () => { throw new TypeError('Failed to fetch'); });
    const { posted } = loadPage();
    await until(() => posted.some((m) => m.method === 'pluginTask.run'));
    const run = posted.find((m) => m.method === 'pluginTask.run');
    expect(run.params.task).toContain('curl');
    expect(run.params.task).toContain('http://127.0.0.1:8765/api/health');
    respond(run.id, { runId: 'r-1' });
    await until(() => posted.some((m) => m.method === 'pluginTask.wait'));
    respond(posted.find((m) => m.method === 'pluginTask.wait').id, { ended: true });
    await until(() => posted.some((m) => m.method === 'pluginTask.messages'));
    respond(posted.find((m) => m.method === 'pluginTask.messages').id,
      [{ role: 'assistant', content: '{"ok":true,"version":"9.9","ffmpeg":"ok","jobs":1}' }]);
    await until(() => text('channelBadge') === '引擎在线');
    expect(text('engineStatus')).toContain('Agent中转');
    expect(text('engineStatus')).toContain('v9.9');
  });

  it('⑤ 一键启动 → bridge-local engine.start (no agent run); CANCELLED → nothing; HOST_TOO_OLD → agent fallback', async () => {
    if (!UI) return;
    const fetchMock = vi.fn(async (url: string) => {
      if (String(url).startsWith('starriver-engine:')) throw new TypeError('Failed to fetch');
      return new Response('{"error":"down"}', { status: 503 });
    });
    (window as any).fetch = fetchMock;
    const { posted } = loadPage({ declared: true, running: true, managed: true, pid: 7 });
    await until(() => text('channelBadge') === '引擎离线');
    posted.length = 0;

    // Happy path: host starts the engine (the confirm dialog is the host's, not the page's).
    const startBtn = document.getElementById('startBtn') as HTMLButtonElement;
    startBtn.click();
    await until(() => posted.some((m) => m.method === 'engine.start'));
    expect(posted.some((m) => m.method === 'pluginTask.run')).toBe(false);
    // From now on the host channel works (engine is up).
    (window as any).fetch = vi.fn(async () => jsonResponse(200, { ok: true, version: '1.2.3', ffmpeg: 'ok', jobs: 0 }));
    respond(posted.find((m) => m.method === 'engine.start').id, { declared: true, running: true, managed: true, pid: 7 });
    await until(() => text('engineStatus').includes('pid 7'));
    expect(text('channelBadge')).toBe('引擎在线');
    expect(posted.some((m) => m.method === 'pluginTask.run')).toBe(false);

    // Cancelled: no agent fallback either.
    posted.length = 0;
    (document.getElementById('startBtn') as HTMLButtonElement).click();
    await until(() => posted.some((m) => m.method === 'engine.start'));
    respond(posted.find((m) => m.method === 'engine.start').id, undefined, { code: 'CANCELLED', message: 'cancelled' });
    await wait(50);
    expect(posted.some((m) => m.method === 'pluginTask.run')).toBe(false);
    expect((document.getElementById('startBtn') as HTMLButtonElement).disabled).toBe(false);

    // Old host: HOST_TOO_OLD → the agent path is used (run message carries the serve command).
    posted.length = 0;
    (document.getElementById('startBtn') as HTMLButtonElement).click();
    await until(() => posted.some((m) => m.method === 'engine.start'));
    respond(posted.find((m) => m.method === 'engine.start').id, undefined, { code: 'HOST_TOO_OLD', message: 'engine.start not available on this host' });
    await until(() => posted.some((m) => m.method === 'pluginTask.run'));
    expect(posted.find((m) => m.method === 'pluginTask.run').params.task).toContain('videocut serve --daemon');
  });
});
