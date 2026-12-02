// WI-255 S3: classify a `shell.openExternal` target in the main process.
// Mirrors the renderer-side `openExternalTarget` (pluginHost.tsx) but is the
// authority: http(s) URL → default browser; absolute existing local path →
// system player; everything else (javascript:, data:, relative, missing file)
// never reaches the shell.

import * as fs from 'fs';
import * as path from 'path';

export type OpenTarget =
  | { kind: 'url'; url: string }
  | { kind: 'file'; path: string }
  | { kind: 'invalid'; reason: string };

export function classifyOpenTarget(args: { url?: unknown; path?: unknown } | null | undefined): OpenTarget {
  const url = typeof args?.url === 'string' ? args.url.trim() : '';
  if (url) {
    if (/^https?:\/\//i.test(url) && !/\s/.test(url)) return { kind: 'url', url };
    return { kind: 'invalid', reason: `unsupported url: ${url.slice(0, 32)}` };
  }
  const p = typeof args?.path === 'string' ? args.path.trim() : '';
  if (!p) return { kind: 'invalid', reason: 'empty target' };
  if (!path.isAbsolute(p)) return { kind: 'invalid', reason: 'local path must be absolute' };
  try {
    if (!fs.existsSync(p)) return { kind: 'invalid', reason: `file not found: ${p}` };
  } catch {
    return { kind: 'invalid', reason: `file not accessible: ${p}` };
  }
  return { kind: 'file', path: p };
}
