/// <reference types="vitest/globals" />
// WI-269: marketplace TTL background refresh + installed-plugin "update available"
// badge/button feeding the shared two-phase update flow.
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, fireEvent, screen } from '@testing-library/react';
import { PluginMarketplaceSection } from './app';
import { I18nProvider } from './i18n';

vi.mock('./contrib/pluginHost', () => ({ syncPluginTabs: vi.fn(async () => {}) }));

const nowSec = () => String(Math.floor(Date.now() / 1000));

function market(overrides: Record<string, any> = {}) {
  return {
    name: 'starplugins', sourceUrl: 'https://github.com/you/starplugins.git', resolvedSha: 'feedface123456',
    addedAt: '1', lastRefreshAt: nowSec(), description: 'first-party', pluginCount: 1,
    plugins: [
      { name: 'starpaper', description: 'Papers', source: './starpaper', version: '0.1.0', sourceKind: 'subdir', installed: true, installedSha: 'abcdef123456', updateAvailable: true },
    ],
    ...overrides,
  };
}

function bridge(overrides: Record<string, any> = {}) {
  (window as any).starriver = {
    marketplaceList: vi.fn(async () => [market()]),
    marketplaceRefresh: vi.fn(async () => market()),
    marketplaceAdd: vi.fn(async () => market()),
    marketplaceRemove: vi.fn(async () => []),
    marketplaceInstall: vi.fn(async () => ({ name: 'starpaper' })),
    updatePlugin: vi.fn(async () => ({ plugin: { name: 'starpaper' } })),
    getSettings: vi.fn(async () => ({ plugins: { marketplace_ttl_hours: 0 } })),
    updateSettings: vi.fn(async () => ({})),
    ...overrides,
  };
  return (window as any).starriver;
}

beforeEach(() => { vi.spyOn(window, 'confirm').mockReturnValue(true); vi.spyOn(window, 'alert').mockReturnValue(undefined); });
afterEach(() => { delete (window as any).starriver; vi.restoreAllMocks(); });

describe('WI-269 update-available badge + button', () => {
  it('badges an installed plugin behind the index and offers Update', async () => {
    bridge();
    render(<I18nProvider><PluginMarketplaceSection /></I18nProvider>);
    expect(await screen.findByTestId('marketplace-update-badge-starpaper')).toBeTruthy();
    expect(screen.getByTestId('marketplace-update-starpaper')).toBeTruthy();
  });

  it('runs the two-phase update (preview → confirm → apply) on Update', async () => {
    const updatePlugin = vi.fn()
      .mockResolvedValueOnce({ plugin: { name: 'starpaper', signatureStatus: 'unsigned' }, oldSha: 'aaa1111222', newSha: 'bbb3333444', changes: [{ path: 'skill/SKILL.md', kind: 'modified' }] })
      .mockResolvedValueOnce({ plugin: { name: 'starpaper' } });
    bridge({ updatePlugin });
    render(<I18nProvider><PluginMarketplaceSection /></I18nProvider>);
    fireEvent.click(await screen.findByTestId('marketplace-update-starpaper'));
    await vi.waitFor(() => expect(updatePlugin).toHaveBeenCalledTimes(2));
    expect(updatePlugin).toHaveBeenNthCalledWith(1, 'starpaper', true);
    expect(updatePlugin).toHaveBeenNthCalledWith(2, 'starpaper', false);
    expect(String((window.confirm as any).mock.calls[0][0])).toContain('starpaper');
  });

  it('does not badge an up-to-date installed plugin', async () => {
    bridge({ marketplaceList: vi.fn(async () => [market({ plugins: [{ name: 'starpaper', source: './starpaper', sourceKind: 'subdir', installed: true, installedSha: 'feedface123456', updateAvailable: false }] })]) });
    render(<I18nProvider><PluginMarketplaceSection /></I18nProvider>);
    await screen.findByTestId('marketplace-installed-starpaper');
    expect(screen.queryByTestId('marketplace-update-badge-starpaper')).toBeNull();
    expect(screen.queryByTestId('marketplace-update-starpaper')).toBeNull();
  });
});

describe('WI-269 TTL background refresh', () => {
  it('refreshes a stale marketplace when TTL > 0', async () => {
    const marketplaceRefresh = vi.fn(async () => market());
    bridge({
      marketplaceList: vi.fn(async () => [market({ lastRefreshAt: '1' })]),
      marketplaceRefresh,
      getSettings: vi.fn(async () => ({ plugins: { marketplace_ttl_hours: 24 } })),
    });
    render(<I18nProvider><PluginMarketplaceSection /></I18nProvider>);
    await vi.waitFor(() => expect(marketplaceRefresh).toHaveBeenCalledWith('starplugins'));
  });

  it('does not refresh when TTL is 0 (off)', async () => {
    const marketplaceRefresh = vi.fn(async () => market());
    bridge({
      marketplaceList: vi.fn(async () => [market({ lastRefreshAt: '1' })]),
      marketplaceRefresh,
      getSettings: vi.fn(async () => ({ plugins: { marketplace_ttl_hours: 0 } })),
    });
    render(<I18nProvider><PluginMarketplaceSection /></I18nProvider>);
    await screen.findByTestId('marketplace-card-starplugins');
    await new Promise((r) => setTimeout(r, 30));
    expect(marketplaceRefresh).not.toHaveBeenCalled();
  });

  it('does not refresh a fresh marketplace within TTL', async () => {
    const marketplaceRefresh = vi.fn(async () => market());
    bridge({
      marketplaceList: vi.fn(async () => [market({ lastRefreshAt: nowSec() })]),
      marketplaceRefresh,
      getSettings: vi.fn(async () => ({ plugins: { marketplace_ttl_hours: 24 } })),
    });
    render(<I18nProvider><PluginMarketplaceSection /></I18nProvider>);
    await screen.findByTestId('marketplace-card-starplugins');
    await new Promise((r) => setTimeout(r, 30));
    expect(marketplaceRefresh).not.toHaveBeenCalled();
  });

  it('swallows an offline refresh failure (keeps old cache, no error)', async () => {
    bridge({
      marketplaceList: vi.fn(async () => [market({ lastRefreshAt: '1' })]),
      marketplaceRefresh: vi.fn(async () => { throw new Error('offline'); }),
      getSettings: vi.fn(async () => ({ plugins: { marketplace_ttl_hours: 24 } })),
    });
    render(<I18nProvider><PluginMarketplaceSection /></I18nProvider>);
    await screen.findByTestId('marketplace-card-starplugins');
    await new Promise((r) => setTimeout(r, 30));
    expect(screen.queryByTestId('marketplace-error')).toBeNull();
  });
});
