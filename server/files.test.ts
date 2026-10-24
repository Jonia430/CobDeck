import assert from 'node:assert/strict';
import fsp from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { Readable } from 'node:stream';
import test, { type TestContext } from 'node:test';
import {
  deleteEntry,
  makeDirectory,
  maxUploadBytes,
  renameEntry,
  resolveDownloadTarget,
  touchFile,
  uploadFile,
  validateEntryName,
  writeFileAtomic,
  writeFileContent,
} from './files.ts';
import { HttpError } from './util.ts';

function isCode(code: string) {
  return (err: unknown) => {
    assert.ok(err instanceof HttpError, `expected HttpError, got ${String(err)}`);
    assert.equal(err.code, code);
    return true;
  };
}

async function makeWorkspace(t: TestContext): Promise<{ base: string; root: string }> {
  const base = await fsp.mkdtemp(path.join(os.tmpdir(), 'hive-t02-'));
  const root = path.join(base, 'ws');
  await fsp.mkdir(root);
  t.after(async () => {
    await fsp.rm(base, { recursive: true, force: true }).catch(() => {});
  });
  return { base, root };
}

async function exists(target: string): Promise<boolean> {
  try {
    await fsp.lstat(target);
    return true;
  } catch {
    return false;
  }
}

test('mkdir, touch, rename and delete work inside the workspace', async (t) => {
  const { root } = await makeWorkspace(t);

  const dir = await makeDirectory(root, 'docs');
  assert.equal(dir.path, 'docs');
  assert.ok((await fsp.stat(path.join(root, 'docs'))).isDirectory());

  const file = await touchFile(root, 'docs/notes.txt');
  assert.equal(file.path, 'docs/notes.txt');
  assert.equal(await fsp.readFile(path.join(root, 'docs', 'notes.txt'), 'utf8'), '');

  await writeFileContent(root, 'docs/notes.txt', 'hello', undefined, true);
  assert.equal(await fsp.readFile(path.join(root, 'docs', 'notes.txt'), 'utf8'), 'hello');

  const renamed = await renameEntry(root, 'docs/notes.txt', 'docs/readme.md');
  assert.equal(renamed.to, 'docs/readme.md');
  assert.equal(await fsp.readFile(path.join(root, 'docs', 'readme.md'), 'utf8'), 'hello');
  assert.equal(await exists(path.join(root, 'docs', 'notes.txt')), false);

  await deleteEntry(root, 'docs/readme.md');
  assert.equal(await exists(path.join(root, 'docs', 'readme.md')), false);

  await makeDirectory(root, 'empty');
  await deleteEntry(root, 'empty');
  assert.equal(await exists(path.join(root, 'empty')), false);

  await makeDirectory(root, 'drafts');
  await touchFile(root, 'drafts/a.txt');
  const renamedDir = await renameEntry(root, 'drafts', 'archive');
  assert.equal(renamedDir.to, 'archive');
  assert.equal(await fsp.readFile(path.join(root, 'archive', 'a.txt'), 'utf8'), '');
  assert.equal(await exists(path.join(root, 'drafts')), false);

  await makeDirectory(root, 'docs/nested');
  await touchFile(root, 'docs/nested/child.txt');
  await assert.rejects(deleteEntry(root, 'docs', false), isCode('NOT_EMPTY'));
  assert.ok(await exists(path.join(root, 'docs', 'nested', 'child.txt')));

  await deleteEntry(root, 'docs', true);
  assert.equal(await exists(path.join(root, 'docs')), false);
  assert.equal(await exists(path.join(root, 'docs', 'nested', 'child.txt')), false);
});

test('parent traversal and absolute paths are rejected', async (t) => {
  const { base, root } = await makeWorkspace(t);

  await assert.rejects(touchFile(root, '../escape.txt'), isCode('BAD_PATH'));
  await assert.rejects(makeDirectory(root, '../escape-dir'), isCode('BAD_PATH'));
  await assert.rejects(touchFile(root, path.join(base, 'absolute.txt')), isCode('BAD_PATH'));
  await assert.rejects(makeDirectory(root, path.resolve(root, '..', 'absolute-dir')), isCode('BAD_PATH'));
  await assert.rejects(resolveDownloadTarget(root, '../outside.txt'), isCode('BAD_PATH'));
  await assert.rejects(deleteEntry(root, '', true), isCode('BAD_PATH'));
  await assert.rejects(deleteEntry(root, '.', true), isCode('BAD_PATH'));

  await touchFile(root, 'a.txt');
  await assert.rejects(renameEntry(root, 'a.txt', '../b.txt'), isCode('BAD_PATH'));

  assert.equal(await exists(path.join(base, 'escape.txt')), false);
  assert.equal(await exists(path.join(base, 'absolute.txt')), false);
  assert.equal(await exists(path.join(base, 'escape-dir')), false);
});

