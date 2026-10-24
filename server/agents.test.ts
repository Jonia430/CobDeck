import assert from 'node:assert/strict';
import test from 'node:test';
import type { AgentDefinition, AppSettings } from '../shared/types.ts';
import { normalizeAgentDefinition } from '../shared/agents.ts';
import { DEFAULT_SHORTCUTS, normalizeShortcuts } from '../shared/shortcuts.ts';
import { matchAgentCommand, resolveRegistry } from './agents.ts';
import type { Store } from './state.ts';

function customAgent(patch: Partial<AgentDefinition> = {}): AgentDefinition {
  const result = normalizeAgentDefinition({
    id: 'my-agent',
    name: 'My Agent',
    bin: 'my-agent',
    aliases: ['my-agent', 'ma'],
    color: '#123456',
    ...patch,
  });
  if (!result.ok) throw new Error(result.field);
  return result.value;
}

function fakeStore(patch: Partial<AppSettings> = {}): Store {
  const settings: AppSettings = {
    disabledAgents: [],
    shortcuts: { ...DEFAULT_SHORTCUTS },
    language: 'zh-CN',
    agents: [],
    ...patch,
  };
  return {
    getSettings: () => settings,
    getInternalSettings: () => settings,
  } as unknown as Store;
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
  assert.equal(matchAgentCommand('hive-demo', fakeStore({ disabledAgents: ['hive-demo'] })), null);
  assert.equal(matchAgentCommand('echo hive-demo', fakeStore()), null);
});

test('user-defined aliases are recognized without an installed binary', () => {
  const store = fakeStore({ agents: [customAgent()] });
  const agent = matchAgentCommand('ma --flag', store);
  assert.equal(agent?.id, 'my-agent');
  assert.equal(agent?.name, 'My Agent');
  assert.equal(agent?.color, '#123456');
});

test('custom agents match declared aliases, not generic binaries', () => {
  const store = fakeStore({ agents: [customAgent({ bin: 'node', aliases: ['my-runner'] })] });
  assert.equal(matchAgentCommand('node index.js', store), null);
  assert.equal(matchAgentCommand('my-runner --flag', store)?.id, 'my-agent');
});

test('disabling a custom agent stops recognition', () => {
  const store = fakeStore({ agents: [customAgent()], disabledAgents: ['my-agent'] });
  assert.equal(matchAgentCommand('ma', store), null);
});

test('user definitions override builtin display fields and extend aliases', () => {
  const store = fakeStore({
    agents: [
      customAgent({
        id: 'claude',
        name: 'Claude Pro',
        bin: 'claude',
        aliases: ['claude-pro', 'cc'],
        color: '#ff0000',
        description: 'private wrapper',
      }),
    ],
  });
  const claude = resolveRegistry(store.getInternalSettings()).find((agent) => agent.id === 'claude');
  assert.ok(claude);
  assert.equal(claude.name, 'Claude Pro');
  assert.equal(claude.color, '#ff0000');
  assert.equal(claude.overridden, true);
  assert.equal(claude.builtin, true);
  assert.ok(claude.aliases.includes('claude'));
  assert.ok(claude.aliases.includes('cc'));
  assert.equal(claude.description, 'private wrapper');
});

test('legacy settings without an agents array still work', () => {
  const legacy = {
    disabledAgents: ['hive-demo'],
    shortcuts: { ...DEFAULT_SHORTCUTS },
    language: 'zh-CN',
  } as AppSettings;
  const store = {
    getInternalSettings: () => legacy,
  } as unknown as Store;
  const registry = resolveRegistry(store.getInternalSettings());
  assert.ok(registry.length > 0);
  assert.equal(registry.find((agent) => agent.id === 'hive-demo')?.enabled, false);
  assert.equal(matchAgentCommand('hive-demo', store), null);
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
