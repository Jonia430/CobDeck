import assert from 'node:assert/strict';
import test from 'node:test';
import enUS from './en-US.ts';
import zhCN from './zh-CN.ts';

test('every English error code has a Chinese fallback template', () => {
  const zhCodes = Object.keys(zhCN.errors ?? {});
  const enCodes = Object.keys(enUS.errors ?? {});
  for (const code of enCodes) {
    assert.ok(zhCodes.includes(code), `zh-CN is missing error code ${code}`);
  }
  for (const code of zhCodes) {
    assert.ok(enCodes.includes(code), `en-US is missing error code ${code}`);
  }
});

test('error templates are non-empty and only use named params', () => {
  for (const [code, template] of Object.entries(enUS.errors ?? {})) {
    assert.equal(typeof template, 'string');
    assert.ok(template.trim().length > 0, `empty template for ${code}`);
    for (const match of template.matchAll(/\{([^}]*)\}/g)) {
      assert.match(match[1], /^\w+$/, `bad placeholder in ${code}: ${match[1]}`);
    }
  }
});

test('locale metadata is complete and directions are valid', () => {
  for (const locale of [zhCN, enUS]) {
    assert.match(locale.meta.code, /^[a-z]{2}-[A-Z]{2}$/);
    assert.ok(locale.meta.name.trim().length > 0);
    assert.ok(locale.meta.englishName.trim().length > 0);
    assert.ok(locale.meta.dir === undefined || locale.meta.dir === 'ltr' || locale.meta.dir === 'rtl');
  }
});

test('Chinese stays the source dictionary', () => {
  assert.deepEqual(zhCN.messages, {});
  assert.ok(Object.keys(enUS.messages).length > 100);
});
