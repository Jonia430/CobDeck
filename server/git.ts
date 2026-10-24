import fsp from 'node:fs/promises';
import path from 'node:path';
import type {
  GitBranches,
  GitChangeKind,
  GitCommit,
  GitCommitDiff,
  GitDiff,
  GitFile,
  GitHunk,
  GitHunks,
  GitStatus,
} from '../shared/types.ts';
import { findGit, HttpError, execCollect, normalizeRel, type ExecResult } from './util.ts';

const cache = new Map<string, { at: number; value: GitStatus }>();
const CACHE_MS = 1200;

/** Diff/log output caps keep a giant file from stalling the server. */
const MAX_DIFF_BYTES = 2 * 1024 * 1024;
const MAX_HUNK_DIFF_BYTES = 4 * 1024 * 1024;
const MAX_SHOW_BYTES = 4 * 1024 * 1024;
const MAX_ERROR_CHARS = 1600;
const REMOTE_TIMEOUT_MS = 60_000;

/**
 * Every index/worktree mutation goes through this queue. Git itself uses
 * .git/index.lock; running our own commands one at a time avoids creating one
 * from two of our requests at once.
 */
let gitQueue: Promise<unknown> = Promise.resolve();
function withGitLock<T>(fn: () => Promise<T>): Promise<T> {
  const run = gitQueue.then(fn, fn);
  gitQueue = run.then(
    () => undefined,
    () => undefined,
  );
  return run;
}

function gitEnv(): NodeJS.ProcessEnv {
  return {
    GIT_OPTIONAL_LOCKS: '0',
    GIT_TERMINAL_PROMPT: '0',
    GIT_LITERAL_PATHSPECS: '1',
    GIT_MERGE_AUTOEDIT: 'no',
    LC_ALL: 'C',
    LANG: 'C',
  };
}

async function runGit(
  root: string,
  args: string[],
  options: { input?: string | Buffer; timeoutMs?: number; cwd?: string; maxBytes?: number } = {},
) {
  const git = findGit();
  if (!git) throw new HttpError(500, '未找到 git 可执行文件', 'NO_GIT');
  return await execCollect(git, args, {
    cwd: options.cwd || root,
    env: gitEnv(),
    input: options.input,
    timeoutMs: options.timeoutMs ?? 20_000,
    maxBytes: options.maxBytes,
  });
}

export function invalidateGit(root: string): void {
  cache.delete(root);
}

/* ----------------------------- validation ------------------------------ */

const MAX_BRANCH_CHARS = 255;
const MAX_PATCH_CHARS = MAX_HUNK_DIFF_BYTES;

/** Reject anything git could read as an option or an illegal ref. */
export function assertBranchName(input: unknown): string {
  if (typeof input !== 'string' || !input) throw new HttpError(400, '缺少分支名', 'BAD_BRANCH');
  const branch = input;
  if (branch !== branch.trim()) throw new HttpError(400, '分支名不能包含首尾空白', 'BAD_BRANCH');
  if (branch.length > MAX_BRANCH_CHARS) throw new HttpError(400, '分支名过长', 'BAD_BRANCH');
  if (branch.startsWith('-') || branch.startsWith('/')) {
    throw new HttpError(400, '非法的分支名', 'BAD_BRANCH');
  }
  if (branch.endsWith('/') || branch.endsWith('.') || branch.endsWith('.lock')) {
    throw new HttpError(400, '非法的分支名', 'BAD_BRANCH');
  }
  if (branch.includes('..') || branch.includes('//') || branch.includes('@{') || branch.includes('\\')) {
    throw new HttpError(400, '非法的分支名', 'BAD_BRANCH');
  }
  if (/[\x00-\x20\x7f~^:?*[\]]/.test(branch)) {
    throw new HttpError(400, '非法的分支名', 'BAD_BRANCH');
  }
  if (branch.split('/').some((part) => !part || part.startsWith('.'))) {
    throw new HttpError(400, '非法的分支名', 'BAD_BRANCH');
  }
  return branch;
}

