import fs from 'node:fs';
import fsp from 'node:fs/promises';
import path from 'node:path';
import type { FileContent, FindResult, FsEntry, FsList, GitStatus } from '../shared/types.ts';
import { config } from './config.ts';
import { gitStatus, invalidateGit } from './git.ts';
import {
  detectShellKind,
  execCollect,
  findGit,
  HttpError,
  isImageFile,
  languageFor,
  quotePathForShell,
  resolveInWorkspace,
  sha1,
  toPosix,
} from './util.ts';

export const IGNORE_ALWAYS = new Set(['.git', '.hg', '.svn']);
export const IGNORE_DIRS = new Set([
  'node_modules',
  'dist',
  'build',
  'out',
  '.next',
  '.nuxt',
  '.cache',
  '.pnpm-store',
  '.yarn',
  'target',
  'coverage',
  '.venv',
  'venv',
  '__pycache__',
  '.mypy_cache',
  '.pytest_cache',
  '.turbo',
  '.parcel-cache',
  'vendor',
  '.hive',
]);
const MAX_ENTRIES = 2000;
const MAX_TEXT = 5 * 1024 * 1024;
const MAX_WRITE = 10 * 1024 * 1024;

export async function listDirectory(
  workspaceRoot: string,
  rel: string,
  showHidden: boolean,
): Promise<FsList> {
  const resolved = await resolveInWorkspace(workspaceRoot, rel, { mustExist: true });
  const st = await fsp.stat(resolved.abs);
  if (!st.isDirectory()) throw new HttpError(400, '不是目录', 'NOT_DIR');
  const dirents = await fsp.readdir(resolved.abs, { withFileTypes: true }).catch((err) => {
    throw new HttpError(403, `无法读取目录: ${err.message}`, 'READ_FAILED', {}, { detail: err.message });
  });

  const status = await gitStatus(workspaceRoot).catch(() => null);
  const decorations = decorationMap(status, resolved.rel);
  const shellKind = detectShellKind(config.shell);
  const entries: FsEntry[] = [];

  for (const dirent of dirents) {
    const name = dirent.name;
    const isDir = dirent.isDirectory();
    if (IGNORE_ALWAYS.has(name)) continue;
    if (isDir && IGNORE_DIRS.has(name)) continue;
    if (!showHidden && name.startsWith('.')) continue;
    const relPath = resolved.rel ? `${resolved.rel}/${name}` : name;
    const absPath = path.join(resolved.abs, name);
    let size: number | null = null;
    let mtime: number | null = null;
    let type: FsEntry['type'] = isDir ? 'dir' : dirent.isSymbolicLink() ? 'symlink' : 'file';
    try {
      const lst = await fsp.lstat(absPath);
      size = type === 'dir' ? null : lst.size;
      mtime = lst.mtimeMs;
      if (lst.isSymbolicLink() && !isDir) type = 'symlink';
    } catch {
      /* unreadable entries are shown without stat */
    }
    const git = decorations.get(relPath) ?? null;
    entries.push({
      name,
      path: relPath,
      absPath,
      shellPath: quotePathForShell(absPath, shellKind),
      type,
      size,
      mtime,
      git,
      hasChildren: type === 'dir',
    });
    if (entries.length >= MAX_ENTRIES) break;
  }

  entries.sort((a, b) => {
    const ad = a.type === 'dir' ? 0 : 1;
    const bd = b.type === 'dir' ? 0 : 1;
    if (ad !== bd) return ad - bd;
    return a.name.localeCompare(b.name, 'zh-CN', { numeric: true, sensitivity: 'base' });
  });

  return {
    path: resolved.rel,
    absPath: resolved.abs,
    entries,
    truncated: dirents.length > entries.length,
    ignored: false,
  };
}

function decorationMap(status: GitStatus | null, dirRel: string): Map<string, string> {
  const map = new Map<string, string>();
  if (!status?.isRepo) return map;
  const prefix = dirRel ? dirRel + '/' : '';
  const dirs = new Set<string>();
  for (const file of status.files) {
    if (prefix && !file.path.startsWith(prefix)) continue;
    const local = prefix ? file.path.slice(prefix.length) : file.path;
    if (local.includes('/')) {
      dirs.add(local.split('/')[0]);
      continue;
    }
    map.set(prefix + local, file.label);
  }
  for (const dir of dirs) map.set(prefix + dir, '•');
  return map;
}

