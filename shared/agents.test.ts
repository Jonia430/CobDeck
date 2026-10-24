import assert from 'node:assert/strict';
import test from 'node:test';
import {
  buildLaunchCommand,
  formatArgsForEditing,
  mergeAgentDefinitions,
  normalizeAgentDefinition,
  resolveAgentArgv,
  sanitizeAgentDefinition,
  slugifyAgentId,
  tokenizeArgs,
} from './agents.ts';
import type { AgentDefinition } from './types.ts';

function definition(patch: Partial<AgentDefinition> = {}): AgentDefinition {
  const result = normalizeAgentDefinition({
    id: 'my-agent',
    name: 'My Agent',
    bin: 'my-agent',
    aliases: ['my-agent', 'ma'],
    ...patch,
  });
  assert.equal(result.ok, true);
  return (result as { ok: true; value: AgentDefinition }).value;
}

test('tokenizeArgs splits quoted argv without shell expansion', () => {
  assert.deepEqual(tokenizeArgs('--model fast'), ['--model', 'fast']);
  assert.deepEqual(tokenizeArgs('--name "my agent" -x'), ['--name', 'my agent', '-x']);
  assert.deepEqual(tokenizeArgs("--path '/tmp/a b'"), ['--path', '/tmp/a b']);
  assert.deepEqual(tokenizeArgs('a && b | c'), ['a', '&&', 'b', '|', 'c']);
});

test('buildLaunchCommand quotes every token for the target shell', () => {
  const def = definition({ launch: 'npx -y @scope/agent', args: ['--name', 'my agent'] });
  assert.equal(
    buildLaunchCommand(def, 'posix'),
    "npx -y @scope/agent --name 'my agent'",
  );
  assert.equal(buildLaunchCommand(def, 'powershell'), "npx -y @scope/agent --name 'my agent'");
  assert.deepEqual(resolveAgentArgv(definition()), ['my-agent']);
  assert.deepEqual(resolveAgentArgv(def), ['npx', '-y', '@scope/agent', '--name', 'my agent']);
});

test('normalizeAgentDefinition rejects unsafe or malformed fields', () => {
  const bad = (input: unknown) => {
    const result = normalizeAgentDefinition(input);
    assert.equal(result.ok, false, `expected invalid: ${JSON.stringify(input)}`);
    return (result as { ok: false; field: string }).field;
  };
  assert.equal(bad(null), 'agent');
  assert.equal(bad({ id: 'Bad Id', name: 'x', bin: 'x' }), 'id');
  assert.equal(bad({ id: 'ok', name: '', bin: 'x' }), 'name');
  assert.equal(bad({ id: 'ok', name: 'x', bin: 'x\nrm -rf /' }), 'bin');
  assert.equal(bad({ id: 'ok', name: 'x', bin: 'x', aliases: ['a\nb'] }), 'aliases');
  assert.equal(bad({ id: 'ok', name: 'x', bin: 'x', args: ['a\nb'] }), 'args');
  assert.equal(bad({ id: 'ok', name: 'x', bin: 'x', launch: 'a\nb' }), 'launch');
  assert.equal(bad({ id: 'ok', name: 'x', bin: 'x', env: { 'BAD KEY': '1' } }), 'env');
  assert.equal(bad({ id: 'ok', name: 'x', bin: 'x', env: { HIVE_TOKEN: '1' } }), 'env');
  assert.equal(bad({ id: 'ok', name: 'x', bin: 'x', env: { KEY: 'a\0b' } }), 'env');
});

test('normalizeAgentDefinition fills defaults and slugifies ids', () => {
  const result = normalizeAgentDefinition({ id: 'my-cli', name: 'My CLI', bin: 'my-cli' });
  assert.equal(result.ok, true);
  const def = (result as { ok: true; value: AgentDefinition }).value;
  assert.deepEqual(def.aliases, ['my-cli']);
  assert.deepEqual(def.args, []);
  assert.equal(def.enabled, true);
  assert.equal(def.color, '#8b9bb4');
  assert.equal(def.env, undefined);
  assert.equal(slugifyAgentId('My Agent 2!'), 'my-agent-2');
});

test('sanitizeAgentDefinition hides env values but keeps key names', () => {
  const def = definition({ env: { API_KEY: 'secret', FLAG: '1' } });
  const safe = sanitizeAgentDefinition(def);
  assert.equal(safe.env, undefined);
  assert.deepEqual(safe.envKeys, ['API_KEY', 'FLAG']);
  assert.equal(JSON.stringify(safe).includes('secret'), false);
});

test('mergeAgentDefinitions keeps secrets for empty values and removes omitted keys', () => {
  const existing = [definition({ env: { API_KEY: 'secret', OLD: 'x' } })];
  const incoming = [
    definition({ env: { API_KEY: '', NEW: 'y' } }),
  ];
  const merged = mergeAgentDefinitions(existing, incoming);
  assert.deepEqual(merged[0].env, { API_KEY: 'secret', NEW: 'y' });
  assert.deepEqual(mergeAgentDefinitions(merged, [definition({ env: {} })])[0].env, {});
  // No env field at all (e.g. a PATCH from an older client) keeps secrets.
  assert.deepEqual(mergeAgentDefinitions(merged, [definition()])[0].env, { API_KEY: 'secret', NEW: 'y' });
});

test('the args editor round-trips spaces, quotes and backslashes', () => {
  const samples = [
    ['--name', 'my agent', '--x'],
    ['a"b', 'c\\d', 'e f'],
    ['plain', '', 'trailing space '],
  ];
  for (const args of samples) {
    assert.deepEqual(tokenizeArgs(formatArgsForEditing(args)), args, JSON.stringify(args));
  }
});