/** Workspace-relative path with the stricter T03 rules (- prefix, traversal, NUL). */
export function assertGitPath(input: unknown): string {
  if (typeof input !== 'string' || !input.trim()) throw new HttpError(400, '缺少文件路径', 'BAD_PATH');
  const rel = normalizeRel(input);
  if (!rel) throw new HttpError(400, '缺少文件路径', 'BAD_PATH');
  if (rel.startsWith('-')) throw new HttpError(400, '非法的文件路径', 'BAD_PATH');
  return rel;
}

/** Only full/short object names and HEAD: no revision ranges or flag injection. */
export function assertCommitRev(input: unknown): string {
  if (typeof input !== 'string' || !input.trim()) throw new HttpError(400, '缺少提交版本', 'BAD_REV');
  const rev = input.trim();
  if (rev === 'HEAD') return rev;
  if (!/^[0-9a-f]{4,40}$/i.test(rev)) throw new HttpError(400, '非法的提交版本', 'BAD_REV');
  return rev;
}

function clampLimit(value: unknown, fallback: number, max: number): number {
  const n = typeof value === 'number' ? value : Number(value);
  if (!Number.isFinite(n)) return fallback;
  return Math.max(1, Math.min(max, Math.floor(n)));
}

/* --------------------------- error rendering --------------------------- */

/** Strip credentials embedded in URLs and query strings before showing stderr. */
export function redactGitOutput(text: string): string {
  return text
    .replace(/([a-z][a-z0-9+.-]*:\/\/)([^/\s@]+)@/gi, '$1***@')
    .replace(/([?&](?:access_token|private_token|oauth2_token|token)=)[^&\s]+/gi, '$1***');
}

function truncateText(text: string, max: number): string {
  if (text.length <= max) return text;
  return text.slice(0, max) + '…';
}

function summarizeOutput(res: ExecResult): string {
  const raw = (res.stdout || res.stderr || '').replace(/\r/g, '').trim();
  return truncateText(redactGitOutput(raw), 2000);
}

function gitFailure(res: ExecResult, fallback: string): HttpError {
  const raw = (res.stderr || res.stdout || '').replace(/\r/g, '').trim();
  let message = raw ? truncateText(redactGitOutput(raw), MAX_ERROR_CHARS) : fallback;
  if (/index\.lock/i.test(raw)) {
    message +=
      '\n提示：检测到 .git/index.lock。可能有另一个 git 进程正在运行；确认没有后手动删除该锁文件再重试（本服务不会自动删除）。';
  }
  return new HttpError(400, message, 'GIT_FAILED');
}

function remoteFailure(res: ExecResult, fallback: string): HttpError {
  if (
    /could not read Username|Authentication failed|Permission denied \(publickey\)|terminal prompts disabled|No such device or address/i.test(
      res.stderr,
    )
  ) {
    return new HttpError(
      400,
      `${truncateText(redactGitOutput(res.stderr.trim()), MAX_ERROR_CHARS) || fallback}\n提示：无法完成认证。请先配置 SSH agent 或已有 credential helper；服务端不会保存凭据。`,
      'GIT_AUTH',
    );
  }
  return gitFailure(res, fallback);
}

function mapTimeout(err: unknown): never {
  if (err instanceof HttpError && err.code === 'TIMEOUT') {
    throw new HttpError(504, '远端 Git 操作超时（60 秒）。请检查网络、SSH agent 或 credential helper。', 'GIT_TIMEOUT');
  }
  throw err;
}

/* ------------------------------- hunk diff ------------------------------ */

interface ParsedHunk extends Omit<GitHunk, 'index'> {
  /** Raw lines belonging to this hunk, without a trailing newline. */
  lines: string[];
}

function parseHunkHeader(header: string): Pick<GitHunk, 'oldStart' | 'oldLines' | 'newStart' | 'newLines'> {
  const match = header.match(/^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/);
  if (!match) return { oldStart: 0, oldLines: 0, newStart: 0, newLines: 0 };
  return {
    oldStart: Number(match[1]),
    oldLines: match[2] === undefined ? 1 : Number(match[2]),
    newStart: Number(match[3]),
    newLines: match[4] === undefined ? 1 : Number(match[4]),
  };
}

