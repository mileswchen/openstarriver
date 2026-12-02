// WI-263: inline widgets (plugin-declared `registerNodes` resource tier + `meta.ui` contract)
// and plugin tab keep-alive. The bridge itself is PluginTab's — these tests cover the widget
// tier wired onto it, the resource/match guards, and the keep-alive container semantics.

import { afterEach, describe, expect, it, vi } from 'vitest';
import React, { useEffect } from 'react';
import { cleanup, fireEvent, render } from '@testing-library/react';
import {
  PluginInlineWidget,
  PluginTab,
  PluginTabKeepAlive,
  metaUiWidgetSpec,
  safeWidgetResource,
  syncPluginTabs,
  widgetNodeMatches,
} from './contrib/pluginHost';
import { renderToolNode, removeConversationNodes } from './contrib/conversationNodes';
import { registerTab, unregisterTab } from './contrib/registry';

function fakeStarriver(plugins: unknown[]) {
  (window as any).starriver = {
    invoke: vi.fn(async (requestJson: string) => {
      const request = JSON.parse(requestJson);
      const result = request.method === 'plugins.list' ? plugins : null;
      return JSON.stringify({
        v: 1,
        id: request.id,
        ok: result !== null,
        result,
        error: result === null ? { code: 'METHOD_NOT_FOUND', message: 'x' } : undefined,
      });
    }),
    onEvent: vi.fn(() => () => {}),
  };
}

function demoPlugin(name = 'demo') {
  return {
    name,
    ui: {
      entry: 'index.html',
      entryUrl: `starriver-plugin://${name}/ui/index.html`,
      tabs: [{ id: 'board', title: 'Board' }],
      permissions: ['task:run'],
      theme: null,
      themeCss: null,
    },
  } as any;
}

afterEach(() => {
  cleanup();
  delete (window as any).starriver;
  // Registered conversation nodes outlive their frame — clear them so one
  // test's `bash` widget never renders inside the next test.
  removeConversationNodes('plugin:demo');
  for (const id of ['plugin:demo:board', 'plugin:a:t', 'plugin:b:t', 'plugin:c:t']) unregisterTab(id);
});

/** Mount a plugin frame with its postMessage captured, then make it register nodes. */
function frameRegistering(plugin: any, nodes: unknown[]) {
  const utils = render(<PluginTab plugin={plugin} tab={{ id: 'board', title: 'Board' }} />);
  const iframe = utils.container.querySelector('iframe') as HTMLIFrameElement;
  const posted: any[] = [];
  iframe.contentWindow!.postMessage = vi.fn((msg: unknown) => { posted.push(msg); }) as any;
  fireEvent(window, new MessageEvent('message', {
    data: { kind: 'registerNodes', nodes },
    source: iframe.contentWindow,
  }));
  return { iframe, posted };
}

