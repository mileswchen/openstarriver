import { app, BrowserWindow, ipcMain, dialog, protocol, shell, Menu, clipboard } from 'electron';
import { spawn, execFile } from 'child_process';
import * as path from 'path';
import * as fs from 'fs';
import * as os from 'os';
import * as https from 'https';
import * as http from 'http';
import { DaemonClient, daemonInvoke, PROTOCOL_VERSION, stopDaemonAndCleanup } from './daemon';
import { acquireSingleInstanceLock } from './single-instance';
import { fetchProviderModels } from './providerProbe';
import { EngineGate, engineCsp, proxyEngineRequest, readLocalEngine, resolveEngineTarget } from './engineProxy';
import { EngineLifecycle } from './engineLifecycle';
import { classifyOpenTarget } from './openTarget';

// STARRIVER_USER_DATA: isolate a second instance BEFORE the single-instance
// lock is taken (electron's appData follows the real macOS home, not $HOME,
// so a HOME-overridden launch still collides with the running app's lock —
// e2e/repro rigs need their own lock dir, DB and daemon).
if (process.env.STARRIVER_USER_DATA) {
  app.setPath('userData', process.env.STARRIVER_USER_DATA);
}

// Single instance (2026-10-04): without the lock, any second launch — another
// double-click, or a different copy of the app (dist build / DMG vs the
// installed one; they all share this lock via the shared userData dir) — ran a
// full second instance: two identical dock icons both fighting over the same
// daemon and SQLite WALs. The loser must quit before any window/backend init;
// 'second-instance' (single-instance.ts) raises the winner's window instead.
const isPrimaryInstance = acquireSingleInstanceLock();
if (!isPrimaryInstance) app.quit();

let mainWindow: BrowserWindow | null = null;
let runtime: any = null;
// FPM P4b: with `STARRIVER_MODE=daemon` (or STARRIVER_DAEMON=1) Electron acts as a
// launcher + client: spawn/connect starriverd, protocol requests proxied over HTTP+SSE;
// app exit does not kill the daemon (shared service).
// BUG-158 mitigation: packaged builds DEFAULT to daemon mode. The embedded NAPI
// runtime runs protocol.dispatch synchronously on the Electron main thread — long
// agent operations freeze the window (GNOME "not responding") — and keep all
// HostRuntime memory inside the Electron process (anon-rss 5.8G → kernel OOM,
// 2026-10-29). starriverd ships in resources/; `STARRIVER_MODE=embedded` opts back
// into the in-process mode (debugging the NAPI bridge itself).
const DAEMON_MODE =
  process.env.STARRIVER_MODE === 'daemon' ||
  process.env.STARRIVER_DAEMON === '1' ||
  (process.env.STARRIVER_MODE !== 'embedded' &&
    app.isPackaged &&
    fs.existsSync(
      path.join(process.resourcesPath, process.platform === 'win32' ? 'starriverd.exe' : 'starriverd'),
    ));
let daemon: DaemonClient | null = null;
// Set when the NAPI module load or AgentRuntime construction fails. Surfaced to
// the renderer via `runtime:backendHealth` so a dead backend shows an error
// screen instead of silently running a broken (zombie) UI.
let runtimeError: string | null = null;

// FPM P3: plugin UI custom protocol — serves only local assets under ~/.starriver/plugins/<name>/ui,
// path traversal rejected; frame-level CSP on responses (no external calls, no fetch), plugin frames have no network.
protocol.registerSchemesAsPrivileged([
  {
    scheme: 'starriver-plugin',
    privileges: { standard: true, secure: true, supportFetchAPI: true, corsEnabled: false },
  },
  // WI-255: local-engine reverse proxy (manifest-declared loopback engines).
  // `stream: true` is what lets video responses flow chunk-by-chunk and Range
  // requests seek — verified by the S0 spike on Electron 28.3.3.
  {
    scheme: 'starriver-engine',
    privileges: { standard: true, secure: true, supportFetchAPI: true, corsEnabled: false, stream: true },
  },
]);

function mimeFor(file: string): string {
  const ext = file.split('.').pop()?.toLowerCase() ?? '';
  switch (ext) {
    case 'html': return 'text/html; charset=utf-8';
    case 'js': case 'mjs': return 'text/javascript; charset=utf-8';
    case 'css': return 'text/css; charset=utf-8';
    case 'json': return 'application/json; charset=utf-8';
    case 'png': return 'image/png';
    case 'jpg': case 'jpeg': return 'image/jpeg';
    case 'gif': return 'image/gif';
    case 'svg': return 'image/svg+xml';
    case 'woff2': return 'font/woff2';
    default: return 'application/octet-stream';
  }
}

const PLUGIN_UI_CSP =
  "default-src 'none'; script-src 'self' starriver-plugin://__host__; style-src 'self' 'unsafe-inline'; " +
  "img-src 'self' data:; font-src 'self' data:; connect-src 'none'; base-uri 'none'; form-action 'none'";

