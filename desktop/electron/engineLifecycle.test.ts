// @vitest-environment node
// WI-255 S2/S3: local-engine lifecycle (status / two-phase start / stop) and the
// main-process `shell.openExternal` target classifier. Real processes + a real
// loopback "engine" (node one-liner) — the same shape as the videocut engine.

import { describe, it, expect, beforeAll, afterAll, afterEach } from 'vitest';
import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import * as net from 'net';
import { EngineLifecycle, probeHealth } from './engineLifecycle';
import { parseLocalEngine } from './engineProxy';
import { classifyOpenTarget } from './openTarget';

async function freePort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const srv = net.createServer();
    srv.listen(0, '127.0.0.1', () => {
      const { port } = srv.address() as net.AddressInfo;
      srv.close(() => resolve(port));
    });
    srv.on('error', reject);
  });
}

function writeManifest(root: string, name: string, localEngine: Record<string, unknown>) {
  fs.mkdirSync(path.join(root, name, 'ui'), { recursive: true });
  fs.writeFileSync(path.join(root, name, 'ui', 'manifest.json'), JSON.stringify({ name, localEngine }));
}

/** A tiny HTTP engine: `/health` → 200 "ok". Returns the start command. */
function engineCommand(port: number): string {
  return `node -e "require('http').createServer((q,s)=>s.end('ok')).listen(${port},'127.0.0.1')"`;
}

const alive: EngineLifecycle[] = [];
function lifecycle(root: string, gate: (p: string) => Promise<boolean> = async () => true) {
  const lc = new EngineLifecycle(root, { allowed: gate }, { healthTimeoutMs: 800, startTimeoutMs: 10000, pollMs: 150 });
  alive.push(lc);
  return lc;
}
afterEach(() => { for (const lc of alive.splice(0)) lc.dispose(); });

