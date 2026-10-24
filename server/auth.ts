import crypto from 'node:crypto';
import fsp from 'node:fs/promises';
import type { IncomingMessage, ServerResponse } from 'node:http';

/**
 * Authentication hardening helpers: request authority checks, rate limiting,
 * audit logging with redaction, and private file permissions.
 *
 * Everything here is intentionally free of server state so it can be unit
 * tested without starting a real HTTP server.
 */

/* --------------------------------- token ---------------------------------- */

/** 32 random bytes, base64url encoded (43 characters, same shape as the old token). */
export function generateToken(): string {
  return crypto.randomBytes(32).toString('base64url');
}

/* --------------------------------- headers -------------------------------- */

function headerValue(value: string | string[] | undefined): string {
  if (Array.isArray(value)) return value[0] || '';
  return value || '';
}

export interface RequestLike {
  headers: IncomingMessage['headers'];
  socket?: { remoteAddress?: string };
}

export function normalizeIp(value: string): string {
  let ip = (value || '').trim().slice(0, 64);
  if (!ip) return 'unknown';
  if (ip.startsWith('[') && ip.endsWith(']')) ip = ip.slice(1, -1);
  const zone = ip.indexOf('%');
  if (zone >= 0) ip = ip.slice(0, zone);
  if (ip.toLowerCase().startsWith('::ffff:')) ip = ip.slice(7);
  return ip || 'unknown';
}

export function isLoopbackIp(value: string): boolean {
  const ip = normalizeIp(value);
  return ip === '::1' || ip === '0:0:0:0:0:0:0:1' || /^127\./.test(ip);
}

export function isLoopbackHostname(hostname: string): boolean {
  const host = (hostname || '').trim().toLowerCase().replace(/^\[|\]$/g, '');
  return host === 'localhost' || host === '::1' || /^127\./.test(host);
}

/**
 * Resolve the client IP for rate limiting and audit logs. Proxy headers are
 * only honored when the operator explicitly opts in: otherwise a client can
 * pick its own bucket by forging X-Forwarded-For.
 */
export function clientIp(req: RequestLike, trustProxy: boolean): string {
  if (trustProxy) {
    const forwarded = headerValue(req.headers['x-forwarded-for']);
    if (forwarded) {
      const first = forwarded.split(',')[0]?.trim().replace(/^"|"$/g, '') || '';
      if (isIpLike(first)) return normalizeIp(first);
    }
  }
  return normalizeIp(req.socket?.remoteAddress || '');
}

function isIpLike(value: string): boolean {
  if (!value || value.length > 64) return false;
  if (!/^[0-9A-Fa-f:.%]+$/.test(value)) return false;
  return value.includes('.') || value.includes(':');
}

/* ------------------------------ host / origin ----------------------------- */

export interface ParsedAuthority {
  hostname: string;
  port: string;
}

/** Parse `example.com:7420`, `127.0.0.1:7420` or `[::1]:7420`. */
export function parseAuthority(value: string): ParsedAuthority | null {
  const raw = (value || '').trim().toLowerCase();
  if (!raw || raw.length > 320) return null;
  if (raw.startsWith('[')) {
    const end = raw.indexOf(']');
    if (end < 0) return null;
    const hostname = raw.slice(1, end);
    const rest = raw.slice(end + 1);
    if (!rest) return { hostname, port: '' };
    if (!rest.startsWith(':') || rest.length === 1) return null;
    return { hostname, port: rest.slice(1) };
  }
  const firstColon = raw.indexOf(':');
  const lastColon = raw.lastIndexOf(':');
  if (firstColon !== -1 && firstColon !== lastColon) return null;
  if (firstColon === -1) return { hostname: raw, port: '' };
  if (firstColon === raw.length - 1) return null;
  return { hostname: raw.slice(0, firstColon), port: raw.slice(firstColon + 1) };
}