describe('WI-263 safeWidgetResource / widgetNodeMatches / metaUiWidgetSpec (pure guards)', () => {
  it('accepts plain ui/ paths and rejects escape, absolute, backslash and non-ui resources', () => {
    expect(safeWidgetResource('ui/widgets/card.html')).toBe('ui/widgets/card.html');
    expect(safeWidgetResource('ui/a/b/c.js')).toBe('ui/a/b/c.js');
    for (const bad of ['ui/../x.html', 'ui/a/../../x', 'ui//x', 'ui/./x', '../x', '/ui/x', 'https://x/y', 'ui/a\\b', 'ui/a b', 'widgets/x.html', '', null, 42]) {
      expect(safeWidgetResource(bad)).toBeNull();
    }
  });

  it('widgetNodeMatches: no needle → always; needle → substring on the raw tool input', () => {
    expect(widgetNodeMatches({ toolName: 'bash' }, null)).toBe(true);
    expect(widgetNodeMatches({ toolName: 'bash', match: { inputContains: '' } }, 'x')).toBe(true);
    const node = { toolName: 'bash', match: { inputContains: 'skills/paper-search/' } };
    expect(widgetNodeMatches(node, 'python3 skills/paper-search/run.py --q')).toBe(true);
    expect(widgetNodeMatches(node, 'ls -la')).toBe(false);
    expect(widgetNodeMatches(node, null)).toBe(false);
  });

  it('metaUiWidgetSpec narrows meta.ui defensively', () => {
    expect(metaUiWidgetSpec(null)).toBeNull();
    expect(metaUiWidgetSpec({})).toBeNull();
    expect(metaUiWidgetSpec({ ui: 'x' })).toBeNull();
    expect(metaUiWidgetSpec({ ui: { plugin: 'demo', resource: '../x' } })).toBeNull();
    expect(metaUiWidgetSpec({ ui: { plugin: '', resource: 'ui/x.html' } })).toBeNull();
    expect(metaUiWidgetSpec({ ui: { resource: 'ui/x.html' } })).toBeNull();
    expect(metaUiWidgetSpec({ ui: { plugin: 'demo', resource: 'ui/widgets/x.html', title: '论文卡', height: 300, junk: 1 } }))
      .toEqual({ plugin: 'demo', resource: 'ui/widgets/x.html', title: '论文卡', height: 300 });
    expect(metaUiWidgetSpec({ ui: { plugin: 'demo', resource: 'ui/x.html', height: Infinity, title: 7 } }))
      .toEqual({ plugin: 'demo', resource: 'ui/x.html', title: undefined, height: undefined });
  });
});

