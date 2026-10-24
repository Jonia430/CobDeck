import assert from 'node:assert/strict';
import fsp from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import {
  SlidingWindowLimiter,
  audit,
  checkRequestAuthority,
  clientIp,
  formatAuditLine,
  generateToken,
  isOriginAllowed,
  parseAllowedOrigins,
  parseHostHeader,
  redactSecrets,
  securityHeaders,
  setAuditSink,
} from './auth.ts';
import { Store } from './state.ts';
import { timingSafeEqual } from './util.ts';

function requestLike(headers: Record<string, string>, remoteAddress = '127.0.0.1') {
  return { headers, socket: { remoteAddress } };
}

test('generateToken returns 32-byte base64url tokens', () => {
  const token = generateToken();
  assert.match(token, /^[A-Za-z0-9_-]{43}$/);
  assert.notEqual(generateToken(), token);
});

test('Store.rotateToken atomically replaces state and token files and invalidates the old token', async () => {
  const dir = await fsp.mkdtemp(path.join(os.tmpdir(), 'hive-auth-'));
  try {
    const store = new Store(dir);
    await store.load();
    const oldToken = store.getToken();
    assert.ok(oldToken.length > 0);

    const nextToken = await store.rotateToken();

    assert.notEqual(nextToken, oldToken);
    assert.match(nextToken, /^[A-Za-z0-9_-]{43}$/);
    assert.equal(store.getToken(), nextToken);
    // The credential check used by HTTP and WS rejects the old token at once.
    assert.equal(timingSafeEqual(oldToken, store.getToken()), false);

    const state = JSON.parse(await fsp.readFile(path.join(dir, 'state.json'), 'utf8')) as { token?: string };
    assert.equal(state.token, nextToken);
    const tokenFile = (await fsp.readFile(path.join(dir, 'token'), 'utf8')).trim();
    assert.equal(tokenFile, nextToken);

    const leftovers = (await fsp.readdir(dir)).filter((name) => name.startsWith('.token-'));
    assert.deepEqual(leftovers, [], 'temporary token files must be renamed away');
  } finally {
    await fsp.rm(dir, { recursive: true, force: true });
  }
});

test(
  'token and state files are 0600 on POSIX',
  { skip: process.platform === 'win32' ? 'Windows ACLs are managed by the OS' : false },
  async () => {
    const dir = await fsp.mkdtemp(path.join(os.tmpdir(), 'hive-auth-mode-'));
    try {
      const store = new Store(dir);
      await store.load();
      await store.rotateToken();
      const tokenMode = (await fsp.stat(path.join(dir, 'token'))).mode & 0o777;
      const stateMode = (await fsp.stat(path.join(dir, 'state.json'))).mode & 0o777;
      assert.equal(tokenMode.toString(8), '600');
      assert.equal(stateMode.toString(8), '600');
    } finally {
      await fsp.rm(dir, { recursive: true, force: true });
    }
  },
);

test('redaction removes token, Authorization and x-hive-token values', () => {
  const token = generateToken();
  const text = `bad token=${token} Authorization: Bearer ${token} x-hive-token: ${token}`;
  const redacted = redactSecrets(text, [token]);
  assert.ok(!redacted.includes(token));
  assert.ok(redacted.includes('[redacted]'));
  // The safety net also catches bare long credentials when no secret is passed.
  assert.equal(redactSecrets(`leaked ${token}`).includes(token), false);
});

test('audit lines carry time/IP/event/result but never the token', () => {
  const token = generateToken();
  const line = formatAuditLine(
    {
      event: 'auth.failed',
      result: 'denied',
      ip: '203.0.113.7',
      method: 'POST',
      path: '/api/auth',
      detail: `invalid token=${token} Authorization: Bearer ${token}`,
    },
    [token],
  );
  assert.ok(!line.includes(token));
  assert.ok(line.startsWith('[hive][audit] '));
  const payload = JSON.parse(line.slice('[hive][audit] '.length)) as Record<string, unknown>;
  assert.equal(payload.event, 'auth.failed');
  assert.equal(payload.result, 'denied');
  assert.equal(payload.ip, '203.0.113.7');
  assert.equal(payload.method, 'POST');
  assert.equal(payload.path, '/api/auth');
  assert.equal(typeof payload.time, 'string');
  assert.match(String(payload.time), /^\d{4}-\d{2}-\d{2}T/);
  assert.ok(!JSON.stringify(payload).includes(token));
});

test('audit sink receives the redacted line and logging failures never throw', () => {
  const lines: string[] = [];
  setAuditSink((line) => lines.push(line));
  try {
    audit({ event: 'auth.rotate', result: 'ok', ip: '127.0.0.1', detail: 'token=abcdef' });
    assert.equal(lines.length, 1);
    assert.ok(lines[0].includes('"event":"auth.rotate"'));
    assert.ok(!lines[0].includes('abcdef'));

    setAuditSink(() => {
      throw new Error('sink exploded');
    });
    assert.doesNotThrow(() => audit({ event: 'auth.rotate', result: 'error' }));
  } finally {
    setAuditSink(() => {});
  }
});

test('parseAllowedOrigins splits, trims and lowercases the whitelist', () => {
  assert.deepEqual(parseAllowedOrigins(' https://Hive.Example/ , http://localhost:5173,, '), [
    'https://hive.example',
    'http://localhost:5173',
  ]);
  assert.deepEqual(parseAllowedOrigins(undefined), []);
});