function splitHunks(diff: string): ParsedHunk[] {
  if (!diff.trim()) return [];
  const lines = diff.split('\n');
  if (lines.length && lines[lines.length - 1] === '') lines.pop();
  const header: string[] = [];
  let i = 0;
  while (i < lines.length && !lines[i].startsWith('@@')) {
    header.push(lines[i]);
    i += 1;
  }
  const hunks: ParsedHunk[] = [];
  while (i < lines.length) {
    if (!lines[i].startsWith('@@')) {
      i += 1;
      continue;
    }
    const hunkHeader = lines[i];
    i += 1;
    const body: string[] = [];
    while (i < lines.length && !lines[i].startsWith('@@')) {
      body.push(lines[i]);
      i += 1;
    }
    hunks.push({
      header: hunkHeader,
      ...parseHunkHeader(hunkHeader),
      lines: body,
      patch: [...header, hunkHeader, ...body].join('\n') + '\n',
    });
  }
  return hunks;
}

async function collectHunks(root: string, rel: string, staged: boolean): Promise<GitHunks> {
  const args = [
    '-c',
    'core.quotepath=false',
    'diff',
    '--no-color',
    '--no-ext-diff',
    '--unified=0',
    '--relative',
  ];
  if (staged) args.push('--cached');
  args.push('--', rel);
  const res = await runGit(root, args, { timeoutMs: 30_000, maxBytes: MAX_HUNK_DIFF_BYTES + 1 });
  if (res.code !== 0) throw gitFailure(res, 'git diff 失败');
  if (res.truncated || res.stdout.length > MAX_HUNK_DIFF_BYTES) {
    throw new HttpError(413, '文件差异过大，无法按 hunk 操作', 'GIT_DIFF_TOO_LARGE');
  }
  let diff = res.stdout;
  let binary = /^Binary files /m.test(diff) || /^GIT binary patch$/m.test(diff);
  if (!diff && !staged) {
    const untracked = await untrackedDiff(root, rel);
    if (untracked) {
      diff = untracked.diff;
      binary = untracked.binary;
    }
  }
  if (binary) return { path: rel, staged, hunks: [], binary: true, truncated: false };
  const hunks = splitHunks(diff).map((hunk, index) => ({
    index,
    header: hunk.header,
    patch: hunk.patch,
    oldStart: hunk.oldStart,
    oldLines: hunk.oldLines,
    newStart: hunk.newStart,
    newLines: hunk.newLines,
  }));
  return { path: rel, staged, hunks, binary: false, truncated: false };
}

/**
 * Pick the server-generated hunk the client asked for. A client `patch` is
 * never applied as-is: it must byte-match a patch this server just produced,
 * which also acts as an optimistic-concurrency check.
 */
function selectHunk(hunks: GitHunk[], index: unknown, patch: unknown): GitHunk {
  let selected: GitHunk | undefined;
  if (typeof index === 'number' && Number.isInteger(index)) {
    selected = hunks.find((hunk) => hunk.index === index);
    if (!selected) throw new HttpError(409, '该 hunk 已不存在，请刷新后重试', 'HUNK_GONE');
  } else if (index !== undefined && index !== null) {
    throw new HttpError(400, 'hunk index 非法', 'BAD_HUNK');
  }
  if (typeof patch === 'string' && patch) {
    if (patch.length > MAX_PATCH_CHARS) throw new HttpError(400, 'patch 过大', 'BAD_HUNK');
    const matched = hunks.find((hunk) => hunk.patch === patch);
    if (!matched) throw new HttpError(409, '提交的 patch 与当前差异不匹配，请刷新后重试', 'HUNK_STALE');
    if (selected && selected.patch !== matched.patch) {
      throw new HttpError(409, 'hunk 内容已变化，请刷新后重试', 'HUNK_STALE');
    }
    selected = selected || matched;
  }
  if (!selected) throw new HttpError(400, '缺少 hunk index 或 patch', 'BAD_HUNK');
  return selected;
}

async function applyHunkPatch(root: string, patch: string, reverse: boolean): Promise<void> {
  const args = ['apply', '--cached', '--unidiff-zero', '--whitespace=nowarn'];
  if (reverse) args.push('-R');
  args.push('-');
  const res = await runGit(root, args, { input: patch, timeoutMs: 20_000 });
  if (res.code !== 0) throw gitFailure(res, reverse ? '取消暂存 hunk 失败' : '暂存 hunk 失败');
}

/* ------------------------------- branches ------------------------------- */