describe('WI-263 plugin-declared widget nodes (registerNodes resource tier)', () => {
  it('mounts a sandboxed iframe over the plugin ui origin for a matching tool call and pushes widgetContext', () => {
    const plugin = demoPlugin();
    frameRegistering(plugin, [{
      id: 'paper-card', toolName: 'bash', resource: 'ui/widgets/paper-card.html',
      match: { inputContains: 'skills/paper-search/' }, title: '论文卡', height: 300,
    }]);
    const node = renderToolNode({ toolName: 'bash', input: '{"command":"python3 skills/paper-search/run.py"}', output: '{"title":"Attention"}', ok: true });
    expect(node).not.toBeNull();
    const utils = render(node as any);
    const box = utils.container.querySelector('.plugin-inline-widget') as HTMLElement;
    expect(box.style.height).toBe('300px');
    const iframe = box.querySelector('iframe') as HTMLIFrameElement;
    expect(iframe.getAttribute('src')).toBe('starriver-plugin://demo/ui/widgets/paper-card.html');
    expect(iframe.getAttribute('sandbox')).toBe('allow-scripts');
    expect(iframe.getAttribute('title')).toBe('论文卡');
    // Payload rides the same frame bridge: context + widgetContext on load.
    const posted: any[] = [];
    iframe.contentWindow!.postMessage = vi.fn((msg: unknown) => { posted.push(msg); }) as any;
    fireEvent.load(iframe);
    const widget = posted.find((m) => m.kind === 'widgetContext');
    expect(widget.widget).toEqual({
      toolName: 'bash',
      toolInput: '{"command":"python3 skills/paper-search/run.py"}',
      toolOutput: '{"title":"Attention"}',
      meta: null,
    });
    expect(posted.find((m) => m.kind === 'context')).toBeDefined();
  });

  it('does not mount when the input does not match (default text, no iframe)', () => {
    frameRegistering(demoPlugin(), [{ id: 'card', toolName: 'bash', resource: 'ui/widgets/card.html', match: { inputContains: 'skills/paper-search/' } }]);
    expect(renderToolNode({ toolName: 'bash', input: 'ls -la', output: 'x', ok: true })).toBeNull();
    expect(renderToolNode({ toolName: 'web_fetch', input: 'skills/paper-search/', output: 'x', ok: true })).toBeNull();
  });

  it('without a match every call of that tool mounts (plugin opted into the whole tool)', () => {
    frameRegistering(demoPlugin(), [{ id: 'card', toolName: 'bash', resource: 'ui/widgets/card.html' }]);
    expect(renderToolNode({ toolName: 'bash', input: 'ls', output: null, ok: null })).not.toBeNull();
  });

  it('drops a declaration whose resource escapes the ui/ dir (no fallback to template)', () => {
    frameRegistering(demoPlugin(), [
      { id: 'bad1', toolName: 'bash', resource: 'ui/../secret.html', template: 'fallback' },
      { id: 'bad2', toolName: 'bash', resource: 'https://evil.example/x.html' },
    ]);
    expect(renderToolNode({ toolName: 'bash', input: 'anything', output: 'x', ok: true })).toBeNull();
  });

  it('template tier keeps working alongside the widget tier', () => {
    frameRegistering(demoPlugin(), [
      { id: 'tpl', toolName: 'bash', template: 'out={{output}}' },
      { id: 'w', toolName: 'run_code', resource: 'ui/widgets/code.html' },
    ]);
    const tpl = renderToolNode({ toolName: 'bash', input: 'x', output: 'v', ok: true }) as any;
    expect(tpl.props.className).toBe('plugin-conversation-node');
    expect(renderToolNode({ toolName: 'run_code', input: 'x', output: 'v', ok: true })).not.toBeNull();
  });

  it('re-pushes widgetContext when the tool output lands after the widget mounted', () => {
    frameRegistering(demoPlugin(), [{ id: 'card', toolName: 'bash', resource: 'ui/widgets/card.html' }]);
    const first = render(renderToolNode({ toolName: 'bash', input: 'cmd', output: null, ok: null }) as any);
    const iframe = first.container.querySelector('iframe') as HTMLIFrameElement;
    const posted: any[] = [];
    iframe.contentWindow!.postMessage = vi.fn((msg: unknown) => { posted.push(msg); }) as any;
    // Same row, output arrives → the payload changes → re-pushed without remounting the frame.
    first.rerender(renderToolNode({ toolName: 'bash', input: 'cmd', output: '{"done":true}', ok: true }) as any);
    expect(first.container.querySelectorAll('iframe')).toHaveLength(1);
    const pushes = posted.filter((m) => m.kind === 'widgetContext');
    expect(pushes.length).toBeGreaterThan(0);
    expect(pushes[pushes.length - 1].widget.toolOutput).toBe('{"done":true}');
    // A re-render with identical content must NOT re-push (memoized on the payload fields).
    posted.length = 0;
    first.rerender(renderToolNode({ toolName: 'bash', input: 'cmd', output: '{"done":true}', ok: true }) as any);
    expect(posted.filter((m) => m.kind === 'widgetContext')).toHaveLength(0);
  });
});

describe('WI-263 PluginInlineWidget height clamp', () => {
  it('clamps to 80..600 and defaults to 220', () => {
    const plugin = demoPlugin();
    const ctx = { toolName: 'bash', input: 'x', output: 'y', ok: true } as any;
    const h = (height?: number) => (render(<PluginInlineWidget plugin={plugin} resource="ui/w.html" height={height} ctx={ctx} />).container.querySelector('.plugin-inline-widget') as HTMLElement).style.height;
    expect(h(undefined)).toBe('220px');
    expect(h(10)).toBe('80px');
    expect(h(9999)).toBe('600px');
    expect(h(300)).toBe('300px');
  });

  it('renders nothing for an unsafe resource', () => {
    const utils = render(<PluginInlineWidget plugin={demoPlugin()} resource="../x.html" ctx={{ toolName: 'bash' } as any} />);
    expect(utils.container.querySelector('.plugin-inline-widget')).toBeNull();
  });
});

