// FPM P3 plugin UI host: plugin frames run in sandboxed iframes (no node, no external
// calls), talking to the shell only through a postMessage bridge; the shell filters against
// the manifest permission whitelist before forwarding host calls over the protocol client

import React, { useEffect, useMemo, useRef, useSyncExternalStore } from 'react';
import { createIpcClient, EventEnvelope, ProtocolClient } from '../client/client';
import { PROTOCOL_METHODS } from '../client/client.gen';
import { hasTranslation, translate } from '../i18n';
import {
  getTab,
  registerShellReplacement,
  registerTab,
  registerTheme,
  TabId,
  unregisterShellReplacement,
  unregisterTab,
  unregisterTheme,
} from './registry';
import {
  ConversationNodeContext,
  registerConversationNode,
  removeConversationNodesByOwnerPrefix,
  renderTemplateNode,
} from './conversationNodes';

// Lazy creation: importing the module outside Electron (jsdom tests) builds no IPC transport.
let protocolClient: ProtocolClient | null = null;
function getClient(): ProtocolClient {
  protocolClient ??= createIpcClient();
  return protocolClient;
}

export interface PluginUiTabInfo {
  id: string;
  title: string;
  /** Per-language titles from the manifest — the plugin's own i18n for its tab. */
  titles?: Record<string, string>;
}

export interface PluginUiInfo {
  entry: string;
  entryUrl: string;
  tabs: PluginUiTabInfo[];
  permissions: string[];
  theme: string | null;
  themeCss: string | null;
  /** Full `<svg>` markup served from the plugin's manifest icon file; sidebar renders it at 16px with currentColor. */
  iconSvg?: string | null;
  /** P1 manifest opt-in: the frame may spawn NEW host sessions (bare session.execute). Default false. */
  background?: boolean;
  /**
   * P2 manifest autonomy ceiling: the highest permission preset this plugin's
   * UI may request (`pluginTask.run` / `session.execute` /
   * `session.setPermissionPreset`). Undeclared → `manual` (fail-closed).
   */
  maxPermissionPreset?: string | null;
}

export interface PluginUiContribution {
  name: string;
  ui?: PluginUiInfo | null;
}

// ── WI-263: inline widgets (plugin-declared nodes + `meta.ui` contract) ──

/** Payload pushed to an inline frame as `{ kind: 'widgetContext', widget }` (alongside the
 *  WI-259 context). `resource` is a validated `ui/…` path inside the plugin's own origin. */
export interface PluginWidgetPayload {
  resource: string;
  title?: string;
  toolName: string;
  toolInput: string | null;
  toolOutput: string | null;
  meta: unknown;
}

/** A widget resource must be a plain `ui/…` relative path: no `..`, no empty/`.` segments,
 *  no backslashes, no absolute prefix — the frame origin is the plugin's own, nothing else. */
export function safeWidgetResource(resource: unknown): string | null {
  if (typeof resource !== 'string' || !resource.startsWith('ui/')) return null;
  if (!/^[A-Za-z0-9._\-/]+$/.test(resource)) return null;
  const segments = resource.split('/');
  if (segments.some((segment) => !segment || segment === '.' || segment === '..')) return null;
  return resource;
}

export function widgetFrameUrl(pluginName: string, resource: string): string {
  return `starriver-plugin://${pluginName}/${resource}`;
}

/** `registerNodes` declaration: `{ id, toolName, template }` (lightweight tier) or
 *  `{ id, toolName, resource, title?, height?, match?: { inputContains } }` (widget tier). */
export interface PluginNodeDeclaration {
  id?: string;
  toolName?: string;
  template?: string;
  resource?: string;
  title?: string;
  height?: number;
  match?: { inputContains?: unknown };
}

/** Widget nodes mount only for tool calls the plugin asked for: exact toolName (registry) plus an
 *  optional `match.inputContains` substring test on the raw tool input — skills put a stable
 *  marker (e.g. their skill dir) in the command, so not every `bash` call grows an iframe. */
export function widgetNodeMatches(node: PluginNodeDeclaration, input: string | null | undefined): boolean {
  const needle = node.match?.inputContains;
  if (typeof needle !== 'string' || needle.length === 0) return true;
  return (input ?? '').includes(needle);
}

export interface MetaUiWidgetSpec {
  plugin: string;
  resource: string;
  title?: string;
  height?: number;
}

/** `meta.ui = { plugin, resource, title?, height? }` — the host-produced presentation contract.
 *  Narrowed defensively (opaque JSON); `null` on any unexpected shape. */