async function listLocalBranches(root: string): Promise<string[]> {
  const res = await runGit(root, ['for-each-ref', '--format=%(refname:short)', 'refs/heads']);
  if (res.code !== 0) throw gitFailure(res, 'git for-each-ref 失败');
  return res.stdout
    .split('\n')
    .map((line) => line.trim())
    .filter(Boolean);
}

async function currentUpstream(root: string): Promise<string | null> {
  const res = await runGit(root, ['rev-parse', '--abbrev-ref', '--symbolic-full-name', '@{upstream}']);
  if (res.code !== 0) return null;
  const value = res.stdout.trim();
  return value && value !== '@{upstream}' ? value : null;
}

async function firstRemote(root: string): Promise<string | null> {
  const res = await runGit(root, ['remote']);
  if (res.code !== 0) return null;
  const value = res.stdout
    .split('\n')
    .map((line) => line.trim())
    .find(Boolean);
  return value || null;
}

async function requireRemote(root: string): Promise<string> {
  const remote = await firstRemote(root);
  if (!remote) {
    throw new HttpError(400, '当前仓库没有配置远端，无法执行远端操作。', 'NO_REMOTE');
  }
  return remote;
}

export async function gitStatus(root: string, fresh = false): Promise<GitStatus> {
  const cached = cache.get(root);
  if (!fresh && cached && Date.now() - cached.at < CACHE_MS) return cached.value;

  const empty: GitStatus = {
    isRepo: false,
    root: null,
    branch: null,
    ahead: 0,
    behind: 0,
    files: [],
  };
  const top = await runGit(root, ['rev-parse', '--show-toplevel']).catch((err: unknown) => {
    return { code: 1, stdout: '', stderr: err instanceof Error ? err.message : String(err), truncated: false };
  });
  if (top.code !== 0) {
    const value = { ...empty, error: top.stderr.trim() || '不是 git 仓库' };
    cache.set(root, { at: Date.now(), value });
    return value;
  }
  const repoRoot = top.stdout.trim();
  const res = await runGit(root, [
    '-c',
    'core.quotepath=false',
    'status',
    '--porcelain=v2',
    '--branch',
    '-z',
    '--untracked-files=all',
  ]);
  if (res.code !== 0) {
    const value = { ...empty, error: res.stderr.trim() || 'git status 失败' };
    cache.set(root, { at: Date.now(), value });
    return value;
  }

  const files: GitFile[] = [];
  let branch: string | null = null;
  let ahead = 0;
  let behind = 0;
  const tokens = res.stdout.split('\0');
  for (let i = 0; i < tokens.length; i += 1) {
    const line = tokens[i];
    if (!line) continue;
    if (line.startsWith('# ')) {
      if (line.startsWith('# branch.head ')) {
        const value = line.slice('# branch.head '.length).trim();
        branch = value === '(detached)' ? 'detached' : value;
      } else if (line.startsWith('# branch.ab ')) {
        const m = line.match(/\+(\d+)\s+-(\d+)/);
        if (m) {
          ahead = Number(m[1]);
          behind = Number(m[2]);
        }
      }
      continue;
    }
    if (line.startsWith('? ')) {
      const p = line.slice(2);
      files.push(makeFile(root, p, '?', '.', 'untracked'));
      continue;
    }
    if (line.startsWith('1 ')) {
      const parts = line.split(' ');
      const xy = parts[1] || '..';
      const p = parts.slice(8).join(' ');
      files.push(makeFile(root, p, xy[0], xy[1], kindFor(xy[0], xy[1])));
      continue;
    }
    if (line.startsWith('2 ')) {
      const parts = line.split(' ');
      const xy = parts[1] || '..';
      const p = parts.slice(9).join(' ');
      const orig = tokens[i + 1] || undefined;
      i += 1;
      const file = makeFile(root, p, xy[0], xy[1], kindFor(xy[0], xy[1]));
      if (orig) file.origPath = orig;
      files.push(file);
      continue;
    }
    if (line.startsWith('u ')) {
      const parts = line.split(' ');
      const xy = parts[1] || 'UU';
      const p = parts.slice(10).join(' ');
      files.push(makeFile(root, p, xy[0], xy[1], 'conflicted'));
      continue;
    }
  }
  files.sort((a, b) => a.path.localeCompare(b.path));
  const value: GitStatus = {
    isRepo: true,
    root: repoRoot,
    branch,
    ahead,
    behind,
    files,
  };
  cache.set(root, { at: Date.now(), value });
  return value;
}

