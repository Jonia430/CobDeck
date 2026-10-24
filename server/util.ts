import fs from 'node:fs';
import fsp from 'node:fs/promises';
import path from 'node:path';
import crypto from 'node:crypto';
import { spawn } from 'node:child_process';
import type { IncomingMessage, ServerResponse } from 'node:http';
import { isWindows } from './config.ts';
import { errorMessage } from './i18n.ts';
import { DEFAULT_LANGUAGE } from '../shared/settings.ts';

export class HttpError extends Error {
  status: number;
  code: string;
  extra: Record<string, unknown>;
  params?: Record<string, string | number>;

  constructor(
    status: number,
    message: string,
    code = 'ERROR',
    extra: Record<string, unknown> = {},
    params?: Record<string, string | number>,
  ) {
    super(message);
    this.status = status;
    this.code = code;
    this.extra = extra;
    this.params = params;
  }
}

export function json(res: ServerResponse, status: number, body: unknown): void {
  const data = Buffer.from(JSON.stringify(body));
  res.writeHead(status, {
    'content-type': 'application/json; charset=utf-8',
    'content-length': String(data.length),
    'cache-control': 'no-store',
  });
  res.end(data);
}

export function text(res: ServerResponse, status: number, body: string, type = 'text/plain; charset=utf-8'): void {
  const data = Buffer.from(body);
  res.writeHead(status, { 'content-type': type, 'content-length': String(data.length) });
  res.end(data);
}

export async function readJson<T = Record<string, unknown>>(req: IncomingMessage, limit = 8 * 1024 * 1024): Promise<T> {
  const chunks: Buffer[] = [];
  let size = 0;
  for await (const chunk of req) {
    const buf = chunk as Buffer;
    size += buf.length;
    if (size > limit) throw new HttpError(413, '请求体过大', 'PAYLOAD_TOO_LARGE');
    chunks.push(buf);
  }
  if (!chunks.length) return {} as T;
  try {
    return JSON.parse(Buffer.concat(chunks).toString('utf8')) as T;
  } catch {
    throw new HttpError(400, 'JSON 格式错误', 'BAD_JSON');
  }
}

export function errorSummaryForLog(err: unknown): string {
  if (err instanceof HttpError) return `${err.code}(${err.status})`;
  const name = err instanceof Error ? err.name : typeof err;
  const code = (err as NodeJS.ErrnoException)?.code;
  const frames =
    err instanceof Error && err.stack
      ? err.stack
          .split('\n')
          .filter((line) => /^\s+at /.test(line))
          .slice(0, 8)
          .join(' | ')
          .replace(/\s+/g, ' ')
          .slice(0, 800)
      : '';
  // Never include err.message: a failing command can echo user input or secrets.
  return [name, code, frames].filter(Boolean).join(' ');
}

export function logError(context: string, err: unknown): void {
  console.error(`[hive] ${context}:`, errorSummaryForLog(err));
}

export function sendError(res: ServerResponse, err: unknown, language = DEFAULT_LANGUAGE): void {
  if (err instanceof HttpError) {
    json(res, err.status, {
      error: errorMessage(language, err.code, err.params, err.message),
      code: err.code,
      ...(err.params ? { params: err.params } : {}),
      ...err.extra,
    });
    return;
  }
  console.error('[hive] request failed:', errorSummaryForLog(err));
  json(res, 500, {
    error: errorMessage(language, 'INTERNAL', undefined, '服务器内部错误'),
    code: 'INTERNAL',
  });
}

export function rid(prefix: string): string {
  return `${prefix}_${crypto.randomBytes(8).toString('hex')}`;
}

export function sha1(data: string | Buffer): string {
  return crypto.createHash('sha1').update(data).digest('hex');
}

export function timingSafeEqual(a: string, b: string): boolean {
  const ba = Buffer.from(a);
  const bb = Buffer.from(b);
  if (ba.length !== bb.length) return false;
  return crypto.timingSafeEqual(ba, bb);
}