test('renaming a directory into its own subtree is rejected', async (t) => {
  const { root } = await makeWorkspace(t);
  await makeDirectory(root, 'deep');
  await assert.rejects(renameEntry(root, 'deep', 'deep/child'), isCode('BAD_PATH'));
  assert.ok(await exists(path.join(root, 'deep')));
});

test('symlinked parents cannot escape and recursive delete does not follow them', async (t) => {
  const { base, root } = await makeWorkspace(t);
  const outside = path.join(base, 'outside');
  await fsp.mkdir(outside);
  await fsp.writeFile(path.join(outside, 'secret.txt'), 'secret');
  const link = path.join(root, 'escape');
  try {
    await fsp.symlink(outside, link, process.platform === 'win32' ? 'junction' : 'dir');
  } catch (err) {
    t.skip(`symlinks unavailable: ${(err as Error).message}`);
    return;
  }

  await assert.rejects(touchFile(root, 'escape/pwn.txt'), isCode('BAD_PATH'));
  await assert.rejects(makeDirectory(root, 'escape/new-dir'), isCode('BAD_PATH'));
  await assert.rejects(resolveDownloadTarget(root, 'escape/secret.txt'), isCode('BAD_PATH'));

  await deleteEntry(root, 'escape', true);
  assert.equal(await exists(link), false);
  assert.equal(await fsp.readFile(path.join(outside, 'secret.txt'), 'utf8'), 'secret');
  assert.equal(await exists(path.join(outside, 'pwn.txt')), false);
});

test('removing a file symlink deletes the link only', async (t) => {
  const { base, root } = await makeWorkspace(t);
  const secret = path.join(base, 'outside-secret.txt');
  await fsp.writeFile(secret, 'do-not-touch');
  const link = path.join(root, 'link.txt');
  try {
    await fsp.symlink(secret, link, 'file');
  } catch (err) {
    t.skip(`file symlinks unavailable: ${(err as Error).message}`);
    return;
  }

  await assert.rejects(resolveDownloadTarget(root, 'link.txt'), isCode('BAD_PATH'));
  await deleteEntry(root, 'link.txt');
  assert.equal(await exists(link), false);
  assert.equal(await fsp.readFile(secret, 'utf8'), 'do-not-touch');
});

test('existing targets are reported with EXISTS', async (t) => {
  const { root } = await makeWorkspace(t);
  await makeDirectory(root, 'dir');
  await touchFile(root, 'a.txt');
  await touchFile(root, 'b.txt');

  await assert.rejects(touchFile(root, 'a.txt'), isCode('EXISTS'));
  await assert.rejects(makeDirectory(root, 'dir'), isCode('EXISTS'));
  await assert.rejects(renameEntry(root, 'b.txt', 'a.txt'), isCode('EXISTS'));
  assert.equal(await fsp.readFile(path.join(root, 'a.txt'), 'utf8'), '');
  assert.equal(await exists(path.join(root, 'b.txt')), true);
});

test('invalid names are rejected with BAD_NAME', async (t) => {
  const { root } = await makeWorkspace(t);

  for (const bad of [
    'CON',
    'con.txt',
    'PRN',
    'aux',
    'NUL.log',
    'COM1',
    'lpt9.txt',
    '..',
    '.',
    'a/b',
    'a\\b',
    '  ',
    'trailing.',
    'trailing ',
    'x\0y',
    // Windows alternate data streams and invalid filename characters.
    'a:b.txt',
    'a<b.txt',
    'a|b.txt',
    'a?b.txt',
    'a*b.txt',
    'a"b.txt',
  ]) {
    assert.throws(() => validateEntryName(bad), isCode('BAD_NAME'), `expected ${JSON.stringify(bad)} to be rejected`);
  }
  assert.equal(validateEntryName('normal-file_1.md'), 'normal-file_1.md');

  await assert.rejects(
    uploadFile(root, '', '../evil.txt', Readable.from([Buffer.from('x')])),
    isCode('BAD_NAME'),
  );
  await assert.rejects(touchFile(root, 'CON'), isCode('BAD_NAME'));
  await assert.rejects(makeDirectory(root, 'aux.txt'), isCode('BAD_NAME'));
});