function registerPluginProtocol(): void {
  const pluginRoot = path.join(os.homedir(), '.starriver', 'plugins');
  // WI-260: the host serves the shared plugin SDK (bridge.js) from a reserved
  // `__host__` origin so upgrades ship with the host. script-src allowlists this
  // origin (see PLUGIN_UI_CSP); the asset dir is read-only and traversal-guarded.
  const sdkRoot = path.join(__dirname, 'plugin-sdk');
  protocol.handle('starriver-plugin', (request) => {
    const url = new URL(request.url);
    if (url.hostname === '__host__') {
      const rel = decodeURIComponent(url.pathname);
      const resolved = path.normalize(path.join(sdkRoot, rel));
      if (!resolved.startsWith(sdkRoot + path.sep)) {
        return new Response('forbidden', { status: 403 });
      }
      if (!fs.existsSync(resolved) || fs.statSync(resolved).isDirectory()) {
        return new Response('not found', { status: 404 });
      }
      return new Response(fs.readFileSync(resolved), {
        headers: {
          'Content-Type': mimeFor(resolved),
          'Content-Security-Policy': PLUGIN_UI_CSP,
          'Cache-Control': 'no-store',
        },
      });
    }
    // WHATWG URL lowercases the host, but plugin directories keep the
    // manifest's case — on case-sensitive filesystems a case-faithful lookup
    // 404s. Match the directory case-insensitively instead.
    const lower = url.hostname;
    if (!lower || /[\\/]/.test(lower) || lower === '.' || lower === '..') {
      return new Response('bad plugin name', { status: 400 });
    }
    let name = lower;
    try {
      const entries = fs.readdirSync(pluginRoot);
      const hit = entries.find((e) => e.toLowerCase() === lower);
      if (hit) name = hit;
    } catch {
      /* plugin root missing — falls through to the 404 below */
    }
    const pluginDir = path.join(pluginRoot, name);
    const rel = decodeURIComponent(url.pathname);
    const resolved = path.normalize(path.join(pluginDir, rel));
    if (!resolved.startsWith(pluginDir + path.sep)) {
      return new Response('forbidden', { status: 403 });
    }
    if (!fs.existsSync(resolved) || fs.statSync(resolved).isDirectory()) {
      return new Response('not found', { status: 404 });
    }
    return new Response(fs.readFileSync(resolved), {
      headers: {
        'Content-Type': mimeFor(resolved),
        // WI-255: only plugins that declare ui.localEngine get the engine
        // scheme opened (connect/img/media); every other plugin's CSP is
        // byte-identical to PLUGIN_UI_CSP (locked by engineProxy tests).
        'Content-Security-Policy': engineCsp(PLUGIN_UI_CSP, readLocalEngine(pluginRoot, name)),
        'Cache-Control': 'no-store',
      },
    });
  });
}

// WI-255: the engine channel's kill switch is the SAME per-plugin switch that
// governs proxyFetch (host PluginNetGuard, queried via pluginTask.netPolicy,
// 5s cache, fail-closed when the host is unreachable). Works in both modes:
// daemon → invokeRaw; embedded → the NAPI runtime.invoke.
const engineGate = new EngineGate(async (plugin) => {
  const request = { id: `engine-gate-${Date.now()}`, method: 'pluginTask.netPolicy', params: { plugin } };
  let response: any;
  if (DAEMON_MODE && daemon) {
    response = await daemon.invokeRaw(request);
  } else if (runtime?.invoke) {
    const raw = await runtime.invoke(JSON.stringify(request), () => {});
    response = typeof raw === 'string' ? JSON.parse(raw) : raw;
  } else {
    throw new Error('host not ready');
  }
  if (response?.error) throw new Error(response.error.message ?? 'netPolicy query failed');
  return response?.result?.enabled === true;
});

// WI-255 S2: engine lifecycle (status / two-phase start / stop) over the same
// manifest + kill switch as the proxy. Renderer-only IPC: a plugin frame never
// reaches ipcRenderer — it goes through pluginHost.tsx (permission gate + the
// startCommand confirm), which is the only caller of these channels.
const engineLifecycle = new EngineLifecycle(path.join(os.homedir(), '.starriver', 'plugins'), engineGate);

function registerEngineIpc(): void {
  ipcMain.handle('engine:status', (_e, plugin: string) => engineLifecycle.status(String(plugin ?? '')));
  ipcMain.handle('engine:startCommand', (_e, plugin: string) => engineLifecycle.startCommand(String(plugin ?? '')));
  ipcMain.handle('engine:start', async (_e, plugin: string, confirmedCommand: string) =>
    engineLifecycle.start(String(plugin ?? ''), String(confirmedCommand ?? '')));
  ipcMain.handle('engine:stop', (_e, plugin: string) => engineLifecycle.stop(String(plugin ?? '')));
  ipcMain.handle('plugin:openExternal', async (_e, args: { plugin?: string; url?: string; path?: string }) => {
    const target = classifyOpenTarget(args);
    if (target.kind === 'invalid') return { ok: false, code: 'INVALID_TARGET', error: target.reason };
    console.log(`[shell] plugin=${args?.plugin ?? '?'} open ${target.kind}=${target.kind === 'url' ? target.url : target.path}`);
    if (target.kind === 'url') {
      await shell.openExternal(target.url);
      return { ok: true };
    }
    const error = await shell.openPath(target.path);
    return error ? { ok: false, code: 'OPEN_FAILED', error } : { ok: true };
  });
}