export function metaUiWidgetSpec(meta: unknown): MetaUiWidgetSpec | null {
  if (!meta || typeof meta !== 'object') return null;
  const ui = (meta as { ui?: unknown }).ui;
  if (!ui || typeof ui !== 'object') return null;
  const { plugin, resource, title, height } = ui as { plugin?: unknown; resource?: unknown; title?: unknown; height?: unknown };
  if (typeof plugin !== 'string' || plugin.length === 0) return null;
  const safe = safeWidgetResource(resource);
  if (!safe) return null;
  return {
    plugin,
    resource: safe,
    title: typeof title === 'string' && title ? title : undefined,
    height: typeof height === 'number' && Number.isFinite(height) ? height : undefined,
  };
}

/** Plugins with UI as of the last `syncPluginTabs` — the `meta.ui` guard: a widget renders only
 *  for an installed plugin that actually has a UI (its tabs are registered), never a name a
 *  tool's meta merely claims. */
const syncedPlugins = new Map<string, PluginUiContribution>();

export function getSyncedPlugin(name: string): PluginUiContribution | undefined {
  return syncedPlugins.get(name);
}

const GENERIC_PLUGIN_ICON =
  '<svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round"><path d="M5.8 2.2v3.3M10.2 2.2v3.3"/><path d="M4.4 5.5h7.2v1.9a3.6 3.6 0 0 1-7.2 0z"/><path d="M8 11.6v2.2"/></svg>';

/** Methods a plugin frame may call = manifest permissions ⊆ required permissions. */
export function canInvoke(permissions: string[], method: string): boolean {
  // WI-255 S2/S3: bridge-local methods have no catalog entry — without this
  // lookup `canInvoke` would treat them as permission-free and let any frame
  // start engines / open external targets.
  const local = LOCAL_METHOD_PERMISSIONS[method];
  if (local) return permissions.includes(local);
  const required = PROTOCOL_METHODS[method]?.permissions ?? [];
  return required.every((permission) => permissions.includes(permission));
}

/** Bridge-local methods (handled in pluginHost, never forwarded to the host
 *  protocol) and the manifest permission each requires. */
export const LOCAL_METHOD_PERMISSIONS: Readonly<Record<string, string>> = {
  'engine.status': 'engine:read',
  'engine.start': 'engine:run',
  'engine.stop': 'engine:run',
  'shell.openExternal': 'shell:open',
};

export type OpenExternalTarget =
  | { kind: 'url'; url: string }
  | { kind: 'file'; path: string }
  | { kind: 'invalid'; reason: string };

/** WI-255 S3: classify a `shell.openExternal` target — http(s) URL or an
 *  absolute local path / file:// URL (existence is checked in main, which
 *  re-validates). Everything else (javascript:, data:, relative paths, …) is
 *  rejected here and never reaches the shell. */
export function openExternalTarget(input: unknown): OpenExternalTarget {
  const raw = typeof input === 'string' ? input.trim() : '';
  if (!raw) return { kind: 'invalid', reason: 'url must be a non-empty string' };
  if (/^https?:\/\//i.test(raw)) {
    return /[\s]/.test(raw) ? { kind: 'invalid', reason: 'url must not contain whitespace' } : { kind: 'url', url: raw };
  }
  let p = raw;
  if (/^file:\/\//i.test(raw)) {
    try { p = decodeURIComponent(new URL(raw).pathname); } catch { return { kind: 'invalid', reason: 'malformed file:// url' }; }
  }
  // A Windows drive path (`C:\…`) looks like a scheme to the next check — exempt it.
  if (!/^[A-Za-z]:[\\/]/.test(p) && /^[a-z][a-z0-9+.-]*:/i.test(p)) {
    return { kind: 'invalid', reason: `unsupported scheme: ${p.slice(0, 24)}` };
  }
  if (!/^(\/|[A-Za-z]:[\\/]|\\\\)/.test(p)) return { kind: 'invalid', reason: 'local path must be absolute' };
  return { kind: 'file', path: p };
}

/** The confirm text for `engine.start` — shows the EXACT command (the user
 *  approves what runs; main refuses a different string). */
export function engineStartConfirmText(name: string, command: string): string {
  return translate('plugins.engine.startConfirm', { name, command });
}

export interface LocalMethodDeps {
  host: typeof window.starriver;
  confirm: (message: string) => boolean;
}

function hostTooOld(method: string) {
  return { code: 'HOST_TOO_OLD', message: `${method} not available on this host` };
}

/** WI-255 S2/S3: serve a bridge-local method from the Electron main process
 *  (engine lifecycle / shell.openExternal). Permission was already checked by
 *  `canInvoke`; the plugin identity is the frame's own — never a parameter. */
