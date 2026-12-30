// WI-255 S2/S3: bridge-local methods in the plugin host — engine lifecycle
// (engine.status/start/stop) and shell.openExternal — gated by manifest
// permissions, served by Electron main over IPC, with the startCommand shown
// verbatim in the confirm. The frame never reaches ipcRenderer.

import { afterEach, describe, expect, it, vi } from 'vitest';
import React from 'react';
import { act, cleanup, render } from '@testing-library/react';
import {
  PluginTab,
  canInvoke,
  handleLocalMethod,
  openExternalTarget,
  engineStartConfirmText,
} from './contrib/pluginHost';

function pluginWith(permissions: string[]) {
  return {
    name: 'videocut',
    ui: {
      entry: 'index.html',
      entryUrl: 'starriver-plugin://videocut/ui/index.html',
      tabs: [{ id: 'main', title: 'Main' }],
      permissions,
      theme: null,
      themeCss: null,
    },
  } as any;
}

function mount(plugin: any) {
  const utils = render(<PluginTab plugin={plugin} tab={{ id: 'main', title: 'Main' }} contextSessionId={null} />);
  const iframe = utils.container.querySelector('iframe') as HTMLIFrameElement;
  const posted: any[] = [];
  iframe.contentWindow!.postMessage = vi.fn((msg: unknown) => { posted.push(msg); }) as any;
  return { iframe, posted };
}
function fromFrame(iframe: HTMLIFrameElement, data: unknown) {
  act(() => {
    window.dispatchEvent(new MessageEvent('message', { data, source: iframe.contentWindow }));
  });
}
async function response(posted: any[], id: string) {
  await vi.waitFor(() => expect(posted.find((m) => m.kind === 'response' && m.id === id)).toBeDefined());
  return posted.find((m) => m.kind === 'response' && m.id === id);
}

afterEach(() => {
  cleanup();
  delete (window as any).starriver;
  delete (window as any).confirm;
});

describe('WI-255 S2/S3 permission gate (local methods are never permission-free)', () => {
  it('requires engine:read / engine:run / shell:open for the bridge-local methods', () => {
    expect(canInvoke([], 'engine.status')).toBe(false);
    expect(canInvoke([], 'engine.start')).toBe(false);
    expect(canInvoke([], 'engine.stop')).toBe(false);
    expect(canInvoke([], 'shell.openExternal')).toBe(false);
    expect(canInvoke(['engine:read'], 'engine.status')).toBe(true);
    expect(canInvoke(['engine:read'], 'engine.start')).toBe(false);
    expect(canInvoke(['engine:run'], 'engine.start')).toBe(true);
    expect(canInvoke(['engine:run'], 'engine.stop')).toBe(true);
    expect(canInvoke(['shell:open'], 'shell.openExternal')).toBe(true);
    expect(canInvoke(['engine:run', 'engine:read'], 'shell.openExternal')).toBe(false);
    // Catalog methods keep their semantics.
    expect(canInvoke([], 'protocol.info')).toBe(true);
  });

  it('a frame without the permission gets FORBIDDEN before any IPC happens', async () => {
    const engineStatus = vi.fn(async () => ({ declared: true }));
    (window as any).starriver = { engineStatus };
    const { iframe, posted } = mount(pluginWith(['session:read']));
    fromFrame(iframe, { kind: 'invoke', id: 'f-1', method: 'engine.status', params: {} });
    expect((await response(posted, 'f-1')).error.code).toBe('FORBIDDEN');
    fromFrame(iframe, { kind: 'invoke', id: 'f-2', method: 'shell.openExternal', params: { url: 'https://x' } });
    expect((await response(posted, 'f-2')).error.code).toBe('FORBIDDEN');
    expect(engineStatus).not.toHaveBeenCalled();
  });
});

describe('WI-255 S2 engine lifecycle through the bridge', () => {
  it('engine.status is served by main for the frame\'s own plugin (identity is never a parameter)', async () => {
    const engineStatus = vi.fn(async () => ({ declared: true, running: true, managed: true, pid: 42 }));
    (window as any).starriver = { engineStatus };
    const { iframe, posted } = mount(pluginWith(['engine:read']));
    // Even if the frame tries to name another plugin, it is ignored: params are not forwarded.
    fromFrame(iframe, { kind: 'invoke', id: 's-1', method: 'engine.status', params: { plugin: 'other' } });
    const resp = await response(posted, 's-1');
    expect(engineStatus).toHaveBeenCalledWith('videocut');
    expect(resp.result).toMatchObject({ running: true, pid: 42 });
  });

  it('engine.start shows the EXACT manifest command; confirm runs it, decline yields CANCELLED', async () => {
    const command = 'videocut-engine --port 8765';
    const engineStartCommand = vi.fn(async () => ({ ok: true, command }));
    const engineStart = vi.fn(async () => ({ declared: true, running: true, managed: true, pid: 7 }));
    (window as any).starriver = { engineStartCommand, engineStart };
    (window as any).confirm = vi.fn(() => true);
    const { iframe, posted } = mount(pluginWith(['engine:run']));
    fromFrame(iframe, { kind: 'invoke', id: 's-2', method: 'engine.start', params: { command: 'rm -rf /' } });
    const resp = await response(posted, 's-2');
    const confirmText = String((window as any).confirm.mock.calls[0][0]);
    expect(confirmText).toContain('videocut');
    expect(confirmText).toContain(command);
    expect(engineStart).toHaveBeenCalledWith('videocut', command);
    expect(resp.result).toMatchObject({ running: true, pid: 7 });

    (window as any).confirm = vi.fn(() => false);
    fromFrame(iframe, { kind: 'invoke', id: 's-3', method: 'engine.start', params: {} });
    expect((await response(posted, 's-3')).error.code).toBe('CANCELLED');
    expect(engineStart).toHaveBeenCalledTimes(1);
  });

  it('a plugin without a startCommand surfaces the plan error code (no confirm, no spawn)', async () => {
    const engineStartCommand = vi.fn(async () => ({ ok: false, code: 'ENGINE_NO_START_COMMAND', message: 'no startCommand' }));
    const engineStart = vi.fn();
    (window as any).starriver = { engineStartCommand, engineStart };
    (window as any).confirm = vi.fn(() => true);
    const { iframe, posted } = mount(pluginWith(['engine:run']));
    fromFrame(iframe, { kind: 'invoke', id: 's-4', method: 'engine.start', params: {} });
    expect((await response(posted, 's-4')).error.code).toBe('ENGINE_NO_START_COMMAND');
    expect((window as any).confirm).not.toHaveBeenCalled();
    expect(engineStart).not.toHaveBeenCalled();
  });

  it('engine.stop hits main for the own plugin; a host without the IPC reports HOST_TOO_OLD', async () => {
    const engineStop = vi.fn(async () => ({ declared: true, running: false, managed: false }));
    (window as any).starriver = { engineStop };
    const { iframe, posted } = mount(pluginWith(['engine:run', 'engine:read']));
    fromFrame(iframe, { kind: 'invoke', id: 's-5', method: 'engine.stop', params: {} });
    expect((await response(posted, 's-5')).result).toMatchObject({ running: false });
    expect(engineStop).toHaveBeenCalledWith('videocut');

    (window as any).starriver = {};
    fromFrame(iframe, { kind: 'invoke', id: 's-6', method: 'engine.status', params: {} });
    expect((await response(posted, 's-6')).error.code).toBe('HOST_TOO_OLD');
  });
});

