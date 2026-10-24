import assert from 'node:assert/strict';
import fsp from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import test, { after } from 'node:test';
import {
  assertBranchName,
  assertCommitRev,
  assertGitPath,
  gitBranches,
  gitFetch,
  gitHunks,
  gitLog,
  gitPull,
  gitPush,
  gitShow,
  gitStageHunk,
  gitSwitch,
  gitUnstageHunk,
  invalidateGit,
  redactGitOutput,
} from './git.ts';
import { HttpError, execCollect, findGit } from './util.ts';

const GIT = findGit();
assert.ok(GIT, 'git executable is required for these tests');
const GIT_BIN: string = GIT;

const repoDirs: string[] = [];

// Keep the host's git config (signing, autocrlf, hooks) out of the fixtures.
Object.assign(process.env, {
  GIT_AUTHOR_NAME: 'Hive Test',
  GIT_AUTHOR_EMAIL: 'hive-test@example.com',
  GIT_COMMITTER_NAME: 'Hive Test',
  GIT_COMMITTER_EMAIL: 'hive-test@example.com',
  GIT_TERMINAL_PROMPT: '0',
  GIT_CONFIG_NOSYSTEM: '1',
  GIT_CONFIG_COUNT: '2',
  GIT_CONFIG_KEY_0: 'core.autocrlf',
  GIT_CONFIG_VALUE_0: 'false',
  GIT_CONFIG_KEY_1: 'commit.gpgsign',
  GIT_CONFIG_VALUE_1: 'false',
});

interface GitResult {
  code: number;
  stdout: string;
  stderr: string;
  truncated: boolean;
}

async function rawGit(cwd: string, args: string[], input?: string | Buffer): Promise<GitResult> {
  const result = await execCollect(GIT_BIN, args, { cwd, input, timeoutMs: 30_000 });
  assert.equal(result.code, 0, `git ${args.join(' ')} failed (${result.code}): ${result.stderr}`);
  invalidateGit(cwd);
  return result;
}

async function initRepo(): Promise<string> {
  const dir = await fsp.mkdtemp(path.join(os.tmpdir(), 'hive-git-'));
  repoDirs.push(dir);
  await rawGit(dir, ['init', '-q', '-b', 'main']);
  await rawGit(dir, ['config', 'user.name', 'Hive Test']);
  await rawGit(dir, ['config', 'user.email', 'hive-test@example.com']);
  return dir;
}

async function initBareRepo(): Promise<string> {
  const dir = await fsp.mkdtemp(path.join(os.tmpdir(), 'hive-git-bare-'));
  repoDirs.push(dir);
  await rawGit(dir, ['init', '--bare', '-q', '-b', 'main']);
  return dir;
}

async function write(dir: string, rel: string, text: string): Promise<void> {
  const abs = path.join(dir, ...rel.split('/'));
  await fsp.mkdir(path.dirname(abs), { recursive: true });
  await fsp.writeFile(abs, text.replace(/\r\n/g, '\n'), 'utf8');
}

async function commitAll(dir: string, message: string): Promise<void> {
  await rawGit(dir, ['add', '-A']);
  await rawGit(dir, ['commit', '-q', '-m', message]);
}

function isHttpError(code: string, status?: number) {
  return (err: unknown): boolean =>
    err instanceof HttpError && err.code === code && (status === undefined || err.status === status);
}

after(async () => {
  for (const dir of repoDirs) {
    await fsp.rm(dir, { recursive: true, force: true, maxRetries: 3 }).catch(() => undefined);
  }
});

