/// <reference types="vitest/globals" />
// WI-265: presentation meta survives the trajectory's tool_use+tool_result merge,
// so replay renders `meta.ui` widgets exactly like the live path. The grouping is
// a pure export (groupTrajTurns); the meta shape contract is WI-263's metaUiWidgetSpec.
import { describe, it, expect } from 'vitest';
import { groupTrajTurns, type TraceEntry } from './app';
import { metaUiWidgetSpec } from './contrib/pluginHost';

const UI_META = { ui: { plugin: 'starpaper', resource: 'ui/widgets/paper.html', title: 'Paper' } };

function entry(kind: TraceEntry['kind'], extra: Partial<TraceEntry> = {}): TraceEntry {
  return { kind, text: '', ...extra } as TraceEntry;
}

describe('groupTrajTurns — WI-265 meta carry', () => {
  it('merged tool row carries the result entry meta (and output/ok), one row only', () => {
    const turns = groupTrajTurns([
      entry('user', { text: 'go' }),
      entry('tool_use', { toolName: 'paper_search', toolInput: '{"q":"x"}' }),
      entry('tool_result', { toolOutput: 'hits', toolOk: true, meta: UI_META }),
    ]);
    expect(turns).toHaveLength(1);
    const rows = turns[0].rows;
    expect(rows).toHaveLength(2); // user + merged tool
    const tool = rows[1];
    expect(tool.kind).toBe('tool');
    expect(tool.merged).toBe(true);
    expect(tool.toolName).toBe('paper_search');
    expect(tool.toolOutput).toBe('hits');
    expect(tool.toolOk).toBe(true);
    expect(tool.meta).toEqual(UI_META);
    // The carried meta satisfies the WI-263 widget contract → the wildcard node hits.
    expect(metaUiWidgetSpec(tool.meta)).toMatchObject({ plugin: 'starpaper', resource: 'ui/widgets/paper.html' });
  });

  it('result meta wins over a stray tool_use meta; unmerged rows keep their own', () => {
    const turns = groupTrajTurns([
      entry('tool_use', { toolName: 'a', meta: { ui: { plugin: 'old', resource: 'ui/old.html' } } }),
      entry('tool_result', { toolOk: true, meta: UI_META }),
      entry('tool_use', { toolName: 'b', meta: { keep: 1 } }),
    ]);
    const rows = turns[0].rows;
    expect(rows[0].meta).toEqual(UI_META);
    expect(rows[1].merged).toBeFalsy();
    expect(rows[1].meta).toEqual({ keep: 1 });
  });

  it('old entries without meta stay undefined (byte-identical replay behaviour)', () => {
    const turns = groupTrajTurns([
      entry('tool_use', { toolName: 'a' }),
      entry('tool_result', { toolOutput: 'out', toolOk: false }),
    ]);
    expect(turns[0].rows[0].meta).toBeUndefined();
    expect(turns[0].rows[0].toolOk).toBe(false);
  });

  it('standalone tool_result and preamble grouping are unchanged', () => {
    const turns = groupTrajTurns([
      entry('system', { text: 'preface' }),
      entry('tool_result', { toolOutput: 'orphan', toolOk: true, meta: UI_META }),
      entry('user', { text: 'hi' }),
    ]);
    expect(turns[0].key).toBe('preamble');
    expect(turns[0].hasUser).toBe(false);
    expect(turns[0].rows[1].meta).toEqual(UI_META);
    expect(turns[1].hasUser).toBe(true);
  });
});