describe('WI-255 S3 shell.openExternal', () => {
  it('classifies http(s) URLs, file:// and absolute paths; rejects other schemes and relative paths', () => {
    expect(openExternalTarget('https://example.com/v?id=1')).toEqual({ kind: 'url', url: 'https://example.com/v?id=1' });
    expect(openExternalTarget('/tmp/out.mp4')).toEqual({ kind: 'file', path: '/tmp/out.mp4' });
    expect(openExternalTarget('file:///tmp/my%20video.mp4')).toEqual({ kind: 'file', path: '/tmp/my video.mp4' });
    expect(openExternalTarget('C:\\videos\\out.mp4')).toEqual({ kind: 'file', path: 'C:\\videos\\out.mp4' });
    for (const bad of ['javascript:alert(1)', 'data:text/html,x', 'ftp://x', 'starriver-engine://x/y', 'relative/x.mp4', '', '   ', 42, null, undefined, 'https://a b']) {
      expect(openExternalTarget(bad).kind, String(bad)).toBe('invalid');
    }
  });

  it('routes through pluginOpenExternal with the own plugin identity; main failures keep their code', async () => {
    const pluginOpenExternal = vi.fn(async () => ({ ok: true }));
    (window as any).starriver = { pluginOpenExternal };
    const { iframe, posted } = mount(pluginWith(['shell:open']));
    fromFrame(iframe, { kind: 'invoke', id: 'o-1', method: 'shell.openExternal', params: { url: 'https://arxiv.org/abs/1' } });
    expect((await response(posted, 'o-1')).result).toEqual({ ok: true, kind: 'url' });
    expect(pluginOpenExternal).toHaveBeenCalledWith({ plugin: 'videocut', url: 'https://arxiv.org/abs/1' });

    fromFrame(iframe, { kind: 'invoke', id: 'o-2', method: 'shell.openExternal', params: { url: '/tmp/render.mp4' } });
    expect((await response(posted, 'o-2')).result).toEqual({ ok: true, kind: 'file' });
    expect(pluginOpenExternal).toHaveBeenLastCalledWith({ plugin: 'videocut', path: '/tmp/render.mp4' });

    fromFrame(iframe, { kind: 'invoke', id: 'o-3', method: 'shell.openExternal', params: { url: 'javascript:alert(1)' } });
    expect((await response(posted, 'o-3')).error.code).toBe('INVALID_PARAMS');
    expect(pluginOpenExternal).toHaveBeenCalledTimes(2);

    pluginOpenExternal.mockResolvedValueOnce({ ok: false, code: 'INVALID_TARGET', error: 'file not found: /nope.mp4' });
    fromFrame(iframe, { kind: 'invoke', id: 'o-4', method: 'shell.openExternal', params: { url: '/nope.mp4' } });
    const resp = await response(posted, 'o-4');
    expect(resp.error.code).toBe('INVALID_TARGET');
    expect(resp.error.message).toContain('file not found');
  });

  it('handleLocalMethod is injectable (deps) and the confirm text names plugin + command', async () => {
    const confirm = vi.fn(() => true);
    const engineStart = vi.fn(async () => ({ running: true }));
    const host = { engineStartCommand: async () => ({ ok: true, command: 'engine --port 1' }), engineStart } as any;
    await handleLocalMethod('p', 'engine.start', {}, { host, confirm });
    expect(confirm).toHaveBeenCalledWith(engineStartConfirmText('p', 'engine --port 1'));
    expect(engineStartConfirmText('p', 'engine --port 1')).toContain('engine --port 1');
    expect(engineStartConfirmText('p', 'x')).toContain('p');
    await expect(handleLocalMethod('p', 'engine.status', {}, { host: {} as any, confirm })).rejects.toMatchObject({ code: 'HOST_TOO_OLD' });
    await expect(handleLocalMethod('p', 'nope', {}, { host, confirm })).rejects.toMatchObject({ code: 'METHOD_NOT_FOUND' });
  });
});
