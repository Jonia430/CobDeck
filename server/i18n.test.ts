import assert from 'node:assert/strict';
import type { ServerResponse } from 'node:http';
import test from 'node:test';
import {
  errorMessage,
  formatMessage,
  negotiateLanguage,
  registerLocale,
  supportedLanguages,
} from './i18n.ts';
import { HttpError, sendError } from './util.ts';

test('explicit x-hive-language wins over Accept-Language', () => {
  assert.equal(negotiateLanguage('en-US', 'zh-CN,zh;q=0.9'), 'en-US');
  assert.equal(negotiateLanguage('en', 'zh-CN'), 'en-US');
  assert.equal(negotiateLanguage('zh', 'en-US'), 'zh-CN');
  // Unsupported explicit language falls back to the default instead of
  // second-guessing the client with a proxy-rewritten header.
  assert.equal(negotiateLanguage('fr-FR', 'en-US'), 'zh-CN');
});

test('Accept-Language is parsed by quality and matched by primary subtag', () => {
  assert.equal(negotiateLanguage(undefined, 'en-US,en;q=0.9'), 'en-US');
  assert.equal(negotiateLanguage('', 'fr-FR,fr;q=0.9,en;q=0.6'), 'en-US');
  assert.equal(negotiateLanguage(undefined, 'zh-TW'), 'zh-CN');
  assert.equal(negotiateLanguage(undefined, 'en;q=0'), 'zh-CN');
  assert.equal(negotiateLanguage(undefined, 'garbage,,;q=abc'), 'zh-CN');
  assert.equal(negotiateLanguage(undefined, ''), 'zh-CN');
});

test('error codes map to localized templates with params', () => {
  assert.equal(errorMessage('en-US', 'UNAUTHORIZED'), 'Unauthorized');
  assert.equal(errorMessage('zh-CN', 'UNAUTHORIZED'), '未授权');
  assert.equal(errorMessage('en-US', 'TOO_LARGE', { limit: '1 MB' }), 'File is too large (limit 1 MB)');
  assert.equal(errorMessage('zh-CN', 'TOO_LARGE', { limit: '1 MB' }), '文件过大（上限 1 MB）');
  // Unknown language falls back to the default, unknown code to the fallback.
  assert.equal(errorMessage('xx-XX', 'UNAUTHORIZED'), '未授权');
  assert.equal(errorMessage('en-US', 'NOPE', undefined, '原始消息'), '原始消息');
  assert.equal(formatMessage('a {b} {c}', { b: 1 }), 'a 1 {c}');
});

test('sendError serializes a localized message, code and params', () => {
  const chunks: string[] = [];
  const res = {
    writeHead: () => res,
    end: (data?: string | Buffer) => {
      if (data) chunks.push(String(data));
      return res;
    },
  } as unknown as ServerResponse;

  sendError(res, new HttpError(404, '工作区不存在', 'WORKSPACE_MISSING'), 'en-US');
  const body = JSON.parse(chunks.join('')) as Record<string, unknown>;
  assert.equal(body.code, 'WORKSPACE_MISSING');
  assert.equal(body.error, 'Workspace not found');

  chunks.length = 0;
  sendError(res, new HttpError(413, '文件过大', 'TOO_LARGE', {}, { limit: '30 MB' }), 'en-US');
  const sized = JSON.parse(chunks.join('')) as Record<string, unknown>;
  assert.equal(sized.error, 'File is too large (limit 30 MB)');
  assert.deepEqual(sized.params, { limit: '30 MB' });

  chunks.length = 0;
  const logs: string[] = [];
  const original = console.error;
  console.error = (...args: unknown[]) => {
    logs.push(args.map((value) => String(value)).join(' '));
  };
  try {
    sendError(res, new Error('secret user input that should not leak'), 'en-US');
  } finally {
    console.error = original;
  }
  const internal = JSON.parse(chunks.join('')) as Record<string, unknown>;
  assert.equal(internal.code, 'INTERNAL');
  assert.equal(internal.error, 'Internal server error');
  assert.equal(JSON.stringify(internal).includes('secret user input'), false);
  // The server log must not repeat the untrusted error message either.
  assert.equal(logs.join(' ').includes('secret user input'), false);
});

test('a discovered locale can be registered at runtime', () => {
  registerLocale({
    meta: { code: 'fr-FR', name: 'Français', englishName: 'French', dir: 'ltr' },
    messages: {},
    errors: { UNAUTHORIZED: 'Non autorisé' },
  });
  assert.ok(supportedLanguages().includes('fr-FR'));
  assert.equal(negotiateLanguage('fr'), 'fr-FR');
  assert.equal(errorMessage('fr-FR', 'UNAUTHORIZED'), 'Non autorisé');
  // Missing codes fall back to the Chinese dictionary, not to the raw key.
  assert.equal(errorMessage('fr-FR', 'NOT_FOUND'), '内容不存在');
});
