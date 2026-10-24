import fsp from 'node:fs/promises';
import path from 'node:path';
import type { SearchHit, SearchResponse } from '../shared/types.ts';
import { IGNORE_ALWAYS, IGNORE_DIRS, listAllFiles, looksBinary } from './files.ts';
import { HttpError, clamp } from './util.ts';

/**
 * Workspace content search.
 *
 * Deliberately dependency-free: no ripgrep binary. The scan is async and
 * time-sliced so a large repository cannot lock the event loop, and it stops at
 * a hit limit or a wall-clock budget. Paths come from listAllFiles() (git
 * ls-files when available) and are re-filtered here so ignored directories can
 * never slip in even when they are tracked or git is missing.
 */
export const SEARCH_LIMITS = {
  maxFileBytes: 1024 * 1024,
  maxQueryLength: 200,
  previewLength: 240,
  defaultLimit: 100,
  maxLimit: 200,
  defaultTimeoutMs: 2000,
  maxTimeoutMs: 10_000,
  defaultMaxFiles: 5000,
  maxMaxFiles: 50_000,
} as const;

export interface SearchOptions {
  query: string;
  caseSensitive?: boolean;
  regex?: boolean;
  limit?: number;
  timeoutMs?: number;
  maxFiles?: number;
  /** Return true to stop early (client disconnected). */
  shouldStop?: () => boolean;
  /** Injectable clock for tests. */
  now?: () => number;
}

interface Match {
  index: number;
  length: number;
}

function isIgnored(rel: string): boolean {
  for (const part of rel.split('/')) {
    if (IGNORE_ALWAYS.has(part) || IGNORE_DIRS.has(part)) return true;
  }
  return false;
}

function buildHit(rel: string, lineNumber: number, line: string, matchIndex: number, matchLength: number): SearchHit {
  const longest = Math.max(1, SEARCH_LIMITS.previewLength);
  const windowStart = Math.max(0, Math.min(matchIndex - 40, Math.max(0, line.length - longest)));
  const body = line.slice(windowStart, windowStart + longest);
  const prefix = windowStart > 0 ? '…' : '';
  const suffix = windowStart + longest < line.length ? '…' : '';
  const preview = prefix + body + suffix;
  const matchStart = prefix.length + (matchIndex - windowStart);
  return {
    path: rel,
    line: lineNumber,
    column: matchIndex + 1,
    preview,
    matchStart,
    matchLength: Math.max(1, Math.min(matchLength, preview.length - matchStart)),
  };
}

function makeMatcher(query: string, caseSensitive: boolean, regex: boolean): (line: string) => Match | null {
  if (regex) {
    let compiled: RegExp;
    try {
      compiled = new RegExp(query, caseSensitive ? 'g' : 'gi');
    } catch {
      throw new HttpError(400, '正则表达式无效', 'BAD_REGEX');
    }
    return (line: string): Match | null => {
      compiled.lastIndex = 0;
      const match = compiled.exec(line);
      if (!match || !match[0].length) return null;
      return { index: match.index, length: match[0].length };
    };
  }
  const needle = caseSensitive ? query : query.toLowerCase();
  return (line: string): Match | null => {
    const haystack = caseSensitive ? line : line.toLowerCase();
    const index = haystack.indexOf(needle);
    return index >= 0 ? { index, length: needle.length } : null;
  };
}

export async function searchWorkspace(root: string, options: SearchOptions): Promise<SearchResponse> {
  const now = options.now ?? Date.now;
  const started = now();
  const query = (options.query ?? '').slice(0, SEARCH_LIMITS.maxQueryLength);
  const limit = clamp(Math.floor(options.limit ?? SEARCH_LIMITS.defaultLimit), 1, SEARCH_LIMITS.maxLimit);
  const timeoutMs = clamp(Math.floor(options.timeoutMs ?? SEARCH_LIMITS.defaultTimeoutMs), 1, SEARCH_LIMITS.maxTimeoutMs);
  const maxFiles = clamp(Math.floor(options.maxFiles ?? SEARCH_LIMITS.defaultMaxFiles), 1, SEARCH_LIMITS.maxMaxFiles);
  const regex = options.regex === true;
  const caseSensitive = options.caseSensitive === true;

  const empty = (): SearchResponse => ({
    query,
    hits: [],
    truncated: false,
    timedOut: false,
    filesScanned: 0,
    filesSkipped: 0,
    limit,
    elapsedMs: Math.max(0, now() - started),
    regex,
    caseSensitive,
  });
  if (!query) return empty();

  const matcher = makeMatcher(query, caseSensitive, regex);
  const files = await listAllFiles(root);
  const hits: SearchHit[] = [];
  let filesScanned = 0;
  let filesSkipped = 0;
  let truncated = false;
  let timedOut = false;

  for (const rel of files) {
    if (hits.length >= limit) {
      truncated = true;
      break;
    }
    if (options.shouldStop?.()) {
      timedOut = true;
      break;
    }
    // Time-slice: yield to the event loop and check the budget every few files.
    if (now() - started > timeoutMs) {
      timedOut = true;
      break;
    }
    if (filesScanned + filesSkipped >= maxFiles) {
      timedOut = true;
      break;
    }
    if (isIgnored(rel)) {
      filesSkipped += 1;
      continue;
    }
    const abs = path.join(root, rel);
    let stat;
    try {
      stat = await fsp.stat(abs);
    } catch {
      filesSkipped += 1;
      continue;
    }
    if (!stat.isFile() || stat.size > SEARCH_LIMITS.maxFileBytes) {
      filesSkipped += 1;
      continue;
    }
    let buffer: Buffer;
    try {
      buffer = await fsp.readFile(abs);
    } catch {
      filesSkipped += 1;
      continue;
    }
    if (looksBinary(buffer.subarray(0, 8192))) {
      filesSkipped += 1;
      continue;
    }
    filesScanned += 1;
    const text = buffer.toString('utf8');
    if (text.includes('\u0000')) {
      // Binary-ish file that slipped past the heuristic (e.g. UTF-16).
      filesScanned -= 1;
      filesSkipped += 1;
      continue;
    }
    const lines = text.split('\n');
    for (let index = 0; index < lines.length; index += 1) {
      const line = lines[index].endsWith('\r') ? lines[index].slice(0, -1) : lines[index];
      const match = matcher(line);
      if (!match) continue;
      hits.push(buildHit(rel, index + 1, line, match.index, match.length));
      if (hits.length >= limit) {
        truncated = true;
        break;
      }
    }
  }

  return {
    query,
    hits,
    truncated,
    timedOut,
    filesScanned,
    filesSkipped,
    limit,
    elapsedMs: Math.max(0, now() - started),
    regex,
    caseSensitive,
  };
}