export async function handleLocalMethod(
  pluginName: string,
  method: string,
  params: unknown,
  deps: LocalMethodDeps = { host: window.starriver, confirm: (message) => window.confirm(message) },
): Promise<unknown> {
  const host = deps.host as Record<string, any> | undefined;
  switch (method) {
    case 'engine.status': {
      if (typeof host?.engineStatus !== 'function') throw hostTooOld('engine.status');
      return host.engineStatus(pluginName);
    }
    case 'engine.stop': {
      if (typeof host?.engineStop !== 'function') throw hostTooOld('engine.stop');
      return host.engineStop(pluginName);
    }
    case 'engine.start': {
      if (typeof host?.engineStartCommand !== 'function' || typeof host?.engineStart !== 'function') throw hostTooOld('engine.start');
      // Two-phase: the manifest command is shown verbatim; main refuses to run
      // anything but the string that was confirmed here.
      const plan = await host.engineStartCommand(pluginName);
      if (!plan?.ok) throw { code: plan?.code ?? 'INTERNAL', message: plan?.message ?? 'engine start plan failed' };
      if (!deps.confirm(engineStartConfirmText(pluginName, plan.command))) {
        throw { code: 'CANCELLED', message: 'engine start cancelled by the user' };
      }
      return host.engineStart(pluginName, plan.command);
    }
    case 'shell.openExternal': {
      if (typeof host?.pluginOpenExternal !== 'function') throw hostTooOld('shell.openExternal');
      const target = openExternalTarget((params as { url?: unknown } | null | undefined)?.url);
      if (target.kind === 'invalid') throw { code: 'INVALID_PARAMS', message: target.reason };
      const result = await host.pluginOpenExternal({
        plugin: pluginName,
        ...(target.kind === 'url' ? { url: target.url } : { path: target.path }),
      });
      if (!result?.ok) throw { code: result?.code ?? 'INTERNAL', message: result?.error ?? 'open failed' };
      return { ok: true, kind: target.kind };
    }
    default:
      throw { code: 'METHOD_NOT_FOUND', message: `unknown local method ${method}` };
  }
}

/**
 * Plugin platform P1 bridge gate: a bare `session.execute` (no sessionId) spawns
 * a NEW host session — the Chat-sidebar pollution this platform exists to end.
 * Data operations belong on `tools.call`; follow-ups pass an existing sessionId.
 * Spawning is allowed only when the UI manifest declares `background: true`
 * (such sessions are stamped `origin=plugin:<name>` and grouped apart from chat).
 */
export function sessionSpawnDenied(
  ui: Pick<PluginUiInfo, 'background'> | null | undefined,
  method: string,
  params: unknown,
): boolean {
  if (method !== 'session.execute' || ui?.background) return false;
  const sessionId = (params as { sessionId?: unknown } | null | undefined)?.sessionId;
  return !(typeof sessionId === 'string' && sessionId.length > 0);
}

/**
 * Plugin platform P1: params forwarded to the host for a plugin frame call.
 * `session.execute` is branded with the manifest identity — the frame cannot
 * claim another origin (whatever it sends is overwritten). The host stamps
 * write-once at creation; continuations ignore it, so a user chat is never
 * re-branded.
 * P2: every `pluginTask.*` call is branded with the manifest `plugin` identity
 * (same overwrite rule) — the host ownership-checks each run handle against
 * it, so a frame can never address another plugin's runs or a user chat.
 * Other methods pass through untouched.
 */
export function pluginCallParams(pluginName: string, method: string, params: unknown): unknown {
  const base = typeof params === 'object' && params !== null ? params : {};
  if (method.startsWith('pluginTask.')) {
    return { ...base, plugin: pluginName };
  }
  // WI-258: widget state is host-managed per plugin; brand the identity so a
  // frame can only address its own state (same overwrite rule as pluginTask).
  if (method.startsWith('widgetState.')) {
    return { ...base, plugin: pluginName };
  }
  if (method !== 'session.execute') return params ?? {};
  return { ...base, origin: `plugin:${pluginName}` };
}

// ── WI-259: frame context + follow-up session fusion ─────────────────────────
// Plugins continue the user's visible chat via `sendFollowUpMessage` (a bridge-
// local method, NOT a host catalog method): idle session → session.execute;
// running → session.queueAdd (no SESSION_BUSY leak). The message is user-visible
// and semantically identical to typing, so it is NOT origin-branded.

/** Host context pushed to a plugin frame (kind:'context'). */
export interface PluginContext {
  /** The session this surface is mounted in; null for an independent Tab (no current session — never guessed). */
  sessionId: string | null;
  theme: string | null;
  locale: string;
}

/** Active theme name (theme.ts applyTheme sets html[data-theme]); null = built-in. */
export function currentTheme(): string | null {
  return document.documentElement.dataset.theme ?? null;
}

/** Active UI locale, mirroring i18n detectSystemLang (stored → navigator → en). */
export function currentLocale(): string {
  try {
    const stored = localStorage.getItem('starriver-language');
    if (stored === 'en' || stored === 'zh') return stored;
  } catch {}
  if (typeof navigator !== 'undefined' && navigator.language?.toLowerCase().startsWith('zh')) return 'zh';
  return 'en';
}