test('gitBranches lists local branches and gitSwitch changes the current branch', async () => {
  const dir = await initRepo();
  await write(dir, 'a.txt', 'one\n');
  await commitAll(dir, 'init');

  let branches = await gitBranches(dir);
  assert.equal(branches.current, 'main');
  assert.deepEqual(branches.locals.sort(), ['main']);
  assert.equal(branches.detached, false);
  assert.equal(branches.remote, null);
  assert.equal(branches.upstream, null);

  await rawGit(dir, ['switch', '-q', '-c', 'feature/one']);
  branches = await gitBranches(dir);
  assert.equal(branches.current, 'feature/one');
  assert.ok(branches.locals.includes('main'));
  assert.ok(branches.locals.includes('feature/one'));

  const status = await gitSwitch(dir, 'main');
  assert.equal(status.branch, 'main');
  assert.equal((await gitBranches(dir)).current, 'main');
});

test('gitSwitch rejects a dirty worktree and leaves branch and files untouched', async () => {
  const dir = await initRepo();
  await write(dir, 'a.txt', 'one\n');
  await commitAll(dir, 'init');
  await rawGit(dir, ['switch', '-q', '-c', 'other']);
  await rawGit(dir, ['switch', '-q', 'main']);
  await write(dir, 'a.txt', 'dirty\n');

  await assert.rejects(() => gitSwitch(dir, 'other'), isHttpError('DIRTY_WORKTREE', 409));
  assert.equal((await gitBranches(dir)).current, 'main');
  assert.equal(await fsp.readFile(path.join(dir, 'a.txt'), 'utf8'), 'dirty\n');
});

test('git path, revision and redaction helpers enforce T03 rules', () => {
  assert.equal(assertGitPath('src/a.ts'), 'src/a.ts');
  for (const unsafe of ['', '../secret', 'src/../../x', '-x', 'a\0b']) {
    assert.throws(
      () => assertGitPath(unsafe),
      (err: unknown) => err instanceof HttpError && err.code === 'BAD_PATH',
      `expected path ${JSON.stringify(unsafe)} to be rejected`,
    );
  }
  assert.equal(assertCommitRev('HEAD'), 'HEAD');
  assert.equal(assertCommitRev('deadbeef'), 'deadbeef');
  for (const unsafe of ['HEAD~1', '--all', 'main', 'a'.repeat(41)]) {
    assert.throws(
      () => assertCommitRev(unsafe),
      (err: unknown) => err instanceof HttpError && err.code === 'BAD_REV',
      `expected rev ${JSON.stringify(unsafe)} to be rejected`,
    );
  }
  const redacted = redactGitOutput(
    'fatal: unable to access https://user:secret@example.com/r.git?token=abc123',
  );
  assert.ok(!redacted.includes('secret'));
  assert.ok(!redacted.includes('abc123'));
  assert.ok(redacted.includes('https://***@example.com'));
});

test('assertBranchName rejects option-like and invalid refs', () => {
  const unsafe = [
    '',
    '-x',
    '--orphan',
    '../main',
    'a..b',
    'a b',
    'a@{b}',
    'foo\\bar',
    'foo//bar',
    '/foo',
    'foo/',
    'foo.lock',
    'foo~1',
    'foo:bar',
    'foo?',
    'foo*',
    'foo[bar]',
    'a\0b',
  ];
  for (const name of unsafe) {
    assert.throws(
      () => assertBranchName(name),
      (err: unknown) => err instanceof HttpError && err.status === 400 && err.code === 'BAD_BRANCH',
      `expected ${JSON.stringify(name)} to be rejected`,
    );
  }
  assert.equal(assertBranchName('feature/x-1'), 'feature/x-1');
  assert.equal(assertBranchName('修复/登录'), '修复/登录');
});

