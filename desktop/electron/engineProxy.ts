// WI-255: plugin local-engine channel — the SECOND sanctioned way out of a
// plugin frame, for plugins that ship a loopback engine (videocut's
// 127.0.0.1:8765). The public-https proxyFetch channel (WI-252) blocks private
// addresses by design and can never reach such an engine; this module lets the
// Electron main process reverse-proxy `starriver-engine://<plugin>/<path>` to
// EXACTLY `127.0.0.1:<manifest.localEngine.port>`:
//
//   - the target host/port come from the installed manifest, never the URL —
//     a frame cannot aim the proxy at another service;
//   - Range/206 + Content-Range pass through untouched (<video> seeking);
//   - request AND response bodies stream (uploads / video never ride
//     postMessage base64);
//   - only plugins that declare localEngine get connect-src/img-src/media-src
//     opened in their frame CSP — every other plugin's CSP is byte-identical
//     to the legacy string;
//   - a per-plugin kill switch (host pluginTask.netPolicy, cached) fail-closes
//     the channel; every request is audited.
//
// S0 spike (2026-12-01, Electron 28.3.3): streaming GET first-chunk 35ms vs
// 2.3s total over 8MiB, Range 206 exact slice, 2MiB streaming POST echo,
// suffix-range tail seek — all verified against a live loopback server.

import * as fs from 'fs';
import * as path from 'path';
import * as http from 'http';

export interface LocalEngineDecl {
  port: number;
  healthPath?: string;
  startCommand?: string;
}

/** Parse + validate `ui.localEngine` from a manifest object. Mirrors the Rust
 *  install-time validation (plugin.rs LocalEngineEntry::validate): unprivileged
 *  port range, healthPath absolute. Invalid/absent ⇒ null (fail closed). */
export function parseLocalEngine(manifest: unknown): LocalEngineDecl | null {
  if (!manifest || typeof manifest !== 'object') return null;
  const raw = (manifest as Record<string, unknown>).localEngine
    ?? (manifest as Record<string, unknown>).local_engine;
  if (!raw || typeof raw !== 'object') return null;
  const e = raw as Record<string, unknown>;
  const port = e.port;
  if (typeof port !== 'number' || !Number.isInteger(port) || port < 1024 || port > 65535) {
    return null;
  }
  const healthPath = e.healthPath ?? e.health_path;
  if (healthPath !== undefined && (typeof healthPath !== 'string' || !healthPath.startsWith('/'))) {
    return null;
  }
  const startCommand = e.startCommand ?? e.start_command;
  if (startCommand !== undefined && typeof startCommand !== 'string') return null;
  return {
    port,
    ...(typeof healthPath === 'string' ? { healthPath } : {}),
    ...(typeof startCommand === 'string' ? { startCommand } : {}),
  };
}

/** Read the installed manifest's localEngine declaration. Plugin directory
 *  lookup is case-insensitive (same rule as registerPluginProtocol: WHATWG URL
 *  lowercases the host, directories keep the manifest's case). */
export function readLocalEngine(pluginRoot: string, hostname: string): LocalEngineDecl | null {
  const name = matchPluginDir(pluginRoot, hostname);
  if (!name) return null;
  try {
    const text = fs.readFileSync(path.join(pluginRoot, name, 'ui', 'manifest.json'), 'utf8');
    return parseLocalEngine(JSON.parse(text));
  } catch {
    return null;
  }
}

/** Case-insensitive plugin directory match; rejects traversal/empty names. */
export function matchPluginDir(pluginRoot: string, hostname: string): string | null {
  const lower = hostname.toLowerCase();
  if (!lower || /[\\/]/.test(lower) || lower === '.' || lower === '..') return null;
  try {
    const hit = fs.readdirSync(pluginRoot).find((e) => e.toLowerCase() === lower);
    return hit ?? null;
  } catch {
    return null;
  }
}

export type EngineTarget =
  | { ok: true; name: string; port: number }
  | { ok: false; code: 'ENGINE_BAD_NAME' | 'ENGINE_NOT_DECLARED' };

/** Resolve the proxy target for `starriver-engine://<plugin>/…`. The port is
 *  the manifest's — never derived from the request URL. */
export function resolveEngineTarget(pluginRoot: string, hostname: string): EngineTarget {
  const name = matchPluginDir(pluginRoot, hostname);
  if (!name) return { ok: false, code: 'ENGINE_BAD_NAME' };
  const decl = readLocalEngine(pluginRoot, name);
  if (!decl) return { ok: false, code: 'ENGINE_NOT_DECLARED' };
  return { ok: true, name, port: decl.port };
}

/** Per-plugin frame CSP: declared localEngine opens exactly the engine scheme
 *  for connect/img/media; undeclared ⇒ the base string returned UNCHANGED
 *  (byte-identical legacy behavior, locked by tests). */