export function buildPluginContext(sessionId: string | null): PluginContext {
  return { sessionId, theme: currentTheme(), locale: currentLocale() };
}

/** Resolve the follow-up target: an explicit non-empty params.sessionId wins, else the surface context. */
export function resolveFollowUpSession(params: unknown, contextSessionId: string | null): string | null {
  const claimed = (params as { sessionId?: unknown } | null | undefined)?.sessionId;
  if (typeof claimed === 'string' && claimed.length > 0) return claimed;
  return contextSessionId && contextSessionId.length > 0 ? contextSessionId : null;
}

/** sendFollowUpMessage reuses the session:execute declaration (no new permission). */
export function followUpDenied(permissions: string[]): boolean {
  return !permissions.includes('session:execute');
}

/** Minimal client surface for routeFollowUp (injectable in tests). */
export interface FollowUpClient {
  call(method: string, params: unknown): Promise<unknown>;
}

/**
 * Route a follow-up into `sessionId`: try execute; on SESSION_BUSY queue instead;
 * if the turn just ended (queueAdd → SESSION_NOT_FOUND, no resident agent) retry
 * execute once. Other errors propagate. No origin branding — the chat is the user's.
 */
export async function routeFollowUp(
  client: FollowUpClient,
  sessionId: string,
  text: string,
): Promise<{ queued: boolean; sessionId: string }> {
  try {
    await client.call('session.execute', { sessionId, task: text });
    return { queued: false, sessionId };
  } catch (err) {
    if ((err as { code?: string })?.code !== 'SESSION_BUSY') throw err;
  }
  try {
    await client.call('session.queueAdd', { sessionId, text });
    return { queued: true, sessionId };
  } catch (err) {
    if ((err as { code?: string })?.code !== 'SESSION_NOT_FOUND') throw err;
  }
  await client.call('session.execute', { sessionId, task: text });
  return { queued: false, sessionId };
}

/** Preset autonomy order (P2 ceiling governance). Unknown names rank null. */
const PRESET_RANK: Record<string, number> = {
  manual: 0,
  'accept-edits': 1,
  auto: 2,
  'danger-full-access': 3,
};

export function presetRank(preset: string): number | null {
  return Object.prototype.hasOwnProperty.call(PRESET_RANK, preset) ? PRESET_RANK[preset] : null;
}

/**
 * Plugin platform P2 bridge gate: the manifest's `maxPermissionPreset` is the
 * plugin's autonomy ceiling — a promise to the user about how much autonomy
 * the plugin can ever ask for. Undeclared → `manual` (fail-closed). Requests
 * above the ceiling (or malformed preset names) are FORBIDDEN here, before
 * the host ever sees them. Covers every escalation path: task runs, bare
 * session spawns, and direct preset changes on an existing session.
 * An omitted preset defaults to `manual` and is always within the ceiling.
 */
export function presetCeilingDenied(
  ui: Pick<PluginUiInfo, 'maxPermissionPreset'> | null | undefined,
  method: string,
  params: unknown,
): boolean {
  const presetParam =
    method === 'pluginTask.run' || method === 'session.execute'
      ? 'permissionPreset'
      : method === 'session.setPermissionPreset'
        ? 'preset'
        : null;
  if (!presetParam) return false;
  const requested = (params as Record<string, unknown> | null | undefined)?.[presetParam];
  if (requested === undefined || requested === null) return false; // omitted → manual
  if (typeof requested !== 'string') return true;
  const requestedRank = presetRank(requested);
  if (requestedRank === null) return true; // unknown preset name → fail-closed
  const ceiling = ui?.maxPermissionPreset ?? 'manual';
  const ceilingRank = presetRank(ceiling) ?? 0; // malformed declaration → manual
  return requestedRank > ceilingRank;
}

interface BridgeMessage {
  kind: 'invoke' | 'unsubscribe' | 'registerNodes' | 'getContext';
  id?: string;
  method?: string;
  params?: unknown;
  subscription?: string;
}

function postToFrame(frame: HTMLIFrameElement | null, message: unknown): void {
  frame?.contentWindow?.postMessage(message, '*');
}

