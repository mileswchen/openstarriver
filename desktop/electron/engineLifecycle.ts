// WI-255 S2: local-engine lifecycle for plugins that declare `ui.localEngine`.
//
// The engine proxy (engineProxy.ts) only forwards to `127.0.0.1:<port>`; this
// module answers "is it up?", starts it from the manifest's `startCommand`, and
// stops what IT started. Same disk source of truth as the proxy (the installed
// `ui/manifest.json`), same kill switch (EngineGate → PluginNetGuard).
//
// Approval model: `start` is two-phase. `startCommand(plugin)` returns the exact
// command so the renderer can show it to the user (high-risk command ⇒ explicit
// confirm); `start(plugin, confirmedCommand)` refuses unless the confirmed
// string equals the manifest's — the user approved precisely what runs.
//
// Process model: POSIX children get their own process group (detached) so the
// whole tree dies on stop/quit (an engine started via `sh -c` is a grandchild);
// Windows uses `taskkill /T`. Only managed (host-started, still tracked) pids
// are ever killed — a user-started engine on the same port is reported, not killed.

import * as childProcess from 'child_process';
import * as fs from 'fs';
import * as http from 'http';
import * as path from 'path';

import { LocalEngineDecl, matchPluginDir, parseLocalEngine } from './engineProxy';

export interface EngineStatus {
  /** The installed manifest declares ui.localEngine. */
  declared: boolean;
  /** The health endpoint answered (any status) within the probe timeout. */
  running: boolean;
  /** This process started the engine and still tracks it. */
  managed: boolean;
  pid?: number;
  startedAt?: string;
  port?: number;
  healthPath?: string;
  startCommand?: string;
  /** Last health response status code (when running). */
  healthStatus?: number;
}

export type EngineStartPlan =
  | { ok: true; command: string }
  | { ok: false; code: 'ENGINE_NOT_DECLARED' | 'ENGINE_NO_START_COMMAND'; message: string };

export interface LifecycleOptions {
  healthTimeoutMs?: number;
  startTimeoutMs?: number;
  pollMs?: number;
}

interface Managed {
  pid: number;
  startedAt: string;
  command: string;
  child: childProcess.ChildProcess;
}

/** GET http://127.0.0.1:<port><healthPath> — resolves with the status code, or
 *  rejects on connection refused / timeout. Any HTTP answer means "up". */
export function probeHealth(port: number, healthPath: string, timeoutMs = 2000): Promise<{ status: number; body: string }> {
  return new Promise((resolve, reject) => {
    const req = http.get({ host: '127.0.0.1', port, path: healthPath, timeout: timeoutMs, agent: false }, (res) => {
      let body = '';
      res.setEncoding('utf8');
      res.on('data', (chunk) => { if (body.length < 4096) body += chunk; });
      res.on('end', () => resolve({ status: res.statusCode ?? 0, body }));
    });
    req.on('timeout', () => { req.destroy(new Error('timeout')); });
    req.on('error', reject);
  });
}

function isAlive(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch (e) {
    // EPERM = alive but not ours; ESRCH = gone.
    return (e as NodeJS.ErrnoException).code === 'EPERM';
  }
}

/** Kill a managed engine tree. POSIX: signal the process group (negative pid);
 *  Windows: `taskkill /T /F`. Never throws. */
export function killEngineTree(pid: number): void {
  try {
    if (process.platform === 'win32') {
      childProcess.spawn('taskkill', ['/pid', String(pid), '/T', '/F'], { stdio: 'ignore', windowsHide: true });
    } else {
      process.kill(-pid, 'SIGTERM');
    }
  } catch {
    try { process.kill(pid, 'SIGTERM'); } catch {}
  }
}

export class EngineLifecycle {
  private managed = new Map<string, Managed>();

  constructor(
    private readonly pluginRoot: string,
    private readonly gate: { allowed(plugin: string): Promise<boolean> },
    private readonly opts: Required<LifecycleOptions> = { healthTimeoutMs: 2000, startTimeoutMs: 15000, pollMs: 300 },
  ) {}

  /** The installed manifest's declaration (null: unknown plugin / undeclared / unparsable). */
  declaration(plugin: string): LocalEngineDecl | null {
    const dir = matchPluginDir(this.pluginRoot, plugin);
    if (!dir) return null;
    try {
      return parseLocalEngine(JSON.parse(fs.readFileSync(path.join(this.pluginRoot, dir, 'ui', 'manifest.json'), 'utf8')));
    } catch {
      return null;
    }
  }

  private async health(decl: LocalEngineDecl): Promise<{ status: number } | null> {
    try {
      return await probeHealth(decl.port, decl.healthPath ?? '/', this.opts.healthTimeoutMs);
    } catch {
      return null;
    }
  }