export function isInside(root: string, target: string): boolean {
  const rel = path.relative(root, target);
  if (rel === '') return true;
  if (path.isAbsolute(rel)) return false;
  return !rel.startsWith('..' + path.sep) && rel !== '..';
}

export function toPosix(p: string): string {
  return p.split(path.sep).join('/');
}

export function normalizeRel(rel: string | null | undefined): string {
  if (!rel) return '';
  let out = rel.replace(/\\/g, '/').trim();
  while (out.startsWith('/')) out = out.slice(1);
  if (out === '.') out = '';
  if (out.includes('\0')) throw new HttpError(400, '非法路径', 'BAD_PATH');
  const normalized = path.posix.normalize(out);
  if (normalized === '.' || normalized === './') return '';
  if (normalized.startsWith('../') || normalized === '..' || path.posix.isAbsolute(normalized)) {
    throw new HttpError(400, '路径越界', 'BAD_PATH');
  }
  return normalized;
}

export async function resolveInWorkspace(
  root: string,
  rel: string | null | undefined,
  options: { mustExist?: boolean; forWrite?: boolean } = {},
): Promise<{ abs: string; rel: string; realRoot: string }> {
  const { mustExist = true, forWrite = false } = options;
  const realRoot = await fsp.realpath(root).catch(() => {
    throw new HttpError(404, '工作区不存在', 'WORKSPACE_MISSING');
  });
  const relNorm = normalizeRel(rel);
  const candidate = path.resolve(realRoot, relNorm);
  if (!isInside(realRoot, candidate)) throw new HttpError(400, '路径越界', 'BAD_PATH');

  if (mustExist) {
    const real = await fsp.realpath(candidate).catch(() => {
      throw new HttpError(404, '路径不存在', 'NOT_FOUND');
    });
    if (!isInside(realRoot, real)) throw new HttpError(403, '符号链接越界', 'BAD_PATH');
    return { abs: real, rel: toPosix(path.relative(realRoot, real)), realRoot };
  }

  // For writes: the file itself may not exist, but its parent must resolve inside the workspace.
  const parent = path.dirname(candidate);
  const realParent = await fsp.realpath(parent).catch(() => {
    throw new HttpError(404, '父目录不存在', 'NOT_FOUND');
  });
  if (!isInside(realRoot, realParent)) throw new HttpError(403, '路径越界', 'BAD_PATH');
  const abs = path.join(realParent, path.basename(candidate));
  if (forWrite && !isInside(realRoot, abs)) throw new HttpError(403, '路径越界', 'BAD_PATH');
  return { abs, rel: toPosix(path.relative(realRoot, abs)), realRoot };
}

const SAFE_POSIX = /^[A-Za-z0-9_./-]+$/;
const SAFE_POWERSHELL = /^[A-Za-z0-9_./:\\-]+$/;
const SAFE_CMD = /^[A-Za-z0-9_./:\\-]+$/;

