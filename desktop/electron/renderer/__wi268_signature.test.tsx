/// <reference types="vitest/globals" />
// WI-268: plugin signature assurance in the Plugins tab — the installed-list
// badge, the two-phase install confirm (dryRun preview surfaces the signature
// status before committing), and the trusted-key management UI.
import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, fireEvent } from '@testing-library/react';
import { PluginsTab } from './app';
import { I18nProvider } from './i18n';

const PLACEHOLDER = 'Install from local dir or git URL';

function entry(name: string, signatureStatus: string) {
  return { name, description: 'd', version: '0.1', skills: ['s'], source_url: '/x', installed_at: '0', signatureStatus };
}

function mockBridge(overrides: Record<string, any> = {}) {
  (window as any).starriver = {
    listPlugins: vi.fn().mockResolvedValue([]),
    marketList: vi.fn().mockResolvedValue([]),
    installPlugin: vi.fn().mockResolvedValue({ name: 'demo' }),
    uninstallPlugin: vi.fn().mockResolvedValue([]),
    selectDirectory: vi.fn().mockResolvedValue(null),
    getSettings: vi.fn().mockResolvedValue({}),
    updateSettings: vi.fn().mockResolvedValue({}),
    pluginTrustList: vi.fn().mockResolvedValue([]),
    pluginTrustAdd: vi.fn().mockResolvedValue([]),
    pluginTrustRemove: vi.fn().mockResolvedValue([]),
    ...overrides,
  };
  return (window as any).starriver;
}

afterEach(() => {
  delete (window as any).starriver;
  vi.restoreAllMocks();
});

describe('WI-268 signature badge', () => {
  it('badges each installed plugin by signature status', async () => {
    mockBridge({
      listPlugins: vi.fn().mockResolvedValue([
        entry('a', 'unsigned'),
        entry('b', 'signed-trusted'),
        entry('c', 'signed-untrusted'),
      ]),
    });
    const { findByText } = render(<I18nProvider><PluginsTab /></I18nProvider>);
    expect(await findByText('Unsigned')).toBeTruthy();
    expect(await findByText('Signed · trusted')).toBeTruthy();
    expect(await findByText('Signed · untrusted key')).toBeTruthy();
  });
});

describe('WI-268 two-phase install confirm', () => {
  it('previews with dryRun then applies when confirmed', async () => {
    const installPlugin = vi.fn()
      .mockResolvedValueOnce({ name: 'demo', signatureStatus: 'signed-untrusted' })
      .mockResolvedValueOnce({ name: 'demo' });
    mockBridge({ installPlugin });
    vi.spyOn(window, 'confirm').mockReturnValue(true);
    const { getByPlaceholderText, getByText } = render(<I18nProvider><PluginsTab /></I18nProvider>);
    fireEvent.change(getByPlaceholderText(PLACEHOLDER), { target: { value: '/tmp/demo' } });
    fireEvent.click(getByText('Install'));
    await vi.waitFor(() => expect(installPlugin).toHaveBeenCalledTimes(2));
    expect(installPlugin).toHaveBeenNthCalledWith(1, '/tmp/demo', true);
    expect(installPlugin).toHaveBeenNthCalledWith(2, '/tmp/demo');
    // The confirm dialog surfaced the previewed signature status.
    expect((window.confirm as any).mock.calls[0][0]).toContain('Signed · untrusted key');
  });

  it('does not apply when the confirm is cancelled', async () => {
    const installPlugin = vi.fn().mockResolvedValueOnce({ name: 'demo', signatureStatus: 'unsigned' });
    mockBridge({ installPlugin });
    vi.spyOn(window, 'confirm').mockReturnValue(false);
    const { getByPlaceholderText, getByText } = render(<I18nProvider><PluginsTab /></I18nProvider>);
    fireEvent.change(getByPlaceholderText(PLACEHOLDER), { target: { value: '/tmp/demo' } });
    fireEvent.click(getByText('Install'));
    await vi.waitFor(() => expect(installPlugin).toHaveBeenCalledTimes(1));
    expect(installPlugin).toHaveBeenCalledWith('/tmp/demo', true);
  });
});

describe('WI-268 trusted-key management', () => {
  it('imports a public key with a label', async () => {
    const pluginTrustAdd = vi.fn().mockResolvedValue([{ publicKey: 'abc', label: 'dev' }]);
    mockBridge({ pluginTrustAdd });
    const { getByPlaceholderText, getByText } = render(<I18nProvider><PluginsTab /></I18nProvider>);
    fireEvent.change(getByPlaceholderText('Public key (base64)'), { target: { value: 'abc' } });
    fireEvent.change(getByPlaceholderText('Label (optional)'), { target: { value: 'dev' } });
    fireEvent.click(getByText('Import'));
    await vi.waitFor(() => expect(pluginTrustAdd).toHaveBeenCalledWith('abc', 'dev'));
  });

  it('removes a trusted key', async () => {
    const pluginTrustRemove = vi.fn().mockResolvedValue([]);
    mockBridge({
      pluginTrustList: vi.fn().mockResolvedValue([{ publicKey: 'k1', label: 'dev' }]),
      pluginTrustRemove,
    });
    const { findByText, getByText } = render(<I18nProvider><PluginsTab /></I18nProvider>);
    await findByText(/dev — k1/);
    fireEvent.click(getByText('Remove'));
    await vi.waitFor(() => expect(pluginTrustRemove).toHaveBeenCalledWith('k1'));
  });
});
