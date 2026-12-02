/// <reference types="vitest/globals" />
// WI-267: plugin tab keep-alive cap setting. Covers the normalize/clamp helper,
// the cap=0 "off" clamp (the `.slice(-0)` whole-array trap), the live store
// subscription driving the container, and the settings control (save / invalid /
// blank-reset) persisting through the settings channel.
import { afterEach, describe, expect, it, vi } from 'vitest';
import React from 'react';
import { act, cleanup, fireEvent, render, waitFor } from '@testing-library/react';
import { PluginKeepAliveSetting } from './app';
import { I18nProvider } from './i18n';
import {
  PLUGIN_KEEPALIVE_CAP,
  PluginTabKeepAlive,
  getKeepAliveCap,
  normalizeKeepAliveCap,
  setKeepAliveCap,
} from './contrib/pluginHost';
import { registerTab, unregisterTab } from './contrib/registry';

const TABS = ['plugin:a:t', 'plugin:b:t', 'plugin:c:t', 'plugin:d:t'];

function Probe({ id }: { id: string }) {
  return <div data-testid={`probe-${id}`}>{id}</div>;
}
function registerProbe(id: string, probe: string) {
  registerTab({ id, labelKey: probe, icon: '', render: () => <Probe id={probe} /> });
}
function fakeSettings(cap: unknown, onUpdate?: (patch: any) => void) {
  (window as any).starriver = {
    getSettings: vi.fn(async () => ({ plugins: { keep_alive_cap: cap } })),
    updateSettings: vi.fn(async (patch: any) => { onUpdate?.(patch); return patch; }),
  };
}

afterEach(() => {
  cleanup();
  for (const id of TABS) unregisterTab(id);
  setKeepAliveCap(PLUGIN_KEEPALIVE_CAP);
  delete (window as any).starriver;
});

describe('WI-267 normalizeKeepAliveCap', () => {
  it('unset → default 3; numbers clamp to integer 0..10; non-finite → default', () => {
    expect(normalizeKeepAliveCap(null)).toBe(3);
    expect(normalizeKeepAliveCap(undefined)).toBe(3);
    expect(normalizeKeepAliveCap('5')).toBe(5);
    expect(normalizeKeepAliveCap(5.7)).toBe(6);
    expect(normalizeKeepAliveCap(-2)).toBe(0);
    expect(normalizeKeepAliveCap(99)).toBe(10);
    expect(normalizeKeepAliveCap('nope')).toBe(3);
  });
});

describe('WI-267 cap=0 keeps only the active tab (slice(-0) trap guarded)', () => {
  it('explicit cap={0} unmounts the previous tab on every switch', () => {
    registerProbe('plugin:a:t', 'a');
    registerProbe('plugin:b:t', 'b');
    const utils = render(<PluginTabKeepAlive activeId="plugin:a:t" debugEnabled={false} cap={0} />);
    expect(utils.container.querySelectorAll('.plugin-keepalive')).toHaveLength(1);
    utils.rerender(<PluginTabKeepAlive activeId="plugin:b:t" debugEnabled={false} cap={0} />);
    expect(utils.container.querySelectorAll('.plugin-keepalive')).toHaveLength(1);
    expect(utils.container.querySelector('[data-testid="probe-a"]')).toBeNull();
    expect(utils.container.querySelector('[data-testid="probe-b"]')).not.toBeNull();
  });
});

describe('WI-267 live store drives the container', () => {
  it('loads the persisted cap, evicts beyond it, and re-resolves when the store changes', async () => {
    registerProbe('plugin:a:t', 'a');
    registerProbe('plugin:b:t', 'b');
    registerProbe('plugin:c:t', 'c');
    registerProbe('plugin:d:t', 'd');
    fakeSettings(2);
    const utils = render(<PluginTabKeepAlive activeId="plugin:a:t" debugEnabled={false} />);
    await waitFor(() => expect(getKeepAliveCap()).toBe(2));
    utils.rerender(<PluginTabKeepAlive activeId="plugin:b:t" debugEnabled={false} />);
    utils.rerender(<PluginTabKeepAlive activeId="plugin:c:t" debugEnabled={false} />);
    expect(utils.container.querySelectorAll('.plugin-keepalive')).toHaveLength(2);
    expect(utils.container.querySelector('[data-testid="probe-a"]')).toBeNull();
    // A save writes the store (here simulated directly) → subscription re-resolves.
    act(() => { setKeepAliveCap(0); });
    utils.rerender(<PluginTabKeepAlive activeId="plugin:d:t" debugEnabled={false} />);
    expect(utils.container.querySelectorAll('.plugin-keepalive')).toHaveLength(1);
    expect(utils.container.querySelector('[data-testid="probe-d"]')).not.toBeNull();
  });
});

describe('WI-267 PluginKeepAliveSetting control', () => {
  const input = (c: HTMLElement) => c.querySelector('[data-testid="keepalive-cap-input"]') as HTMLInputElement;
  const saveBtn = (c: HTMLElement) => Array.from(c.querySelectorAll('button')).find((b) => /Save|保存/.test(b.textContent || '')) as HTMLButtonElement;

  it('loads the persisted value and saves a valid cap through the settings channel + store', async () => {
    const patches: any[] = [];
    fakeSettings(5, (p) => patches.push(p));
    const { container } = render(<I18nProvider><PluginKeepAliveSetting /></I18nProvider>);
    await waitFor(() => expect(input(container).value).toBe('5'));
    fireEvent.change(input(container), { target: { value: '7' } });
    await act(async () => { fireEvent.click(saveBtn(container)); });
    expect(patches).toEqual([{ plugins: { keep_alive_cap: 7 } }]);
    expect(getKeepAliveCap()).toBe(7);
  });

  it('blocks out-of-range / non-integer input (no patch, store unchanged)', async () => {
    const patches: any[] = [];
    fakeSettings(3, (p) => patches.push(p));
    const { container } = render(<I18nProvider><PluginKeepAliveSetting /></I18nProvider>);
    await waitFor(() => expect(input(container).value).toBe('3'));
    for (const bad of ['11', '-1', '2.5', 'abc']) {
      fireEvent.change(input(container), { target: { value: bad } });
      await act(async () => { fireEvent.click(saveBtn(container)); });
    }
    expect(patches).toEqual([]);
    expect(getKeepAliveCap()).toBe(3);
  });

  it('blank clears the override back to the default (3)', async () => {
    const patches: any[] = [];
    fakeSettings(8, (p) => patches.push(p));
    setKeepAliveCap(8);
    const { container } = render(<I18nProvider><PluginKeepAliveSetting /></I18nProvider>);
    await waitFor(() => expect(input(container).value).toBe('8'));
    fireEvent.change(input(container), { target: { value: '' } });
    await act(async () => { fireEvent.click(saveBtn(container)); });
    expect(patches).toEqual([{ plugins: { keep_alive_cap: null } }]);
    expect(getKeepAliveCap()).toBe(3);
  });
});
