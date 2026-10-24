import assert from 'node:assert/strict';
import fsp from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import type { AgentDefinition } from '../shared/types.ts';
import { normalizeAgentDefinition } from '../shared/agents.ts';
import { Store } from './state.ts';

async function tempDir(): Promise<string> {
  return await fsp.mkdtemp(path.join(os.tmpdir(), 'hive-state-'));
}

async function writeState(dir: string, payload: unknown): Promise<void> {
  await fsp.writeFile(path.join(dir, 'state.json'), JSON.stringify(payload, null, 2));
}

function agent(patch: Partial<AgentDefinition> = {}): AgentDefinition {
  const result = normalizeAgentDefinition({
    id: 'my-agent',
    name: 'My Agent',
    bin: 'my-agent',
    aliases: ['my-agent', 'ma'],
    ...patch,
  });
  if (!result.ok) throw new Error(result.field);
  return result.value;
}

test('legacy state with only disabledAgents loads and is not rewritten with junk', async () => {
  const dir = await tempDir();
  try {
    await writeState(dir, {
      version: 1,
      token: 'legacy-token',
      workspaces: [],
      layouts: {},
      sessions: [],
      settings: { disabledAgents: ['hive-demo'] },
    });
    const store = new Store(dir);
    await store.load();
    assert.equal(store.getToken(), 'legacy-token');
    assert.deepEqual(store.getSettings().disabledAgents, ['hive-demo']);
    assert.deepEqual(store.getSettings().agents, []);
    assert.deepEqual(store.getAgentDefinitions(), []);
  } finally {
    await fsp.rm(dir, { recursive: true, force: true });
  }
});

test('custom agents persist and env values never appear in the wire settings', async () => {
  const dir = await tempDir();
  try {
    await writeState(dir, {
      version: 1,
      token: 't',
      workspaces: [],
      layouts: {},
      sessions: [],
      settings: {
        disabledAgents: [],
        language: 'en-US',
        agents: [agent({ env: { API_KEY: 'secret', FLAG: '1' } })],
      },
    });
    const store = new Store(dir);
    await store.load();
    const wire = store.getSettings();
    assert.equal(wire.agents.length, 1);
    assert.equal(wire.agents[0].env, undefined);
    assert.deepEqual(wire.agents[0].envKeys, ['API_KEY', 'FLAG']);
    assert.equal(JSON.stringify(wire).includes('secret'), false);

    const internal = store.getAgentDefinitions();
    assert.equal(internal[0].env?.API_KEY, 'secret');

    // Empty value keeps the stored secret; deleting a key removes it.
    store.updateSettings({ agents: [{ ...wire.agents[0], env: { API_KEY: '', FLAG: '' } }] });
    assert.deepEqual(store.getAgentDefinitions()[0].env, { API_KEY: 'secret', FLAG: '1' });
    store.updateSettings({ agents: [{ ...wire.agents[0], env: {} }] });
    assert.deepEqual(store.getAgentDefinitions()[0].env, {});
  } finally {
    await fsp.rm(dir, { recursive: true, force: true });
  }
});

test('invalid agent entries in state are dropped instead of crashing', async () => {
  const dir = await tempDir();
  try {
    await writeState(dir, {
      version: 1,
      token: 't',
      workspaces: [],
      layouts: {},
      sessions: [],
      settings: {
        disabledAgents: [],
        agents: [
          { id: 'bad id', name: 'nope', bin: 'x' },
          agent(),
        ],
      },
    });
    const store = new Store(dir);
    await store.load();
    assert.deepEqual(
      store.getAgentDefinitions().map((item) => item.id),
      ['my-agent'],
    );
  } finally {
    await fsp.rm(dir, { recursive: true, force: true });
  }
});