test('origin checks default to loopback/same-host and reject cross-site origins', () => {
  const local = { remote: false, allowedOrigins: [], hostHeader: '127.0.0.1:7420' };
  assert.equal(isOriginAllowed('', local), true);
  assert.equal(isOriginAllowed('http://127.0.0.1:7420', local), true);
  assert.equal(isOriginAllowed('http://localhost:5173', local), true);
  assert.equal(isOriginAllowed('https://evil.example', local), false);
  assert.equal(isOriginAllowed('not a url', local), false);
  assert.equal(isOriginAllowed('file:///etc/passwd', local), false);

  const remote = { remote: true, allowedOrigins: ['https://hive.example'], hostHeader: 'hive.example' };
  assert.equal(isOriginAllowed('https://hive.example', remote), true);
  assert.equal(isOriginAllowed('https://evil.example', remote), false);
  assert.equal(isOriginAllowed('https://hive.example:8443', remote), false);

  const hostOnly = { remote: true, allowedOrigins: ['hive.example:7420'], hostHeader: 'hive.example:7420' };
  assert.equal(isOriginAllowed('http://hive.example:7420', hostOnly), true);
  assert.equal(isOriginAllowed('http://hive.example:9999', hostOnly), false);
});

test('host header validation accepts IPs/hostnames with ports and rejects malformed values', () => {
  assert.deepEqual(parseHostHeader('127.0.0.1:7420'), { hostname: '127.0.0.1', port: '7420' });
  assert.deepEqual(parseHostHeader('example.com'), { hostname: 'example.com', port: '' });
  assert.deepEqual(parseHostHeader('[::1]:7420'), { hostname: '::1', port: '7420' });
  for (const bad of [
    '',
    'bad host',
    'evil.example/path',
    'user@evil.example',
    'evil.example,other.example',
    'example.com:',
    'example.com:99999',
    'http://example.com',
    '[::1',
    '[::1]:',
  ]) {
    assert.equal(parseHostHeader(bad), null, `expected ${JSON.stringify(bad)} to be rejected`);
  }
});

test('checkRequestAuthority validates Host always and Origin on remote listeners', () => {
  assert.equal(
    checkRequestAuthority(requestLike({ host: '127.0.0.1:7420', origin: 'http://127.0.0.1:7420' }), {
      remote: false,
      allowedOrigins: [],
    }),
    null,
  );
  assert.equal(
    checkRequestAuthority(requestLike({ host: '127.0.0.1:7420', origin: 'https://evil.example' }), {
      remote: false,
      allowedOrigins: [],
    }),
    'untrusted-origin',
  );
  assert.equal(
    checkRequestAuthority(requestLike({ origin: 'http://127.0.0.1:7420' }), { remote: false, allowedOrigins: [] }),
    'missing-host',
  );
  assert.equal(
    checkRequestAuthority(requestLike({ host: 'bad host' }), { remote: false, allowedOrigins: [] }),
    'invalid-host',
  );

  const remoteOptions = { remote: true, allowedOrigins: ['https://hive.example'], listenHost: '0.0.0.0' };
  assert.equal(
    checkRequestAuthority(requestLike({ host: 'hive.example', origin: 'https://evil.example' }), remoteOptions),
    'untrusted-origin',
  );
  assert.equal(
    checkRequestAuthority(requestLike({ host: 'evil.example', origin: 'https://evil.example' }), remoteOptions),
    'untrusted-host',
  );
  assert.equal(
    checkRequestAuthority(requestLike({ host: 'hive.example', origin: 'https://hive.example' }), remoteOptions),
    null,
  );
  // Non-browser clients (curl, native WS) do not send Origin.
  assert.equal(checkRequestAuthority(requestLike({ host: 'hive.example' }), remoteOptions), null);
});

test('sliding window rate limiter expires old hits and rejects over-limit bursts', () => {
  const limiter = new SlidingWindowLimiter(3, 1000);
  assert.equal(limiter.allow('ip', 0), true);
  assert.equal(limiter.allow('ip', 400), true);
  assert.equal(limiter.allow('ip', 800), true);
  assert.equal(limiter.allow('ip', 900), false);
  // The hit at 0 has aged out, so one new request is allowed at 1001.
  assert.equal(limiter.allow('ip', 1001), true);
  assert.equal(limiter.allow('ip', 1002), false);
  assert.equal(limiter.allow('other', 1002), true);
  assert.equal(limiter.allow('ip', 1402), true);
});

test('clientIp ignores X-Forwarded-For unless trustProxy is enabled', () => {
  const req = requestLike({ 'x-forwarded-for': '203.0.113.9, 10.0.0.1' }, '::ffff:10.0.0.5');
  assert.equal(clientIp(req, false), '10.0.0.5');
  assert.equal(clientIp(req, true), '203.0.113.9');
  assert.equal(clientIp(requestLike({}, '::ffff:127.0.0.1'), false), '127.0.0.1');
  // Garbage proxy values fall back to the socket instead of creating a bucket.
  assert.equal(clientIp(requestLike({ 'x-forwarded-for': 'not-an-ip' }, '127.0.0.1'), true), '127.0.0.1');
  assert.equal(clientIp(requestLike({}, ''), false), 'unknown');
});

test('security headers include nosniff, no-referrer and report-only CSP', () => {
  const headers = securityHeaders();
  assert.equal(headers['x-content-type-options'], 'nosniff');
  assert.equal(headers['referrer-policy'], 'no-referrer');
  assert.match(headers['content-security-policy-report-only'], /default-src 'self'/);
  assert.match(headers['content-security-policy-report-only'], /style-src 'self' 'unsafe-inline'/);
  assert.match(headers['content-security-policy-report-only'], /frame-ancestors 'none'/);
});
