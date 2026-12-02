/* Starriver plugin bridge SDK (WI-260).
 *
 * Single-file, dependency-free, no eval / no inline — served by the host at
 * starriver-plugin://__host__/bridge.js and loaded by plugin pages via
 *   <script src="starriver-plugin://__host__/bridge.js"></script>
 * (the host CSP script-src allowlists the __host__ origin). Upgrades ship with
 * the host; plugins never copy this file.
 *
 * It wraps the postMessage bridge ({kind:'invoke'} → {kind:'response'}) into a
 * semantic API. The raw invoke channel is preserved (bridge.invoke) so old
 * plugins keep working. The shell brands plugin identity (pluginTask and
 * widgetState methods) and gates permissions — the SDK never trusts a frame claim.
 *
 * Missing host capabilities surface as HOST_TOO_OLD (never silent). The
 * transport is injectable (createBridge) for unit tests.
 */
(function () {
  'use strict';

  var DEFAULT_TIMEOUT_MS = 30000;

  function createBridge(transport) {
    var seq = 0;
    var pending = Object.create(null);
    // runId -> active subscription; runId -> Set<handler>; context fan-out.
    var subsByRun = Object.create(null);
    var handlersByRun = Object.create(null);
    var contextCache = null;
    var contextHandlers = [];
    var widgetCache = null;
    var widgetHandlers = [];

    function fail(code, message) {
      var e = new Error(message || code);
      e.code = code;
      return e;
    }

    // Old hosts lacking a method return METHOD_NOT_FOUND; normalize to a clear
    // capability signal so plugins can degrade explicitly.
    function normalizeError(err) {
      if (err && err.code === 'METHOD_NOT_FOUND') {
        return fail('HOST_TOO_OLD', 'host lacks this capability: ' + (err.message || ''));
      }
      return err || fail('INTERNAL', 'unknown error');
    }

    function routeEvent(envelope) {
      if (!envelope || !envelope.subscription) return;
      for (var runId in subsByRun) {
        if (subsByRun[runId] === envelope.subscription) {
          var set = handlersByRun[runId];
          if (set) set.forEach(function (h) { try { h(envelope); } catch (e) { /* isolate */ } });
        }
      }
    }

    function onMessage(data) {
      if (!data || typeof data !== 'object') return;
      if (data.kind === 'response' && data.id && pending[data.id]) {
        var p = pending[data.id];
        delete pending[data.id];
        clearTimeout(p.timer);
        if (data.error) p.reject(normalizeError(data.error));
        else p.resolve(data.result);
        return;
      }
      if (data.kind === 'event') { routeEvent(data.envelope); return; }
      if (data.kind === 'widgetContext') {
        widgetCache = data.widget || null;
        widgetHandlers.slice().forEach(function (cb) { try { cb(widgetCache); } catch (e) { /* isolate */ } });
        return;
      }
      if (data.kind === 'context') {
        contextCache = data.context || null;
        contextHandlers.forEach(function (cb) { try { cb(contextCache); } catch (e) { /* isolate */ } });
      }
    }

    if (transport && typeof transport.subscribe === 'function') transport.subscribe(onMessage);

    /** Low-level invoke (raw channel preserved for compatibility). */
    function invoke(method, params, opts) {
      opts = opts || {};
      return new Promise(function (resolve, reject) {
        if (transport && typeof transport.available === 'function' && !transport.available()) {
          reject(fail('NO_BRIDGE', 'host bridge unavailable (page opened standalone)'));
          return;
        }
        var id = 'sdk_' + (++seq);
        var timeoutMs = opts.timeoutMs == null ? DEFAULT_TIMEOUT_MS : opts.timeoutMs;
        var timer = setTimeout(function () {
          if (pending[id]) { delete pending[id]; reject(fail('TIMEOUT', method + ' timed out')); }
        }, timeoutMs);
        pending[id] = { resolve: resolve, reject: reject, timer: timer };
        transport.post({ kind: 'invoke', id: id, method: method, params: params || {} });
      });
    }

    function callTool(name, args, opts) {
      return invoke('tools.call', { name: name, arguments: args || {} }, opts);
    }

    /** pluginTask.run (WI-257 queuing). Records the run's event subscription. */
    async function runTask(task, opts) {
      opts = opts || {};
      var params = { task: task };
      if (opts.runId) params.runId = opts.runId;
      if (opts.preset) params.permissionPreset = opts.preset;
      if (opts.agent) params.agent = opts.agent;
      var res = await invoke('pluginTask.run', params, opts);
      if (res && res.runId && res.subscription) subsByRun[res.runId] = res.subscription;
      return res;
    }

    function waitTurn(runId, opts) {
      opts = opts || {};
      return invoke('pluginTask.wait', { runId: runId, timeoutMs: opts.timeoutMs == null ? 4000 : opts.timeoutMs },
        { timeoutMs: (opts.timeoutMs == null ? 4000 : opts.timeoutMs) + 5000 });
    }

    /** Ensure a live subscription for runId (WI-256 subscribe); returns it or null if ended. */
    async function ensureSubscription(runId) {
      if (subsByRun[runId]) return subsByRun[runId];
      var res = await invoke('pluginTask.subscribe', { runId: runId });
      if (res && res.active && res.subscription) { subsByRun[runId] = res.subscription; return res.subscription; }
      return null;
    }

    /** Subscribe to a run's events. Returns an unsubscribe function. */
    function onEvent(runId, cb) {
      if (!handlersByRun[runId]) handlersByRun[runId] = new Set();
      handlersByRun[runId].add(cb);
      ensureSubscription(runId).catch(function () { /* ended/host-too-old: caller reconciles via messages */ });
      return function () {
        var set = handlersByRun[runId];
        if (set) { set.delete(cb); if (!set.size) delete handlersByRun[runId]; }
      };
    }

    /** Approval recovery (WI-256): existing pending + live approvalRequested relay. */
    function onApproval(runId, cb) {
      invoke('pluginTask.pendingApprovals', { runId: runId })
        .then(function (res) {
          var list = (res && res.pending) || [];
          list.forEach(function (p) { try { cb({ type: 'approvalRequested', payload: p, recovered: true }); } catch (e) { /* isolate */ } });
        })
        .catch(function () { /* host-too-old/ended: no recovery */ });
      return onEvent(runId, function (envelope) {
        if (envelope && envelope.type === 'approvalRequested') cb(envelope);
      });
    }

    function approve(runId, requestId, decision) {
      return invoke('pluginTask.approve', { runId: runId, requestId: requestId, decision: decision });
    }

    /** WI-259 follow-up (bridge-local sendFollowUpMessage). */
    function followUp(text, opts) {
      opts = opts || {};
      var params = { text: text };
      if (opts.sessionId) params.sessionId = opts.sessionId;
      return invoke('sendFollowUpMessage', params, opts);
    }

    // WI-258 widget state (shell brands plugin identity).
    var state = {
      get: function (key, opts) { opts = opts || {}; return invoke('widgetState.get', scopeParams(key, opts), opts); },
      set: function (key, value, opts) { opts = opts || {}; var p = scopeParams(key, opts); p.value = value; return invoke('widgetState.set', p, opts); },
      delete: function (key, opts) { opts = opts || {}; return invoke('widgetState.delete', scopeParams(key, opts), opts); },
      list: function (opts) { opts = opts || {}; var p = {}; if (opts.surface != null) p.surface = opts.surface; if (opts.sessionId != null) p.sessionId = opts.sessionId; return invoke('widgetState.list', p, opts); }
    };
    function scopeParams(key, opts) {
      var p = { key: key };
      if (opts.surface != null) p.surface = opts.surface;
      if (opts.sessionId != null) p.sessionId = opts.sessionId;
      return p;
    }

    /** pluginTask.proxyFetch + Response shim (absorbs starpaper fetchT/shim). */
    async function fetch(url, opts) {
      opts = opts || {};
      var params = { url: url, timeoutMs: opts.timeoutMs == null ? DEFAULT_TIMEOUT_MS : opts.timeoutMs };
      if (opts.method) params.method = opts.method;
      if (opts.headers) params.headers = opts.headers;
      if (opts.body != null) params.body = opts.body;
      var pf = await invoke('pluginTask.proxyFetch', params, { timeoutMs: params.timeoutMs + 5000 });
      var headers = {};
      Object.keys(pf.headers || {}).forEach(function (k) { headers[String(k).toLowerCase()] = pf.headers[k]; });
      var text = pf.bodyText != null ? pf.bodyText : '';
      return {
        ok: pf.status >= 200 && pf.status < 300,
        status: pf.status,
        headers: { get: function (k) { var v = headers[String(k).toLowerCase()]; return v === undefined ? null : v; } },
        json: function () { return Promise.resolve(JSON.parse(text)); },
        text: function () { return Promise.resolve(text); }
      };
    }

    /** WI-262 large-file download: proxyFetch downloadTo mode. The host
     * streams the GET response into the plugin's downloads/ workspace and
     * returns { mode, status, path, bytes, sha256, url, durationMs }. The
     * absolute path is for agent/skill-side readers — the frame itself cannot
     * read the local filesystem (images may ride same-origin <img>). */
    async function download(url, filename, opts) {
      opts = opts || {};
      var timeoutMs = opts.timeoutMs == null ? 120000 : opts.timeoutMs;
      var params = { url: url, downloadTo: filename, timeoutMs: timeoutMs };
      if (opts.maxBytes != null) params.maxBytes = opts.maxBytes;
      if (opts.headers) params.headers = opts.headers;
      return invoke('pluginTask.proxyFetch', params, { timeoutMs: timeoutMs + 5000 });
    }

    // WI-255 S1 local-engine reverse proxy (CSP opens starriver-engine: for
    // declaring plugins). The plugin name is the frame's own host.
    // S2: lifecycle is bridge-local (engine:read / engine:run in the manifest);
    // `start` shows the exact startCommand to the user for confirmation — the
    // promise rejects with CANCELLED if they decline.
    var engine = {
      fetch: function (path, init) {
        var name = (typeof location !== 'undefined' && location.hostname) || '';
        var url = 'starriver-engine://' + name + '/' + String(path).replace(/^\/+/, '');
        return window.fetch(url, init);
      },
      start: function () { return invoke('engine.start', {}); },
      stop: function () { return invoke('engine.stop', {}); },
      status: function () { return invoke('engine.status', {}); }
    };

    /** WI-255 S3: open an http(s) URL in the browser / an existing local file in
     *  the system player (manifest `shell:open`). Other schemes are rejected. */
    function openExternal(url) {
      return invoke('shell.openExternal', { url: url });
    }

    /** WI-259 context: request the current context (resolved when pushed). */
    function getContext(opts) {
      if (contextCache) return Promise.resolve(contextCache);
      opts = opts || {};
      return new Promise(function (resolve, reject) {
        var timer = setTimeout(function () { reject(fail('TIMEOUT', 'getContext timed out')); }, opts.timeoutMs == null ? 5000 : opts.timeoutMs);
        contextHandlers.push(function once(ctx) {
          clearTimeout(timer);
          var i = contextHandlers.indexOf(once);
          if (i >= 0) contextHandlers.splice(i, 1);
          resolve(ctx);
        });
        transport.post({ kind: 'getContext' });
      });
    }

    function onContextChange(cb) {
      contextHandlers.push(cb);
      if (contextCache) { try { cb(contextCache); } catch (e) { /* isolate */ } }
      return function () { var i = contextHandlers.indexOf(cb); if (i >= 0) contextHandlers.splice(i, 1); };
    }

    /** WI-263: inline-widget payload { toolName, toolInput, toolOutput, meta } pushed by the
     * shell beside the context (on load, on getContext, and again when the tool output lands
     * after the widget mounted). `getWidgetContext(opts)` resolves the latest payload (asks the
     * shell once if none arrived yet); `onWidgetContext(cb)` fires on every push. */
    function getWidgetContext(opts) {
      if (widgetCache) return Promise.resolve(widgetCache);
      opts = opts || {};
      return new Promise(function (resolve, reject) {
        var timer = setTimeout(function () { reject(fail('TIMEOUT', 'getWidgetContext timed out')); }, opts.timeoutMs == null ? 5000 : opts.timeoutMs);
        widgetHandlers.push(function once(widget) {
          clearTimeout(timer);
          var i = widgetHandlers.indexOf(once);
          if (i >= 0) widgetHandlers.splice(i, 1);
          resolve(widget);
        });
        transport.post({ kind: 'getContext' });
      });
    }

    function onWidgetContext(cb) {
      widgetHandlers.push(cb);
      if (widgetCache) { try { cb(widgetCache); } catch (e) { /* isolate */ } }
      return function () { var i = widgetHandlers.indexOf(cb); if (i >= 0) widgetHandlers.splice(i, 1); };
    }

    return {
      invoke: invoke,
      callTool: callTool,
      runTask: runTask,
      waitTurn: waitTurn,
      onEvent: onEvent,
      onApproval: onApproval,
      approve: approve,
      followUp: followUp,
      state: state,
      fetch: fetch,
      download: download,
      engine: engine,
      openExternal: openExternal,
      getContext: getContext,
      onContextChange: onContextChange,
      getWidgetContext: getWidgetContext,
      onWidgetContext: onWidgetContext
    };
  }

  function defaultTransport() {
    return {
      post: function (msg) { window.parent.postMessage(msg, '*'); },
      subscribe: function (cb) {
        var listener = function (e) { cb(e.data); };
        window.addEventListener('message', listener);
        return function () { window.removeEventListener('message', listener); };
      },
      available: function () { return window.parent !== window; }
    };
  }

  var bridge = createBridge(defaultTransport());
  // Test hook: build an instance over an injectable transport.
  bridge.__create = createBridge;
  window.starriverBridge = bridge;
})();