function kindFor(x: string, y: string): GitChangeKind {
  const both = x + y;
  if (both.includes('U')) return 'conflicted';
  if (x === 'R' || y === 'R') return 'renamed';
  if (x === 'C' || y === 'C') return 'copied';
  if (x === 'A' || y === 'A') return 'added';
  if (x === 'D' || y === 'D') return 'deleted';
  return 'modified';
}

function makeFile(workspaceRoot: string, p: string, index: string, worktree: string, kind: GitChangeKind): GitFile {
  const staged = index !== '.' && index !== '?' && index !== ' ';
  const unstaged = worktree !== '.' && worktree !== ' ' && worktree !== '?';
  const label = worktree !== '.' && worktree !== ' ' ? worktree : index !== '.' && index !== ' ' ? index : '?';
  return {
    path: p,
    absPath: path.join(workspaceRoot, p),
    index,
    worktree,
    staged,
    unstaged,
    kind,
    label: label === '?' ? 'U' : label,
  };
}

export async function gitDiff(workspaceRoot: string, rel: string, staged: boolean): Promise<GitDiff> {
  const safeRel = normalizeRel(rel);
  if (!safeRel) throw new HttpError(400, '缺少文件路径', 'BAD_PATH');
  const args = [
    '-c',
    'core.quotepath=false',
    'diff',
    '--no-color',
    '--no-ext-diff',
    '--unified=3',
    '--relative',
  ];
  if (staged) args.push('--cached');
  args.push('--', safeRel);
  const res = await runGit(workspaceRoot, args);
  if (res.code !== 0) {
    throw new HttpError(400, res.stderr.trim() || 'git diff 失败', 'GIT_FAILED', {}, {
      detail: (res.stderr.trim() || 'git diff').slice(0, 400),
    });
  }
  let diff = res.stdout;
  let binary = /^Binary files /m.test(diff) || /^GIT binary patch$/m.test(diff);
  if (!diff && !staged) {
    const untracked = await untrackedDiff(workspaceRoot, safeRel);
    if (untracked) {
      diff = untracked.diff;
      binary = untracked.binary;
    }
  }
  const truncated = res.truncated || diff.length > 2 * 1024 * 1024;
  if (diff.length > 2 * 1024 * 1024) diff = diff.slice(0, 2 * 1024 * 1024);
  return { path: safeRel, staged, diff, binary, truncated };
}

async function untrackedDiff(root: string, rel: string): Promise<{ diff: string; binary: boolean } | null> {
  const abs = path.join(root, rel);
  let stat;
  try {
    stat = await fsp.stat(abs);
  } catch {
    return null;
  }
  if (!stat.isFile()) return null;
  if (stat.size > 1024 * 1024) {
    return { diff: `Binary file ${rel} (${stat.size} bytes, too large to preview)`, binary: true };
  }
  const buf = await fsp.readFile(abs);
  if (buf.includes(0)) return { diff: `Binary file ${rel}`, binary: true };
  const text = buf.toString('utf8');
  const lines = text.split(/\r?\n/);
  if (lines.length && lines[lines.length - 1] === '') lines.pop();
  const body = lines.map((l) => '+' + l).join('\n');
  const hasFinalNewline = text === '' || /\r?\n$/.test(text);
  const hunk = lines.length
    ? `@@ -0,0 +1,${lines.length} @@\n${body}\n${hasFinalNewline ? '' : '\\ No newline at end of file\n'}`
    : '';
  return {
    diff:
      `diff --git a/${rel} b/${rel}\n` +
      `new file mode 100644\n` +
      `--- /dev/null\n` +
      `+++ b/${rel}\n` +
      hunk,
    binary: false,
  };
}

function assertPaths(paths: unknown): string[] {
  if (!Array.isArray(paths) || paths.length === 0) throw new HttpError(400, '缺少文件列表', 'BAD_PATHS');
  if (paths.length > 500) throw new HttpError(400, '一次操作的文件过多', 'BAD_PATHS');
  return paths.map((p) => {
    if (typeof p !== 'string') throw new HttpError(400, '非法路径', 'BAD_PATH');
    const rel = normalizeRel(p);
    if (!rel) throw new HttpError(400, '非法路径', 'BAD_PATH');
    return rel;
  });
}