function registerEngineProtocol(): void {
  const pluginRoot = path.join(os.homedir(), '.starriver', 'plugins');
  protocol.handle('starriver-engine', async (request) => {
    const url = new URL(request.url);
    const target = resolveEngineTarget(pluginRoot, url.hostname);
    if (!target.ok) {
      const status = target.code === 'ENGINE_BAD_NAME' ? 400 : 403;
      return new Response(target.code, { status });
    }
    if (!(await engineGate.allowed(target.name))) {
      return new Response('ENGINE_DISABLED', { status: 403 });
    }
    // Target is ALWAYS 127.0.0.1:<manifest port> — the URL carries only
    // path/query, so a frame cannot aim the proxy at another host/service.
    return proxyEngineRequest(request, target.port, (line) => console.log(`[engine] ${line}`));
  });
}

/** Linux composes the title-bar/dock icon from this window property; the
 *  packaged hicolor icons only cover the Applications menu entry, so without
 *  it the running window falls back to the X11 default glyph (2026-10-08
 *  user report: title bar + taskbar never showed the app logo). Works in dev
 *  and packaged alike — assets/icon.png rides inside the asar (`files`). */
function windowIconPath(): string | undefined {
  if (process.platform !== 'linux') return undefined;
  return path.join(__dirname, 'assets', 'icon.png');
}

