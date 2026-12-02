// @vitest-environment node
// WI-255: local-engine channel unit tests — manifest parsing/validation,
// per-plugin CSP, target resolution (case-insensitive, traversal-safe),
// the streaming/Range reverse proxy against a REAL loopback http server,
// and the fail-closed kill-switch cache.
import { describe, it, expect, beforeAll, afterAll } from 'vitest';
import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import * as http from 'http';
import {
  parseLocalEngine, engineCsp, matchPluginDir, readLocalEngine, resolveEngineTarget,
  proxyEngineRequest, EngineGate,
} from './engineProxy';

const LEGACY_CSP =
  "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; " +
  "img-src 'self' data:; font-src 'self' data:; connect-src 'none'; base-uri 'none'; form-action 'none'";

describe('parseLocalEngine', () => {
  it('parses camelCase and snake_case declarations', () => {
    expect(parseLocalEngine({ localEngine: { port: 8765, healthPath: '/health', startCommand: 'x' } }))
      .toEqual({ port: 8765, healthPath: '/health', startCommand: 'x' });
    expect(parseLocalEngine({ local_engine: { port: 9000, health_path: '/hz' } }))
      .toEqual({ port: 9000, healthPath: '/hz' });
  });
  it('rejects unsafe/invalid declarations (fail closed → null)', () => {
    expect(parseLocalEngine(null)).toBeNull();
    expect(parseLocalEngine({})).toBeNull();
    expect(parseLocalEngine({ localEngine: {} })).toBeNull();
    expect(parseLocalEngine({ localEngine: { port: 80 } })).toBeNull();
    expect(parseLocalEngine({ localEngine: { port: 1023 } })).toBeNull();
    expect(parseLocalEngine({ localEngine: { port: 65536 } })).toBeNull();
    expect(parseLocalEngine({ localEngine: { port: 8765.5 } })).toBeNull();
    expect(parseLocalEngine({ localEngine: { port: '8765' } })).toBeNull();
    expect(parseLocalEngine({ localEngine: { port: 8765, healthPath: 'health' } })).toBeNull();
    expect(parseLocalEngine({ localEngine: { port: 8765, startCommand: 42 } })).toBeNull();
    expect(parseLocalEngine({ localEngine: { port: 1024 } })).toEqual({ port: 1024 });
    expect(parseLocalEngine({ localEngine: { port: 65535 } })).toEqual({ port: 65535 });
  });
});

describe('engineCsp', () => {
  it('undeclared ⇒ byte-identical legacy CSP', () => {
    expect(engineCsp(LEGACY_CSP, null)).toBe(LEGACY_CSP);
  });
  it('declared ⇒ engine scheme opened for connect/img/media only', () => {
    const csp = engineCsp(LEGACY_CSP, { port: 8765 });
    expect(csp).toContain('connect-src starriver-engine:');
    expect(csp).not.toContain("connect-src 'none'");
    expect(csp).toContain("img-src 'self' data: starriver-engine:");
    expect(csp).toContain('media-src starriver-engine: blob:');
    // Everything else untouched.
    expect(csp).toContain("script-src 'self'");
    expect(csp).toContain("default-src 'none'");
    expect(csp).toContain("base-uri 'none'");
    expect(csp).toContain("form-action 'none'");
  });
  it('WI-260: preserves the SDK script-src origin for declared and undeclared engines', () => {
    const withSdk = LEGACY_CSP.replace("script-src 'self'", "script-src 'self' starriver-plugin://__host__");
    // Undeclared: byte-identical (SDK origin retained).
    expect(engineCsp(withSdk, null)).toBe(withSdk);
    // Declared: engine scheme added without dropping the SDK script origin.
    const csp = engineCsp(withSdk, { port: 8765 });
    expect(csp).toContain('script-src \'self\' starriver-plugin://__host__');
    expect(csp).toContain('connect-src starriver-engine:');
  });
});