function nulInput(paths: string[]): string {
  return paths.join('\0') + '\0';
}

export async function gitStage(workspaceRoot: string, paths: unknown): Promise<void> {
  const list = assertPaths(paths);
  await withGitLock(async () => {
    const res = await runGit(workspaceRoot, ['add', '--pathspec-from-file=-', '--pathspec-file-nul'], {
      input: nulInput(list),
    });
    if (res.code !== 0) {
      throw new HttpError(400, res.stderr.trim() || 'git add 失败', 'GIT_FAILED', {}, {
        detail: (res.stderr.trim() || 'git add').slice(0, 400),
      });
    }
    invalidateGit(workspaceRoot);
  });
}

export async function gitUnstage(workspaceRoot: string, paths: unknown): Promise<void> {
  const list = assertPaths(paths);
  await withGitLock(async () => {
    let res = await runGit(
      workspaceRoot,
      ['restore', '--staged', '--pathspec-from-file=-', '--pathspec-file-nul'],
      { input: nulInput(list) },
    );
    if (res.code !== 0 && /HEAD/i.test(res.stderr)) {
      res = await runGit(workspaceRoot, ['rm', '--cached', '-r', '--pathspec-from-file=-', '--pathspec-file-nul'], {
        input: nulInput(list),
      });
    }
    if (res.code !== 0) {
      throw new HttpError(400, res.stderr.trim() || 'git restore --staged 失败', 'GIT_FAILED', {}, {
        detail: (res.stderr.trim() || 'git restore --staged').slice(0, 400),
      });
    }
    invalidateGit(workspaceRoot);
  });
}

export async function gitCommit(workspaceRoot: string, message: unknown): Promise<string> {
  if (typeof message !== 'string' || !message.trim()) throw new HttpError(400, '提交信息不能为空', 'BAD_MESSAGE');
  if (message.length > 10_000) throw new HttpError(400, '提交信息过长', 'BAD_MESSAGE');
  return withGitLock(async () => {
    const res = await runGit(workspaceRoot, ['commit', '-F', '-'], { input: message });
    if (res.code !== 0) {
      throw new HttpError(400, res.stderr.trim() || res.stdout.trim() || 'git commit 失败', 'GIT_FAILED', {}, {
        detail: (res.stderr.trim() || res.stdout.trim() || 'git commit').slice(0, 400),
      });
    }
    invalidateGit(workspaceRoot);
    return res.stdout.trim();
  });
}

export async function gitDiscard(workspaceRoot: string, paths: unknown): Promise<void> {
  const list = assertPaths(paths);
  await withGitLock(async () => {
    const status = await gitStatus(workspaceRoot, true);
    const untracked = new Set(status.files.filter((f) => f.kind === 'untracked').map((f) => f.path));
    const tracked = list.filter((p) => !untracked.has(p));
    const remove = list.filter((p) => untracked.has(p));
    if (tracked.length) {
      const res = await runGit(
        workspaceRoot,
        ['restore', '--worktree', '--pathspec-from-file=-', '--pathspec-file-nul'],
        { input: nulInput(tracked) },
      );
      if (res.code !== 0) {
        throw new HttpError(400, res.stderr.trim() || 'git restore 失败', 'GIT_FAILED', {}, {
          detail: (res.stderr.trim() || 'git restore').slice(0, 400),
        });
      }
    }
    if (remove.length) {
      // git clean has no --pathspec-from-file on older Git versions; pass paths as
      // argv (no shell) after `--`, with GIT_LITERAL_PATHSPECS disabling glob magic.
      const res = await runGit(workspaceRoot, ['clean', '-f', '-d', '--', ...remove]);
      if (res.code !== 0) {
        throw new HttpError(400, res.stderr.trim() || 'git clean 失败', 'GIT_FAILED', {}, {
          detail: (res.stderr.trim() || 'git clean').slice(0, 400),
        });
      }
    }
    invalidateGit(workspaceRoot);
  });
}

/* ----------------------------- workflow API ----------------------------- */