export function PluginTab({
  plugin,
  tab,
  contextSessionId = null,
  widget,
}: {
  plugin: PluginUiContribution;
  tab: PluginUiTabInfo;
  /** WI-259: the session this surface is mounted in. Independent Tabs pass null
   *  (no current session — never guessed); Chat-mounted surfaces (WI-263) pass their session id. */
  contextSessionId?: string | null;
  /** WI-263: inline-widget mode — the frame loads the widget resource instead of the tab entry
   *  and receives `{ kind: 'widgetContext', widget }` next to the context. Same sandbox, same
   *  manifest permissions, same per-frame source check: zero fork in the bridge. */
  widget?: PluginWidgetPayload;
}) {
  const iframeRef = useRef<HTMLIFrameElement>(null);
  const pluginName = plugin.name;
  // The payload is read through a ref so the bridge effect below keeps its exact
  // dependency list (no resubscribe churn when the parent re-renders the row).
  const widgetRef = useRef(widget);
  widgetRef.current = widget;
  const pushWidget = (frame: HTMLIFrameElement | null) => {
    const current = widgetRef.current;
    if (!current) return;
    postToFrame(frame, {
      kind: 'widgetContext',
      widget: {
        toolName: current.toolName,
        toolInput: current.toolInput,
        toolOutput: current.toolOutput,
        meta: current.meta,
      },
    });
  };
  // Re-push when the payload itself changes (e.g. the tool output arrives after the
  // widget mounted at call time). The frame may not be loaded yet — onLoad pushes again.
  useEffect(() => {
    pushWidget(iframeRef.current);
  }, [widget]);

  useEffect(() => {
    const subscriptions = new Map<string, () => void>();
    const sendContext = () => {
      postToFrame(iframeRef.current, { kind: 'context', context: buildPluginContext(contextSessionId) });
      pushWidget(iframeRef.current);
    };
    const onMessage = (event: MessageEvent) => {
      const frame = iframeRef.current;
      if (!frame || event.source !== frame.contentWindow) return;
      const message = event.data as BridgeMessage | undefined;
      if (!message || typeof message !== 'object') return;
      if (message.kind === 'getContext') {
        // Frame asks for the current context (covers late-loading frames that
        // missed the onLoad push).
        sendContext();
        return;
      }
      if (message.kind === 'registerNodes') {
        // Declarative conversation node, two tiers (WI-263):
        //  - template: { id, toolName, template } — HTML-escaped centrally in
        //    conversationNodes.renderTemplateNode (lightweight, no iframe);
        //  - widget:   { id, toolName, resource, title?, height?, match? } — sandbox
        //    iframe over the plugin's own `ui/` origin, toolInput/toolOutput via the bridge.
        // A `resource` that fails the ui/ guard is dropped (never falls back to template).
        const nodes = (message as { nodes?: PluginNodeDeclaration[] }).nodes;
        for (const node of Array.isArray(nodes) ? nodes : []) {
          if (!node?.id || !node.toolName) continue;
          if (node.resource !== undefined) {
            const resource = safeWidgetResource(node.resource);
            if (!resource) continue;
            const height = typeof node.height === 'number' && Number.isFinite(node.height) ? node.height : undefined;
            const title = typeof node.title === 'string' && node.title ? node.title : undefined;
            registerConversationNode({
              owner: `plugin:${pluginName}`,
              id: node.id,
              toolName: node.toolName,
              priority: 150,
              render: (ctx) => widgetNodeMatches(node, ctx.input)
                ? (
                  <PluginInlineWidget
                    plugin={plugin}
                    resource={resource}
                    title={title}
                    height={height}
                    ctx={ctx}
                    contextSessionId={contextSessionId}
                  />
                )
                : null,
            });
            continue;
          }
          if (!node.template) continue;
          registerConversationNode({
            owner: `plugin:${pluginName}`,
            id: node.id,
            toolName: node.toolName,
            priority: 150,
            render: (ctx) => renderTemplateNode(node, ctx),
          });
        }
        return;
      }

      if (message.kind === 'unsubscribe' && message.subscription) {
        subscriptions.get(message.subscription)?.();
        subscriptions.delete(message.subscription);
        return;
      }
      if (message.kind !== 'invoke' || !message.method || !message.id) return;

      const { id, method, params } = message;
      // WI-259: follow-up is bridge-local (not a catalog method), so it is
      // intercepted here with its own session:execute permission check and
      // execute/queue routing. No origin branding — the message is the user's.
      if (method === 'sendFollowUpMessage') {
        if (followUpDenied(plugin.ui?.permissions ?? [])) {
          postToFrame(frame, {
            kind: 'response',
            id,
            error: {
              code: 'FORBIDDEN',
              message: `plugin \`${pluginName}\` lacks permission for \`sendFollowUpMessage\` (requires session:execute)`,
            },
          });
          return;
        }
        const target = resolveFollowUpSession(params, contextSessionId);
        if (!target) {
          postToFrame(frame, {
            kind: 'response',
            id,
            error: {
              code: 'NO_SESSION_CONTEXT',
              message:
                'no target session: pass an existing `sessionId`, or use a Chat-mounted surface ' +
                '(an independent Tab has no current session)',
            },
          });
          return;
        }
        const text = (params as { text?: unknown } | null | undefined)?.text;
        if (typeof text !== 'string' || text.length === 0) {
          postToFrame(frame, {
            kind: 'response',
            id,
            error: { code: 'INVALID_PARAMS', message: '`text` must be a non-empty string' },
          });
          return;
        }
        routeFollowUp(getClient(), target, text)
          .then((result) => postToFrame(frame, { kind: 'response', id, result }))
          .catch((error) => {
            postToFrame(frame, {
              kind: 'response',
              id,
              error: { code: error?.code ?? 'INTERNAL', message: String(error?.message ?? error) },
            });
          });
        return;
      }
      if (!canInvoke(plugin.ui?.permissions ?? [], method)) {
        postToFrame(frame, {
          kind: 'response',
          id,
          error: { code: 'FORBIDDEN', message: `plugin \`${pluginName}\` lacks permission for \`${method}\`` },
        });
        return;
      }
      if (sessionSpawnDenied(plugin.ui, method, params)) {
        postToFrame(frame, {
          kind: 'response',
          id,
          error: {
            code: 'FORBIDDEN',
            message:
              `plugin \`${pluginName}\` may not spawn host sessions: use \`tools.call\` for data operations, ` +
              'pass an existing `sessionId` to continue a session, or declare `"background": true` in ui/manifest.json',
          },
        });
        return;
      }
      if (presetCeilingDenied(plugin.ui, method, params)) {
        const ceiling = plugin.ui?.maxPermissionPreset ?? 'manual';
        postToFrame(frame, {
          kind: 'response',
          id,
          error: {
            code: 'FORBIDDEN',
            message:
              `plugin \`${pluginName}\` requested a permission preset above its manifest ceiling ` +
              `\`maxPermissionPreset: "${ceiling}"\` (undeclared defaults to "manual")`,
          },
        });
        return;
      }

      // WI-255 S2/S3: bridge-local methods (engine lifecycle / shell.openExternal)
      // are served by the Electron main process over IPC — never forwarded to
      // the host protocol. Permission was checked by `canInvoke` above.
      if (LOCAL_METHOD_PERMISSIONS[method]) {
        handleLocalMethod(pluginName, method, params)
          .then((result) => postToFrame(frame, { kind: 'response', id, result }))
          .catch((error) => {
            postToFrame(frame, {
              kind: 'response',
              id,
              error: { code: error?.code ?? 'INTERNAL', message: String(error?.message ?? error) },
            });
          });
        return;
      }

      // P1: plugin-spawned sessions are branded from the manifest identity —
      // the frame cannot claim another origin (the bridge overwrites whatever
      // it sends). The host stamps write-once at creation; continuations of
      // existing sessions ignore it, so a user chat is never re-branded.
      getClient()
        .call(method, pluginCallParams(pluginName, method, params))
        .then((result) => {
          postToFrame(frame, { kind: 'response', id, result });
          // Streaming method: subscribe and forward events to the plugin frame.
          if (PROTOCOL_METHODS[method]?.streaming && result && typeof result === 'object') {
            const subscription = (result as { subscription?: string }).subscription;
            if (subscription) {
              const unsubscribe = getClient().subscribe(subscription, (envelope: EventEnvelope) => {
                postToFrame(frame, { kind: 'event', subscription, envelope });
              });
              subscriptions.set(subscription, unsubscribe);
            }
          }
        })
        .catch((error) => {
          postToFrame(frame, {
            kind: 'response',
            id,
            error: { code: error?.code ?? 'INTERNAL', message: String(error?.message ?? error) },
          });
        });
    };

    window.addEventListener('message', onMessage);
    // Push context on mount and whenever the mounted session changes; the frame
    // can also re-request via getContext, and onLoad covers the initial load.
    sendContext();
    return () => {
      window.removeEventListener('message', onMessage);
      subscriptions.forEach((unsubscribe) => unsubscribe());
    };
  }, [plugin.ui, pluginName, contextSessionId]);

  const widgetSrc = widget ? widgetFrameUrl(pluginName, widget.resource) : null;
  return (
    <iframe
      ref={iframeRef}
      sandbox="allow-scripts"
      src={widgetSrc ?? plugin.ui?.entryUrl}
      title={widget?.title ?? tab.title}
      onLoad={() => {
        postToFrame(iframeRef.current, { kind: 'context', context: buildPluginContext(contextSessionId) });
        pushWidget(iframeRef.current);
      }}
      style={{ width: '100%', height: '100%', border: 'none', background: 'transparent' }}
    />
  );
}