export function engineCsp(baseCsp: string, decl: LocalEngineDecl | null): string {
  if (!decl) return baseCsp;
  const directives = baseCsp.split(';').map((d) => d.trim()).filter(Boolean);
  const out: string[] = [];
  let sawMedia = false;
  for (const d of directives) {
    const [name, ...values] = d.split(/\s+/);
    if (name === 'connect-src') {
      out.push(`connect-src ${values.filter((v) => v !== "'none'").join(' ')} starriver-engine:`.replace(/\s+/g, ' ').trim());
    } else if (name === 'img-src') {
      out.push(`${d} starriver-engine:`);
    } else if (name === 'media-src') {
      sawMedia = true;
      out.push(`${d} starriver-engine: blob:`);
    } else {
      out.push(d);
    }
  }
  if (!sawMedia) out.push('media-src starriver-engine: blob:');
  return out.join('; ');
}

// Hop-by-hop headers must not cross the proxy boundary (RFC 9110 §7.6.1).
const HOP_HEADERS = new Set([
  'connection', 'keep-alive', 'transfer-encoding', 'host', 'content-length',
  'upgrade', 'proxy-connection', 'te', 'trailer',
]);

/** Reverse-proxy one frame request to the loopback engine. Streams both
 *  directions; passes Range/206/Content-Range through untouched. Upstream
 *  failure ⇒ 502 ENGINE_UPSTREAM; idle socket >120s ⇒ destroyed (502). */
export function proxyEngineRequest(
  request: Request,
  port: number,
  audit?: (line: string) => void,
): Promise<Response> {
  const started = Date.now();
  const url = new URL(request.url);
  return new Promise<Response>((resolve) => {
    let settled = false;
    const finish = (r: Response) => { if (!settled) { settled = true; resolve(r); } };
    const headers: Record<string, string> = {};
    request.headers.forEach((v, k) => {
      if (!HOP_HEADERS.has(k.toLowerCase())) headers[k] = v;
    });
    const upstream = http.request(
      {
        host: '127.0.0.1', // loopback ONLY — the manifest port is the sole variable
        port,
        path: url.pathname + url.search,
        method: request.method,
        headers,
      },
      (res) => {
        const rh: Record<string, string> = {};
        for (const [k, v] of Object.entries(res.headers)) {
          if (!HOP_HEADERS.has(k.toLowerCase()) && v !== undefined) {
            rh[k] = Array.isArray(v) ? v.join(', ') : v;
          }
        }
        let bytes = 0;
        const stream = new ReadableStream<Uint8Array>({
          start(controller) {
            res.on('data', (c: Buffer) => {
              bytes += c.length;
              controller.enqueue(new Uint8Array(c));
            });
            res.on('end', () => {
              controller.close();
              audit?.(`engine plugin=${url.hostname} method=${request.method} path=${url.pathname} status=${res.statusCode} bytes=${bytes} ms=${Date.now() - started}`);
            });
            res.on('error', (e) => controller.error(e));
          },
          cancel() {
            res.destroy();
          },
        });
        finish(new Response(stream, { status: res.statusCode ?? 502, headers: rh }));
      },
    );
    upstream.setTimeout(120_000, () => upstream.destroy(new Error('engine idle timeout')));
    upstream.on('error', (e) => {
      audit?.(`engine plugin=${url.hostname} method=${request.method} path=${url.pathname} status=502 error=${e.message} ms=${Date.now() - started}`);
      finish(new Response(`ENGINE_UPSTREAM: ${e.message}`, { status: 502 }));
    });
    if (request.body) {
      void (async () => {
        const reader = request.body!.getReader();
        for (;;) {
          const { done, value } = await reader.read();
          if (done) break;
          upstream.write(Buffer.from(value));
        }
        upstream.end();
      })().catch(() => upstream.destroy());
    } else {
      upstream.end();
    }
  });
}

/** Per-plugin kill switch backed by the host's pluginTask.netPolicy (the same
 *  PluginNetGuard switch that governs proxyFetch). Cached `ttlMs`; a query
 *  failure fail-CLOSES (brief 1s negative cache so a down host isn't hammered).
 *  The host being unreachable must never silently open the channel. */
export class EngineGate {
  private cache = new Map<string, { at: number; enabled: boolean }>();
  constructor(
    private readonly query: (plugin: string) => Promise<boolean>,
    private readonly ttlMs = 5000,
  ) {}

  async allowed(plugin: string): Promise<boolean> {
    const hit = this.cache.get(plugin);
    const now = Date.now();
    if (hit && now - hit.at < (hit.enabled ? this.ttlMs : 1000)) return hit.enabled;
    try {
      const enabled = await this.query(plugin);
      this.cache.set(plugin, { at: now, enabled });
      return enabled;
    } catch {
      this.cache.set(plugin, { at: now, enabled: false });
      return false;
    }
  }
}