describe('target resolution', () => {
  let root: string;
  beforeAll(() => {
    root = fs.mkdtempSync(path.join(os.tmpdir(), 'wi255-engine-'));
    // Mixed-case directory: URL hostnames arrive lowercased (WHATWG).
    fs.mkdirSync(path.join(root, 'VideoCut', 'ui'), { recursive: true });
    fs.writeFileSync(
      path.join(root, 'VideoCut', 'ui', 'manifest.json'),
      JSON.stringify({ entry: 'index.html', tabs: [], localEngine: { port: 8765 } }),
    );
    fs.mkdirSync(path.join(root, 'plain', 'ui'), { recursive: true });
    fs.writeFileSync(
      path.join(root, 'plain', 'ui', 'manifest.json'),
      JSON.stringify({ entry: 'index.html', tabs: [] }),
    );
  });
  afterAll(() => fs.rmSync(root, { recursive: true, force: true }));

  it('matches case-insensitively and reads the declared port', () => {
    expect(matchPluginDir(root, 'videocut')).toBe('VideoCut');
    expect(readLocalEngine(root, 'videocut')).toEqual({ port: 8765 });
    expect(resolveEngineTarget(root, 'videocut')).toEqual({ ok: true, name: 'VideoCut', port: 8765 });
  });
  it('undeclared plugin ⇒ ENGINE_NOT_DECLARED', () => {
    expect(resolveEngineTarget(root, 'plain')).toEqual({ ok: false, code: 'ENGINE_NOT_DECLARED' });
  });
  it('unknown/traversal names ⇒ ENGINE_BAD_NAME', () => {
    expect(resolveEngineTarget(root, 'nope')).toEqual({ ok: false, code: 'ENGINE_BAD_NAME' });
    expect(resolveEngineTarget(root, '..')).toEqual({ ok: false, code: 'ENGINE_BAD_NAME' });
    expect(resolveEngineTarget(root, '')).toEqual({ ok: false, code: 'ENGINE_BAD_NAME' });
    expect(matchPluginDir(root, 'a/b')).toBeNull();
    expect(matchPluginDir(root, 'a\\b')).toBeNull();
  });
});

