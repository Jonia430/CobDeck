import fsp from 'node:fs/promises';
import path from 'node:path';
import { log } from './util.ts';

/**
 * Persisted terminal snapshots.
 *
 * Every session owns one ANSI file under `<stateDir>/snapshots/<sessionId>.ansi`.
 * The file is written off the hot PTY path: callers debounce, writes are atomic
 * (tmp file + rename) and coalesced so a slow disk never queues up N copies of
 * the screen. Files are capped, so a chatty agent cannot grow the state
 * directory without bound.
 */

export interface SnapshotRecord {
  /** Sanitized ANSI text. Empty when the file could not be decoded. */
  data: string;
  /** File mtime in milliseconds. */
  at: number;
  /** On-disk size before any tail truncation. */
  bytes: number;
  /** True when the file looked corrupt (invalid UTF-8 / NUL bytes). */
  corrupted: boolean;
  /** True when the tail had to be read instead of the whole file. */
  truncated: boolean;
}

export interface SnapshotStoreOptions {
  /** Per-session cap. Defaults to 2 MB and only the tail is kept. */
  maxBytes?: number;
  /** Number of snapshot files kept during a prune. Defaults to 64. */
  maxFiles?: number;
}

const DEFAULT_MAX_BYTES = 2 * 1024 * 1024;
const DEFAULT_MAX_FILES = 64;
const MAX_ID_LENGTH = 128;
const LINE_BOUNDARY_WINDOW = 4096;
const SESSION_ID_RE = /^[A-Za-z0-9_-]{1,128}$/;
const SNAPSHOT_FILE_RE = /^([A-Za-z0-9_-]{1,128})\.ansi$/;

function validId(sessionId: string): boolean {
  return typeof sessionId === 'string' && sessionId.length <= MAX_ID_LENGTH && SESSION_ID_RE.test(sessionId);
}

/** Read only the last `maxBytes` bytes, starting on a UTF-8 boundary. */
async function readTail(file: string, maxBytes: number): Promise<Buffer> {
  const handle = await fsp.open(file, 'r');
  try {
    const stat = await handle.stat();
    const start = Math.max(0, stat.size - maxBytes);
    const length = stat.size - start;
    const raw = Buffer.alloc(length);
    await handle.read(raw, 0, length, start);
    let offset = 0;
    while (offset < raw.length && (raw[offset] & 0xc0) === 0x80) offset += 1;
    return raw.subarray(offset);
  } finally {
    await handle.close().catch(() => {});
  }
}

/** Drop an escape sequence cut in half at the beginning of a tail. */
function trimLeadingPartialEscape(text: string): string {
  if (!text.startsWith('\x1b')) return text;
  const complete = /^\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[@-_])/.exec(text);
  if (complete) return text;
  const partial = /^\x1b(?:\[[0-?]*[ -/]*|\][^\x07\x1b]*)?/.exec(text);
  return text.slice(partial ? partial[0].length : 1);
}

/** Drop an escape sequence cut in half at the end of a truncated file. */
function trimIncompleteTrailingEscape(text: string): string {
  if (!text.includes('\x1b')) return text;
  let match = /\x1b\[[0-?]*[ -/]*$/.exec(text);
  if (match) return text.slice(0, match.index);
  match = /\x1b\][^\x07\x1b]*$/.exec(text);
  if (match) return text.slice(0, match.index);
  if (text.endsWith('\x1b')) return text.slice(0, -1);
  return text;
}

/**
 * Keep the tail of an oversized snapshot. Prefer starting after a newline so a
 * cursor/color sequence is not severed, but never read backwards more than a
 * few KB for it.
 */
function truncateSnapshot(data: string, maxBytes: number): string {
  const buffer = Buffer.from(data, 'utf8');
  if (buffer.length <= maxBytes) return trimIncompleteTrailingEscape(data);
  let start = buffer.length - maxBytes;
  while (start < buffer.length && (buffer[start] & 0xc0) === 0x80) start += 1;
  const newline = buffer.indexOf(0x0a, start);
  if (newline >= 0 && newline - start <= LINE_BOUNDARY_WINDOW) start = newline + 1;
  let text = buffer.subarray(start).toString('utf8');
  text = trimLeadingPartialEscape(text);
  text = trimIncompleteTrailingEscape(text);
  return text;
}

export class SnapshotStore {
  readonly dir: string;
  readonly maxBytes: number;
  readonly maxFiles: number;

  /** Latest payload per session waiting for the current writer to pick it up. */
  private latest = new Map<string, string>();
  private chains = new Map<string, Promise<boolean>>();
  private tempSeq = 0;

  constructor(stateDir: string, options: SnapshotStoreOptions = {}) {
    this.dir = path.join(stateDir, 'snapshots');
    this.maxBytes = Math.max(32, Math.floor(options.maxBytes ?? DEFAULT_MAX_BYTES));
    this.maxFiles = Math.max(1, Math.floor(options.maxFiles ?? DEFAULT_MAX_FILES));
  }

  async ensureDir(): Promise<void> {
    await fsp.mkdir(this.dir, { recursive: true, mode: 0o700 });
  }

  /** Absolute file path, or null for an unsafe session id. */
  fileFor(sessionId: string): string | null {
    if (!validId(sessionId)) return null;
    return path.join(this.dir, `${sessionId}.ansi`);
  }