  async status(plugin: string): Promise<EngineStatus> {
    const decl = this.declaration(plugin);
    if (!decl) return { declared: false, running: false, managed: false };
    // Reap dead managed entries first so `managed` is never stale.
    const entry = this.managed.get(plugin);
    if (entry && !isAlive(entry.pid)) this.managed.delete(plugin);
    const alive = this.managed.get(plugin);
    const health = await this.health(decl);
    return {
      declared: true,
      running: health !== null,
      managed: alive !== undefined,
      ...(alive ? { pid: alive.pid, startedAt: alive.startedAt } : {}),
      port: decl.port,
      healthPath: decl.healthPath ?? '/',
      ...(decl.startCommand ? { startCommand: decl.startCommand } : {}),
      ...(health ? { healthStatus: health.status } : {}),
    };
  }

  /** Phase 1 of start: the exact command the user must approve. */
  startCommand(plugin: string): EngineStartPlan {
    const decl = this.declaration(plugin);
    if (!decl) return { ok: false, code: 'ENGINE_NOT_DECLARED', message: `plugin ${plugin} does not declare ui.localEngine` };
    if (!decl.startCommand) return { ok: false, code: 'ENGINE_NO_START_COMMAND', message: `plugin ${plugin} declares no localEngine.startCommand` };
    return { ok: true, command: decl.startCommand };
  }

  /** Phase 2 of start: `confirmedCommand` must equal the manifest's command.
   *  Idempotent while a managed engine is alive; waits for the health endpoint. */
  async start(plugin: string, confirmedCommand: string): Promise<EngineStatus> {
    if (!(await this.gate.allowed(plugin))) {
      throw Object.assign(new Error('engine channel disabled for this plugin (network kill switch)'), { code: 'ENGINE_DISABLED' });
    }
    const plan = this.startCommand(plugin);
    if (!plan.ok) throw Object.assign(new Error(plan.message), { code: plan.code });
    if (confirmedCommand !== plan.command) {
      throw Object.assign(new Error('start command differs from the manifest; confirm the exact command first'), { code: 'ENGINE_COMMAND_MISMATCH' });
    }
    const decl = this.declaration(plugin)!;
    const existing = this.managed.get(plugin);
    if (existing && isAlive(existing.pid)) {
      return this.status(plugin);
    }
    if (await this.health(decl)) {
      // Someone else (the user, another app) already serves this port: do not
      // spawn a second engine and do not claim ownership.
      return this.status(plugin);
    }
    const startedAt = new Date().toISOString();
    const child = childProcess.spawn(confirmedCommand, {
      shell: true,
      detached: process.platform !== 'win32',
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    const record: Managed = { pid: child.pid ?? -1, startedAt, command: confirmedCommand, child };
    if (record.pid < 0) throw Object.assign(new Error('failed to spawn engine'), { code: 'ENGINE_SPAWN_FAILED' });
    this.managed.set(plugin, record);
    child.on('exit', () => { if (this.managed.get(plugin) === record) this.managed.delete(plugin); });
    // Drain pipes; keep a bounded tail for diagnostics (never forwarded to the frame).
    let tail = '';
    const sink = (chunk: Buffer) => { tail = (tail + chunk.toString('utf8')).slice(-2000); };
    child.stdout?.on('data', sink);
    child.stderr?.on('data', sink);
    console.log(`[engine] plugin=${plugin} start pid=${record.pid} command=${JSON.stringify(confirmedCommand)}`);

    const deadline = Date.now() + this.opts.startTimeoutMs;
    while (Date.now() < deadline) {
      if (child.exitCode !== null) break;
      if (await this.health(decl)) {
        console.log(`[engine] plugin=${plugin} up port=${decl.port} pid=${record.pid}`);
        return this.status(plugin);
      }
      await new Promise((r) => setTimeout(r, this.opts.pollMs));
    }
    const failed = child.exitCode !== null ? `engine exited with code ${child.exitCode}` : 'engine did not become healthy in time';
    if (child.exitCode !== null) this.managed.delete(plugin);
    throw Object.assign(new Error(`${failed}${tail ? `\n${tail.trim().split('\n').slice(-5).join('\n')}` : ''}`), { code: 'ENGINE_START_FAILED' });
  }

  /** Stop a MANAGED engine only. A user-started engine is reported, left alone. */
  async stop(plugin: string): Promise<EngineStatus> {
    const entry = this.managed.get(plugin);
    if (!entry) return this.status(plugin);
    if (isAlive(entry.pid)) killEngineTree(entry.pid);
    this.managed.delete(plugin);
    console.log(`[engine] plugin=${plugin} stop pid=${entry.pid}`);
    return this.status(plugin);
  }

  /** App shutdown: kill every managed engine tree. */
  dispose(): void {
    for (const [plugin, entry] of this.managed) {
      if (isAlive(entry.pid)) killEngineTree(entry.pid);
      console.log(`[engine] plugin=${plugin} dispose pid=${entry.pid}`);
    }
    this.managed.clear();
  }
}
