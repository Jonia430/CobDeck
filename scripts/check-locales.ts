#!/usr/bin/env node
/**
 * Locale hygiene check.
 *
 * - Lists keys used by `t('...')` in src/ that en-US does not translate.
 * - Lists error codes missing from either dictionary.
 * - Exit code is 0 by default (missing English is allowed and falls back to
 *   Chinese); pass --strict to fail CI.
 */
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import zhCN from '../shared/locales/zh-CN.ts';
import enUS from '../shared/locales/en-US.ts';

const root = path.resolve(fileURLToPath(new URL('..', import.meta.url)));
const strict = process.argv.includes('--strict');

const files: string[] = [];
function walk(dir: string): void {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    if (entry.name === 'node_modules' || entry.name === 'web' || entry.name.startsWith('.')) continue;
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) walk(full);
    else if (/\.(ts|tsx)$/.test(entry.name) && !entry.name.endsWith('.test.ts')) files.push(full);
  }
}
walk(path.join(root, 'src'));

const used = new Set<string>();
const call = /\bt\(\s*'((?:[^'\\]|\\.)*)'/g;
for (const file of files) {
  const text = fs.readFileSync(file, 'utf8');
  for (const match of text.matchAll(call)) {
    used.add(match[1].replace(/\\(['\\])/g, '$1'));
  }
}

const missingEnglish = [...used].filter((key) => !(key in enUS.messages)).sort();
const zhCodes = Object.keys(zhCN.errors ?? {});
const enCodes = Object.keys(enUS.errors ?? {});
const missingErrorZh = enCodes.filter((code) => !zhCodes.includes(code));
const missingErrorEn = zhCodes.filter((code) => !enCodes.includes(code));

console.log(`locales: ${zhCN.meta.code}, ${enUS.meta.code}`);
console.log(`source files scanned: ${files.length}`);
console.log(`keys used via t(): ${used.size}`);
console.log(`en-US messages: ${Object.keys(enUS.messages).length}`);
console.log(`error codes: ${zhCodes.length}`);

if (missingEnglish.length) {
  console.log(`\n[report] ${missingEnglish.length} key(s) used but not translated to en-US (falls back to Chinese):`);
  for (const key of missingEnglish) console.log(`  - ${key}`);
} else {
  console.log('\n[ok] every literal t() key has an en-US translation');
}

if (missingErrorZh.length || missingErrorEn.length) {
  console.log('\n[error] error catalogs differ:');
  for (const code of missingErrorZh) console.log(`  - zh-CN is missing ${code}`);
  for (const code of missingErrorEn) console.log(`  - en-US is missing ${code}`);
} else {
  console.log('[ok] zh-CN and en-US define the same error codes');
}

if (strict && (missingEnglish.length || missingErrorZh.length || missingErrorEn.length)) {
  process.exitCode = 1;
}
