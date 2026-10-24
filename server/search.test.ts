import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import fsp from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { HttpError, findGit } from './util.ts';
import { searchWorkspace } from './search.ts';

async function fixture(): Promise<string> {
  const root = await fsp.mkdtemp(path.join(os.tmpdir(), 'hive-search-'));
  await fsp.mkdir(path.join(root, 'src'), { recursive: true });
  await fsp.writeFile(path.join(root, 'src', 'a.ts'), 'const name = "hive-deck";\n// hive-deck again\n');
  await fsp.writeFile(path.join(root, 'README.md'), '# hive-deck\nA workspace.\n');
  for (const dir of ['node_modules', 'dist', '.git', '.hive']) {
    await fsp.mkdir(path.join(root, dir), { recursive: true });
    await fsp.writeFile(path.join(root, dir, 'ignored.txt'), 'hive-deck should not be found here\n');
  }
  await fsp.writeFile(path.join(root, 'binary.bin'), Buffer.from([0x00, 0x01, 0x02, 0x68, 0x69, 0x76, 0x65]));
  const big = 'x'.repeat(1024 * 1024 + 32) + 'hive-deck';
  await fsp.writeFile(path.join(root, 'big.log'), big);
  await fsp.writeFile(path.join(root, 'special.txt'), 'a.b(c)[d] hive-deck\n');
  return root;
}

test('search finds content, reports line/column and ignores binary/large files', async () => {
  const root = await fixture();
  try {
    const result = await searchWorkspace(root, { query: 'hive-deck', limit: 50 });
    assert.equal(result.timedOut, false);
    const paths = new Set(result.hits.map((hit) => hit.path));
    assert.ok(paths.has('src/a.ts'));
    assert.ok(paths.has('README.md'));
    assert.ok(paths.has('special.txt'));
    assert.equal(paths.has('binary.bin'), false);
    assert.equal(paths.has('big.log'), false);
    for (const hit of result.hits) {
      assert.equal(hit.path.includes('node_modules'), false);
      assert.equal(hit.path.includes('dist/'), false);
      assert.equal(hit.path.startsWith('.hive/'), false);
      assert.equal(hit.path.startsWith('.git/'), false);
    }
    const first = result.hits.find((hit) => hit.path === 'src/a.ts');
    assert.ok(first);
    assert.equal(first.line, 1);
    assert.equal(first.column, 15);
    assert.equal(first.preview.slice(first.matchStart, first.matchStart + first.matchLength), 'hive-deck');
    const second = result.hits.find((hit) => hit.path === 'src/a.ts' && hit.line === 2);
    assert.ok(second);
    // binary.bin and big.log are skipped by size/content heuristics; ignored
    // directories never reach the scanner because listAllFiles filters them.
    assert.ok(result.filesSkipped >= 2);
  } finally {
    await fsp.rm(root, { recursive: true, force: true });
  }
});

test('special characters are literal in fixed-string mode', async () => {
  const root = await fixture();
  try {
    const literal = await searchWorkspace(root, { query: 'a.b(c)[d]' });
    assert.equal(literal.hits.length, 1);
    assert.equal(literal.hits[0].path, 'special.txt');
    const none = await searchWorkspace(root, { query: 'a.b(c)[e]' });
    assert.equal(none.hits.length, 0);
  } finally {
    await fsp.rm(root, { recursive: true, force: true });
  }
});

test('regex mode validates the pattern and supports case sensitivity', async () => {
  const root = await fixture();
  try {
    const insensitive = await searchWorkspace(root, { query: 'HIVE-\\w+', regex: true });
    assert.ok(insensitive.hits.length > 0);
    const sensitive = await searchWorkspace(root, { query: 'HIVE-\\w+', regex: true, caseSensitive: true });
    assert.equal(sensitive.hits.length, 0);
    await assert.rejects(
      () => searchWorkspace(root, { query: '(', regex: true }),
      (err: unknown) => err instanceof HttpError && err.code === 'BAD_REGEX',
    );
  } finally {
    await fsp.rm(root, { recursive: true, force: true });
  }
});

test('empty query returns an empty, non-crashing response', async () => {
  const root = await fixture();
  try {
    const result = await searchWorkspace(root, { query: '   ' });
    assert.deepEqual(result.hits, []);
    assert.equal(result.timedOut, false);
  } finally {
    await fsp.rm(root, { recursive: true, force: true });
  }
});

