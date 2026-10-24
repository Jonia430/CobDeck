import assert from 'node:assert/strict';
import test from 'node:test';
import type { AppSettings } from '../shared/types.ts';
import { DEFAULT_SHORTCUTS, normalizeShortcuts } from '../shared/shortcuts.ts';
import { matchAgentCommand } from './agents.ts';
import type { Store } from './state.ts';

function fakeStore(disabledAgents: string[] = []): Store {
  const settings: AppSettings = { disabledAgents, shortcuts: { ...DEFAULT_SHORTCUTS }, language: 'zh-CN' };
  return { getSettings: () => settings } as unknown as Store;
}

test('builtin hive-demo is recognized from a shell command', () => {
  const agent = matchAgentCommand('hive-demo --name claude', fakeStore());
  assert.equal(agent?.id, 'hive-demo');
  assert.equal(agent?.name, 'Hive Demo');
});

test('recognition looks past cd/&& and wrapper commands', () => {
  assert.equal(matchAgentCommand('cd apps/web && hive-demo', fakeStore())?.id, 'hive-demo');
  assert.equal(matchAgentCommand('npx -y hive-demo', fakeStore())?.id, 'hive-demo');
  assert.equal(matchAgentCommand("bash -lc 'hive-demo'", fakeStore()), null);
});

test('installed-only and disabled agents are not recognized', () => {
  assert.equal(matchAgentCommand('claude --resume', fakeStore()), null);
  assert.equal(matchAgentCommand('hive-demo', fakeStore(['hive-demo'])), null);
  assert.equal(matchAgentCommand('echo hive-demo', fakeStore()), null);
});

test('shortcut defaults are complete and unknown keys are ignored', () => {
  assert.ok(DEFAULT_SHORTCUTS.prefix);
  assert.ok(DEFAULT_SHORTCUTS.splitRight);
  const normalized = normalizeShortcuts({
    prefix: 'Ctrl+Shift+Space',
    splitRight: 'S',
    unknown: 'x',
    settings: 'Ctrl+,',
  });
  assert.equal(normalized.prefix, 'Ctrl+Shift+Space');
  assert.equal(normalized.splitRight, 'S');
  assert.equal(normalized.settings, 'Ctrl+,');
  assert.equal((normalized as Record<string, string>).unknown, undefined);
});