test('upload is streamed, size-limited and never leaves a partial target', async (t) => {
  const { root } = await makeWorkspace(t);

  const chunks = Readable.from([Buffer.alloc(6, 0x61), Buffer.alloc(6, 0x62)]);
  await assert.rejects(uploadFile(root, '', 'big.bin', chunks, { maxBytes: 10 }), isCode('TOO_LARGE'));
  assert.equal(await exists(path.join(root, 'big.bin')), false);
  const leftovers = (await fsp.readdir(root)).filter((name) => name.startsWith('.hive-upload'));
  assert.deepEqual(leftovers, []);

  await makeDirectory(root, 'uploads');
  const bytes = Buffer.from([0, 1, 2, 3, 250, 251, 252, 253, 254, 255, 0, 10, 13]);
  const result = await uploadFile(root, 'uploads', 'blob.bin', Readable.from([bytes.subarray(0, 5), bytes.subarray(5)]), {
    maxBytes: 1024,
  });
  assert.equal(result.path, 'uploads/blob.bin');
  assert.equal(result.size, bytes.length);
  assert.deepEqual(await fsp.readFile(path.join(root, 'uploads', 'blob.bin')), bytes);

  const target = await resolveDownloadTarget(root, 'uploads/blob.bin');
  assert.equal(target.size, bytes.length);
  assert.equal(target.name, 'blob.bin');
  assert.deepEqual(await fsp.readFile(target.abs), bytes);

  await assert.rejects(
    uploadFile(root, 'uploads', 'blob.bin', Readable.from([Buffer.from('refused')]), { maxBytes: 1024 }),
    isCode('EXISTS'),
  );
  assert.deepEqual(await fsp.readFile(path.join(root, 'uploads', 'blob.bin')), bytes);

  await uploadFile(root, 'uploads', 'blob.bin', Readable.from([Buffer.from('replaced')]), {
    maxBytes: 1024,
    overwrite: true,
  });
  assert.equal(await fsp.readFile(path.join(root, 'uploads', 'blob.bin'), 'utf8'), 'replaced');
});

test('maxUploadBytes honours HIVE_MAX_UPLOAD_MB', () => {
  const previous = process.env.HIVE_MAX_UPLOAD_MB;
  try {
    process.env.HIVE_MAX_UPLOAD_MB = '7';
    assert.equal(maxUploadBytes(), 7 * 1024 * 1024);
    process.env.HIVE_MAX_UPLOAD_MB = '0';
    assert.equal(maxUploadBytes(), 20 * 1024 * 1024);
    delete process.env.HIVE_MAX_UPLOAD_MB;
    assert.equal(maxUploadBytes(), 20 * 1024 * 1024);
  } finally {
    if (previous === undefined) delete process.env.HIVE_MAX_UPLOAD_MB;
    else process.env.HIVE_MAX_UPLOAD_MB = previous;
  }
});

test('atomic writes replace content and leave no temp file', async (t) => {
  const { root } = await makeWorkspace(t);
  const target = path.join(root, 'atomic.txt');
  await writeFileAtomic(target, 'first');
  await writeFileAtomic(target, 'second');
  assert.equal(await fsp.readFile(target, 'utf8'), 'second');
  assert.deepEqual(
    (await fsp.readdir(root)).filter((name) => name.includes('hive-tmp')),
    [],
  );
});

test('failed atomic write leaves the existing target untouched', async (t) => {
  const { root } = await makeWorkspace(t);
  const targetDir = path.join(root, 'existing');
  await fsp.mkdir(targetDir);
  await fsp.writeFile(path.join(targetDir, 'keep.txt'), 'keep');

  await assert.rejects(writeFileAtomic(targetDir, 'replacement'));
  assert.equal(await fsp.readFile(path.join(targetDir, 'keep.txt'), 'utf8'), 'keep');
  assert.ok((await fsp.stat(targetDir)).isDirectory());
  assert.deepEqual(
    (await fsp.readdir(root)).filter((name) => name.includes('hive-tmp')),
    [],
  );
});