describe('proxyEngineRequest (real loopback server)', () => {
  const TOTAL = 256 * 1024;
  const byte = (i: number) => i % 251;
  let server: http.Server;
  let port: number;
  const seenHeaders: http.IncomingHttpHeaders[] = [];

  beforeAll(async () => {
    server = http.createServer((req, res) => {
      seenHeaders.push(req.headers);
      const url = new URL(req.url ?? '/', 'http://127.0.0.1');
      if (url.pathname === '/blob') {
        const range = req.headers.range;
        let start = 0, end = TOTAL - 1, partial = false;
        const m = range ? /bytes=(\d*)-(\d*)/.exec(range) : null;
        if (m) {
          partial = true;
          if (m[1]) { start = +m[1]; end = m[2] ? Math.min(+m[2], TOTAL - 1) : TOTAL - 1; }
          else { start = TOTAL - +m[2]; }
        }
        const len = end - start + 1;
        res.writeHead(partial ? 206 : 200, {
          'Content-Type': 'application/octet-stream',
          'Content-Length': String(len),
          'Accept-Ranges': 'bytes',
          'X-Engine': 'mock',
          ...(partial ? { 'Content-Range': `bytes ${start}-${end}/${TOTAL}` } : {}),
        });
        let i = start;
        const tick = () => {
          if (i > end) { res.end(); return; }
          const n = Math.min(32 * 1024, end - i + 1);
          const buf = Buffer.alloc(n);
          for (let k = 0; k < n; k++) buf[k] = byte(i + k);
          i += n;
          res.write(buf);
          setTimeout(tick, 10);
        };
        tick();
        return;
      }
      if (url.pathname === '/echo' && req.method === 'POST') {
        const chunks: Buffer[] = [];
        req.on('data', (c) => chunks.push(c));
        req.on('end', () => {
          const body = Buffer.concat(chunks);
          res.writeHead(200, { 'Content-Length': String(body.length) });
          res.end(body);
        });
        return;
      }
      res.writeHead(404); res.end();
    });
    await new Promise<void>((r) => server.listen(0, '127.0.0.1', () => r()));
    port = (server.address() as { port: number }).port;
  });
  afterAll(async () => { await new Promise((r) => server.close(r)); });

  it('streams the full body with correct bytes and timing', async () => {
    const t0 = Date.now();
    const res = await proxyEngineRequest(new Request('https://videocut/blob'), port);
    expect(res.status).toBe(200);
    expect(res.headers.get('x-engine')).toBe('mock');
    const reader = res.body!.getReader();
    let first: number | null = null, total = 0, ok = true;
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      if (first === null) first = Date.now() - t0;
      for (let k = 0; k < value.length; k++) if (value[k] !== byte(total + k)) ok = false;
      total += value.length;
    }
    const dur = Date.now() - t0;
    expect(total).toBe(TOTAL);
    expect(ok).toBe(true);
    expect(first!).toBeLessThan(dur * 0.6); // streamed, not buffered-then-sent
  });

  it('passes Range through and returns 206 + Content-Range (video seek)', async () => {
    const res = await proxyEngineRequest(
      new Request('https://videocut/blob', { headers: { Range: 'bytes=100000-100999' } }), port);
    expect(res.status).toBe(206);
    expect(res.headers.get('content-range')).toBe(`bytes 100000-100999/${TOTAL}`);
    expect(res.headers.get('accept-ranges')).toBe('bytes');
    const buf = new Uint8Array(await res.arrayBuffer());
    expect(buf.length).toBe(1000);
    for (let k = 0; k < buf.length; k++) expect(buf[k]).toBe(byte(100000 + k));
  });

  it('supports suffix ranges (tail seek)', async () => {
    const res = await proxyEngineRequest(
      new Request('https://videocut/blob', { headers: { Range: 'bytes=-500' } }), port);
    expect(res.status).toBe(206);
    const buf = new Uint8Array(await res.arrayBuffer());
    expect(buf.length).toBe(500);
    expect(buf[0]).toBe(byte(TOTAL - 500));
  });

  it('streams request bodies (upload) and strips hop-by-hop headers', async () => {
    const up = new Uint8Array(128 * 1024);
    for (let k = 0; k < up.length; k++) up[k] = byte(k);
    const res = await proxyEngineRequest(
      new Request('https://videocut/echo', {
        method: 'POST', body: up,
        headers: { 'X-Custom': 'keep', Connection: 'keep-alive', 'Transfer-Encoding': 'chunked' },
      }), port);
    expect(res.status).toBe(200);
    const back = new Uint8Array(await res.arrayBuffer());
    expect(back.length).toBe(up.length);
    for (let k = 0; k < back.length; k++) expect(back[k]).toBe(up[k]);
    const last = seenHeaders[seenHeaders.length - 1];
    expect(last['x-custom']).toBe('keep');
    // Node's http client manages connection/transfer-encoding itself; the
    // proxy must not forward the frame's values as extra duplicates.
    expect(String(last['transfer-encoding'] ?? '')).not.toContain('chunked, chunked');
  });

  it('upstream down ⇒ 502 ENGINE_UPSTREAM', async () => {
    const dead = http.createServer();
    await new Promise<void>((r) => dead.listen(0, '127.0.0.1', () => r()));
    const deadPort = (dead.address() as { port: number }).port;
    await new Promise((r) => dead.close(r));
    const res = await proxyEngineRequest(new Request('https://videocut/blob'), deadPort);
    expect(res.status).toBe(502);
    expect(await res.text()).toContain('ENGINE_UPSTREAM');
  });

  it('audits completed requests', async () => {
    const lines: string[] = [];
    const res = await proxyEngineRequest(new Request('https://videocut/blob'), port, (l) => lines.push(l));
    await res.arrayBuffer();
    expect(lines.length).toBe(1);
    expect(lines[0]).toContain('status=200');
    expect(lines[0]).toContain(`bytes=${TOTAL}`);
  });
});

describe('EngineGate (kill switch)', () => {
  it('caches positive results within ttl', async () => {
    let calls = 0;
    const gate = new EngineGate(async () => { calls++; return true; }, 5000);
    expect(await gate.allowed('p')).toBe(true);
    expect(await gate.allowed('p')).toBe(true);
    expect(calls).toBe(1);
  });
  it('fail-closes on query error and retries after the short negative ttl', async () => {
    let calls = 0;
    const gate = new EngineGate(async () => { calls++; throw new Error('host down'); }, 5000);
    expect(await gate.allowed('p')).toBe(false);
    expect(await gate.allowed('p')).toBe(false); // negative cache, no hammering
    expect(calls).toBe(1);
    await new Promise((r) => setTimeout(r, 1100));
    expect(await gate.allowed('p')).toBe(false);
    expect(calls).toBe(2);
  });
  it('disabled plugin stays disabled; per-plugin isolation', async () => {
    const gate = new EngineGate(async (p) => p !== 'off', 5000);
    expect(await gate.allowed('off')).toBe(false);
    expect(await gate.allowed('on')).toBe(true);
  });
});