describe('EngineLifecycle', () => {
  let root: string;
  beforeAll(() => { root = fs.mkdtempSync(path.join(os.tmpdir(), 'wi255-')); });
  afterAll(() => { fs.rmSync(root, { recursive: true, force: true }); });

  it('status/startCommand for undeclared or start-less plugins fail closed', async () => {
    const lc = lifecycle(root);
    expect(await lc.status('ghost')).toEqual({ declared: false, running: false, managed: false });
    expect(lc.startCommand('ghost')).toMatchObject({ ok: false, code: 'ENGINE_NOT_DECLARED' });
    writeManifest(root, 'nostart', { port: 65000, healthPath: '/health' });
    expect(lc.startCommand('nostart')).toMatchObject({ ok: false, code: 'ENGINE_NO_START_COMMAND' });
    const st = await lc.status('nostart');
    expect(st).toMatchObject({ declared: true, running: false, managed: false, port: 65000, healthPath: '/health' });
    expect(st.startCommand).toBeUndefined();
  });

  it('start refuses when the kill switch is off or the confirmed command differs (nothing spawned)', async () => {
    const port = await freePort();
    writeManifest(root, 'videocut', { port, healthPath: '/health', startCommand: engineCommand(port) });
    const closed = lifecycle(root, async () => false);
    await expect(closed.start('videocut', engineCommand(port))).rejects.toMatchObject({ code: 'ENGINE_DISABLED' });
    expect((await closed.status('videocut')).managed).toBe(false);

    const lc = lifecycle(root);
    expect(lc.startCommand('videocut')).toEqual({ ok: true, command: engineCommand(port) });
    await expect(lc.start('videocut', `${engineCommand(port)} ; rm -rf /`)).rejects.toMatchObject({ code: 'ENGINE_COMMAND_MISMATCH' });
    const st = await lc.status('videocut');
    expect(st.running).toBe(false);
    expect(st.managed).toBe(false);
    await expect(lc.start('videocut', 'node -e "process.exit(3)"')).rejects.toMatchObject({ code: 'ENGINE_COMMAND_MISMATCH' });
  });

  it('starts the declared command, reports managed+healthy, is idempotent, and stop kills the tree', async () => {
    const port = await freePort();
    writeManifest(root, 'videocut', { port, healthPath: '/health', startCommand: engineCommand(port) });
    const lc = lifecycle(root);
    const command = (lc.startCommand('videocut') as { command: string }).command;

    const started = await lc.start('videocut', command);
    expect(started).toMatchObject({ declared: true, running: true, managed: true, port, healthStatus: 200 });
    expect(started.pid).toBeGreaterThan(0);
    expect(typeof started.startedAt).toBe('string');
    // The tree is really ours: the health endpoint answers through the grandchild.
    expect(await probeHealth(port, '/health')).toEqual({ status: 200, body: 'ok' });

    // Idempotent: a second start keeps the SAME pid (no second engine).
    const again = await lc.start('videocut', command);
    expect(again.pid).toBe(started.pid);
    expect(again.managed).toBe(true);

    const stopped = await lc.stop('videocut');
    expect(stopped.managed).toBe(false);
    // SIGTERM to the process group: the engine is gone (probe refused).
    await expect(probeHealth(port, '/health', 1500)).rejects.toBeDefined();
    expect((await lc.status('videocut')).running).toBe(false);
    // Stopping again is a no-op report.
    expect((await lc.stop('videocut')).managed).toBe(false);
  });

  it('a user-started engine is reported, never adopted or killed', async () => {
    const port = await freePort();
    writeManifest(root, 'videocut', { port, healthPath: '/health', startCommand: engineCommand(port) });
    // "User" engine: a plain http server in this test process.
    const server = (await import('http')).createServer((_q, s) => s.end('ok'));
    await new Promise<void>((r) => server.listen(port, '127.0.0.1', () => r()));
    try {
      const lc = lifecycle(root);
      const st = await lc.start('videocut', engineCommand(port));
      expect(st).toMatchObject({ running: true, managed: false, healthStatus: 200 });
      expect(st.pid).toBeUndefined();
      const afterStop = await lc.stop('videocut');
      expect(afterStop).toMatchObject({ running: true, managed: false });
    } finally {
      await new Promise<void>((r) => server.close(() => r()));
    }
  });

  it('a crashing command surfaces ENGINE_START_FAILED with the exit code and stderr tail', async () => {
    writeManifest(root, 'crashy', { port: 65001, healthPath: '/health', startCommand: 'node -e "console.error(\'boom detail\');process.exit(3)"' });
    const lc = lifecycle(root, async () => true);
    // Short start timeout so a non-listening port fails fast.
    const fast = new EngineLifecycle(root, { allowed: async () => true }, { healthTimeoutMs: 300, startTimeoutMs: 4000, pollMs: 100 });
    alive.push(fast);
    const command = (fast.startCommand('crashy') as { command: string }).command;
    const err: any = await fast.start('crashy', command).catch((e) => e);
    expect(err.code).toBe('ENGINE_START_FAILED');
    expect(err.message).toContain('exited with code 3');
    expect(err.message).toContain('boom detail');
    expect((await fast.status('crashy')).managed).toBe(false);
    void lc;
  });

  it('dispose kills every managed engine', async () => {
    const a = await freePort();
    const b = await freePort();
    writeManifest(root, 'eng-a', { port: a, healthPath: '/health', startCommand: engineCommand(a) });
    writeManifest(root, 'eng-b', { port: b, healthPath: '/health', startCommand: engineCommand(b) });
    const lc = lifecycle(root);
    await lc.start('eng-a', (lc.startCommand('eng-a') as { command: string }).command);
    await lc.start('eng-b', (lc.startCommand('eng-b') as { command: string }).command);
    lc.dispose();
    await expect(probeHealth(a, '/health', 1500)).rejects.toBeDefined();
    await expect(probeHealth(b, '/health', 1500)).rejects.toBeDefined();
    expect((await lc.status('eng-a')).managed).toBe(false);
  });

  it('probeHealth rejects on a closed port and reports non-200 statuses as "up"', async () => {
    const port = await freePort();
    await expect(probeHealth(port, '/health', 300)).rejects.toBeDefined();
    const server = (await import('http')).createServer((_q, s) => { s.statusCode = 503; s.end('starting'); });
    await new Promise<void>((r) => server.listen(port, '127.0.0.1', () => r()));
    try {
      expect(await probeHealth(port, '/health')).toEqual({ status: 503, body: 'starting' });
    } finally {
      await new Promise<void>((r) => server.close(() => r()));
    }
  });
});