export function looksBinary(buf: Buffer): boolean {
  const len = Math.min(buf.length, 8192);
  let control = 0;
  for (let i = 0; i < len; i += 1) {
    const b = buf[i];
    if (b === 0) return true;
    if (b < 7 || (b > 13 && b < 32)) control += 1;
  }
  return len > 0 && control / len > 0.15;
}

function etagFor(stat: fs.Stats, content: Buffer | null): string {
  return `${Math.floor(stat.mtimeMs)}-${stat.size}-${content ? sha1(content).slice(0, 12) : 'bin'}`;
}

export async function readFileContent(workspaceRoot: string, rel: string): Promise<FileContent> {
  const resolved = await resolveInWorkspace(workspaceRoot, rel, { mustExist: true });
  const stat = await fsp.stat(resolved.abs);
  if (stat.isDirectory()) throw new HttpError(400, '这是一个目录', 'IS_DIR');
  if (stat.size > 50 * 1024 * 1024) throw new HttpError(413, '文件超过 50 MB', 'TOO_LARGE', {}, { limit: '50 MB' });

  const handle = await fsp.open(resolved.abs, 'r');
  let head: Buffer;
  let textBuf: Buffer;
  try {
    head = Buffer.alloc(Math.min(8192, stat.size));
    if (head.length) await handle.read(head, 0, head.length, 0);
    const readLen = Math.min(stat.size, MAX_TEXT);
    textBuf = Buffer.alloc(readLen);
    if (readLen) await handle.read(textBuf, 0, readLen, 0);
  } finally {
    await handle.close();
  }

  const image = isImageFile(resolved.abs);
  const binary = looksBinary(head) || (image && stat.size > 0);
  const truncated = stat.size > MAX_TEXT;
  if (binary) {
    return {
      path: resolved.rel,
      absPath: resolved.abs,
      text: '',
      etag: etagFor(stat, null),
      mtime: stat.mtimeMs,
      size: stat.size,
      language: 'binary',
      binary: true,
      image,
      truncated: false,
      lineCount: 0,
    };
  }
  const text = textBuf.toString('utf8');
  return {
    path: resolved.rel,
    absPath: resolved.abs,
    text,
    etag: etagFor(stat, textBuf),
    mtime: stat.mtimeMs,
    size: stat.size,
    language: languageFor(resolved.abs),
    binary: false,
    image: false,
    truncated,
    lineCount: text ? text.split('\n').length : 0,
  };
}

export async function writeFileContent(
  workspaceRoot: string,
  rel: string,
  text: string,
  etag: string | undefined,
  force: boolean,
): Promise<{ etag: string; mtime: number; size: number; lineCount: number }> {
  if (typeof text !== 'string') throw new HttpError(400, '内容必须是文本', 'BAD_BODY');
  if (Buffer.byteLength(text) > MAX_WRITE) throw new HttpError(413, '内容超过 10 MB', 'TOO_LARGE', {}, { limit: '10 MB' });
  const resolved = await resolveInWorkspace(workspaceRoot, rel, { mustExist: false, forWrite: true });

  let current: fs.Stats | null = null;
  let currentEtag: string | null = null;
  let mode = 0o644;
  try {
    current = await fsp.stat(resolved.abs);
    if (current.isDirectory()) throw new HttpError(400, '目标是目录', 'IS_DIR');
    const existing = await fsp.readFile(resolved.abs);
    currentEtag = etagFor(current, existing);
    mode = current.mode & 0o777;
  } catch (err) {
    if (err instanceof HttpError) throw err;
    current = null;
  }

  if (current && !force) {
    if (!etag || etag !== currentEtag) {
      throw new HttpError(409, '文件已被其他进程修改', 'CONFLICT', {
        etag: currentEtag,
        mtime: current.mtimeMs,
        size: current.size,
      });
    }
  }

  const dir = path.dirname(resolved.abs);
  const tmp = path.join(dir, `.${path.basename(resolved.abs)}.hive-tmp-${process.pid}-${Date.now().toString(36)}`);
  await fsp.writeFile(tmp, text, { mode });
  try {
    await fsp.chmod(tmp, mode).catch(() => {});
    await fsp.rename(tmp, resolved.abs);
  } catch {
    await fsp.rm(resolved.abs, { force: true }).catch(() => {});
    await fsp.rename(tmp, resolved.abs);
  } finally {
    await fsp.rm(tmp, { force: true }).catch(() => {});
  }
  const stat = await fsp.stat(resolved.abs);
  invalidateGit(workspaceRoot);
  return {
    etag: etagFor(stat, Buffer.from(text)),
    mtime: stat.mtimeMs,
    size: stat.size,
    lineCount: text ? text.split('\n').length : 0,
  };
}