describe('WI-263 meta.ui render contract (built-in wildcard node, installed-plugin guard)', () => {
  it('does not render before the plugin is known from syncPluginTabs, then renders after', async () => {
    const meta = { ui: { plugin: 'demo', resource: 'ui/widgets/x.html', title: '卡', height: 120 } };
    expect(renderToolNode({ toolName: 'bash', input: '{}', output: 'o', ok: true, meta })).toBeNull();
    fakeStarriver([demoPlugin()]);
    await syncPluginTabs();
    const node = renderToolNode({ toolName: 'bash', input: '{}', output: 'o', ok: true, meta });
    expect(node).not.toBeNull();
    const utils = render(node as any);
    const iframe = utils.container.querySelector('iframe') as HTMLIFrameElement;
    expect(iframe.getAttribute('src')).toBe('starriver-plugin://demo/ui/widgets/x.html');
    expect((utils.container.querySelector('.plugin-inline-widget') as HTMLElement).style.height).toBe('120px');
    // Unknown plugin (never synced) → degrade to text.
    expect(renderToolNode({ toolName: 'bash', input: '{}', output: 'o', ok: true, meta: { ui: { plugin: 'ghost', resource: 'ui/x.html' } } })).toBeNull();
    // A plugin in the list WITHOUT ui does not count as installed-with-UI.
    fakeStarriver([{ name: 'demo', ui: null }]);
    await syncPluginTabs();
    expect(renderToolNode({ toolName: 'bash', input: '{}', output: 'o', ok: true, meta })).toBeNull();
  });

  it('a plugin-explicit node outranks the generic meta.ui node (priority)', async () => {
    // Order mirrors runtime: sync (which wipes plugin-owned nodes and remounts
    // frames) first, then the frame re-registers its nodes.
    fakeStarriver([demoPlugin()]);
    await syncPluginTabs();
    frameRegistering(demoPlugin(), [{ id: 'explicit', toolName: 'bash', resource: 'ui/widgets/explicit.html' }]);
    const node = renderToolNode({ toolName: 'bash', input: 'x', output: 'y', ok: true, meta: { ui: { plugin: 'demo', resource: 'ui/widgets/generic.html' } } });
    const utils = render(node as any);
    expect((utils.container.querySelector('iframe') as HTMLIFrameElement).getAttribute('src')).toBe('starriver-plugin://demo/ui/widgets/explicit.html');
  });

  it('every syncPluginTabs bumps the generation so kept-alive frames remount (reload code, re-register nodes)', async () => {
    fakeStarriver([demoPlugin()]);
    await syncPluginTabs();
    const utils = render(<PluginTabKeepAlive activeId="plugin:demo:board" debugEnabled={false} />);
    const first = utils.container.querySelector('iframe') as HTMLIFrameElement;
    // Re-render alone keeps the very same frame element (keep-alive).
    utils.rerender(<PluginTabKeepAlive activeId="plugin:demo:board" debugEnabled={false} />);
    expect(utils.container.querySelector('iframe')).toBe(first);
    await syncPluginTabs();
    utils.rerender(<PluginTabKeepAlive activeId="plugin:demo:board" debugEnabled={false} />);
    const second = utils.container.querySelector('iframe') as HTMLIFrameElement;
    expect(second).not.toBe(first);
    expect(second.getAttribute('src')).toBe('starriver-plugin://demo/ui/index.html');
  });
});

