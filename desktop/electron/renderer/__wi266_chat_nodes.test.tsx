/// <reference types="vitest/globals" />
// WI-266: live Chat consumes the same conversation-node registry as trajectory
// replay, and re-resolves nodes when the registry changes (plugin install/uninstall).
// Covers: (A) the new version/subscription primitives; (B) renderToolNode hit/miss/
// uninstall; (C) the Chat tool-row contract — a registry hit renders the node and
// suppresses the raw result (header-only ToolRow), a miss keeps ToolRow unchanged,
// and the useSyncExternalStore subscription drives re-render on register/uninstall.
import { afterEach, describe, expect, it } from 'vitest';
import React, { useSyncExternalStore } from 'react';
import { act, cleanup, render } from '@testing-library/react';
import { ToolRow } from './app';
import { I18nProvider } from './i18n';
import {
  conversationNodesVersion,
  registerConversationNode,
  removeConversationNodes,
  renderToolNode,
  subscribeConversationNodes,
} from './contrib/conversationNodes';

const OWNER = 'plugin:wi266-test';

afterEach(() => {
  cleanup();
  removeConversationNodes(OWNER);
  removeConversationNodes('builtin:wi266');
});

/** Mirrors app.tsx `toolNameOf` (module-private there). */
function nameOf(content: string): string {
  const m = content.replace(/^🔧\s*/, '').match(/^([^:\s]+)/);
  return m ? m[1] : '';
}

interface ToolItem {
  tool: string;
  result?: string;
  ok?: boolean | null;
  streaming?: boolean;
  toolName?: string;
  toolInput?: string;
  meta?: unknown;
}

/** Faithful replica of app.tsx renderItem's generic (non-subagent) tool branch. */
function ChatToolRow({ item }: { item: ToolItem }) {
  useSyncExternalStore(subscribeConversationNodes, conversationNodesVersion);
  const node = renderToolNode({
    toolName: item.toolName || nameOf(item.tool),
    input: item.toolInput,
    output: item.result,
    ok: item.ok,
    meta: item.meta,
    sessionId: undefined,
    surface: 'live',
  });
  return (
    <div className="message tool">
      <div className="bubble">
        <ToolRow
          content={item.tool}
          result={node ? undefined : item.result}
          ok={item.ok}
          streaming={item.streaming}
          collapsible
        />
        {node}
      </div>
    </div>
  );
}

const w = (ui: React.ReactElement) => render(<I18nProvider>{ui}</I18nProvider>);
const MARKER = 'RAW_OUTPUT_MARKER_266';

describe('WI-266 A — registry version + subscription', () => {
  it('version bumps on register, dispose and owner removal; listeners fire and unsubscribe', () => {
    const seen: number[] = [];
    const unsub = subscribeConversationNodes(() => seen.push(conversationNodesVersion()));
    const v0 = conversationNodesVersion();
    const handle = registerConversationNode({
      owner: OWNER, id: 'n1', toolName: 'paper_search',
      render: () => <div>node</div>,
    });
    expect(conversationNodesVersion()).toBeGreaterThan(v0);
    handle.dispose();
    const v1 = conversationNodesVersion();
    registerConversationNode({ owner: OWNER, id: 'n2', render: () => <div>w</div> });
    removeConversationNodes(OWNER);
    expect(conversationNodesVersion()).toBeGreaterThan(v1);
    expect(seen.length).toBeGreaterThanOrEqual(3);
    const count = seen.length;
    unsub();
    registerConversationNode({ owner: OWNER, id: 'n3', render: () => <div>x</div> });
    expect(seen.length).toBe(count); // unsubscribed → no further notifications
  });
});