test('hit limit is enforced and reported', async () => {
  const root = await fixture();
  try {
    const lines = Array.from({ length: 10 }, (_, index) => `hit ${index} hive-deck`);
    await fsp.writeFile(path.join(root, 'many.txt'), lines.join('\n'));
    const result = await searchWorkspace(root, { query: 'hive-deck', limit: 3 });
    assert.equal(result.hits.length, 3);
    assert.equal(result.truncated, true);
    assert.equal(result.limit, 3);
  } finally {
    await fsp.rm(root, { recursive: true, force: true });
  }
});

test('time budget stops the scan and is reported', async () => {
  const root = await fixture();
  try {
    let clock = 0;
    const result = await searchWorkspace(root, {
      query: 'hive-deck',
      timeoutMs: 100,
      now: () => (clock += 500),
    });
    assert.equal(result.timedOut, true);
    assert.equal(result.hits.length, 0);
  } finally {
    await fsp.rm(root, { recursive: true, force: true });
  }
});

test('long lines are windowed around the match', async () => {
  const root = await fixture();
  try {
    const line = 'x'.repeat(300) + ' needle ' + 'y'.repeat(300);
    await fsp.writeFile(path.join(root, 'long.txt'), `${line}\n`);
    const result = await searchWorkspace(root, { query: 'needle' });
    const hit = result.hits.find((item) => item.path === 'long.txt');
    assert.ok(hit);
    assert.ok(hit.preview.startsWith('…'));
    assert.ok(hit.preview.endsWith('…'));
    assert.equal(hit.preview.slice(hit.matchStart, hit.matchStart + hit.matchLength), 'needle');
    assert.ok(hit.preview.length <= 242);
  } finally {
    await fsp.rm(root, { recursive: true, force: true });
  }
});

test('searching the real workspace finds hive-deck in README', async () => {
  const root = path.resolve(process.cwd());
  const result = await searchWorkspace(root, { query: 'hive-deck', limit: 20, timeoutMs: 5000 });
  assert.equal(result.timedOut, false);
  assert.ok(result.hits.length > 0);
  assert.ok(result.hits.some((hit) => hit.path === 'README.md'));
});

test('NaN/Infinity limits fall back to the safe defaults', async () => {
  const root = await fixture();
  try {
    const result = await searchWorkspace(root, { query: 'hive-deck', limit: Number.NaN, timeoutMs: Number.NaN });
    assert.equal(result.limit, 100);
    assert.equal(Number.isNaN(result.elapsedMs), false);
    assert.ok(result.hits.length <= 100);
  } finally {
    await fsp.rm(root, { recursive: true, force: true });
  }
});

test('whitespace-only queries short-circuit instead of scanning', async () => {
  const root = await fixture();
  try {
    const result = await searchWorkspace(root, { query: '   ' });
    assert.deepEqual(result.hits, []);
    assert.equal(result.filesScanned, 0);
  } finally {
    await fsp.rm(root, { recursive: true, force: true });
  }
});

test('regex mode rejects catastrophic backtracking shapes', async () => {
  const root = await fixture();
  try {
    for (const pattern of ['(a+)+$', '(a|aa)+$', '[a-z]**', '(a{1,})*']) {
      await assert.rejects(
        () => searchWorkspace(root, { query: pattern, regex: true }),
        (err: unknown) => err instanceof HttpError && err.code === 'BAD_REGEX',
        pattern,
      );
    }
  } finally {
    await fsp.rm(root, { recursive: true, force: true });
  }
});

test('tracked symlinks/junctions cannot escape the workspace', async (t) => {
  const root = await fsp.mkdtemp(path.join(os.tmpdir(), 'hive-search-escape-'));
  const outside = await fsp.mkdtemp(path.join(os.tmpdir(), 'hive-search-outside-'));
  try {
    await fsp.writeFile(path.join(outside, 'secret.txt'), 'TOPSECRET_MARKER\n');
    await fsp.writeFile(path.join(root, 'normal.txt'), 'normal\n');
    try {
      await fsp.symlink(outside, path.join(root, 'linked'), process.platform === 'win32' ? 'junction' : 'dir');
    } catch {
      t.skip('symlink/junction creation is not permitted on this platform');
      return;
    }
    const git = findGit();
    if (git) {
      try {
        execFileSync(git, ['init', '-q'], { cwd: root, stdio: 'ignore' });
        execFileSync(git, ['add', '-A'], { cwd: root, stdio: 'ignore' });
      } catch {
        /* fall back to the directory walker */
      }
    }
    const result = await searchWorkspace(root, { query: 'TOPSECRET_MARKER' });
    assert.equal(
      result.hits.some((hit) => hit.path.startsWith('linked/')),
      false,
      'search must not follow a junction/symlink outside the workspace',
    );
  } finally {
    await fsp.rm(root, { recursive: true, force: true });
    await fsp.rm(outside, { recursive: true, force: true });
  }
});