describe('WI-263 PluginTabKeepAlive', () => {
  const mounts: Record<string, number> = {};
  function Probe({ id }: { id: string }) {
    useEffect(() => { mounts[id] = (mounts[id] ?? 0) + 1; }, []);
    return <div data-testid={`probe-${id}`}>{id}</div>;
  }
  function registerProbeTab(id: string, probeId: string) {
    registerTab({ id, labelKey: probeId, icon: '', render: () => <Probe id={probeId} /> });
  }

  it('keeps visited plugin tabs mounted when switched away (display:none) and never remounts', () => {
    registerProbeTab('plugin:a:t', 'a');
    registerProbeTab('plugin:b:t', 'b');
    mounts.a = 0; mounts.b = 0;
    const utils = render(<PluginTabKeepAlive activeId="plugin:a:t" debugEnabled={false} />);
    let boxes = utils.container.querySelectorAll('.plugin-keepalive');
    expect(boxes).toHaveLength(1);
    expect(boxes[0].classList.contains('plugin-keepalive-active')).toBe(true);
    expect((boxes[0] as HTMLElement).style.display).toBe('');
    // Switch to B: A stays mounted but hidden; B is the active one.
    utils.rerender(<PluginTabKeepAlive activeId="plugin:b:t" debugEnabled={false} />);
    boxes = utils.container.querySelectorAll('.plugin-keepalive');
    expect(boxes).toHaveLength(2);
    const [a, b] = [boxes[0] as HTMLElement, boxes[1] as HTMLElement];
    expect(a.style.display).toBe('none');
    expect(a.querySelector('[data-testid="probe-a"]')).not.toBeNull();
    expect(b.classList.contains('plugin-keepalive-active')).toBe(true);
    expect(b.querySelector('[data-testid="probe-b"]')).not.toBeNull();
    // Switch to a non-plugin tab: both hidden, both still mounted.
    utils.rerender(<PluginTabKeepAlive activeId={null} debugEnabled={false} />);
    boxes = utils.container.querySelectorAll('.plugin-keepalive');
    expect(boxes).toHaveLength(2);
    expect((boxes[0] as HTMLElement).style.display).toBe('none');
    expect((boxes[1] as HTMLElement).style.display).toBe('none');
    // Back to A: visible again, and nothing was remounted on the way. (The LRU
    // list reorders — A moved to the end — so locate boxes by their probe.)
    utils.rerender(<PluginTabKeepAlive activeId="plugin:a:t" debugEnabled={false} />);
    const boxOf = (probe: string) => Array.from(utils.container.querySelectorAll<HTMLElement>('.plugin-keepalive'))
      .find((el) => el.querySelector(`[data-testid="probe-${probe}"]`)) as HTMLElement;
    expect(boxOf('a').style.display).toBe('');
    expect(boxOf('a').classList.contains('plugin-keepalive-active')).toBe(true);
    expect(boxOf('b').style.display).toBe('none');
    expect(mounts.a).toBe(1);
    expect(mounts.b).toBe(1);
  });

  it('evicts the least-recently-visited tab beyond the cap (real unmount)', () => {
    registerProbeTab('plugin:a:t', 'a');
    registerProbeTab('plugin:b:t', 'b');
    registerProbeTab('plugin:c:t', 'c');
    const utils = render(<PluginTabKeepAlive activeId="plugin:a:t" debugEnabled={false} cap={2} />);
    utils.rerender(<PluginTabKeepAlive activeId="plugin:b:t" debugEnabled={false} cap={2} />);
    expect(utils.container.querySelectorAll('.plugin-keepalive')).toHaveLength(2);
    utils.rerender(<PluginTabKeepAlive activeId="plugin:c:t" debugEnabled={false} cap={2} />);
    expect(utils.container.querySelectorAll('.plugin-keepalive')).toHaveLength(2);
    expect(utils.container.querySelector('[data-testid="probe-a"]')).toBeNull();
    expect(utils.container.querySelector('[data-testid="probe-b"]')).not.toBeNull();
    expect(utils.container.querySelector('[data-testid="probe-c"]')).not.toBeNull();
  });

  it('unregisters (unmounts) a tab removed from the registry and mounts fresh when it returns', () => {
    registerProbeTab('plugin:a:t', 'a');
    mounts.a = 0;
    const utils = render(<PluginTabKeepAlive activeId="plugin:a:t" debugEnabled={false} />);
    expect(utils.container.querySelector('[data-testid="probe-a"]')).not.toBeNull();
    unregisterTab('plugin:a:t');
    utils.rerender(<PluginTabKeepAlive activeId="plugin:a:t" debugEnabled={false} />);
    expect(utils.container.querySelector('.plugin-keepalive')).toBeNull();
    registerProbeTab('plugin:a:t', 'a');
    utils.rerender(<PluginTabKeepAlive activeId="plugin:a:t" debugEnabled={false} />);
    expect(utils.container.querySelector('[data-testid="probe-a"]')).not.toBeNull();
    expect(mounts.a).toBe(2);
  });
});