describe('classifyOpenTarget (main-process authority)', () => {
  it('accepts http(s) URLs and absolute existing paths; rejects everything else', () => {
    expect(classifyOpenTarget({ url: 'https://example.com/a?b=1' })).toEqual({ kind: 'url', url: 'https://example.com/a?b=1' });
    expect(classifyOpenTarget({ url: 'HTTP://x' })).toEqual({ kind: 'url', url: 'HTTP://x' });
    const file = path.join(os.tmpdir(), 'wi255-open-target.txt');
    fs.writeFileSync(file, 'x');
    try {
      expect(classifyOpenTarget({ path: file })).toEqual({ kind: 'file', path: file });
    } finally { fs.unlinkSync(file); }
    for (const bad of ['javascript:alert(1)', 'file:///etc/passwd', 'data:text/html,x', 'ftp://x', 'https://a b', 'starriver-engine://x/y']) {
      expect(classifyOpenTarget({ url: bad }).kind, bad).toBe('invalid');
    }
    expect(classifyOpenTarget({ path: 'relative/x.mp4' }).kind).toBe('invalid');
    expect(classifyOpenTarget({ path: '/nonexistent/wi255/x.mp4' }).kind).toBe('invalid');
    expect(classifyOpenTarget({}).kind).toBe('invalid');
    expect(classifyOpenTarget(null).kind).toBe('invalid');
    // A url wins over a path; a bad url is rejected even with a good path.
    expect(classifyOpenTarget({ url: 'javascript:x', path: '/' }).kind).toBe('invalid');
  });
});

/** Contract test against the first-party plugin repo when it is on this
 *  machine (skips elsewhere): the shipped videocut manifest must be readable by
 *  the proxy's parser and by the lifecycle's `declaration()` as installed. */
describe('first-party videocut manifest (env-gated)', () => {
  it('parses with parseLocalEngine and resolves through EngineLifecycle.declaration', async () => {
    const manifestPath = process.env.STARPLUGINS_VIDEOCUT_MANIFEST;
    if (!manifestPath) return;
    const manifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8'));
    expect(parseLocalEngine(manifest)).toEqual({ port: 8765, healthPath: '/api/health', startCommand: 'videocut serve --port 8765' });
    // As installed: <root>/videocut/ui/manifest.json.
    const root = fs.mkdtempSync(path.join(os.tmpdir(), 'wi255-first-party-'));
    try {
      fs.mkdirSync(path.join(root, 'videocut', 'ui'), { recursive: true });
      fs.copyFileSync(manifestPath, path.join(root, 'videocut', 'ui', 'manifest.json'));
      const lc = new EngineLifecycle(root, { allowed: async () => true }, { healthTimeoutMs: 300, startTimeoutMs: 500, pollMs: 100 });
      expect(lc.declaration('VIDEOCUT')).toEqual({ port: 8765, healthPath: '/api/health', startCommand: 'videocut serve --port 8765' });
      expect(lc.startCommand('videocut')).toEqual({ ok: true, command: 'videocut serve --port 8765' });
      // Nothing listening on this machine's 8765 is assumed: status only checks shape.
      const st = await lc.status('videocut');
      expect(st).toMatchObject({ declared: true, managed: false, port: 8765, healthPath: '/api/health' });
    } finally {
      fs.rmSync(root, { recursive: true, force: true });
    }
  });
});