const DEFAULT_WIDGET_HEIGHT = 220;
const WIDGET_HEIGHT_MIN = 80;
const WIDGET_HEIGHT_MAX = 600;

/** WI-263: one inline widget mounted beside a tool result. The payload is memoized on its
 *  primitive fields (meta serialized) so a parent re-render of the message list never
 *  re-pushes the widget context or re-runs the bridge effect. */
export function PluginInlineWidget({
  plugin,
  resource,
  title,
  height,
  ctx,
  contextSessionId = null,
}: {
  plugin: PluginUiContribution;
  resource: string;
  title?: string;
  height?: number;
  ctx: ConversationNodeContext;
  contextSessionId?: string | null;
}) {
  const safe = safeWidgetResource(resource);
  const metaJson = JSON.stringify(ctx.meta ?? null);
  const widget = useMemo<PluginWidgetPayload>(
    () => ({
      resource: safe ?? '',
      title,
      toolName: ctx.toolName,
      toolInput: ctx.input ?? null,
      toolOutput: ctx.output ?? null,
      meta: ctx.meta ?? null,
    }),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [safe, title, ctx.toolName, ctx.input, ctx.output, metaJson],
  );
  if (!safe) return null;
  const clamped = Math.round(Math.min(WIDGET_HEIGHT_MAX, Math.max(WIDGET_HEIGHT_MIN, height ?? DEFAULT_WIDGET_HEIGHT)));
  return (
    <div className="plugin-inline-widget" style={{ height: clamped }}>
      <PluginTab
        plugin={plugin}
        tab={{ id: '__widget', title: title ?? resource }}
        widget={widget}
        contextSessionId={contextSessionId}
      />
    </div>
  );
}

