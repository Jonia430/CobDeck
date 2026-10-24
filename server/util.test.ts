import assert from 'node:assert/strict';
import path from 'node:path';
import test from 'node:test';
import { HttpError, isInside, normalizeRel, quotePathForShell, timingSafeEqual } from './util.ts';
import { StatusTracker } from './status.ts';

test('normalizeRel keeps workspace-relative paths and rejects escapes', () => {
  assert.equal(normalizeRel(''), '');
  assert.equal(normalizeRel('.'), '');
  assert.equal(normalizeRel('src/../README.md'), 'README.md');
  assert.equal(normalizeRel('/src/app.ts'), 'src/app.ts');
  assert.throws(() => normalizeRel('../secret'), (err: unknown) => err instanceof HttpError && err.code === 'BAD_PATH');
  assert.throws(() => normalizeRel('src/../../secret'), HttpError);
});

test('isInside compares path segments, not string prefixes', () => {
  const root = path.resolve(process.cwd(), 'hive-test-root');
  assert.equal(isInside(root, path.join(root, 'src', 'a.ts')), true);
  assert.equal(isInside(root, path.join(root + '-evil', 'a.ts')), false);
  assert.equal(isInside(root, root), true);
});

test('quotePathForShell quotes both POSIX and PowerShell paths', () => {
  assert.equal(quotePathForShell('/home/u/project/a.ts', 'posix'), '/home/u/project/a.ts');
  assert.equal(quotePathForShell("/home/u/my project/a.ts", 'posix'), "'/home/u/my project/a.ts'");
  assert.equal(quotePathForShell("/home/u/it's/a.ts", 'posix'), "'/home/u/it'\\''s/a.ts'");
  assert.equal(quotePathForShell('C:\\work\\hive\\a.ts', 'powershell'), 'C:\\work\\hive\\a.ts');
  assert.equal(quotePathForShell('C:\\work\\my project\\a.ts', 'powershell'), "'C:\\work\\my project\\a.ts'");
  assert.equal(quotePathForShell("C:\\it's\\a.ts", 'powershell'), "'C:\\it''s\\a.ts'");
});

test('timingSafeEqual rejects different lengths and accepts equal values', () => {
  assert.equal(timingSafeEqual('abc', 'abc'), true);
  assert.equal(timingSafeEqual('abc', 'abd'), false);
  assert.equal(timingSafeEqual('abc', 'abcd'), false);
});

test('status tracker: OSC 7501 waiting, then blocked after 45s of silence', () => {
  const changes: string[] = [];
  const tracker = new StatusTracker('claude', (snap) => changes.push(snap.status));
  const now = Date.now();
  tracker.feed('\x1b]7501;{"state":"waiting","task":"approve"}\x07');
  tracker.feed('Allow this command? [y/N]\r\n');
  tracker.tick(now + 3000);
  assert.equal(tracker.snapshot().status, 'waiting');
  tracker.tick(now + 50_000);
  assert.equal(tracker.snapshot().status, 'blocked');
  assert.ok(changes.includes('waiting'));
  assert.ok(changes.includes('blocked'));
});

test('status tracker: sustained output is working, exit code maps to exited/error', () => {
  const tracker = new StatusTracker('', () => {});
  const now = Date.now();
  tracker.feed('building...\r\n');
  tracker.tick(now + 500);
  assert.equal(tracker.snapshot().status, 'working');
  tracker.exit(0);
  assert.equal(tracker.snapshot().status, 'exited');
  tracker.reset('');
  tracker.feed('boom\r\n');
  tracker.exit(1);
  assert.equal(tracker.snapshot().status, 'error');
});
