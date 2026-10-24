import crypto from 'node:crypto';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import type { FileHandle } from 'node:fs/promises';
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
  isInside,
  languageFor,
  mimeFor,
  normalizeRel,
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
const MAX_UPLOAD_DEFAULT_MB = 20;

/** Upload limit in bytes. Override with HIVE_MAX_UPLOAD_MB (capped at 4 GB). */
export function maxUploadBytes(): number {
  const raw = Number(process.env.HIVE_MAX_UPLOAD_MB);
  const mb = Number.isFinite(raw) && raw > 0 ? Math.min(raw, 4096) : MAX_UPLOAD_DEFAULT_MB;
  return Math.floor(mb * 1024 * 1024);
}

const WINDOWS_RESERVED_NAME = /^(con|prn|aux|nul|com[1-9]|lpt[1-9])(?:\..*)?$/i;

/** Reject names that are not a single, portable file/directory name. */
export function validateEntryName(name: string): string {
  if (typeof name !== 'string' || !name.trim()) throw new HttpError(400, '文件名不能为空', 'BAD_NAME');
  if (name === '.' || name === '..') throw new HttpError(400, '文件名不合法', 'BAD_NAME');
  if (name.length > 255) throw new HttpError(400, '文件名过长', 'BAD_NAME');
  if (/[\\/\0]/.test(name)) throw new HttpError(400, '文件名不能包含路径分隔符', 'BAD_NAME');
  // Windows treats `name:stream` as an alternate data stream (the visible file
  // becomes `name`), and `< > " | ? *` are invalid there too. Reject them on
  // every platform so a workspace stays portable.
  if (/[<>:"|?*]/.test(name)) throw new HttpError(400, '文件名包含非法字符', 'BAD_NAME');
  if (/[\x00-\x1f\x7f]/.test(name)) throw new HttpError(400, '文件名包含非法字符', 'BAD_NAME');
  if (/[. ]$/.test(name)) throw new HttpError(400, '文件名不能以点或空格结尾', 'BAD_NAME');
  if (WINDOWS_RESERVED_NAME.test(name)) throw new HttpError(400, '文件名是系统保留名', 'BAD_NAME');
  return name;
}

/**
 * Mutating APIs only accept workspace-relative paths. Unlike the read helpers we
 * explicitly reject POSIX absolute paths, Windows drive paths and UNC paths
 * instead of silently treating them as workspace-relative.
 */
function workspaceRelative(rel: string | null | undefined, allowRoot: boolean): string {
  if (typeof rel !== 'string' || rel.length === 0) {
    if (allowRoot && (rel === '' || rel == null)) return '';
    throw new HttpError(400, '缺少路径', 'BAD_PATH');
  }
  if (rel.includes('\0')) throw new HttpError(400, '非法路径', 'BAD_PATH');
  if (/^[\\/]/.test(rel) || /^[A-Za-z]:/.test(rel)) {
    throw new HttpError(400, '不允许绝对路径，请使用工作区相对路径', 'BAD_PATH');
  }
  const normalized = normalizeRel(rel);
  if (!normalized) {
    if (allowRoot) return '';
    throw new HttpError(400, '缺少路径', 'BAD_PATH');
  }
  return normalized;
}

function mapFsError(err: unknown): HttpError {
  const code = (err as NodeJS.ErrnoException)?.code;
  switch (code) {
    case 'EEXIST':
      return new HttpError(409, '目标已存在', 'EXISTS');
    case 'ENOENT':
      return new HttpError(404, '路径不存在', 'NOT_FOUND');
    case 'ENOTDIR':
      return new HttpError(400, '父路径不是目录', 'NOT_DIR');
    case 'ENOTEMPTY':
      return new HttpError(409, '目录非空', 'NOT_EMPTY');
    case 'EISDIR':
      return new HttpError(400, '目标是目录', 'IS_DIR');
    case 'ENAMETOOLONG':
      return new HttpError(400, '文件名过长', 'BAD_NAME');
    case 'EINVAL':
      return new HttpError(400, '文件名不合法', 'BAD_NAME');
    case 'EBUSY':
      return new HttpError(409, '文件正在被占用', 'BUSY');
    case 'EPERM':
    case 'EACCES':
      return new HttpError(403, '没有权限执行该操作', 'FORBIDDEN');
    case 'EXDEV':
      return new HttpError(400, '不允许跨设备移动', 'BAD_PATH');
    default:
      return new HttpError(500, err instanceof Error ? err.message : '文件操作失败', 'FS_ERROR');
  }
}

async function realRootOf(root: string): Promise<string> {
  return fsp.realpath(root).catch(() => {
    throw new HttpError(404, '工作区不存在', 'WORKSPACE_MISSING');
  });
}

interface ExistingEntry {
  abs: string;
  rel: string;
  realRoot: string;
  stat: fs.Stats;
}

/**
 * Resolve an existing entry without following the final symlink. The parent
 * directory is realpath'd, so a symlinked parent cannot escape the workspace.
 * Operating on a symlink itself (rename/unlink) is allowed; recursing through it
 * is handled separately by callers.
 */
async function resolveExistingEntry(root: string, rel: string): Promise<ExistingEntry> {
  const relNorm = workspaceRelative(rel, false);
  const realRoot = await realRootOf(root);
  const candidate = path.resolve(realRoot, relNorm);
  if (!isInside(realRoot, candidate)) throw new HttpError(400, '路径越界', 'BAD_PATH');
  const parent = path.dirname(candidate);
  const realParent = await fsp.realpath(parent).catch(() => {
    throw new HttpError(404, '父目录不存在', 'NOT_FOUND');
  });
  if (!isInside(realRoot, realParent)) throw new HttpError(403, '符号链接越界', 'BAD_PATH');
  const abs = path.join(realParent, path.basename(candidate));
  if (!isInside(realRoot, abs)) throw new HttpError(403, '路径越界', 'BAD_PATH');
  const stat = await fsp.lstat(abs).catch(() => {
    throw new HttpError(404, '路径不存在', 'NOT_FOUND');
  });
  return { abs, rel: toPosix(path.relative(realRoot, abs)), realRoot, stat };
}

interface NewEntry {
  abs: string;
  rel: string;
  realRoot: string;
  name: string;
}

/** Resolve a not-yet-existing entry; its parent must exist and stay inside the workspace. */
async function resolveNewEntry(root: string, rel: string): Promise<NewEntry> {
  const relNorm = workspaceRelative(rel, false);
  const name = validateEntryName(path.posix.basename(relNorm));
  const realRoot = await realRootOf(root);
  const candidate = path.resolve(realRoot, relNorm);
  if (!isInside(realRoot, candidate)) throw new HttpError(400, '路径越界', 'BAD_PATH');
  const parentRel = path.posix.dirname(relNorm);
  const parentCandidate = path.resolve(realRoot, parentRel === '.' ? '' : parentRel);
  const realParent = await fsp.realpath(parentCandidate).catch(() => {
    throw new HttpError(404, '父目录不存在', 'NOT_FOUND');
  });
  if (!isInside(realRoot, realParent)) throw new HttpError(403, '符号链接越界', 'BAD_PATH');
  const abs = path.join(realParent, name);
  if (!isInside(realRoot, abs)) throw new HttpError(403, '路径越界', 'BAD_PATH');
  return { abs, rel: toPosix(path.relative(realRoot, abs)), realRoot, name };
}

async function isSameEntry(a: string, b: string): Promise<boolean> {
  try {
    const [ra, rb] = await Promise.all([fsp.realpath(a), fsp.realpath(b)]);
    return process.platform === 'win32' ? ra.toLowerCase() === rb.toLowerCase() : ra === rb;
  } catch {
    return false;
  }
}

function touchMutated(root: string): void {
  invalidateFileList(root);
  invalidateGit(root);
}

/**
 * Write `data` to `abs` through a temp file in the same directory, then rename.
 * The destination is never unlinked: if the rename fails, the old file (or
 * directory) is left untouched and the error is reported.
 */
export async function writeFileAtomic(abs: string, data: string | Buffer, mode = 0o644): Promise<void> {
  const dir = path.dirname(abs);
  const tmp = path.join(
    dir,
    `.${path.basename(abs)}.hive-tmp-${process.pid}-${Date.now().toString(36)}-${crypto.randomBytes(4).toString('hex')}`,
  );
  try {
    await fsp.writeFile(tmp, data, { mode });
    await fsp.chmod(tmp, mode).catch(() => {});
    try {
      await fsp.rename(tmp, abs);
    } catch (first) {
      // Windows refuses to replace a read-only file. Clear the readonly bit and
      // retry once; never delete the destination just to make room.
      if (process.platform === 'win32') {
        await fsp.chmod(abs, 0o666).catch(() => {});
        try {
          await fsp.rename(tmp, abs);
          return;
        } catch (second) {
          throw mapFsError(second);
        }
      }
      throw mapFsError(first);
    }
  } finally {
    await fsp.rm(tmp, { force: true }).catch(() => {});
  }
}

export interface EntryResult {
  path: string;
  absPath: string;
}

export async function makeDirectory(workspaceRoot: string, rel: string): Promise<EntryResult> {
  const target = await resolveNewEntry(workspaceRoot, rel);
  try {
    await fsp.mkdir(target.abs);
  } catch (err) {
    throw mapFsError(err);
  }
  touchMutated(workspaceRoot);
  return { path: target.rel, absPath: target.abs };
}

export async function touchFile(workspaceRoot: string, rel: string): Promise<EntryResult> {
  const target = await resolveNewEntry(workspaceRoot, rel);
  let handle: FileHandle | null = null;
  try {
    // 'wx' creates atomically and fails instead of truncating an existing file.
    handle = await fsp.open(target.abs, 'wx', 0o644);
  } catch (err) {
    throw mapFsError(err);
  } finally {
    await handle?.close().catch(() => {});
  }
  touchMutated(workspaceRoot);
  return { path: target.rel, absPath: target.abs };
}

export interface RenameResult {
  from: string;
  to: string;
  absPath: string;
  unchanged?: boolean;
}

export async function renameEntry(workspaceRoot: string, fromRel: string, toRel: string): Promise<RenameResult> {
  const from = await resolveExistingEntry(workspaceRoot, fromRel);
  const to = await resolveNewEntry(workspaceRoot, toRel);

  const relative = path.relative(from.abs, to.abs);
  const intoItself = relative === '' || (!relative.startsWith('..' + path.sep) && relative !== '..' && !path.isAbsolute(relative));
  if (intoItself && from.abs !== to.abs) {
    throw new HttpError(400, '不能把目录移动到自身内部', 'BAD_PATH');
  }

  let destStat: fs.Stats | null = null;
  try {
    destStat = await fsp.lstat(to.abs);
  } catch {
    destStat = null;
  }

  if (destStat) {
    if (from.abs === to.abs) {
      return { from: from.rel, to: to.rel, absPath: to.abs, unchanged: true };
    }
    const caseOnly = process.platform === 'win32' && from.abs.toLowerCase() === to.abs.toLowerCase();
    if (!caseOnly || !(await isSameEntry(from.abs, to.abs))) {
      throw new HttpError(409, '目标已存在', 'EXISTS');
    }
    // Case-only rename on a case-insensitive filesystem: move aside first so the
    // old name is released before creating the new one.
    const tmp = path.join(path.dirname(from.abs), `.hive-rename-${crypto.randomUUID()}.tmp`);
    try {
      await fsp.rename(from.abs, tmp);
      await fsp.rename(tmp, to.abs);
    } catch (err) {
      await fsp.rename(tmp, from.abs).catch(() => {});
      throw mapFsError(err);
    }
  } else {
    try {
      await fsp.rename(from.abs, to.abs);
    } catch (err) {
      throw mapFsError(err);
    }
  }

  touchMutated(workspaceRoot);
  return { from: from.rel, to: to.rel, absPath: to.abs };
}

async function removeFileOrLink(abs: string): Promise<void> {
  try {
    await fsp.unlink(abs);
  } catch (err) {
    const code = (err as NodeJS.ErrnoException)?.code;
    // Windows junctions are reparse points; unlink can refuse them, rmdir
    // removes the junction itself without touching what it points to.
    if (code === 'EPERM' || code === 'EISDIR') {
      try {
        await fsp.rmdir(abs);
        return;
      } catch (second) {
        throw mapFsError(second);
      }
    }
    throw mapFsError(err);
  }
}

export interface DeleteResult {
  path: string;
  recursive: boolean;
}

export async function deleteEntry(workspaceRoot: string, rel: string, recursive = false): Promise<DeleteResult> {
  const entry = await resolveExistingEntry(workspaceRoot, rel);
  if (entry.rel === '') throw new HttpError(400, '不能删除工作区根目录', 'BAD_PATH');

  if (entry.stat.isDirectory() && !entry.stat.isSymbolicLink()) {
    if (recursive) {
      try {
        // fsp.rm does not follow symlinks inside the tree, so links pointing
        // outside the workspace are unlinked rather than traversed.
        await fsp.rm(entry.abs, { recursive: true, force: false, maxRetries: 2 });
      } catch (err) {
        throw mapFsError(err);
      }
    } else {
      const children = await fsp.readdir(entry.abs).catch((err) => {
        throw mapFsError(err);
      });
      if (children.length > 0) throw new HttpError(409, '目录非空', 'NOT_EMPTY');
      try {
        await fsp.rmdir(entry.abs);
      } catch (err) {
        throw mapFsError(err);
      }
    }
  } else {
    await removeFileOrLink(entry.abs);
  }

  touchMutated(workspaceRoot);
  return { path: entry.rel, recursive };
}

export interface DownloadTarget {
  abs: string;
  path: string;
  name: string;
  size: number;
  mtime: number;
  mime: string;
}

export async function resolveDownloadTarget(workspaceRoot: string, rel: string): Promise<DownloadTarget> {
  const relNorm = workspaceRelative(rel, false);
  const resolved = await resolveInWorkspace(workspaceRoot, relNorm, { mustExist: true });
  const stat = await fsp.stat(resolved.abs);
  if (stat.isDirectory()) throw new HttpError(400, '不能下载目录', 'IS_DIR');
  if (!stat.isFile()) throw new HttpError(400, '不是普通文件', 'NOT_FOUND');
  return {
    abs: resolved.abs,
    path: resolved.rel,
    name: path.basename(resolved.abs),
    size: stat.size,
    mtime: stat.mtimeMs,
    mime: mimeFor(resolved.abs),
  };
}

export interface UploadOptions {
  maxBytes?: number;
  overwrite?: boolean;
}

export interface UploadResult extends EntryResult {
  size: number;
}

/**
 * Stream a raw request body into `name` inside `dirRel`. The data is written to
 * a temp file and only renamed into place after the whole body arrived, so an
 * oversized or interrupted upload never leaves a half-written target.
 */
export async function uploadFile(
  workspaceRoot: string,
  dirRel: string,
  name: string,
  source: AsyncIterable<Buffer | string>,
  options: UploadOptions = {},
): Promise<UploadResult> {
  const safeName = validateEntryName(name);
  const maxBytes = options.maxBytes ?? maxUploadBytes();
  const dirNorm = workspaceRelative(dirRel, true);
  const resolvedDir = await resolveInWorkspace(workspaceRoot, dirNorm, { mustExist: true });
  const dirStat = await fsp.stat(resolvedDir.abs);
  if (!dirStat.isDirectory()) throw new HttpError(400, '目标不是目录', 'IS_DIR');
  const abs = path.join(resolvedDir.abs, safeName);
  if (!isInside(resolvedDir.realRoot, abs)) throw new HttpError(403, '路径越界', 'BAD_PATH');

  const existing = await fsp.lstat(abs).catch(() => null);
  if (existing) {
    if (existing.isDirectory()) throw new HttpError(409, '同名目录已存在', 'IS_DIR');
    if (!options.overwrite) throw new HttpError(409, '目标文件已存在', 'EXISTS');
  }

  const tmp = path.join(resolvedDir.abs, `.hive-upload-${crypto.randomUUID()}.tmp`);
  let handle: FileHandle | null = null;
  let size = 0;
  let tooLarge = false;
  try {
    handle = await fsp.open(tmp, 'wx', 0o644);
    for await (const chunk of source) {
      const buf = typeof chunk === 'string' ? Buffer.from(chunk) : chunk;
      size += buf.length;
      if (size > maxBytes) {
        // Keep draining the request (without writing) so the client can still
        // receive the 413 response instead of seeing a socket reset.
        tooLarge = true;
        continue;
      }
      let offset = 0;
      while (offset < buf.length) {
        const { bytesWritten } = await handle.write(buf, offset, buf.length - offset, null);
        offset += bytesWritten;
      }
    }
    await handle.close();
    handle = null;
    if (tooLarge) throw new HttpError(413, '文件超过上传大小限制', 'TOO_LARGE', { maxBytes });
    if (!options.overwrite) {
      const raced = await fsp.lstat(abs).catch(() => null);
      if (raced) throw new HttpError(409, '目标文件已存在', 'EXISTS');
    }
    try {
      await fsp.rename(tmp, abs);
    } catch (err) {
      throw mapFsError(err);
    }
  } catch (err) {
    throw err instanceof HttpError ? err : mapFsError(err);
  } finally {
    await handle?.close().catch(() => {});
    await fsp.rm(tmp, { force: true }).catch(() => {});
  }

  touchMutated(workspaceRoot);
  return { path: toPosix(path.relative(resolvedDir.realRoot, abs)), absPath: abs, size };
}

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

  await writeFileAtomic(resolved.abs, text, mode);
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
