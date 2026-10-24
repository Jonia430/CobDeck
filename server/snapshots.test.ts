import assert from 'node:assert/strict';
import fsp from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { SessionManager } from './sessions.ts';
import { SnapshotStore } from './snapshots.ts';
import type { PersistedSession, Store } from './state.ts';

async function tempDir(prefix = 'hive-snapshot-'): Promise<string> {
  return await fsp.mkdtemp(path.join(os.tmpdir(), prefix));
}

async function removeDir(dir: string): Promise<void> {
  await fsp.rm(dir, { recursive: true, force: true, maxRetries: 3 }).catch(() => {});
}

async function exists(file: string): Promise<boolean> {
  try {
    await fsp.stat(file);
    return true;
  } catch {
    return false;
  }
}

async function tempFiles(dir: string): Promise<string[]> {
  const entries = await fsp.readdir(dir).catch(() => [] as string[]);
  return entries.filter((name) => name.endsWith('.tmp') || name.startsWith('.'));
}

function sessionRecord(workspaceId: string, id: string): PersistedSession {
  return {
    id,
    workspaceId,
    name: 'demo shell',
    command: 'echo hi',
    cwdRel: '',
    shell: process.platform === 'win32' ? 'powershell.exe' : '/bin/bash',
    createdAt: Date.now(),
    cols: 80,
    rows: 24,
  };
}

/**
 * Minimal Store double for the recovery path. The test intentionally avoids the
 * real Store so `node --test` can run with native type stripping (state.ts pulls
 * in `@shared/*` aliases that only tsx/vite resolve).
 */
function fakeStore(dir: string, records: PersistedSession[]): Store {
  return {
    dir,
    listPersistedSessions: () => records.map((record) => ({ ...record })),
    getWorkspace: (id: string) => ({ id, name: 'test', root: dir, createdAt: Date.now() }),
    getSettings: () => ({ disabledAgents: [], shortcuts: {}, language: 'zh-CN' }),
    upsertSession: () => {},
    removeSession: () => {},
  } as unknown as Store;
}

test('snapshot round-trip preserves ANSI and stays atomic', async () => {
  const dir = await tempDir();
  try {
    const store = new SnapshotStore(dir, { maxBytes: 4096 });
    const payload = '\x1b[32mhello\x1b[0m\r\nline two\r\n\x1b[1;34m$\x1b[0m ';
    assert.equal(await store.save('s_roundtrip', payload), true);
    const loaded = await store.load('s_roundtrip');
    assert.ok(loaded);
    assert.equal(loaded!.data, payload);
    assert.equal(loaded!.corrupted, false);
    assert.equal(loaded!.truncated, false);
    assert.ok(loaded!.at > 0);
    assert.ok(loaded!.bytes > 0);
    assert.ok(await exists(store.fileFor('s_roundtrip')!));
    assert.deepEqual(await tempFiles(store.dir), []);
  } finally {
    await removeDir(dir);
  }
});

test('oversized snapshots keep only the tail under the byte cap', async () => {
  const dir = await tempDir();
  try {
    const store = new SnapshotStore(dir, { maxBytes: 64 });
    const payload = `HEAD-MARKER\r\n${'x'.repeat(400)}\r\nTAIL-MARKER\r\n`;
    await store.save('s_big', payload);
    const loaded = await store.load('s_big');
    assert.ok(loaded);
    assert.ok(!loaded!.data.includes('HEAD-MARKER'));
    assert.ok(loaded!.data.includes('TAIL-MARKER'));
    assert.ok(Buffer.byteLength(loaded!.data, 'utf8') <= 64);
  } finally {
    await removeDir(dir);
  }
});

test('truncation keeps UTF-8 characters intact', async () => {
  const dir = await tempDir();
  try {
    const store = new SnapshotStore(dir, { maxBytes: 97 });
    const payload = `${'中'.repeat(200)}END`;
    await store.save('s_utf8', payload);
    const loaded = await store.load('s_utf8');
    assert.ok(loaded);
    assert.ok(!loaded!.corrupted);
    assert.ok(!loaded!.data.includes('\uFFFD'));
    assert.ok(loaded!.data.endsWith('END'));
    assert.ok(Buffer.byteLength(loaded!.data, 'utf8') <= 97);
  } finally {
    await removeDir(dir);
  }
});

