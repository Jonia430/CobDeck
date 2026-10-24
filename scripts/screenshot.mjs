#!/usr/bin/env node
/**
 * Take a deterministic screenshot with the locally installed Edge.
 * Usage: node scripts/screenshot.mjs [outFile] [--diff]
 */
import fs from 'node:fs';
import path from 'node:path';
import { chromium } from 'playwright-core';

const out = process.argv[2] || 'docs/overview.png';
const wantDiff = process.argv.includes('--diff');
const base = process.env.HIVE_URL || 'http://127.0.0.1:7420';
const token = process.env.HIVE_TOKEN || 'demo-token';
const edge = 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe';

fs.mkdirSync(path.dirname(out), { recursive: true });

const browser = await chromium.launch({
  executablePath: edge,
  headless: true,
  args: ['--disable-gpu', '--font-render-hinting=none', '--force-device-scale-factor=1'],
});
const page = await browser.newPage({ viewport: { width: 1760, height: 1040 }, deviceScaleFactor: 1 });
const errors = [];
page.on('pageerror', (error) => errors.push(`pageerror: ${error.message}`));
page.on('console', (message) => {
  if (message.type() === 'error') errors.push(`console: ${message.text()}`);
});

await page.goto(`${base}/?token=${encodeURIComponent(token)}`, { waitUntil: 'networkidle', timeout: 30_000 });
await page.waitForSelector('.pane', { timeout: 20_000 });
await page.waitForTimeout(3200);

if (wantDiff) {
  await page.locator('.rail-btn[title="Git"]').click();
  await page.waitForTimeout(900);
  const row = page.locator('.git-row').first();
  if (await row.count()) {
    await row.click();
    await page.waitForTimeout(1200);
  }
} else {
  const readme = page.getByText('README.md', { exact: true }).first();
  if (await readme.count()) {
    await readme.click();
    await page.waitForTimeout(1300);
  }
}

await page.screenshot({ path: out, fullPage: false });
console.log(`saved ${out}`);
if (errors.length) {
  console.log('browser errors:');
  for (const error of errors.slice(0, 20)) console.log(' -', error);
} else {
  console.log('no browser errors');
}
await browser.close();