describe('WI-266 B — renderToolNode hit / miss / uninstall', () => {
  it('exact toolName hits; unknown tool misses; removal restores the miss', () => {
    expect(renderToolNode({ toolName: 'paper_search', output: 'x' })).toBeNull();
    registerConversationNode({
      owner: OWNER, id: 'paper', toolName: 'paper_search',
      render: (ctx) => <div data-testid="node">{ctx.output}</div>,
    });
    const hit = renderToolNode({ toolName: 'paper_search', output: 'hits' });
    expect(hit).not.toBeNull();
    expect(renderToolNode({ toolName: 'other_tool', output: 'x' })).toBeNull();
    removeConversationNodes(OWNER);
    expect(renderToolNode({ toolName: 'paper_search', output: 'x' })).toBeNull();
  });

  it('wildcard node reads meta.ui; exact beats wildcard', () => {
    registerConversationNode({
      owner: OWNER, id: 'wild', priority: 90,
      render: (ctx) => {
        const ui = (ctx.meta as { ui?: { plugin?: string } } | undefined)?.ui;
        return ui ? <div data-testid="wild">{ui.plugin}</div> : null;
      },
    });
    const meta = { ui: { plugin: 'starpaper', resource: 'ui/w.html' } };
    expect(renderToolNode({ toolName: 'anything', meta })).not.toBeNull();
    expect(renderToolNode({ toolName: 'anything', meta: { noUi: 1 } })).toBeNull();
    registerConversationNode({
      owner: OWNER, id: 'exact', toolName: 'anything', priority: 10,
      render: () => <div data-testid="exact">E</div>,
    });
    const node = renderToolNode({ toolName: 'anything', meta }) as React.ReactElement;
    expect((node.props as { 'data-testid'?: string })['data-testid']).toBe('exact');
  });
});

describe('WI-266 C — Chat tool row consumes the registry live', () => {
  it('miss → ToolRow shows the raw result, no node', () => {
    const { container } = w(<ChatToolRow item={{ tool: '🔧 paper_search: {"q":"x"}', result: MARKER, ok: true }} />);
    expect(container.textContent).toContain(MARKER);
    expect(container.querySelector('[data-testid="node"]')).toBeNull();
  });

  it('register → subscription re-renders: node appears, raw result suppressed; uninstall → back', () => {
    const { container } = w(<ChatToolRow item={{ tool: '🔧 paper_search: {"q":"x"}', toolName: 'paper_search', result: MARKER, ok: true }} />);
    expect(container.textContent).toContain(MARKER);
    // Installing a plugin registers its node — the live row must re-resolve.
    let handle!: { dispose: () => void };
    act(() => {
      handle = registerConversationNode({
        owner: OWNER, id: 'paper', toolName: 'paper_search',
        render: () => <div data-testid="node">WIDGET</div>,
      });
    });
    expect(container.querySelector('[data-testid="node"]')).not.toBeNull();
    expect(container.textContent).toContain('WIDGET');
    expect(container.textContent).not.toContain(MARKER); // header-only ToolRow on hit
    // Uninstalling removes the node — the row falls back to the raw result.
    act(() => { handle.dispose(); });
    expect(container.querySelector('[data-testid="node"]')).toBeNull();
    expect(container.textContent).toContain(MARKER);
  });

  it('meta.ui wildcard widget renders live and suppresses the raw result', () => {
    registerConversationNode({
      owner: 'builtin:wi266', id: 'meta-ui', priority: 90,
      render: (ctx) => {
        const ui = (ctx.meta as { ui?: { plugin?: string } } | undefined)?.ui;
        return ui ? <div data-testid="node">{ui.plugin}</div> : null;
      },
    });
    const meta = { ui: { plugin: 'starpaper', resource: 'ui/w.html' } };
    const { container } = w(<ChatToolRow item={{ tool: '🔧 mcp_x_search: {}', toolName: 'mcp_x_search', result: MARKER, ok: true, meta }} />);
    expect(container.querySelector('[data-testid="node"]')?.textContent).toBe('starpaper');
    expect(container.textContent).not.toContain(MARKER);
  });

  it('built-in todo card is suppressed live (global widget owns it) but renders in replay', () => {
    const output = '## TODO\n- [x] setup\n- [ ] rules';
    // The real built-in node (registered on app import) skips the live surface.
    expect(renderToolNode({ toolName: 'todo_write', output, surface: 'live' })).toBeNull();
    expect(renderToolNode({ toolName: 'todo_write', output, surface: 'replay' })).not.toBeNull();
    // Live Chat row for todo_write therefore keeps the default ToolRow (no duplicate card).
    const { container } = w(<ChatToolRow item={{ tool: '🔧 todo_write', toolName: 'todo_write', result: output, ok: true }} />);
    expect(container.querySelector('.todo-card')).toBeNull();
  });

  it('client feedback row (no 🔧, no meta) is unchanged — no node, result shown', () => {
    const { container } = w(<ChatToolRow item={{ tool: 'provider switched', result: MARKER, ok: true }} />);
    expect(container.querySelector('[data-testid="node"]')).toBeNull();
    expect(container.textContent).toContain(MARKER);
  });
});