test('gitHunks stages and unstages single hunks from server-generated patches', async () => {
  const dir = await initRepo();
  const original = `${Array.from({ length: 30 }, (_, index) => `line ${index + 1}`).join('\n')}\n`;
  await write(dir, 'app.txt', original);
  await commitAll(dir, 'init');

  const changed = original.split('\n');
  changed[1] = 'line 2 changed';
  changed[15] = 'line 16 changed';
  await write(dir, 'app.txt', changed.join('\n'));

  let hunks = await gitHunks(dir, 'app.txt', false);
  assert.equal(hunks.binary, false);
  assert.equal(hunks.hunks.length, 2);
  assert.ok(hunks.hunks[0].patch.startsWith('diff --git a/app.txt b/app.txt\n'));
  assert.ok(hunks.hunks[0].patch.includes('-line 2\n'));
  assert.ok(hunks.hunks[0].patch.includes('+line 2 changed\n'));
  assert.ok(!hunks.hunks[0].patch.includes('line 16 changed'));
  assert.equal(hunks.hunks[0].oldStart, 2);
  assert.equal(hunks.hunks[1].oldStart, 16);

  // A patch that does not exactly match a server-generated hunk is refused.
  await assert.rejects(
    () => gitStageHunk(dir, 'app.txt', { index: 0, patch: `${hunks.hunks[0].patch}+evil\n` }),
    isHttpError('HUNK_STALE', 409),
  );
  await assert.rejects(() => gitStageHunk(dir, 'app.txt', { index: 99 }), isHttpError('HUNK_GONE', 409));

  await gitStageHunk(dir, 'app.txt', { index: 0, patch: hunks.hunks[0].patch });
  let cached = await rawGit(dir, ['diff', '--cached', '--', 'app.txt']);
  assert.ok(cached.stdout.includes('+line 2 changed'));
  assert.ok(!cached.stdout.includes('line 16 changed'));
  let worktree = await rawGit(dir, ['diff', '--', 'app.txt']);
  assert.ok(worktree.stdout.includes('+line 16 changed'));
  assert.ok(!worktree.stdout.includes('line 2 changed'));

  hunks = await gitHunks(dir, 'app.txt', false);
  assert.equal(hunks.hunks.length, 1);
  // Patch-only selection also works (still re-verified against fresh server output).
  await gitStageHunk(dir, 'app.txt', { patch: hunks.hunks[0].patch });

  cached = await rawGit(dir, ['diff', '--cached', '--', 'app.txt']);
  assert.ok(cached.stdout.includes('line 2 changed'));
  assert.ok(cached.stdout.includes('line 16 changed'));
  worktree = await rawGit(dir, ['diff', '--', 'app.txt']);
  assert.equal(worktree.stdout.trim(), '');

  const staged = await gitHunks(dir, 'app.txt', true);
  assert.equal(staged.staged, true);
  assert.equal(staged.hunks.length, 2);
  await gitUnstageHunk(dir, 'app.txt', { index: 0, patch: staged.hunks[0].patch });

  cached = await rawGit(dir, ['diff', '--cached', '--', 'app.txt']);
  assert.ok(!cached.stdout.includes('line 2 changed'));
  assert.ok(cached.stdout.includes('line 16 changed'));
  worktree = await rawGit(dir, ['diff', '--', 'app.txt']);
  assert.ok(worktree.stdout.includes('+line 2 changed'));
  assert.ok(!worktree.stdout.includes('line 16 changed'));
});

test('gitHunks can stage a new untracked file as one server-generated hunk', async () => {
  const dir = await initRepo();
  await write(dir, 'base.txt', 'base\n');
  await commitAll(dir, 'init');
  await write(dir, 'new.txt', 'hello\nworld\n');

  const hunks = await gitHunks(dir, 'new.txt', false);
  assert.equal(hunks.binary, false);
  assert.equal(hunks.hunks.length, 1);
  assert.ok(hunks.hunks[0].patch.includes('new file mode 100644'));
  assert.ok(hunks.hunks[0].patch.includes('+hello'));

  await gitStageHunk(dir, 'new.txt', { index: 0, patch: hunks.hunks[0].patch });
  const status = await rawGit(dir, ['status', '--porcelain']);
  assert.match(status.stdout, /^A\s+new\.txt$/m);
});