export async function gitBranches(root: string): Promise<GitBranches> {
  const status = await gitStatus(root, false);
  if (!status.isRepo) {
    return { current: null, locals: [], ahead: 0, behind: 0, detached: false, upstream: null, remote: null };
  }
  const [locals, upstream, remote] = await Promise.all([
    listLocalBranches(root),
    currentUpstream(root),
    firstRemote(root),
  ]);
  return {
    current: status.branch,
    locals,
    ahead: status.ahead,
    behind: status.behind,
    detached: status.branch === 'detached',
    upstream,
    remote,
  };
}

export async function gitLog(root: string, limitInput?: unknown): Promise<GitCommit[]> {
  const limit = clampLimit(limitInput ?? 20, 20, 100);
  const res = await runGit(
    root,
    [
      '-c',
      'log.showSignature=false',
      'log',
      '-n',
      String(limit),
      '--no-color',
      '--format=%H%x00%h%x00%aI%x00%an%x00%s%x00',
    ],
    { timeoutMs: 20_000, maxBytes: 2 * 1024 * 1024 },
  );
  if (res.code !== 0) {
    if (/does not have any commits|bad default revision|ambiguous argument|unknown revision/i.test(res.stderr)) return [];
    throw gitFailure(res, 'git log 失败');
  }
  const parts = res.stdout.split('\0');
  const commits: GitCommit[] = [];
  for (let i = 0; i + 4 < parts.length; i += 5) {
    const [hash, shortHash, date, author, subject] = parts.slice(i, i + 5);
    if (!hash) break;
    commits.push({ hash, shortHash, date, author, subject });
  }
  return commits;
}

export async function gitSwitch(root: string, branchInput: unknown): Promise<GitStatus> {
  const branch = assertBranchName(branchInput);
  return withGitLock(async () => {
    const status = await gitStatus(root, true);
    if (!status.isRepo) throw new HttpError(400, '不是 git 仓库', 'NOT_REPO');
    if (status.branch === branch) return status;
    const locals = await listLocalBranches(root);
    if (!locals.includes(branch)) throw new HttpError(404, `本地分支不存在：${branch}`, 'NO_BRANCH');
    if (status.files.length) {
      throw new HttpError(
        409,
        `工作区有 ${status.files.length} 个未提交的更改，已阻止切换分支。请先提交、暂存或放弃这些更改。`,
        'DIRTY_WORKTREE',
      );
    }
    const res = await runGit(root, ['switch', branch], { timeoutMs: 30_000 });
    if (res.code !== 0) throw gitFailure(res, 'git switch 失败');
    invalidateGit(root);
    return await gitStatus(root, true);
  });
}

export async function gitShow(root: string, revInput: unknown): Promise<GitCommitDiff> {
  const rev = assertCommitRev(revInput);
  const meta = await runGit(
    root,
    ['show', '-s', '--no-color', '--format=%H%x00%h%x00%aI%x00%an%x00%s', rev],
    { timeoutMs: 20_000 },
  );
  if (meta.code !== 0) throw gitFailure(meta, 'git show 失败');
  const [hash, shortHash, date, author, subject] = meta.stdout.replace(/\n$/, '').split('\0');
  const res = await runGit(
    root,
    ['show', '--format=', '--patch', '--no-color', '--no-ext-diff', '--find-renames=50%', rev],
    { timeoutMs: 30_000, maxBytes: MAX_SHOW_BYTES + 1 },
  );
  if (res.code !== 0) throw gitFailure(res, 'git show 失败');
  let diff = res.stdout;
  const binary = /^Binary files /m.test(diff) || /^GIT binary patch$/m.test(diff);
  const truncated = res.truncated || diff.length > MAX_DIFF_BYTES;
  if (diff.length > MAX_DIFF_BYTES) diff = diff.slice(0, MAX_DIFF_BYTES);
  return {
    hash: hash || rev,
    shortHash: shortHash || rev.slice(0, 7),
    author: author || '',
    date: date || '',
    subject: subject || '',
    diff,
    binary,
    truncated,
  };
}

export async function gitHunks(root: string, relInput: unknown, staged: boolean): Promise<GitHunks> {
  const rel = assertGitPath(relInput);
  return collectHunks(root, rel, staged);
}

