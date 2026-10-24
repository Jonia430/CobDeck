import fsp from 'node:fs/promises';
import path from 'node:path';
import type { GitChangeKind, GitDiff, GitFile, GitStatus } from '../shared/types.ts';
import { findGit, HttpError, execCollect, normalizeRel } from './util.ts';

const cache = new Map<string, { at: number; value: GitStatus }>();
const CACHE_MS = 1200;

function gitEnv(): NodeJS.ProcessEnv {
  return {
    GIT_OPTIONAL_LOCKS: '0',
    GIT_TERMINAL_PROMPT: '0',
    GIT_LITERAL_PATHSPECS: '1',
    LC_ALL: 'C',
    LANG: 'C',
  };
}

async function runGit(
  root: string,
  args: string[],
  options: { input?: string | Buffer; timeoutMs?: number; cwd?: string } = {},
) {
  const git = findGit();
  if (!git) throw new HttpError(500, '未找到 git 可执行文件', 'NO_GIT');
  return await execCollect(git, args, {
    cwd: options.cwd || root,
    env: gitEnv(),
    input: options.input,
    timeoutMs: options.timeoutMs ?? 20_000,
  });
}

export function invalidateGit(root: string): void {
  cache.delete(root);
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
  return {
    diff:
      `diff --git a/${rel} b/${rel}\n` +
      `new file mode 100644\n` +
      `--- /dev/null\n` +
      `+++ b/${rel}\n` +
      `@@ -0,0 +1,${lines.length} @@\n` +
      body +
      (body ? '\n' : ''),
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
  const res = await runGit(workspaceRoot, ['add', '--pathspec-from-file=-', '--pathspec-file-nul'], {
    input: nulInput(list),
  });
  if (res.code !== 0) {
    throw new HttpError(400, res.stderr.trim() || 'git add 失败', 'GIT_FAILED', {}, {
      detail: (res.stderr.trim() || 'git add').slice(0, 400),
    });
  }
  invalidateGit(workspaceRoot);
}

export async function gitUnstage(workspaceRoot: string, paths: unknown): Promise<void> {
  const list = assertPaths(paths);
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
}

export async function gitCommit(workspaceRoot: string, message: unknown): Promise<string> {
  if (typeof message !== 'string' || !message.trim()) throw new HttpError(400, '提交信息不能为空', 'BAD_MESSAGE');
  if (message.length > 10_000) throw new HttpError(400, '提交信息过长', 'BAD_MESSAGE');
  const res = await runGit(workspaceRoot, ['commit', '-F', '-'], { input: message });
  if (res.code !== 0) {
    throw new HttpError(400, res.stderr.trim() || res.stdout.trim() || 'git commit 失败', 'GIT_FAILED', {}, {
      detail: (res.stderr.trim() || res.stdout.trim() || 'git commit').slice(0, 400),
    });
  }
  invalidateGit(workspaceRoot);
  return res.stdout.trim();
}

export async function gitDiscard(workspaceRoot: string, paths: unknown): Promise<void> {
  const list = assertPaths(paths);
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
}