test('gitLog lists commits newest first and gitShow returns the patch', async () => {
  const dir = await initRepo();
  await write(dir, 'a.txt', 'one\n');
  await commitAll(dir, 'first commit');
  await write(dir, 'a.txt', 'one\ntwo\n');
  await commitAll(dir, 'second commit');

  const log = await gitLog(dir, 20);
  assert.equal(log.length, 2);
  assert.equal(log[0].subject, 'second commit');
  assert.equal(log[1].subject, 'first commit');
  assert.match(log[0].hash, /^[0-9a-f]{40}$/);
  assert.equal(log[0].author, 'Hive Test');
  assert.ok(log[0].shortHash.length >= 7);
  assert.ok(log[0].hash.startsWith(log[0].shortHash));

  const show = await gitShow(dir, log[0].hash);
  assert.equal(show.subject, 'second commit');
  assert.equal(show.hash, log[0].hash);
  assert.equal(show.binary, false);
  assert.ok(show.diff.includes('+two'));

  assert.equal((await gitLog(dir, 1)).length, 1);
  await assert.rejects(() => gitShow(dir, '--patch'), isHttpError('BAD_REV', 400));
  await assert.rejects(() => gitShow(dir, 'HEAD~1'), isHttpError('BAD_REV', 400));
});

test('gitLog returns an empty list for a repository without commits', async () => {
  const dir = await initRepo();
  assert.deepEqual(await gitLog(dir, 20), []);
});

test('remote operations fail readably when no remote is configured', async () => {
  const dir = await initRepo();
  await write(dir, 'a.txt', 'one\n');
  await commitAll(dir, 'init');

  await assert.rejects(() => gitFetch(dir), isHttpError('NO_REMOTE', 400));
  await assert.rejects(() => gitPull(dir), isHttpError('NO_REMOTE', 400));
  await assert.rejects(() => gitPush(dir), isHttpError('NO_REMOTE', 400));
});

test('fetch, fast-forward pull and push work against a local bare remote', async () => {
  const bare = await initBareRepo();
  const dir = await initRepo();
  await write(dir, 'a.txt', 'one\n');
  await commitAll(dir, 'init');
  await rawGit(dir, ['remote', 'add', 'origin', bare]);
  await rawGit(dir, ['push', '-q', '-u', 'origin', 'main']);

  let branches = await gitBranches(dir);
  assert.equal(branches.remote, 'origin');
  assert.equal(branches.upstream, 'origin/main');

  // Advance the remote from a second clone, then fetch/pull it.
  const other = await fsp.mkdtemp(path.join(os.tmpdir(), 'hive-git-clone-'));
  repoDirs.push(other);
  await rawGit(other, ['clone', '-q', bare, '.']);
  await rawGit(other, ['config', 'user.name', 'Hive Test']);
  await rawGit(other, ['config', 'user.email', 'hive-test@example.com']);
  await write(other, 'b.txt', 'remote\n');
  await commitAll(other, 'remote commit');
  await rawGit(other, ['push', '-q', 'origin', 'main']);

  await gitFetch(dir);
  branches = await gitBranches(dir);
  assert.equal(branches.behind, 1);

  await gitPull(dir);
  assert.equal(await fsp.readFile(path.join(dir, 'b.txt'), 'utf8'), 'remote\n');
  assert.equal((await gitBranches(dir)).behind, 0);

  // A dirty worktree blocks pull before git can touch it.
  await write(dir, 'a.txt', 'dirty\n');
  await assert.rejects(() => gitPull(dir), isHttpError('DIRTY_WORKTREE', 409));
  assert.equal(await fsp.readFile(path.join(dir, 'a.txt'), 'utf8'), 'dirty\n');

  // Push a local commit back to the bare remote.
  await rawGit(dir, ['restore', '--worktree', '--', 'a.txt']);
  await write(dir, 'c.txt', 'local\n');
  await commitAll(dir, 'local commit');
  const head = (await rawGit(dir, ['rev-parse', 'HEAD'])).stdout.trim();
  await gitPush(dir);
  const remoteHead = (await rawGit(bare, ['rev-parse', 'main'])).stdout.trim();
  assert.equal(remoteHead, head);
});