export async function gitStageHunk(
  root: string,
  pathInput: unknown,
  options: { index?: unknown; patch?: unknown },
): Promise<void> {
  const rel = assertGitPath(pathInput);
  await withGitLock(async () => {
    const data = await collectHunks(root, rel, false);
    if (data.binary) throw new HttpError(400, '二进制文件不支持按 hunk 暂存', 'BINARY');
    if (!data.hunks.length) throw new HttpError(409, '没有可暂存的 hunk，请刷新后重试', 'NO_HUNKS');
    const hunk = selectHunk(data.hunks, options.index, options.patch);
    await applyHunkPatch(root, hunk.patch, false);
    invalidateGit(root);
  });
}

export async function gitUnstageHunk(
  root: string,
  pathInput: unknown,
  options: { index?: unknown; patch?: unknown },
): Promise<void> {
  const rel = assertGitPath(pathInput);
  await withGitLock(async () => {
    const data = await collectHunks(root, rel, true);
    if (data.binary) throw new HttpError(400, '二进制文件不支持按 hunk 取消暂存', 'BINARY');
    if (!data.hunks.length) throw new HttpError(409, '没有可取消暂存的 hunk，请刷新后重试', 'NO_HUNKS');
    const hunk = selectHunk(data.hunks, options.index, options.patch);
    await applyHunkPatch(root, hunk.patch, true);
    invalidateGit(root);
  });
}

export async function gitFetch(root: string): Promise<string> {
  return withGitLock(async () => {
    try {
      await requireRemote(root);
      const res = await runGit(root, ['fetch', '--prune', '--no-recurse-submodules'], {
        timeoutMs: REMOTE_TIMEOUT_MS,
        maxBytes: 2 * 1024 * 1024,
      });
      if (res.code !== 0) throw remoteFailure(res, 'git fetch 失败');
      invalidateGit(root);
      return summarizeOutput(res);
    } catch (err) {
      mapTimeout(err);
    }
  });
}

export async function gitPull(root: string): Promise<string> {
  return withGitLock(async () => {
    try {
      await requireRemote(root);
      const status = await gitStatus(root, true);
      if (!status.branch || status.branch === 'detached') {
        throw new HttpError(400, 'detached HEAD 不能执行 pull', 'DETACHED');
      }
      if (status.files.length) {
        throw new HttpError(
          409,
          `工作区有 ${status.files.length} 个未提交的更改，已阻止拉取。请先提交或放弃这些更改。`,
          'DIRTY_WORKTREE',
        );
      }
      const upstream = await currentUpstream(root);
      if (!upstream) {
        throw new HttpError(400, '当前分支没有上游分支，无法 pull。请先设置 upstream。', 'NO_UPSTREAM');
      }
      const res = await runGit(root, ['pull', '--ff-only', '--no-rebase', '--no-edit'], {
        timeoutMs: REMOTE_TIMEOUT_MS,
        maxBytes: 2 * 1024 * 1024,
      });
      if (res.code !== 0) {
        const raw = `${res.stderr}\n${res.stdout}`;
        if (/not possible to fast-forward|diverging branches|fatal: Not possible/i.test(raw)) {
          throw new HttpError(
            409,
            '无法快进合并：本地分支与远端已经分叉。请手动 rebase/merge 后再试。',
            'NOT_FAST_FORWARD',
          );
        }
        throw remoteFailure(res, 'git pull 失败');
      }
      invalidateGit(root);
      return summarizeOutput(res);
    } catch (err) {
      mapTimeout(err);
    }
  });
}

export async function gitPush(root: string): Promise<string> {
  return withGitLock(async () => {
    try {
      const remote = await requireRemote(root);
      const status = await gitStatus(root, true);
      const upstream = await currentUpstream(root);
      let args: string[];
      if (upstream) {
        args = ['push'];
      } else {
        if (!status.branch || status.branch === 'detached') {
          throw new HttpError(400, 'detached HEAD 不能 push', 'DETACHED');
        }
        args = ['push', '--set-upstream', remote, assertBranchName(status.branch)];
      }
      const res = await runGit(root, args, {
        timeoutMs: REMOTE_TIMEOUT_MS,
        maxBytes: 2 * 1024 * 1024,
      });
      if (res.code !== 0) throw remoteFailure(res, 'git push 失败');
      invalidateGit(root);
      return summarizeOutput(res);
    } catch (err) {
      mapTimeout(err);
    }
  });
}