function createWindow(): void {
  mainWindow = new BrowserWindow({
    width: 1100,
    height: 750,
    minWidth: 800,
    minHeight: 500,
    backgroundColor: '#f5f5f5',
    icon: windowIconPath(),
    webPreferences: {
      preload: path.join(__dirname, 'preload.js'),
      contextIsolation: true,
      nodeIntegration: false,
    },
    titleBarStyle: "hiddenInset",
  });
  // Null the reference on close: on macOS the app stays resident and a stale
  // destroyed BrowserWindow makes every later webContents.send throw
  // "Object has been destroyed" (an uncaughtException in daemon mode).
  mainWindow.once('closed', () => { mainWindow = null; });

  // Right-click menu: conversation text is selectable — expose Copy where a
  // selection exists, Copy link on links, Paste/Select All in editable fields.
  mainWindow.webContents.on('context-menu', (_event, params) => {
    const items: Electron.MenuItemConstructorOptions[] = [];
    if (params.selectionText.trim().length > 0) {
      items.push({ role: 'copy', label: '复制' });
    }
    if (params.linkURL) {
      // WI-212: http(s) links also open in the system default browser —
      // same whitelist as the click path and the IPC handler.
      if (/^https?:\/\//i.test(params.linkURL)) {
        items.push({
          label: '在浏览器打开',
          click: () => { void shell.openExternal(params.linkURL).catch(() => {}); },
        });
      }
      items.push({
        label: '复制链接',
        click: () => { clipboard.writeText(params.linkURL); },
      });
    }
    if (params.isEditable) {
      items.push({ role: 'paste', label: '粘贴' }, { role: 'selectAll', label: '全选' });
    }
    if (items.length > 0) {
      Menu.buildFromTemplate(items).popup();
    }
  });

  // WI-212: the renderer must never open Electron child windows — any
  // window.open (target=_blank that bypassed the React <a> layer) is denied
  // here, with http(s) re-routed to the system default browser.
  mainWindow.webContents.setWindowOpenHandler(({ url }) => {
    if (/^https?:\/\//i.test(url)) void shell.openExternal(url).catch(() => {});
    return { action: 'deny' };
  });
  // The window loads only the local renderer: navigation is always prevented,
  // and an http(s) navigation attempt (relative href, dragged link, …) is
  // re-routed to the system browser instead of hijacking the app.
  mainWindow.webContents.on('will-navigate', (event, url) => {
    event.preventDefault();
    if (/^https?:\/\//i.test(url)) void shell.openExternal(url).catch(() => {});
  });

  mainWindow.loadFile(path.join(__dirname, 'renderer', 'index.html'));
}

app.whenReady().then(async () => {
  // A second instance may reach 'ready' before its quit lands — never init
  // windows/backend there (the primary already owns the daemon and the DBs).
  if (!isPrimaryInstance) return;
  registerPluginProtocol();
  registerEngineProtocol();
  registerEngineIpc();

  // Custom titlebar window controls
  // Directory picker
  ipcMain.handle('dialog:selectDirectory', async () => {
    if (!mainWindow) return null;
    const result = await dialog.showOpenDialog(mainWindow, {
      properties: ['openDirectory', 'createDirectory'],
      title: 'Select project directory',
    });
    return result.canceled ? null : result.filePaths[0] || null;
  });

  // New-task diagnostics: the renderer appends one JSON line per transition
  // (open/close/restore/adopt/paint) so a repro can be reconstructed from
  // <userData>/newtask-diag.log without devtools. No PII beyond session ids.
  ipcMain.on('runtime:diag', (_e, line: string) => {
    try {
      fs.appendFileSync(path.join(app.getPath('userData'), 'newtask-diag.log'), String(line).slice(0, 4000) + '\n');
    } catch { /* diagnostics must never break the app */ }
  });

  // Temp file storage for image attachments
  ipcMain.handle('runtime:saveTempFile', (_e, name: string, base64Data: string) => {
    const tmpDir = path.join(os.tmpdir(), 'starriver');
    if (!fs.existsSync(tmpDir)) {
      fs.mkdirSync(tmpDir, { recursive: true });
    }
    // Images now ride the attachment seam; clean stale temp files (e.g. old
    // image uploads) best-effort so the tmp dir does not grow forever.
    try {
      const cutoff = Date.now() - 24 * 60 * 60 * 1000;
      for (const f of fs.readdirSync(tmpDir)) {
        const p = path.join(tmpDir, f);
        try {
          if (fs.statSync(p).mtimeMs < cutoff) fs.unlinkSync(p);
        } catch {
          /* raced or already gone */
        }
      }
    } catch {
      /* cleanup is best-effort */
    }
    const safeName = name.replace(/[^a-zA-Z0-9._-]/g, '_');
    const filePath = path.join(tmpDir, `${Date.now()}_${safeName}`);
    fs.writeFileSync(filePath, base64Data, 'base64');
    return filePath;
  });


  ipcMain.handle("win:close", () => mainWindow?.close());
  ipcMain.handle("win:minimize", () => mainWindow?.minimize());
  ipcMain.handle("win:maximize", () => {
    if (mainWindow?.isMaximized()) mainWindow.unmaximize();
    else mainWindow?.maximize();
  });

  // ── shell:openTerminal / shell:openIDE / shell:openFile ──
  // Renderer-initiated "open the workspace elsewhere" actions: spawn the
  // user's terminal emulator / IDE on the session's workspace directory, or
  // open ONE file in the user's editor (turn file list Open). These run
  // OUTSIDE the agent (user-invoked, main-process spawn) — sandbox
  // does not apply. A settings-provided command template (`apps.*_command`,
  // `{dir}` placeholder) wins over the platform default; `{dir}` (and
  // `{file}` for openFile) is single-quoted before `sh -c` so paths with
  // spaces survive.
  const shellQuote = (value: string) => `'${value.replace(/'/g, `'\\''`)}'`;
  const runCommandTemplate = (template: string, cwd: string, file?: string) =>
    new Promise<void>((resolve, reject) => {
      let command = template.replace(/\{dir\}/g, shellQuote(cwd));
      if (file !== undefined) command = command.replace(/\{file\}/g, shellQuote(file));
      const child = spawn('/bin/sh', ['-c', command], {
        cwd,
        stdio: 'ignore',
      });
      child.on('error', reject);
      child.on('exit', (code) =>
        code === 0 ? resolve() : reject(new Error(`command exited with ${code}`)),
      );
    });
  const firstOnPath = (names: string[]): Promise<string | null> =>
    new Promise((resolve) => {
      let index = 0;
      const next = () => {
        if (index >= names.length) return resolve(null);
        const name = names[index++];
        execFile(process.platform === 'win32' ? 'where' : 'which', [name], (err) => (err ? next() : resolve(name)));
      };
      next();
    });

  // WI-212: open a link in the system default browser. The http(s) whitelist
  // lives here (and again in preload + the renderer <a> layer): agent output
  // is untrusted content, so file:/javascript:/custom schemes must never
  // reach shell.openExternal from any path.
  ipcMain.handle('shell:openExternal', async (_e, raw: unknown): Promise<{ ok: boolean }> => {
    const url = typeof raw === 'string' ? raw.trim() : '';
    if (!/^https?:\/\//i.test(url)) return { ok: false };
    let parsed: URL;
    try { parsed = new URL(url); } catch { return { ok: false }; }
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return { ok: false };
    try {
      await shell.openExternal(parsed.toString());
      return { ok: true };
    } catch {
      return { ok: false };
    }
  });

  ipcMain.handle('shell:openTerminal', async (_e, args: { cwd: string; command?: string }) => {
    const cwd = String(args?.cwd ?? '');
    if (!cwd || !fs.existsSync(cwd)) throw new Error(`directory not found: ${cwd || '(empty)'}`);
    if (args?.command) {
      await runCommandTemplate(args.command, cwd);
      return { ok: true };
    }
    if (process.platform === 'darwin') {
      await new Promise<void>((resolve, reject) => {
        spawn('open', ['-a', 'Terminal', cwd], { stdio: 'ignore' })
          .on('error', reject)
          .on('exit', (code) => (code === 0 ? resolve() : reject(new Error(`open exited with ${code}`))));
      });
      return { ok: true };
    }
    if (process.platform === 'win32') {
      await new Promise<void>((resolve, reject) => {
        spawn('cmd', ['/K', 'cd', `/d "${cwd}"`], { cwd, stdio: 'ignore', shell: true })
          .on('error', reject);
        resolve();
      });
      return { ok: true };
    }
    const terminal = await firstOnPath(['x-terminal-emulator', 'gnome-terminal', 'konsole']);
    if (!terminal) throw new Error('no terminal emulator found on PATH');
    await new Promise<void>((resolve, reject) => {
      spawn(terminal, [cwd], { cwd, stdio: 'ignore', detached: true })
        .on('error', reject)
        .unref();
      resolve();
    });
    return { ok: true };
  });

  // Models settings "open config file": open ~/.starriver/settings.yaml with the system
  // default editor (the model registry persists in its llm.providers section). When the file
  // does not exist yet, write an empty document first so openPath fails loudly on missing paths.
  ipcMain.handle('shell:openModelsConfig', async () => {
    const configPath = path.join(os.homedir(), '.starriver', 'settings.yaml');
    try {
      if (!fs.existsSync(configPath)) {
        fs.mkdirSync(path.dirname(configPath), { recursive: true });
        fs.writeFileSync(configPath, '', 'utf8');
      }
      const error = await shell.openPath(configPath);
      return error ? { ok: false, error } : { ok: true };
    } catch (e: any) {
      return { ok: false, error: String(e?.message || e) };
    }
  });

  ipcMain.handle('shell:openIDE', async (_e, args: { cwd: string; command?: string }) => {
    const cwd = String(args?.cwd ?? '');
    if (!cwd || !fs.existsSync(cwd)) throw new Error(`directory not found: ${cwd || '(empty)'}`);
    if (args?.command) {
      await runCommandTemplate(args.command, cwd);
      return { ok: true };
    }
    // Probe the `code` CLI first; fall back to the macOS app bundle.
    const onPath = await firstOnPath(['code']);
    if (onPath) {
      await new Promise<void>((resolve, reject) => {
        const child = spawn(onPath, [cwd], { cwd, stdio: 'ignore', detached: true });
        child.on('error', reject);
        child.unref();
        resolve();
      });
      return { ok: true };
    }
    if (process.platform === 'darwin') {
      await new Promise<void>((resolve, reject) => {
        spawn('open', ['-a', 'Visual Studio Code', cwd], { stdio: 'ignore' })
          .on('error', reject)
          .on('exit', (code) => (code === 0 ? resolve() : reject(new Error(`open exited with ${code}`))));
      });
      return { ok: true };
    }
    throw new Error('VS Code CLI (`code`) not found on PATH — configure apps.ide_command in settings.yaml');
  });

  // Turn file list Open: open ONE file in the user's editor. A settings
  // `apps.ide_command` template runs with `{file}` (full path) and `{dir}`
  // (the file's directory) placeholders; the renderer only calls this when
  // an editor IS configured (no template → it opens the file in the
  // right-hand panel instead), so the shell.openPath branch below is the
  // defensive path, not the designed default.
  ipcMain.handle('shell:openFile', async (_e, args: { path: string; command?: string }) => {
    const filePath = String(args?.path ?? '');
    if (!filePath || !fs.existsSync(filePath)) throw new Error(`file not found: ${filePath || '(empty)'}`);
    if (args?.command) {
      await runCommandTemplate(args.command, path.dirname(filePath), filePath);
      return { ok: true };
    }
    const error = await shell.openPath(filePath);
    return error ? { ok: false, error } : { ok: true };
  });
  if (!DAEMON_MODE) {
  try {
    // Dev: the NAPI dylib sits at <repo>/target/release/. Packaged:
    // electron-builder ships it via `extraResources` into resources/ (macOS:
    // Contents/Resources, win/linux: resources/ next to the binary) — so
    // process.resourcesPath resolves it on every platform.
    const napiPath = app.isPackaged
      ? path.join(process.resourcesPath, 'starriver_desktop.node')
      : path.join(__dirname, '..', '..', 'target', 'release', 'starriver_desktop.node');
    const napiModule = require(napiPath);
    const AgentRuntime = napiModule.AgentRuntime || napiModule;
    runtime = new AgentRuntime();
    console.log('[main] NAPI methods:', Object.keys(Object.getPrototypeOf(runtime)).filter((k: string) => !k.startsWith('_')).sort().join(', '));

  // P4a: embedded protocol server — browsers/third-party fronts connect to the same protocol over loopback HTTP+SSE.
    ipcMain.handle('runtime:httpServerInfo', () => runtime.httpServerInfo?.() ?? null);
    ipcMain.handle('runtime:startHttpServer', () => {
      if (!runtime.startHttpServer) throw new Error('startHttpServer not available — please rebuild the Rust NAPI module');
      return runtime.startHttpServer();
    });
    ipcMain.handle('runtime:stopHttpServer', () => runtime.stopHttpServer?.());
    try {
      const serverInfo = runtime.startHttpServer();
      console.log('[main] protocol HTTP server:', serverInfo);
    } catch (error) {
      console.error('[main] protocol HTTP server start failed:', error);
    }

    // renderer over the existing runtime:event channel (subscription
    // multiplexes concurrent runs). Legacy typed handlers stay for the old UI.
    ipcMain.handle('runtime:invoke', (_e, requestJson: string) => {
      if (!runtime.invoke) {
        console.error('[main] runtime.invoke is undefined — NAPI module may be outdated');
        throw new Error('invoke not available — please rebuild the Rust NAPI module');
      }
      return runtime.invoke(requestJson, (_err: any, event: any) => {
        // One throw here (stale window, destroyed webContents, …) must not
        // kill the relay silently: without the catch every later event is
        // dropped by the Rust side's `let _ =` and the UI freezes while the
        // backend keeps running.
        try {
          if (event && mainWindow) {
            mainWindow.webContents.send('runtime:event', event);
          }
        } catch (error) {
          console.error('[main] runtime:event forward failed:', error);
        }
      });
    });

    console.log('[main] NAPI runtime loaded with all features');
  } catch (e) {
    runtimeError = e instanceof Error ? e.message : String(e);
    console.error('[main] NAPI module not loaded:', runtimeError);
  }
  } else {
  // FPM P4b: daemon mode — Electron is only a launcher + client.
    // DaemonClient owns reuse/spawn and crash auto-restart (child exit + probe + backoff);
    // after a restart the SSE is rebuilt and `daemon:status` (connected) tells upstream to refresh.
    try {
      daemon = new DaemonClient({
        onStatus: (status) => {
          if (status.state === 'connected' || status.state === 'failed') {
            runtimeError = status.state === 'failed' ? status.error : null;
          }
          if (mainWindow) mainWindow.webContents.send('daemon:status', status);
        },
        onRestarted: (info) => {
          // Re-handshake after a restart (the version may have changed); the renderer refreshes
          // session snapshots on daemon:status connected (SQLite-persisted).
          void daemonInvoke(info, 'protocol.info', {})
            .then((handshake: any) => {
              if (handshake.protocolVersion !== PROTOCOL_VERSION) {
                runtimeError = `protocol version mismatch after daemon restart: daemon v${handshake.protocolVersion} vs client v${PROTOCOL_VERSION}`;
              }
            })
            .catch((error) => {
              runtimeError = error instanceof Error ? error.message : String(error);
            });
        },
      });
      // Protocol entry point (FPM acceptance #4: all UI traffic goes through the protocol;
      // daemon mode dispatches over HTTP); events come through DaemonClient's SSE — listeners
      daemon.onEnvelope((envelope) => {
        if (mainWindow) mainWindow.webContents.send('runtime:event', envelope);
      });
      ipcMain.handle('runtime:invoke', async (_e, requestJson: string) => {
        const request = JSON.parse(requestJson);
        const response = await daemon!.invokeRaw(request);
        return JSON.stringify(response);
      });
      ipcMain.handle('runtime:httpServerInfo', () => {
        const info = daemon?.currentInfo();
        return info ? JSON.stringify({ port: info.port, token: info.token }) : null;
      });
      ipcMain.handle('runtime:startHttpServer', () => {
        const info = daemon?.currentInfo();
        return info ? JSON.stringify({ port: info.port, token: info.token }) : null;
      });
      ipcMain.handle('runtime:stopHttpServer', () => undefined);
      await daemon.connect();
      const handshake: any = await daemon.invoke('protocol.info', {});
      if (handshake.protocolVersion !== PROTOCOL_VERSION) {
        throw new Error(
          `protocol version mismatch: daemon v${handshake.protocolVersion} vs client v${PROTOCOL_VERSION} — 请升级 starriverd 或客户端`,
        );
      }
      ipcMain.handle('runtime:daemonStop', async () => {
        if (daemon) {
          await daemon.stop();
          daemon = null;
        }
        return true;
      });
      console.log(
        '[main] daemon mode connected:',
        `http://127.0.0.1:${daemon.currentInfo()?.port} (pid ${daemon.currentInfo()?.pid})`,
      );
    } catch (e) {
      runtimeError = e instanceof Error ? e.message : String(e);
      console.error('[main] daemon not available:', runtimeError);
    }
  }

  // ── Fetch provider models from remote API (pure main-process feature, shared by both modes) ──
  ipcMain.handle('runtime:fetchProviderModels', (_e: any, baseUrl: string, apiKey?: string, engine?: 'ollama' | 'lmstudio', apiFormat?: string) =>
    fetchProviderModels(baseUrl, apiKey, engine, apiFormat));

  // Backend health — registered OUTSIDE the try so the renderer can always ask
  // "is the backend alive?" and surface a clear error screen when it isn't.
  // Without this, a failed constructor yields a UI that opens but whose every
  // IPC rejects with "No handler registered" (the silent zombie mode).
  // WI-31: LAN address for the pairing flow (preload declared it, the
  // handler was never registered — every call rejected with "No handler").
  ipcMain.handle('runtime:lanAddress', () => {
    for (const list of Object.values(os.networkInterfaces())) {
      for (const net of list ?? []) {
        if (net.family === 'IPv4' && !net.internal) return net.address;
      }
    }
    return '127.0.0.1';
  });
  // WI-31: retry from the backend error screen. Init failures are resolved
  // outside the renderer (build starriverd, free the port, drop a stale
  // daemon.json) — a supervised relaunch re-runs the whole init sequence in
  // both embedded and daemon modes.
  ipcMain.handle('runtime:retryInit', () => {
    app.relaunch();
    app.exit(0);
    return { ok: true, relaunched: true };
  });
  ipcMain.handle('runtime:backendHealth', () => ({
    ok: runtime !== null || daemon?.isConnected() === true,
    error: runtimeError,
  }));
  ipcMain.handle('runtime:quitApp', () => app.quit());

  // ── Daemon lifecycle: explicit stop + in-app uninstall ──
  // Default: app exit does not kill the daemon (shared service; phone pairing / remote UI stay online).
  // Explicit user channels: the menu "Stop background service and quit", the quitStopsDaemon setting (quit stops the service),
  // macOS in-app uninstall (aligned with Docker Desktop's in-app uninstall: stop the service and clear data first,
  // then guide the user to drag the .app to the Trash after exit — the platform has no drag-to-Trash hook; this is the mainstream approach).
  const desktopPrefsPath = () => path.join(app.getPath('userData'), 'desktop-prefs.json');
  const readQuitStopsDaemon = (): boolean => {
    try {
      return JSON.parse(fs.readFileSync(desktopPrefsPath(), 'utf8')).quitStopsDaemon === true;
    } catch {
      return false;
    }
  };
  ipcMain.handle('prefs:getQuitStopsDaemon', () => readQuitStopsDaemon());
  ipcMain.handle('prefs:setQuitStopsDaemon', (_e, value: boolean) => {
    const prefsPath = desktopPrefsPath();
    let prefs: Record<string, unknown> = {};
    try {
      prefs = JSON.parse(fs.readFileSync(prefsPath, 'utf8'));
    } catch {
      // fresh prefs file
    }
    prefs.quitStopsDaemon = value === true;
    fs.mkdirSync(path.dirname(prefsPath), { recursive: true });
    fs.writeFileSync(prefsPath, JSON.stringify(prefs, null, 2));
    return prefs.quitStopsDaemon;
  });

  let quitting = false;
  const showBox = (opts: Electron.MessageBoxOptions) =>
    mainWindow ? dialog.showMessageBox(mainWindow, opts) : dialog.showMessageBox(opts);
  const surfaceStopHint = async (hint: string | undefined): Promise<void> => {
    if (!hint) return;
    await showBox({
      type: 'warning',
      title: 'Starriver 后台服务',
      message: '后台服务未能退出',
      detail: `可手动执行：${hint}`,
    });
  };

  async function quitStoppingDaemon(): Promise<void> {
    quitting = true;
    try {
      const result = await stopDaemonAndCleanup();
      await surfaceStopHint(result.hint);
    } catch (error) {
      console.error('[main] stop-daemon-and-quit failed:', error);
    } finally {
      app.quit();
    }
  }

  app.on('before-quit', (event) => {
    // Managed engines die with the app (whole process group) — never orphaned.
    engineLifecycle.dispose();
    if (quitting || !readQuitStopsDaemon()) return;
    quitting = true;
    event.preventDefault();
    void stopDaemonAndCleanup()
      .then((result) => surfaceStopHint(result.hint))
      .catch((error) => console.error('[main] quit daemon-stop failed:', error))
      .finally(() => app.quit());
  });

  async function runInAppUninstall(): Promise<void> {
    const { response, checkboxChecked } = await showBox({
      type: 'question',
      title: '卸载 Starriver',
      message: '卸载 Starriver？',
      detail:
        '将停止后台服务（starriverd）并清理运行时文件，然后退出应用。完成后请手动把 Starriver.app 拖入废纸篓。',
      checkboxLabel: '同时删除会话数据（~/.starriver，不可恢复）',
      checkboxChecked: false,
      buttons: ['取消', '卸载'],
      defaultId: 0,
      cancelId: 0,
    });
    if (response !== 1) return;
    const result = await stopDaemonAndCleanup();
    if (checkboxChecked) {
      try {
        fs.rmSync(path.join(os.homedir(), '.starriver'), { recursive: true, force: true });
      } catch (error) {
        console.error('[main] uninstall data cleanup failed:', error);
      }
    }
    await showBox({
      type: result.confirmed ? 'info' : 'warning',
      title: '卸载 Starriver',
      message: '卸载完成',
      detail: result.confirmed
        ? '后台服务已停止。现在可以将 Starriver.app 拖入废纸篓。'
        : `后台服务未能退出，可手动执行：${result.hint ?? 'pkill -f starriverd'}。之后再将 Starriver.app 拖入废纸篓。`,
      buttons: ['好'],
    });
    quitting = true;
    app.quit();
  }

  function buildAppMenu(): void {
    const isMac = process.platform === 'darwin';
    const stopItem: Electron.MenuItemConstructorOptions = {
      label: '停止后台服务并退出',
      accelerator: isMac ? 'Cmd+Q' : 'Ctrl+Q',
      click: () => void quitStoppingDaemon(),
    };
    const template: Electron.MenuItemConstructorOptions[] = isMac
      ? [
          {
            label: app.name,
            submenu: [
              { role: 'about' },
              { type: 'separator' },
              { label: '卸载 Starriver…', click: () => void runInAppUninstall() },
              { type: 'separator' },
              { role: 'services' },
              { type: 'separator' },
              { role: 'hide' },
              { role: 'hideOthers' },
              { role: 'unhide' },
              { type: 'separator' },
              stopItem,
            ],
          },
          { role: 'editMenu' },
          { role: 'viewMenu' },
          { role: 'windowMenu' },
        ]
      : [
          { label: '文件', submenu: [stopItem] },
          { role: 'editMenu' },
          { role: 'viewMenu' },
          { role: 'windowMenu' },
        ];
    Menu.setApplicationMenu(Menu.buildFromTemplate(template));
  }
  buildAppMenu();

  createWindow();
});