test('corrupt or truncated files fall back instead of throwing', async () => {
  const dir = await tempDir();
  try {
    const store = new SnapshotStore(dir, { maxBytes: 4096 });
    await store.ensureDir();
    const file = store.fileFor('s_bad')!;

    await fsp.writeFile(file, Buffer.from([0x68, 0x69, 0xff, 0xfe, 0x00, 0x41]));
    const invalid = await store.load('s_bad');
    assert.ok(invalid);
    assert.equal(invalid!.corrupted, true);
    assert.equal(invalid!.data, '');

    await fsp.writeFile(file, Buffer.from('abc\0def', 'utf8'));
    const nul = await store.load('s_bad');
    assert.equal(nul!.corrupted, true);
    assert.equal(nul!.data, '');

    // A file cut in the middle of a CSI/OSC sequence is repaired, not fatal.
    await fsp.writeFile(file, 'prompt> hello\x1b[3', 'utf8');
    const cutCsi = await store.load('s_bad');
    assert.equal(cutCsi!.corrupted, false);
    assert.equal(cutCsi!.data, 'prompt> hello');

    await fsp.writeFile(file, 'prompt> hello\x1b', 'utf8');
    assert.equal((await store.load('s_bad'))!.data, 'prompt> hello');

    await fsp.writeFile(file, 'prompt> \x1b]0;title', 'utf8');
    assert.equal((await store.load('s_bad'))!.data, 'prompt> ');

    // Truncated UTF-8 (multi-byte character cut in half) is treated as corrupt.
    const cutUtf8 = Buffer.from('hello中', 'utf8').subarray(0, 7);
    await fsp.writeFile(file, cutUtf8);
    const broken = await store.load('s_bad');
    assert.equal(broken!.corrupted, true);
    assert.equal(broken!.data, '');
  } finally {
    await removeDir(dir);
  }
});

test('missing snapshot returns null', async () => {
  const dir = await tempDir();
  try {
    const store = new SnapshotStore(dir, { maxBytes: 4096 });
    assert.equal(await store.load('s_missing'), null);
    assert.equal(store.fileFor('../escape'), null);
    assert.equal(store.fileFor('bad id'), null);
  } finally {
    await removeDir(dir);
  }
});

test('prune removes stale sessions, temp files and excess snapshots', async () => {
  const dir = await tempDir();
  try {
    const store = new SnapshotStore(dir, { maxBytes: 4096, maxFiles: 2 });
    await store.save('s_one', 'one');
    await store.save('s_two', 'two');
    await store.save('s_three', 'three');
    await store.save('s_gone', 'stale');
    const temp = path.join(store.dir, '.s_one-1-1.tmp');
    await fsp.writeFile(temp, 'partial');

    const now = Date.now() / 1000;
    await fsp.utimes(store.fileFor('s_one')!, now - 300, now - 300);
    await fsp.utimes(store.fileFor('s_two')!, now - 200, now - 200);
    await fsp.utimes(store.fileFor('s_three')!, now - 100, now - 100);

    const result = await store.prune(['s_one', 's_two', 's_three'], { maxFiles: 2 });
    assert.ok(result.removed >= 2);
    assert.equal(await exists(store.fileFor('s_gone')!), false);
    assert.equal(await exists(temp), false);
    assert.deepEqual((await fsp.readdir(store.dir)).sort(), ['s_three.ansi', 's_two.ansi']);
  } finally {
    await removeDir(dir);
  }
});

test('remove deletes the snapshot file', async () => {
  const dir = await tempDir();
  try {
    const store = new SnapshotStore(dir, { maxBytes: 4096 });
    await store.save('s_del', 'before');
    const file = store.fileFor('s_del')!;
    assert.ok(await exists(file));
    await store.remove('s_del');
    assert.equal(await store.load('s_del'), null);
    assert.equal(await exists(file), false);
  } finally {
    await removeDir(dir);
  }
});

