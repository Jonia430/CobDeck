import fsp from 'node:fs/promises';
import path from 'node:path';
import type { SearchHit, SearchResponse } from '../shared/types.ts';
import { IGNORE_ALWAYS, IGNORE_DIRS, listAllFiles, looksBinary } from './files.ts';
import { HttpError, clamp, isInside } from './util.ts';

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
  /** Regex is evaluated on a capped slice so one giant line cannot monopolise the loop. */
  maxRegexLine: 2000,
  maxRegexPattern: 200,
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
  /** Include dotfiles/dot-directories (matches the file tree's show-hidden pref). */
  includeHidden?: boolean;
  /** Return true to stop early (client disconnected). */
  shouldStop?: () => boolean;
  /** Injectable clock for tests. */
  now?: () => number;
}

interface Match {
  index: number;
  length: number;
}

function isIgnored(rel: string, includeHidden: boolean): boolean {
  for (const part of rel.split('/')) {
    if (IGNORE_ALWAYS.has(part) || IGNORE_DIRS.has(part)) return true;
    if (!includeHidden && part.startsWith('.')) return true;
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
    assertSafeRegex(query);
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

/**
 * Reject regex shapes known to backtrack catastrophically. This is a guard rail,
 * not a full regex sandbox: the line cap and in-loop budget below are the second
 * line of defence, because JavaScript offers no per-RegExp timeout.
 */
function assertSafeRegex(pattern: string): void {
  if (pattern.length > SEARCH_LIMITS.maxRegexPattern) {
    throw new HttpError(400, '正则表达式过长', 'BAD_REGEX');
  }
  const unsafe = [
    /\([^()]*[+*][^()]*\)\s*[+*{]/, // nested quantifier: (a+)+, (a*)*
    /\([^()]*\|[^()]*\)\s*[+*{]/, // quantified alternation: (a|aa)+
    /\[[^\]]*\][+*]\s*[+*{]/, // [a-z]** 
    /\{\d+,\}\s*\)\s*[+*{]/, // (a{1,})*
    /\\[1-9]/, // backreference
    /\{\d+,\}\s*[+*]/, // (a{1,})*
  ];
  if (unsafe.some((rule) => rule.test(pattern))) {
    throw new HttpError(400, '正则表达式过于复杂，可能造成长时间匹配', 'BAD_REGEX');
  }
}

export async function searchWorkspace(root: string, options: SearchOptions): Promise<SearchResponse> {
  const now = options.now ?? Date.now;
  const started = now();
  const numberOr = (value: number | undefined, fallback: number): number =>
    typeof value === 'number' && Number.isFinite(value) ? Math.floor(value) : fallback;
  const query = (options.query ?? '').trim().slice(0, SEARCH_LIMITS.maxQueryLength);
  const limit = clamp(numberOr(options.limit, SEARCH_LIMITS.defaultLimit), 1, SEARCH_LIMITS.maxLimit);
  const timeoutMs = clamp(numberOr(options.timeoutMs, SEARCH_LIMITS.defaultTimeoutMs), 1, SEARCH_LIMITS.maxTimeoutMs);
  const maxFiles = clamp(numberOr(options.maxFiles, SEARCH_LIMITS.defaultMaxFiles), 1, SEARCH_LIMITS.maxMaxFiles);
  const regex = options.regex === true;
  const caseSensitive = options.caseSensitive === true;
  const includeHidden = options.includeHidden === true;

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

  const realRoot = await fsp.realpath(root).catch(() => null);
  if (!realRoot) throw new HttpError(404, '工作区不存在', 'WORKSPACE_MISSING');
  const matcher = makeMatcher(query, caseSensitive, regex);
  const files = await listAllFiles(root);
  const hits: SearchHit[] = [];
  let filesScanned = 0;
  let filesSkipped = 0;
  let truncated = false;
  let timedOut = false;

  fileLoop: for (const rel of files) {
    if (hits.length >= limit) {
      truncated = true;
      break;
    }
    if (options.shouldStop?.()) {
      timedOut = true;
      break;
    }
    // Time-slice: check the budget before every file and every few lines.
    if (now() - started > timeoutMs) {
      timedOut = true;
      break;
    }
    if (filesScanned + filesSkipped >= maxFiles) {
      timedOut = true;
      break;
    }
    if (isIgnored(rel, includeHidden)) {
      filesSkipped += 1;
      continue;
    }
    const abs = path.join(root, rel);
    // Resolve every candidate before reading: git ls-files can emit tracked
    // symlinks/junctions, and they must never escape the workspace root.
    let realAbs: string;
    try {
      realAbs = await fsp.realpath(abs);
    } catch {
      filesSkipped += 1;
      continue;
    }
    if (!isInside(realRoot, realAbs)) {
      filesSkipped += 1;
      continue;
    }
    let stat;
    try {
      stat = await fsp.stat(realAbs);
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
      buffer = await fsp.readFile(realAbs);
    } catch {
      filesSkipped += 1;
      continue;
    }
    // Re-check after reading: a growing log can exceed the stat size.
    if (buffer.length > SEARCH_LIMITS.maxFileBytes) {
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
      if ((index & 63) === 0 && now() - started > timeoutMs) {
        timedOut = true;
        break fileLoop;
      }
      const line = lines[index].endsWith('\r') ? lines[index].slice(0, -1) : lines[index];
      // A single pathological line (minified bundle, huge log line) is capped so
      // a user regex cannot hold the loop for seconds.
      const subject =
        regex && line.length > SEARCH_LIMITS.maxRegexLine ? line.slice(0, SEARCH_LIMITS.maxRegexLine) : line;
      const match = matcher(subject);
      if (!match) continue;
      hits.push(buildHit(rel, index + 1, line, match.index, match.length));
      if (hits.length >= limit) {
        truncated = true;
        break fileLoop;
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