// WI-263 path B: the host-produced `meta.ui` contract. One built-in wildcard node
// (priority 90 — a plugin's explicit node for the tool wins). Renders only for an installed
// plugin with a UI (known from the last syncPluginTabs) and a `ui/`-safe resource; anything
// else degrades to the default text (never a blank). Not replayed: meta is not persisted
// (kernel ToolResult block / session.trace carry no meta) — plugin-declared nodes are the
// replay-safe path.
registerConversationNode({
  owner: 'shell',
  id: 'meta-ui-widget',
  priority: 90,
  render: (ctx) => {
    const spec = metaUiWidgetSpec(ctx.meta);
    if (!spec) return null;
    const plugin = getSyncedPlugin(spec.plugin);
    if (!plugin?.ui) return null;
    return (
      <PluginInlineWidget
        plugin={plugin}
        resource={spec.resource}
        title={spec.title}
        height={spec.height}
        ctx={ctx}
        contextSessionId={ctx.sessionId ?? null}
      />
    );
  },
});

/** WI-263: how many plugin tabs stay mounted (hidden) when switched away. */
export const PLUGIN_KEEPALIVE_CAP = 3;

// WI-267: live keep-alive cap store. The settings control writes it on save and
// the container subscribes (useSyncExternalStore), so a changed cap re-resolves
// without a restart. Module-level mutable state mirrors the conversationNodes
// registry pattern; vitest isolates it per test file.
let keepAliveCapValue = PLUGIN_KEEPALIVE_CAP;
const capListeners = new Set<() => void>();
/** Normalize a persisted/user cap: unset → default 3; otherwise clamp integer 0..10. */
export function normalizeKeepAliveCap(v: unknown): number {
  if (v == null) return PLUGIN_KEEPALIVE_CAP;
  const n = typeof v === 'number' ? v : Number(v);
  if (!Number.isFinite(n)) return PLUGIN_KEEPALIVE_CAP;
  return Math.max(0, Math.min(10, Math.round(n)));
}
export function getKeepAliveCap(): number { return keepAliveCapValue; }
export function setKeepAliveCap(n: number): void {
  const next = normalizeKeepAliveCap(n);
  if (next === keepAliveCapValue) return;
  keepAliveCapValue = next;
  for (const listener of capListeners) listener();
}
export function subscribeKeepAliveCap(listener: () => void): () => void {
  capListeners.add(listener);
  return () => { capListeners.delete(listener); };
}

/** WI-263 keep-alive: every plugin tab the user has opened stays mounted in its own
 *  stable-keyed div; the inactive ones are `display:none`. Switching back is a style flip —
 *  the iframe, its runtime state and its event subscriptions survive. Beyond `cap` the
 *  least-recently-visited tab is really unmounted (recovery then rides WI-258 widgetState +
 *  WI-256 pendingApprovals). A tab unregistered by syncPluginTabs unmounts; the same id
 *  re-registered later mounts fresh. */