app.on('window-all-closed', () => {
  if (process.platform !== 'darwin') app.quit();
});

app.on('activate', () => {
  if (BrowserWindow.getAllWindows().length === 0) createWindow();
});

// ── MCP / Scheduled / Trace（embedded only）──
// daemon mode is taken over by daemonCompat's protocol proxy table (same channel names, through MethodRegistry).
if (!DAEMON_MODE) {
  ipcMain.handle('runtime:listMcpServers', () => runtime.listMcpServers?.() ?? []);
  ipcMain.handle('runtime:addMcpServer', (_e: any, name: string, transport: string, command: string, argsJson: string, envJson: string, url: string | null, oauthJson: string | null) =>
    runtime.addMcpServer?.(name, transport, command, argsJson, envJson, url ?? null, oauthJson ?? null));
  ipcMain.handle('runtime:removeMcpServer', (_e: any, name: string) => runtime.removeMcpServer?.(name));
  ipcMain.handle('runtime:refreshMcpTools', (_e: any, name?: string) => runtime.refreshMcpTools?.(name ?? null));
  ipcMain.handle('runtime:testMcpServer', (_e: any, name: string) => runtime.testMcpServer?.(name));
  ipcMain.handle('runtime:testMcpTool', (_e: any, name: string, toolName: string) => runtime.testMcpTool?.(name, toolName));
  ipcMain.handle('runtime:oauthConnect', (_e: any, name: string) => runtime.oauthConnect?.(name));
  ipcMain.handle('runtime:oauthDisconnect', (_e: any, name: string) => runtime.oauthDisconnect?.(name));

  ipcMain.handle('runtime:listScheduledTasks', () => runtime.listScheduledTasks?.() ?? []);
  ipcMain.handle('runtime:addScheduledTask', (_e: any, name: string, modeJson: string, prompt: string, model: string | null, enabled: boolean, startDate?: string, endDate?: string, skills?: string[]) =>
    runtime.addScheduledTask?.(name, modeJson, prompt, model, enabled, startDate ?? null, endDate ?? null, skills ?? []));
  ipcMain.handle('runtime:removeScheduledTask', (_e: any, name: string) => runtime.removeScheduledTask?.(name));
  ipcMain.handle('runtime:updateScheduledTask', (_e: any, name: string, modeJson: string | null, prompt: string | null, model: string | null, enabled: boolean | null, startDate: string | null, endDate: string | null, skills?: string[] | null) =>
    runtime.updateScheduledTask?.(name, modeJson, prompt, model, enabled, startDate, endDate, skills ?? null));
  ipcMain.handle('runtime:runScheduledTaskNow', (_e: any, name: string) => runtime.runScheduledTaskNow?.(name));
  ipcMain.handle('runtime:getTaskRunHistory', (_e: any, name: string) => runtime.getTaskRunHistory?.(name) ?? []);
  ipcMain.handle('runtime:listAllTaskRuns', () => runtime.listAllTaskRuns?.() ?? []);
  ipcMain.handle('runtime:getSessionTrace', (_e: any, sessionId: string) => runtime.getSessionTrace?.(sessionId) ?? { entries: [] });
}

// ── Auto-update ──
import { autoUpdater } from 'electron-updater';
autoUpdater.autoDownload = false;
autoUpdater.autoInstallOnAppQuit = true;

ipcMain.handle('updater:check', async () => {
  try {
    const result = await autoUpdater.checkForUpdates();
    return { available: !!result?.updateInfo, version: result?.updateInfo?.version };
  } catch { return { available: false }; }
});

ipcMain.handle('updater:download', async () => {
  try { await autoUpdater.downloadUpdate(); return { ok: true }; }
  catch (e: any) { return { ok: false, error: e.message }; }
});

autoUpdater.on('update-available', (info) => {
  mainWindow?.webContents.send('updater:status', { status: 'available', version: info.version });
});

autoUpdater.on('download-progress', (progress) => {
  mainWindow?.webContents.send('updater:status', { status: 'downloading', percent: progress.percent });
});

autoUpdater.on('update-downloaded', () => {
  mainWindow?.webContents.send('updater:status', { status: 'downloaded' });
});
