#!/usr/bin/env node
/**
 * Seed a demo workspace with three Agent sessions and a two-tab layout.
 * Usage: node scripts/seed-demo.mjs [baseUrl]
 */
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const base = process.argv[2] || 'http://127.0.0.1:7420';
const token = process.env.HIVE_TOKEN || readToken();
const headers = { 'x-hive-token': token, 'content-type': 'application/json' };

function readToken() {
  const candidates = [
    path.join(process.cwd(), '.hive', 'token'),
    path.join(os.homedir(), '.local', 'state', 'hive', 'token'),
    path.join(process.env.LOCALAPPDATA || '', 'hive', 'token'),
    path.join(os.homedir(), 'AppData', 'Local', 'hive', 'token'),
  ];
  for (const file of candidates) {
    try {
      const value = fs.readFileSync(file, 'utf8').trim();
      if (value) return value;
    } catch {
      /* try next */
    }
  }
  console.error('找不到 token。请设置 HIVE_TOKEN，或先启动一次服务端。');
  process.exit(1);
}

async function request(method, url, body) {
  const response = await fetch(base + url, {
    method,
    headers,
    body: body ? JSON.stringify(body) : undefined,
  });
  if (!response.ok) {
    throw new Error(`${method} ${url} → ${response.status}: ${await response.text()}`);
  }
  return response.status === 204 ? null : response.json();
}

const workspaces = await request('GET', '/api/workspaces');
let workspace = workspaces[0];
if (!workspace) {
  workspace = await request('POST', '/api/workspaces', { path: process.cwd(), name: 'myaiterminal' });
  console.log('created workspace', workspace.id);
}
console.log('workspace', workspace.id, workspace.root);

// Reset existing sessions so repeated seeding stays deterministic.
const existing = await request('GET', `/api/sessions?workspace=${workspace.id}`);
for (const session of existing) {
  await request('DELETE', `/api/sessions/${session.id}`);
}

const claude = await request('POST', '/api/sessions', {
  workspaceId: workspace.id,
  name: 'claude',
  command: '',
  cwdRel: '',
});
await new Promise((resolve) => setTimeout(resolve, 1800));
await request('POST', `/api/sessions/${claude.id}/input`, { data: 'hive-demo --name claude\r' });
const shell = await request('POST', '/api/sessions', {
  workspaceId: workspace.id,
  name: 'shell',
  command: 'git status --short; git log --oneline -3',
  cwdRel: '',
});
const build = await request('POST', '/api/sessions', {
  workspaceId: workspace.id,
  name: 'build',
  command: 'node scripts/build-loop.mjs',
  cwdRel: '',
});

await new Promise((resolve) => setTimeout(resolve, 1200));

const layout = {
  workspaceId: workspace.id,
  tabs: [
    {
      id: 'tab_main',
      title: 'main',
      root: {
        type: 'split',
        id: 'split_main',
        dir: 'row',
        ratio: 0.54,
        a: { type: 'leaf', id: 'pane_claude', sessionId: claude.id },
        b: { type: 'leaf', id: 'pane_shell', sessionId: shell.id },
      },
    },
    {
      id: 'tab_build',
      title: 'build',
      root: { type: 'leaf', id: 'pane_build', sessionId: build.id },
    },
  ],
  activeTabId: 'tab_main',
};
await request('PUT', '/api/layout', layout);

console.log('seeded sessions:', claude.id, shell.id, build.id);
console.log('open', `${base}/?token=${encodeURIComponent(token)}`);