export function PluginTabKeepAlive({
  activeId,
  debugEnabled,
  cap,
}: {
  activeId: TabId | null;
  debugEnabled: boolean;
  cap?: number;
}) {
  // WI-267: an explicit cap prop (tests) overrides the live store; otherwise the
  // container follows the persisted setting via subscription.
  const storeCap = useSyncExternalStore(subscribeKeepAliveCap, getKeepAliveCap);
  const effective = cap ?? storeCap;
  // cap <= 0 = keep-alive off (only the active tab stays mounted). Clamp to 1 to
  // avoid the `.slice(-0) === .slice(0)` whole-array trap.
  const keep = effective <= 0 ? 1 : effective;
  const [visited, setVisited] = React.useState<TabId[]>([]);
  useEffect(() => {
    if (!activeId) return;
    setVisited((prev) => {
      if (prev[prev.length - 1] === activeId) return prev;
      return [...prev.filter((id) => id !== activeId), activeId].slice(-keep);
    });
  }, [activeId, keep]);
  // Load the persisted cap once on mount (skipped when an explicit prop is given).
  useEffect(() => {
    if (cap !== undefined) return;
    let alive = true;
    Promise.resolve((window as any).starriver?.getSettings?.())
      .then((s: any) => { if (alive) setKeepAliveCap(normalizeKeepAliveCap(s?.plugins?.keep_alive_cap)); })
      .catch(() => {});
    return () => { alive = false; };
  }, [cap]);
  return (
    <>
      {visited.map((id) => {
        const contribution = getTab(id);
        if (!contribution) return null;
        const active = id === activeId;
        return (
          <div
            key={id}
            className={`plugin-keepalive${active ? ' plugin-keepalive-active' : ''}`}
            style={active ? undefined : { display: 'none' }}
          >
            {contribution.render({ debugEnabled })}
          </div>
        );
      })}
    </>
  );
}

const registeredPluginTabIds: TabId[] = [];
const registeredPluginThemeNames: string[] = [];
let pluginTabGeneration = 0;

/** Fetch plugin UI contributions from the host and register tabs/themes (called after install/uninstall). */
export async function syncPluginTabs(): Promise<void> {
  // Every sync (install/uninstall/update) starts a new generation: the tab
  // render closures below embed it in the PluginTab key, so the keep-alive
  // container remounts plugin frames — they reload current plugin code and
  // re-send their `registerNodes` declarations (plugin-owned nodes are wiped
  // on every sync, see removeConversationNodesByOwnerPrefix below).
  const generation = ++pluginTabGeneration;
  for (const id of registeredPluginTabIds.splice(0)) {
    unregisterTab(id);
  }
  for (const name of registeredPluginThemeNames.splice(0)) {
    unregisterTheme(name);
  }
  unregisterShellReplacement();
  // Plugin node registrations use the `plugin:<name>` owner, cleaned up by prefix — an uninstalled
  // plugin's contributions must not keep rendering in the chain.
  removeConversationNodesByOwnerPrefix('plugin:');
  const plugins = await getClient().call<PluginUiContribution[]>('plugins.list', {});
  // WI-263: the `meta.ui` guard reads this — only plugins with UI from this very sync.
  syncedPlugins.clear();
  for (const plugin of plugins) {
    const ui = plugin.ui;
    if (!ui || ui.tabs.length === 0) continue;
    syncedPlugins.set(plugin.name, plugin);
    if (ui.theme && ui.themeCss) {
      const themeName = `plugin:${plugin.name}`;
      registerTheme({ name: themeName, css: ui.themeCss });
      registeredPluginThemeNames.push(themeName);
    }
    // Full-shell replacement: the manifest declares shell:replace and provides a __shell tab.
    const shellTab = ui.permissions.includes('shell:replace')
      ? ui.tabs.find((t) => t.id === '__shell')
      : undefined;
    if (shellTab) {
      registerShellReplacement({
        id: `plugin:${plugin.name}:__shell`,
        name: plugin.name,
        render: () => <PluginTab plugin={plugin} tab={shellTab} />,
      });
    }
    for (const tab of ui.tabs) {
      if (tab.id === '__shell') continue;
      const id = `plugin:${plugin.name}:${tab.id}`;
      registeredPluginTabIds.push(id);
      // Sidebar label precedence: ① manifest `titles` (plugin-owned i18n, passed
      // as `labels`); ② shell dictionary key `pluginTabs.<plugin>.<tabId>` in
      // en.json/zh.json (fallback for first-party plugins whose manifests don't
      // carry translations yet); ③ raw manifest `title` (t() renders it verbatim).
      // No re-sync needed on language switch — the sidebar re-renders via i18n
      // context and picks the language from `labels` at render time.
      const labelKey = `pluginTabs.${plugin.name}.${tab.id}`;
      registerTab({
        id,
        labelKey: hasTranslation(labelKey) ? labelKey : tab.title,
        labels: tab.titles && Object.keys(tab.titles).length > 0 ? tab.titles : undefined,
        icon: ui.iconSvg || GENERIC_PLUGIN_ICON,
        render: () => <PluginTab key={`${id}#${generation}`} plugin={plugin} tab={tab} />,
      });
    }
  }
}