/**
 * Basic Host header validation. This rejects values that cannot be a host
 * authority (paths, userinfo, whitespace, control characters, bad ports).
 */
export function parseHostHeader(value: string): ParsedAuthority | null {
  const raw = (value || '').trim();
  if (!raw || raw.length > 255) return null;
  if (/[\s/\\@,"'<>]/.test(raw)) return null;
  if (/[\x00-\x1f\x7f]/.test(raw)) return null;
  const parsed = parseAuthority(raw);
  if (!parsed) return null;
  const { hostname, port } = parsed;
  if (!hostname) return null;
  if (hostname.startsWith('[') || hostname.includes(']')) return null;
  if (raw.startsWith('[')) {
    if (!/^[0-9A-Fa-f:.]+$/.test(hostname)) return null;
  } else if (!/^[A-Za-z0-9._-]+$/.test(hostname) || /^[.-]|[.-]$/.test(hostname)) {
    // Leading/trailing dots are legal in absolute DNS names but unusual here.
    return null;
  }
  if (port) {
    if (!/^\d{1,5}$/.test(port)) return null;
    const n = Number(port);
    if (n < 1 || n > 65535) return null;
  }
  return parsed;
}

/** Compare two `host[:port]` authorities, tolerating an omitted default port. */
export function sameAuthority(a: string, b: string): boolean {
  const left = parseAuthority(a);
  const right = parseAuthority(b);
  if (!left || !right) return false;
  if (!left.hostname || left.hostname !== right.hostname) return false;
  if (left.port && right.port) return left.port === right.port;
  return true;
}

/** Parse HIVE_ALLOWED_ORIGINS: comma separated origins or bare hosts. */
export function parseAllowedOrigins(raw: string | undefined): string[] {
  return (raw || '')
    .split(',')
    .map((value) => value.trim().toLowerCase().replace(/\/+$/, ''))
    .filter(Boolean);
}

function allowedEntryMatchesOrigin(entry: string, origin: URL): boolean {
  const raw = (entry || '').trim().toLowerCase().replace(/\/+$/, '');
  if (!raw) return false;
  if (raw === '*') return true;
  if (raw.includes('://')) {
    let parsed: URL;
    try {
      parsed = new URL(raw);
    } catch {
      return false;
    }
    if (parsed.protocol !== origin.protocol) return false;
    if (parsed.hostname.toLowerCase() !== origin.hostname.toLowerCase()) return false;
    return parsed.port === origin.port;
  }
  const parsed = parseAuthority(raw);
  if (!parsed || parsed.hostname !== origin.hostname.toLowerCase()) return false;
  if (parsed.port) return parsed.port === (origin.port || defaultPort(origin.protocol));
  return origin.port === '';
}

function defaultPort(protocol: string): string {
  return protocol === 'https:' ? '443' : '80';
}

/** Compare the Host header against an Origin URL, including non-default ports. */
function hostMatchesOrigin(hostHeader: string, origin: URL): boolean {
  const host = parseAuthority(hostHeader);
  if (!host || host.hostname !== origin.hostname.toLowerCase()) return false;
  if (host.port) return host.port === (origin.port || defaultPort(origin.protocol));
  return origin.port === '';
}

function allowedEntryMatchesHost(entry: string, host: ParsedAuthority): boolean {
  const raw = (entry || '').trim().toLowerCase();
  if (!raw) return false;
  if (raw === '*') return true;
  let hostname = '';
  let port = '';
  if (raw.includes('://')) {
    try {
      const parsed = new URL(raw);
      hostname = parsed.hostname.toLowerCase();
      port = parsed.port;
    } catch {
      return false;
    }
  } else {
    const parsed = parseAuthority(raw);
    if (!parsed) return false;
    hostname = parsed.hostname;
    port = parsed.port;
  }
  if (hostname !== host.hostname) return false;
  if (port && host.port) return port === host.port;
  return true;
}

export interface OriginOptions {
  /** True when the server listens on a non-loopback address. */
  remote: boolean;
  allowedOrigins: string[];
  hostHeader: string;
}

/**
 * Validate a browser Origin header.
 *
 * - missing Origin is allowed (curl, native clients); browser CSRF always
 *   sends one, and token auth already requires an explicit header;
 * - loopback origins are allowed by default on a loopback listener;
 * - same-host origins are always allowed;
 * - everything else must be in HIVE_ALLOWED_ORIGINS.
 */
export function isOriginAllowed(origin: string, options: OriginOptions): boolean {
  const raw = (origin || '').trim();
  if (!raw) return true;
  let parsed: URL;
  try {
    parsed = new URL(raw);
  } catch {
    return false;
  }
  if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return false;

  for (const entry of options.allowedOrigins) {
    if (allowedEntryMatchesOrigin(entry, parsed)) return true;
  }
  if (options.hostHeader && hostMatchesOrigin(options.hostHeader, parsed)) return true;
  if (!options.remote && isLoopbackHostname(parsed.hostname)) return true;
  return false;
}

export interface AuthorityOptions {
  remote: boolean;
  allowedOrigins: string[];
  /** HIVE_HOST, used to sanity check Host when a whitelist is configured. */
  listenHost?: string;
}

export type AuthorityError = 'missing-host' | 'invalid-host' | 'untrusted-host' | 'untrusted-origin';

/**
 * Validate Host and Origin for one HTTP request (also used for WS upgrades).
 * Returns a short machine-readable reason or null when the request is allowed.
 */
export function checkRequestAuthority(req: RequestLike, options: AuthorityOptions): AuthorityError | null {
  const hostHeader = headerValue(req.headers.host).trim();
  if (!hostHeader) return 'missing-host';
  const host = parseHostHeader(hostHeader);
  if (!host) return 'invalid-host';

  if (options.remote) {
    // With a whitelist configured, also pin the Host header so DNS rebinding
    // cannot reach the server through an unrelated name.
    if (options.allowedOrigins.length > 0) {
      const trustedHost =
        isLoopbackHostname(host.hostname) ||
        (options.listenHost ? sameAuthority(hostHeader, options.listenHost) : false) ||
        options.allowedOrigins.some((entry) => allowedEntryMatchesHost(entry, host));
      if (!trustedHost) return 'untrusted-host';
    }
  }

  const origin = headerValue(req.headers.origin).trim();
  if (origin && !isOriginAllowed(origin, { remote: options.remote, allowedOrigins: options.allowedOrigins, hostHeader })) {
    return 'untrusted-origin';
  }
  return null;
}

/* ------------------------------- rate limit ------------------------------- */

/**
 * In-memory sliding-window limiter. `allow()` records the hit when it returns
 * true; pass `now` in tests to control the clock.
 */
export class SlidingWindowLimiter {
  private hits = new Map<string, number[]>();
  private checks = 0;
  readonly limit: number;
  readonly windowMs: number;

  constructor(limit: number, windowMs = 60_000) {
    if (!Number.isFinite(limit) || limit < 1) throw new Error('limit must be >= 1');
    if (!Number.isFinite(windowMs) || windowMs < 1) throw new Error('windowMs must be >= 1');
    this.limit = limit;
    this.windowMs = windowMs;
  }

  allow(key: string, now = Date.now()): boolean {
    const bucket = (this.hits.get(key) || []).filter((at) => now - at < this.windowMs);
    if (bucket.length >= this.limit) {
      this.hits.set(key, bucket);
      return false;
    }
    bucket.push(now);
    this.hits.set(key, bucket);
    this.checks += 1;
    if (this.checks >= 512) {
      this.checks = 0;
      this.sweep(now);
    }
    return true;
  }

  reset(key?: string): void {
    if (key === undefined) this.hits.clear();
    else this.hits.delete(key);
  }

  private sweep(now: number): void {
    for (const [key, bucket] of this.hits) {
      const kept = bucket.filter((at) => now - at < this.windowMs);
      if (kept.length) this.hits.set(key, kept);
      else this.hits.delete(key);
    }
  }
}

/* --------------------------------- audit ---------------------------------- */

export const REDACTED = '[redacted]';

/**
 * Scrub credentials from arbitrary log text: known token values, sensitive
 * header names/keys, bearer credentials, and long base64url-looking strings.
 */
export function redactSecrets(text: string, extraSecrets: string[] = []): string {
  let output = String(text ?? '');
  for (const secret of extraSecrets) {
    if (secret && secret.length >= 4) output = output.split(secret).join(REDACTED);
  }
  output = output.replace(
    /\b(authorization|x-hive-token|token|password|passwd|secret|cookie|set-cookie)(\s*[:=]\s*)("[^"]*"|'[^']*'|Bearer\s+[^\s,;]+|[^\s,;]+)/gi,
    (_match, name: string, separator: string) => `${name}${separator}${REDACTED}`,
  );
  output = output.replace(/\bBearer\s+[A-Za-z0-9._~+/=-]+/gi, `Bearer ${REDACTED}`);
  // Safety net: a bare token must never survive even when the caller forgot to
  // pass it as a secret.
  output = output.replace(/\b[A-Za-z0-9_-]{32,}\b/g, REDACTED);
  return output;
}

export type AuditResult = 'ok' | 'denied' | 'error';

export interface AuditRecord {
  event: string;
  result: AuditResult;
  ip?: string;
  method?: string;
  path?: string;
  detail?: string;
}

export type AuditSink = (line: string) => void;

let auditSink: AuditSink = (line) => console.log(line);

/** Test hook; production uses stdout. */
export function setAuditSink(sink: AuditSink): void {
  auditSink = sink;
}

export function formatAuditLine(record: AuditRecord, extraSecrets: string[] = []): string {
  const detail = record.detail ? redactSecrets(record.detail, extraSecrets) : undefined;
  const payload = {
    time: new Date().toISOString(),
    event: record.event,
    result: record.result,
    ip: record.ip || 'unknown',
    ...(record.method ? { method: record.method } : {}),
    ...(record.path ? { path: record.path } : {}),
    ...(detail ? { detail } : {}),
  };
  return `[hive][audit] ${JSON.stringify(payload)}`;
}

/** Emit one audit line. Logging must never break a request or leak secrets. */
export function audit(record: AuditRecord, extraSecrets: string[] = []): void {
  try {
    auditSink(formatAuditLine(record, extraSecrets));
  } catch {
    /* ignore logging failures */
  }
}

/* ------------------------------ file security ----------------------------- */

/** Apply 0600 on POSIX; Windows ACLs are managed by the OS and left untouched. */
export async function hardenFileMode(filePath: string): Promise<void> {
  if (process.platform === 'win32') return;
  await fsp.chmod(filePath, 0o600).catch(() => {});
}

/* ----------------------------- security headers ---------------------------- */

export const CSP_REPORT_ONLY = [
  "default-src 'self'",
  "script-src 'self'",
  "style-src 'self' 'unsafe-inline'",
  "img-src 'self' data: blob:",
  "font-src 'self' data:",
  "connect-src 'self' ws: wss:",
  "worker-src 'self' blob:",
  "frame-ancestors 'none'",
  "base-uri 'self'",
  "form-action 'self'",
].join('; ');

export function securityHeaders(): Record<string, string> {
  return {
    'x-content-type-options': 'nosniff',
    'referrer-policy': 'no-referrer',
    'content-security-policy-report-only': CSP_REPORT_ONLY,
  };
}

export function applySecurityHeaders(res: ServerResponse): void {
  for (const [name, value] of Object.entries(securityHeaders())) res.setHeader(name, value);
}
