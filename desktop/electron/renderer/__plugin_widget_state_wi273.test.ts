// WI-273 plugin-side regression: starpaper/videocut localStorage→widgetState
// conversion (hydrate-on-load + persist-on-write) and xhs follow-up button.
//
// Loads the REAL plugin pages (index.html + app.js) from the starplugins
// monorepo into jsdom over a shared mock bridge/store, so a "reload" with the
// same store proves state survives an iframe rebuild. The starplugins repo is
// external to openstarriver and not present on every machine — the suite skips
// gracefully when it is absent (no new environmental failures elsewhere).

import { describe, it, expect, beforeEach } from 'vitest';
import fs from 'node:fs';
import path from 'node:path';

const PLUGINS_DIR =
  process.env.STARPLUGINS_DIR || '/Users/xiaomo-macpro/Documents/Projects/starplugins';
const present = fs.existsSync(PLUGINS_DIR);

function readPlugin(name: string) {
  const dir = path.join(PLUGINS_DIR, name, 'ui');
  const html = fs.readFileSync(path.join(dir, 'index.html'), 'utf8');
  const app = fs.readFileSync(path.join(dir, 'app.js'), 'utf8');
  return { html, app };
}

// Strip external <script src> tags (bridge.js / app.js) — we install a mock
// bridge and eval app.js ourselves.
function mountBody(html: string) {
  const noScripts = html.replace(/<script[^>]*src=[^>]*><\/script>/gi, '');
  const m = noScripts.match(/<body[^>]*>([\s\S]*)<\/body>/i);
  document.body.innerHTML = m ? m[1] : noScripts;
}

interface MockBridge {
  calls: { set: [string, unknown][]; followUp: [string, any][] };
  state: {
    list: () => Promise<any>;
    get: (k: string) => Promise<any>;
    set: (k: string, v: unknown) => Promise<any>;
    delete: (k: string) => Promise<any>;
  };
  invoke: (...a: any[]) => Promise<any>;
  runTask: (...a: any[]) => Promise<any>;
  waitTurn: (...a: any[]) => Promise<any>;
  getContext: () => Promise<any>;
  followUp: (text: string, opts?: any) => Promise<any>;
  onEvent: () => () => void;
  onApproval: () => () => void;
  onContextChange: () => () => void;
  onWidgetContext: () => () => void;
  fetch: (...a: any[]) => Promise<any>;
}

function makeBridge(store: Record<string, unknown>, sessionId: string | null): MockBridge {
  const calls = { set: [] as [string, unknown][], followUp: [] as [string, any][] };
  const noop = () => () => {};
  return {
    calls,
    state: {
      list: async () => ({
        keys: Object.keys(store).map((k) => ({ key: k, surface: '', sessionId: '', bytes: 0, updatedAt: 0 })),
      }),
      get: async (k: string) => ({ value: k in store ? store[k] : null, updatedAt: 0 }),
      set: async (k: string, v: unknown) => {
        store[k] = v;
        calls.set.push([k, v]);
        return { ok: true, bytes: 0 };
      },
      delete: async (k: string) => {
        delete store[k];
        return { ok: true };
      },
    },
    invoke: async () => ({}),
    runTask: async () => ({ runId: 'r1', subscription: 'sub1' }),
    waitTurn: async () => ({ ended: true }),
    getContext: async () => ({ sessionId, theme: null, locale: 'zh' }),
    followUp: async (text: string, opts?: any) => {
      calls.followUp.push([text, opts]);
      return { queued: false, sessionId: opts && opts.sessionId };
    },
    onEvent: noop,
    onApproval: noop,
    onContextChange: noop,
    onWidgetContext: noop,
    fetch: async () => ({ ok: true, status: 200, headers: { get: () => null }, json: async () => ({}), text: async () => '' }),
  };
}

const flush = () => new Promise((r) => setTimeout(r, 20));

async function loadPlugin(name: string, store: Record<string, unknown>, sessionId: string | null = null) {
  const { html, app } = readPlugin(name);
  mountBody(html);
  const bridge = makeBridge(store, sessionId);
  (window as any).starriverBridge = bridge;
  // app.js is a self-contained (async) IIFE; eval in the jsdom global scope.
  // eslint-disable-next-line no-new-func
  new Function(app)();
  // jsdom's readyState is already 'complete', so a classic-script plugin that
  // binds on DOMContentLoaded (xhs) would never see the event. Dispatch it to
  // simulate the browser lifecycle the host actually provides.
  document.dispatchEvent(new Event('DOMContentLoaded'));
  await flush();
  return bridge;
}

describe.skipIf(!present)('WI-273 plugin widgetState + follow-up', () => {
  beforeEach(() => {
    document.body.innerHTML = '';
    delete (window as any).starriverBridge;
  });

  it('starpaper persists mode via widgetState and restores it on reload', async () => {
    const store: Record<string, unknown> = {};
    // First load (empty store): default rigorous, switch to fast → persist.
    const b1 = await loadPlugin('starpaper', store);
    expect(document.getElementById('modeRig')!.style.fontWeight).toBe('700');
    document.getElementById('modeFast')!.click();
    await flush();
    expect(store['sp_mode']).toBe('fast');
    expect(b1.calls.set.some(([k, v]) => k === 'sp_mode' && v === 'fast')).toBe(true);

    // Reload with the SAME store (iframe rebuild) → hydration restores fast.
    await loadPlugin('starpaper', store);
    expect(document.getElementById('modeFast')!.style.fontWeight).toBe('700');
    expect(document.getElementById('modeRig')!.style.fontWeight).toBe('400');
  });

  it('videocut persists engine base URL via widgetState and restores it on reload', async () => {
    const store: Record<string, unknown> = {};
    const b1 = await loadPlugin('videocut', store);
    const input = document.getElementById('baseUrl') as HTMLInputElement;
    input.value = 'http://127.0.0.1:9999';
    input.dispatchEvent(new Event('change'));
    await flush();
    expect(store['vc_base']).toBe('http://127.0.0.1:9999');
    expect(b1.calls.set.some(([k]) => k === 'vc_base')).toBe(true);

    await loadPlugin('videocut', store);
    expect((document.getElementById('baseUrl') as HTMLInputElement).value).toBe('http://127.0.0.1:9999');
  });

  it('xhs follow-up writes the result into the current context session', async () => {
    const store: Record<string, unknown> = {};
    const bridge = await loadPlugin('xhs-seeding', store, 's1');
    (document.getElementById('result') as HTMLTextAreaElement).value = '种草文案终稿';
    document.getElementById('followUpBtn')!.click();
    await flush();
    expect(bridge.calls.followUp.length).toBe(1);
    expect(bridge.calls.followUp[0][0]).toBe('种草文案终稿');
    expect(bridge.calls.followUp[0][1]).toMatchObject({ sessionId: 's1' });
  });

  it('xhs follow-up guides the user when no session is open (no silent send)', async () => {
    const store: Record<string, unknown> = {};
    const bridge = await loadPlugin('xhs-seeding', store, null);
    (document.getElementById('result') as HTMLTextAreaElement).value = '种草文案终稿';
    document.getElementById('followUpBtn')!.click();
    await flush();
    expect(bridge.calls.followUp.length).toBe(0);
    expect(document.getElementById('toast')!.textContent).toContain('会话');
  });
});