  /** Path recorded in state.json (POSIX separators, never absolute). */
  relativePath(sessionId: string): string | null {
    if (!validId(sessionId)) return null;
    return `snapshots/${sessionId}.ansi`;
  }

  async load(sessionId: string): Promise<SnapshotRecord | null> {
    const file = this.fileFor(sessionId);
    if (!file) return null;
    let stat;
    try {
      stat = await fsp.stat(file);
    } catch {
      return null;
    }
    if (!stat.isFile()) return null;

    const truncated = stat.size > this.maxBytes;
    let buffer: Buffer;
    try {
      buffer = truncated ? await readTail(file, this.maxBytes) : await fsp.readFile(file);
    } catch (err) {
      log(`读取快照 ${sessionId} 失败:`, err);
      return null;
    }
    const at = Number.isFinite(stat.mtimeMs) && stat.mtimeMs > 0 ? stat.mtimeMs : Date.now();
    if (buffer.includes(0)) {
      return { data: '', at, bytes: stat.size, corrupted: true, truncated };
    }
    let text: string;
    try {
      text = new TextDecoder('utf-8', { fatal: true }).decode(buffer);
    } catch {
      return { data: '', at, bytes: stat.size, corrupted: true, truncated };
    }
    text = trimIncompleteTrailingEscape(trimLeadingPartialEscape(text));
    return { data: text, at, bytes: stat.size, corrupted: false, truncated };
  }

  /**
   * Queue an atomic write. Concurrent calls for one session are coalesced: the
   * current writer finishes, then picks up only the newest payload.
   */
  async save(sessionId: string, data: string): Promise<boolean> {
    if (!validId(sessionId) || typeof data !== 'string') return false;
    this.latest.set(sessionId, data);
    const running = this.chains.get(sessionId);
    if (running) return running;
    const task = this.drain(sessionId).finally(() => {
      if (this.chains.get(sessionId) === task) this.chains.delete(sessionId);
    });
    this.chains.set(sessionId, task);
    return task;
  }

  async remove(sessionId: string): Promise<void> {
    this.latest.delete(sessionId);
    const running = this.chains.get(sessionId);
    if (running) await running.catch(() => {});
    // A writer may have queued another payload while we waited; drop it too.
    this.latest.delete(sessionId);
    const file = this.fileFor(sessionId);
    if (!file) return;
    try {
      await fsp.rm(file, { force: true });
    } catch (err) {
      log(`删除快照 ${sessionId} 失败:`, err);
    }
  }

  /**
   * Startup cleanup: remove temp files, snapshots for sessions that no longer
   * exist, and all but the newest `maxFiles` snapshots.
   */
  async prune(validIds: Iterable<string>, options: { maxFiles?: number } = {}): Promise<{ removed: number }> {
    const valid = new Set(validIds);
    const limit = Math.max(1, Math.floor(options.maxFiles ?? this.maxFiles));
    let entries;
    try {
      entries = await fsp.readdir(this.dir, { withFileTypes: true });
    } catch {
      return { removed: 0 };
    }
    let removed = 0;
    const kept: Array<{ file: string; mtime: number }> = [];
    for (const entry of entries) {
      if (!entry.isFile()) continue;
      const file = path.join(this.dir, entry.name);
      if (entry.name.endsWith('.tmp') || entry.name.startsWith('.')) {
        if (await this.unlink(file)) removed += 1;
        continue;
      }
      const match = SNAPSHOT_FILE_RE.exec(entry.name);
      if (!match || !valid.has(match[1])) {
        if (await this.unlink(file)) removed += 1;
        continue;
      }
      try {
        const stat = await fsp.stat(file);
        kept.push({ file, mtime: stat.mtimeMs });
      } catch {
        /* raced with a delete */
      }
    }
    kept.sort((a, b) => b.mtime - a.mtime);
    for (const extra of kept.slice(limit)) {
      if (await this.unlink(extra.file)) removed += 1;
    }
    return { removed };
  }

  private async unlink(file: string): Promise<boolean> {
    try {
      await fsp.rm(file, { force: true });
      return true;
    } catch {
      return false;
    }
  }

  private async drain(sessionId: string): Promise<boolean> {
    let ok = true;
    try {
      while (this.latest.has(sessionId)) {
        const data = this.latest.get(sessionId)!;
        this.latest.delete(sessionId);
        try {
          await this.writeAtomic(sessionId, data);
        } catch (err) {
          ok = false;
          log(`写入快照 ${sessionId} 失败:`, err);
        }
      }
    } finally {
      /* the coalescing map is cleaned by save()'s finally */
    }
    return ok;
  }

  private async writeAtomic(sessionId: string, data: string): Promise<void> {
    const file = this.fileFor(sessionId);
    if (!file) return;
    await this.ensureDir();
    const text = truncateSnapshot(data, this.maxBytes);
    const temp = path.join(this.dir, `.${sessionId}-${process.pid}-${++this.tempSeq}.tmp`);
    try {
      await fsp.writeFile(temp, text, { mode: 0o600 });
      try {
        await fsp.rename(temp, file);
      } catch {
        // Windows can refuse to replace an existing file; mirror state.ts.
        await fsp.rm(file, { force: true }).catch(() => {});
        await fsp.rename(temp, file);
      }
      await fsp.chmod(file, 0o600).catch(() => {});
    } finally {
      await fsp.rm(temp, { force: true }).catch(() => {});
    }
  }
}