test('concurrent saves coalesce to the newest payload', async () => {
  const dir = await tempDir();
  try {
    const store = new SnapshotStore(dir, { maxBytes: 4096 });
    const results = await Promise.all([
      store.save('s_conc', 'A'.repeat(1000)),
      store.save('s_conc', 'B'.repeat(1000)),
      store.save('s_conc', 'C'.repeat(1000)),
    ]);
    assert.deepEqual(results, [true, true, true]);
    const loaded = await store.load('s_conc');
    assert.equal(loaded!.data, 'C'.repeat(1000));
    assert.deepEqual(await tempFiles(store.dir), []);
  } finally {
    await removeDir(dir);
  }
});

test('SessionManager restores persisted snapshots and prunes ghosts on startup', async () => {
  const dir = await tempDir();
  try {
    const record = sessionRecord('w_test', 's_recover');
    const snapshots = new SnapshotStore(dir);
    await snapshots.save(record.id, '\x1b[36mRESTORED-FRAME\x1b[0m\r\n$ ');
    await snapshots.save('s_ghost', 'orphan frame');
    const ghostFile = snapshots.fileFor('s_ghost')!;

    const manager = new SessionManager(fakeStore(dir, [record]), { onUpdate() {}, onRemoved() {} });
    await manager.init();
    try {
      assert.equal(await exists(ghostFile), false, 'stale snapshot should be pruned');

      const session = manager.get(record.id);
      assert.ok(session);
      const meta = session!.meta();
      assert.equal(meta.recovery, 'snapshot');
      assert.equal(meta.status, 'exited');
      assert.equal(meta.pid, null);
      assert.ok(meta.recoveredAt && meta.recoveredAt > 0);

      const snap = await session!.snapshot(meta.cols, meta.rows);
      assert.match(snap.data, /RESTORED-FRAME/);
    } finally {
      manager.disposeAll();
    }
  } finally {
    await removeDir(dir);
  }
});

test('a corrupt snapshot does not block startup and falls back to an empty screen', async () => {
  const dir = await tempDir();
  try {
    const record = sessionRecord('w_test', 's_corrupt');
    const snapshots = new SnapshotStore(dir);
    await snapshots.ensureDir();
    await fsp.writeFile(snapshots.fileFor(record.id)!, Buffer.from([0xff, 0x00, 0xfe, 0x01]));

    const manager = new SessionManager(fakeStore(dir, [record]), { onUpdate() {}, onRemoved() {} });
    await manager.init();
    try {
      const session = manager.get(record.id);
      assert.ok(session);
      assert.equal(session!.meta().recovery, 'snapshot');
      const snap = await session!.snapshot(80, 24);
      assert.ok(!snap.data.includes('RESTORED'), 'corrupt payload must not leak into the terminal');
      assert.ok(snap.data.length < 512);
    } finally {
      manager.disposeAll();
    }
  } finally {
    await removeDir(dir);
  }
});

test('records from an older state without snapshot fields still load', async () => {
  const dir = await tempDir();
  try {
    const record = sessionRecord('w_test', 's_legacy');
    assert.equal(record.snapshotFile, undefined);
    assert.equal(record.snapshotAt, undefined);

    const manager = new SessionManager(fakeStore(dir, [record]), { onUpdate() {}, onRemoved() {} });
    await manager.init();
    try {
      const session = manager.get(record.id);
      assert.ok(session);
      const meta = session!.meta();
      assert.equal(meta.recovery, null);
      assert.equal(meta.status, 'exited');
      assert.equal(meta.name, record.name);
      assert.equal(meta.command, record.command);
      const snap = await session!.snapshot(meta.cols, meta.rows);
      assert.ok(snap.data.length < 512);
    } finally {
      manager.disposeAll();
    }
  } finally {
    await removeDir(dir);
  }
});