const fileListCache = new Map<string, { at: number; files: string[] }>();
const FILE_CACHE_MS = 15_000;

export async function listAllFiles(workspaceRoot: string): Promise<string[]> {
  const cached = fileListCache.get(workspaceRoot);
  if (cached && Date.now() - cached.at < FILE_CACHE_MS) return cached.files;
  let files: string[] = [];
  const git = findGit();
  if (git) {
    const res = await execCollect(git, ['ls-files', '-co', '--exclude-standard', '-z'], {
      cwd: workspaceRoot,
      env: { GIT_OPTIONAL_LOCKS: '0', LC_ALL: 'C', LANG: 'C' },
      timeoutMs: 15_000,
    }).catch(() => null);
    if (res && res.code === 0) {
      files = res.stdout.split('\0').filter(Boolean);
    }
  }
  if (!files.length) {
    const stack: Array<{ dir: string; rel: string; depth: number }> = [{ dir: workspaceRoot, rel: '', depth: 0 }];
    while (stack.length && files.length < 30_000) {
      const { dir, rel, depth } = stack.pop()!;
      if (depth > 14) continue;
      let entries;
      try {
        entries = await fsp.readdir(dir, { withFileTypes: true });
      } catch {
        continue;
      }
      for (const entry of entries) {
        if (entry.name.startsWith('.') || IGNORE_DIRS.has(entry.name) || IGNORE_ALWAYS.has(entry.name)) continue;
        const childRel = rel ? `${rel}/${entry.name}` : entry.name;
        if (entry.isDirectory()) stack.push({ dir: path.join(dir, entry.name), rel: childRel, depth: depth + 1 });
        else if (entry.isFile()) files.push(childRel);
        if (files.length >= 30_000) break;
      }
    }
  }
  files = files.map((f) => toPosix(f)).filter((f) => f && !f.startsWith('../'));
  files.sort();
  fileListCache.set(workspaceRoot, { at: Date.now(), files });
  return files;
}

export function invalidateFileList(workspaceRoot: string): void {
  fileListCache.delete(workspaceRoot);
}

export async function findFiles(workspaceRoot: string, query: string, limit = 50): Promise<FindResult[]> {
  const q = query.trim().toLowerCase();
  const files = await listAllFiles(workspaceRoot);
  if (!q) {
    return files.slice(0, limit).map((p) => toResult(workspaceRoot, p));
  }
  const scored: Array<{ score: number; path: string }> = [];
  for (const p of files) {
    const lower = p.toLowerCase();
    const base = lower.slice(lower.lastIndexOf('/') + 1);
    let score: number;
    if (base === q) score = 0;
    else if (base.startsWith(q)) score = 1;
    else if (base.includes(q)) score = 2;
    else if (lower.includes(q)) score = 3 + (lower.length - q.length) / 1000;
    else continue;
    scored.push({ score, path: p });
  }
  scored.sort((a, b) => a.score - b.score || a.path.length - b.path.length || a.path.localeCompare(b.path));
  return scored.slice(0, limit).map((s) => toResult(workspaceRoot, s.path));
}

function toResult(root: string, rel: string): FindResult {
  const posix = toPosix(rel);
  const idx = posix.lastIndexOf('/');
  const absPath = path.join(root, rel);
  return {
    path: posix,
    absPath,
    shellPath: quotePathForShell(absPath, detectShellKind(config.shell)),
    name: idx >= 0 ? posix.slice(idx + 1) : posix,
    dir: idx >= 0 ? posix.slice(0, idx) : '',
    type: 'file',
  };
}