export function quotePathForShell(abs: string, shellKind: 'posix' | 'powershell' | 'cmd' = isWindows ? 'powershell' : 'posix'): string {
  if (shellKind === 'powershell') {
    if (SAFE_POWERSHELL.test(abs)) return abs;
    return `'${abs.replace(/'/g, "''")}'`;
  }
  if (shellKind === 'cmd') {
    if (SAFE_CMD.test(abs)) return abs;
    return `"${abs.replace(/"/g, '""')}"`;
  }
  if (SAFE_POSIX.test(abs)) return abs;
  return `'${abs.replace(/'/g, `'\\''`)}'`;
}

export function detectShellKind(shell: string): 'posix' | 'powershell' | 'cmd' {
  const base = path.basename(shell).toLowerCase();
  if (base.includes('powershell') || base.includes('pwsh')) return 'powershell';
  if (base.includes('cmd')) return 'cmd';
  return isWindows ? 'powershell' : 'posix';
}

export function stripAnsi(input: string): string {
  return input
    // OSC ... BEL / ST
    .replace(/\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)/g, '')
    // CSI
    .replace(/\x1b\[[0-?]*[ -/]*[@-~]/g, '')
    // other escapes
    .replace(/\x1b[@-_]/g, '')
    .replace(/\r/g, '');
}

export function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  if (n < 1024 * 1024 * 1024) return `${(n / 1024 / 1024).toFixed(1)} MB`;
  return `${(n / 1024 / 1024 / 1024).toFixed(2)} GB`;
}

export function whichSync(bin: string): string | null {
  const isWin = process.platform === 'win32';
  const dirs = (process.env.PATH || '').split(path.delimiter).filter(Boolean);
  const exts = isWin ? (process.env.PATHEXT || '.EXE;.CMD;.BAT;.COM').split(';') : [''];
  const hasExt = isWin ? /\.[a-z0-9]+$/i.test(bin) : false;
  for (const dir of dirs) {
    for (const ext of exts) {
      const candidate = path.join(dir, hasExt ? bin : bin + ext);
      try {
        const st = fs.statSync(candidate);
        if (st.isFile()) return candidate;
      } catch {
        /* keep looking */
      }
    }
  }
  return null;
}

let cachedGit: string | null | undefined;
export function findGit(): string | null {
  if (cachedGit !== undefined) return cachedGit;
  const env = process.env.HIVE_GIT;
  if (env && fs.existsSync(env)) return (cachedGit = env);
  const onPath = whichSync('git');
  if (onPath) return (cachedGit = onPath);
  const common = isWindows
    ? [
        'C:\\Program Files\\Git\\cmd\\git.exe',
        'C:\\Program Files (x86)\\Git\\cmd\\git.exe',
        path.join(process.env.LOCALAPPDATA || '', 'Programs', 'Git', 'cmd', 'git.exe'),
      ]
    : ['/usr/bin/git', '/usr/local/bin/git', '/opt/homebrew/bin/git'];
  for (const p of common) {
    try {
      if (p && fs.statSync(p).isFile()) return (cachedGit = p);
    } catch {
      /* ignore */
    }
  }
  return (cachedGit = null);
}

export interface ExecResult {
  code: number;
  stdout: string;
  stderr: string;
  truncated: boolean;
}

export function execCollect(
  bin: string,
  args: string[],
  options: {
    cwd?: string;
    env?: NodeJS.ProcessEnv;
    /** Use exactly `env` instead of merging it over process.env (for probes). */
    replaceEnv?: boolean;
    input?: string | Buffer;
    timeoutMs?: number;
    maxBytes?: number;
  } = {},
): Promise<ExecResult> {
  const { cwd, env, replaceEnv, input, timeoutMs = 20_000, maxBytes = 12 * 1024 * 1024 } = options;
  return new Promise((resolve, reject) => {
    let child;
    try {
      child = spawn(bin, args, {
        cwd,
        env: env ? (replaceEnv ? env : { ...process.env, ...env }) : process.env,
        windowsHide: true,
        stdio: ['pipe', 'pipe', 'pipe'],
      });
    } catch (err) {
      reject(err);
      return;
    }
    const out: Buffer[] = [];
    const errOut: Buffer[] = [];
    let size = 0;
    let truncated = false;
    let settled = false;
    const timer = setTimeout(() => {
      if (!settled) {
        child.kill();
        settled = true;
        reject(new HttpError(504, '命令执行超时', 'TIMEOUT'));
      }
    }, timeoutMs);

    child.stdout.on('data', (buf: Buffer) => {
      size += buf.length;
      if (size > maxBytes) {
        truncated = true;
        return;
      }
      out.push(buf);
    });
    child.stderr.on('data', (buf: Buffer) => {
      if (errOut.length < 256) errOut.push(buf);
    });
    child.on('error', (err) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      reject(err);
    });
    child.on('close', (code) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      resolve({
        code: code ?? 0,
        stdout: Buffer.concat(out).toString('utf8'),
        stderr: Buffer.concat(errOut).toString('utf8'),
        truncated,
      });
    });
    if (input !== undefined) child.stdin.end(input);
    else child.stdin.end();
  });
}

export async function fileExists(p: string): Promise<boolean> {
  try {
    await fsp.access(p);
    return true;
  } catch {
    return false;
  }
}

export async function sleep(ms: number): Promise<void> {
  await new Promise((r) => setTimeout(r, ms));
}

export function clamp(n: number, min: number, max: number): number {
  const value = Number.isFinite(n) ? n : min;
  return Math.max(min, Math.min(max, value));
}

const EXT_LANG: Record<string, string> = {
  ts: 'typescript',
  tsx: 'tsx',
  js: 'javascript',
  jsx: 'jsx',
  mjs: 'javascript',
  cjs: 'javascript',
  json: 'json',
  jsonc: 'json',
  css: 'css',
  scss: 'scss',
  less: 'less',
  html: 'html',
  htm: 'html',
  md: 'markdown',
  mdx: 'markdown',
  py: 'python',
  rs: 'rust',
  go: 'go',
  java: 'java',
  c: 'c',
  h: 'c',
  cpp: 'cpp',
  cc: 'cpp',
  hpp: 'cpp',
  cs: 'csharp',
  rb: 'ruby',
  php: 'php',
  sh: 'shell',
  bash: 'shell',
  zsh: 'shell',
  fish: 'shell',
  ps1: 'powershell',
  psm1: 'powershell',
  yml: 'yaml',
  yaml: 'yaml',
  toml: 'toml',
  ini: 'ini',
  sql: 'sql',
  xml: 'xml',
  svg: 'xml',
  vue: 'vue',
  svelte: 'svelte',
  lua: 'lua',
  dart: 'dart',
  swift: 'swift',
  kt: 'kotlin',
  dockerfile: 'dockerfile',
  gitignore: 'text',
  env: 'text',
  txt: 'text',
  log: 'text',
  diff: 'diff',
  patch: 'diff',
};

export function languageFor(file: string): string {
  const base = path.basename(file).toLowerCase();
  if (base === 'dockerfile') return 'dockerfile';
  if (base === 'makefile') return 'makefile';
  const ext = base.includes('.') ? base.split('.').pop()! : '';
  return EXT_LANG[ext] || 'text';
}

export function mimeFor(file: string): string {
  const ext = path.extname(file).toLowerCase();
  const map: Record<string, string> = {
    '.html': 'text/html; charset=utf-8',
    '.js': 'text/javascript; charset=utf-8',
    '.mjs': 'text/javascript; charset=utf-8',
    '.css': 'text/css; charset=utf-8',
    '.json': 'application/json; charset=utf-8',
    '.svg': 'image/svg+xml',
    '.png': 'image/png',
    '.jpg': 'image/jpeg',
    '.jpeg': 'image/jpeg',
    '.gif': 'image/gif',
    '.webp': 'image/webp',
    '.ico': 'image/x-icon',
    '.woff': 'font/woff',
    '.woff2': 'font/woff2',
    '.ttf': 'font/ttf',
    '.map': 'application/json',
    '.txt': 'text/plain; charset=utf-8',
    '.md': 'text/markdown; charset=utf-8',
  };
  return map[ext] || 'application/octet-stream';
}

export function isImageFile(file: string): boolean {
  return /\.(png|jpe?g|gif|webp|ico|bmp|avif)$/i.test(file);
}

export function humanTime(ts: number): string {
  if (!ts) return '—';
  return new Date(ts).toLocaleTimeString('zh-CN', { hour12: false });
}

export function log(...args: unknown[]): void {
  console.log('[hive]', ...args);
}
