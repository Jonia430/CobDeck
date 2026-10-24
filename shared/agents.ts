import type { AgentDefinition } from './types.ts';

/**
 * Pure helpers for user-defined agents. Shared by the server (validation,
 * launch command building) and the client (form parsing/preview).
 *
 * Security rules:
 * - The server never runs a shell for an agent definition, but the PTY is an
 *   interactive shell, so every token is quoted before it is written there.
 * - Tokens, names and env values reject control characters, which blocks the
 *   obvious `\n` command-injection route.
 * - `HIVE_*` env keys are reserved for session metadata.
 */
export const AGENT_LIMITS = {
  id: 40,
  name: 80,
  bin: 200,
  alias: 80,
  aliases: 20,
  args: 40,
  arg: 500,
  launch: 500,
  envEntries: 30,
  envKey: 64,
  envValue: 2000,
  description: 200,
  icon: 16,
} as const;

export const AGENT_ID_RE = /^[a-z0-9][a-z0-9._-]{0,39}$/;
export const AGENT_ENV_KEY_RE = /^[A-Za-z_][A-Za-z0-9_]{0,63}$/;
export const AGENT_COLOR_RE = /^#[0-9a-fA-F]{3,8}$/;
export const DEFAULT_AGENT_COLOR = '#8b9bb4';

export type ShellKind = 'posix' | 'powershell' | 'cmd';

export type AgentValidation =
  | { ok: true; value: AgentDefinition }
  | { ok: false; field: string };

function hasControl(value: string): boolean {
  return /[\u0000-\u001f\u007f]/.test(value);
}

function cleanString(value: unknown, max: number, field: string): string | null {
  if (typeof value !== 'string') return null;
  const trimmed = value.trim();
  if (!trimmed || trimmed.length > max || hasControl(trimmed)) return null;
  return trimmed;
}

/** Quote one argv token for the shell the session runs, without executing a shell here. */
export function quoteShellToken(token: string, kind: ShellKind = 'posix'): string {
  const safe = /^[A-Za-z0-9_@%+=:,./\\-]+$/.test(token);
  if (kind === 'powershell') {
    return safe ? token : `'${token.replace(/'/g, "''")}'`;
  }
  if (kind === 'cmd') {
    if (safe && !/[%!^&|<>]/.test(token)) return token;
    return `"${token.replace(/"/g, '""')}"`;
  }
  return safe ? token : `'${token.replace(/'/g, `'\\''`)}'`;
}

/**
 * Split a launch/args string into argv. Quotes group whitespace and a
 * backslash escapes the next character (inside double quotes) or itself
 * outside quotes. There is no variable expansion, globbing, pipe or redirect
 * handling.
 */
export function tokenizeArgs(line: string): string[] {
  const tokens: string[] = [];
  let current = '';
  let quote: '"' | "'" | null = null;
  let started = false;
  for (let index = 0; index < line.length; index += 1) {
    const char = line[index];
    if (quote) {
      if (char === quote) {
        quote = null;
      } else if (char === '\\' && quote === '"' && index + 1 < line.length) {
        current += line[index + 1];
        index += 1;
      } else {
        current += char;
      }
      started = true;
      continue;
    }
    if (char === '"' || char === "'") {
      quote = char;
      started = true;
      continue;
    }
    if (char === '\\' && index + 1 < line.length) {
      current += line[index + 1];
      index += 1;
      started = true;
      continue;
    }
    if (/\s/.test(char)) {
      if (started || current) tokens.push(current);
      current = '';
      started = false;
      continue;
    }
    current += char;
    started = true;
  }
  if (started || current) tokens.push(current);
  return tokens;
}

/** Render argv for the Settings editor so tokenizeArgs() round-trips exactly. */
export function formatArgsForEditing(args: string[]): string {
  return args
    .map((arg) => {
      if (arg === '') return '""';
      if (!/[\s"'\\]/.test(arg)) return arg;
      return `"${arg.replace(/\\/g, '\\\\').replace(/"/g, '\\"')}"`;
    })
    .join(' ');
}

export function slugifyAgentId(name: string): string {
  const slug = name
    .toLowerCase()
    .normalize('NFKD')
    .replace(/[^a-z0-9._-]+/g, '-')
    .replace(/^[-.]+|[-.]+$/g, '')
    .slice(0, AGENT_LIMITS.id);
  return slug || 'agent';
}

function normalizeArgs(input: unknown): string[] | null {
  if (input === undefined || input === null) return [];
  const list = typeof input === 'string' ? tokenizeArgs(input) : input;
  if (!Array.isArray(list)) return null;
  if (list.length > AGENT_LIMITS.args) return null;
  const out: string[] = [];
  for (const raw of list) {
    if (typeof raw !== 'string') return null;
    if (!raw.length) continue;
    if (raw.length > AGENT_LIMITS.arg || hasControl(raw)) return null;
    out.push(raw);
  }
  return out;
}

function normalizeEnv(input: unknown): Record<string, string> | null {
  if (input === undefined || input === null) return {};
  if (typeof input !== 'object' || Array.isArray(input)) return null;
  const entries = Object.entries(input as Record<string, unknown>);
  if (entries.length > AGENT_LIMITS.envEntries) return null;
  const out: Record<string, string> = {};
  for (const [key, value] of entries) {
    if (!AGENT_ENV_KEY_RE.test(key) || key.length > AGENT_LIMITS.envKey) return null;
    if (key.toUpperCase().startsWith('HIVE_')) return null;
    if (typeof value !== 'string') return null;
    if (value.length > AGENT_LIMITS.envValue || value.includes('\0')) return null;
    out[key] = value;
  }
  return out;
}

/**
 * Validate and normalize untrusted input (HTTP body or state.json).
 * `field` is a machine-readable identifier so the client can point at the form
 * input without the server embedding natural language.
 */
export function normalizeAgentDefinition(input: unknown): AgentValidation {
  if (!input || typeof input !== 'object' || Array.isArray(input)) return { ok: false, field: 'agent' };
  const raw = input as Record<string, unknown>;
  const id = typeof raw.id === 'string' ? raw.id.trim().toLowerCase() : '';
  if (!AGENT_ID_RE.test(id)) return { ok: false, field: 'id' };
  const name = cleanString(raw.name, AGENT_LIMITS.name, 'name');
  if (!name) return { ok: false, field: 'name' };
  const bin = cleanString(raw.bin, AGENT_LIMITS.bin, 'bin');
  if (!bin) return { ok: false, field: 'bin' };

  const aliases: string[] = [];
  if (raw.aliases !== undefined) {
    if (!Array.isArray(raw.aliases) || raw.aliases.length > AGENT_LIMITS.aliases) {
      return { ok: false, field: 'aliases' };
    }
    for (const alias of raw.aliases) {
      if (typeof alias !== 'string') return { ok: false, field: 'aliases' };
      const trimmed = alias.trim();
      if (!trimmed) continue;
      if (trimmed.length > AGENT_LIMITS.alias || hasControl(trimmed)) return { ok: false, field: 'aliases' };
      if (!aliases.includes(trimmed)) aliases.push(trimmed);
    }
  }
  if (!aliases.length) aliases.push(bin);

  const args = normalizeArgs(raw.args);
  if (!args) return { ok: false, field: 'args' };

  let launch: string | undefined;
  if (raw.launch !== undefined && raw.launch !== null && raw.launch !== '') {
    const value = cleanString(raw.launch, AGENT_LIMITS.launch, 'launch');
    if (!value) return { ok: false, field: 'launch' };
    if (!tokenizeArgs(value).length) return { ok: false, field: 'launch' };
    launch = value;
  }

  const env = normalizeEnv(raw.env);
  if (!env) return { ok: false, field: 'env' };

  let description: string | undefined;
  if (raw.description !== undefined && raw.description !== null && raw.description !== '') {
    if (typeof raw.description !== 'string' || raw.description.length > AGENT_LIMITS.description) {
      return { ok: false, field: 'description' };
    }
    description = raw.description.trim() || undefined;
  }

  const color =
    typeof raw.color === 'string' && AGENT_COLOR_RE.test(raw.color.trim())
      ? raw.color.trim()
      : DEFAULT_AGENT_COLOR;

  const icon =
    typeof raw.icon === 'string' && raw.icon.trim() && raw.icon.trim().length <= AGENT_LIMITS.icon
      ? raw.icon.trim()
      : undefined;

  const workspaceId = cleanString(raw.workspaceId, 80, 'workspaceId') ?? undefined;

  const value: AgentDefinition = {
    id,
    name,
    bin,
    aliases,
    args,
    ...(launch ? { launch } : {}),
    // Keeping `env` absent means "leave stored secrets untouched"; an explicit
    // object (even {}) means "replace with these values".
    ...(raw.env !== undefined && raw.env !== null ? { env } : {}),
    ...(description ? { description } : {}),
    color,
    ...(icon ? { icon } : {}),
    enabled: raw.enabled !== false,
    ...(workspaceId ? { workspaceId } : {}),
  };
  return { ok: true, value };
}

/** Normalize a list, dropping invalid entries and duplicate ids (last wins). */
export function normalizeAgentList(input: unknown): AgentDefinition[] {
  if (!Array.isArray(input)) return [];
  const byId = new Map<string, AgentDefinition>();
  for (const item of input) {
    const result = normalizeAgentDefinition(item);
    if (!result.ok) continue;
    byId.delete(result.value.id);
    byId.set(result.value.id, result.value);
  }
  return [...byId.values()];
}

/** Public (wire) view: env values never leave the server once saved. */
export function sanitizeAgentDefinition(definition: AgentDefinition): AgentDefinition {
  const { env, ...rest } = definition;
  return { ...rest, envKeys: Object.keys(env ?? {}) };
}

/**
 * Merge an incoming registry with the stored one. An empty env value means
 * "keep the existing secret", so the UI can show only keys without echoing
 * values; omitting a key removes it.
 */
export function mergeAgentDefinitions(
  existing: AgentDefinition[],
  incoming: AgentDefinition[],
): AgentDefinition[] {
  return incoming.map((definition) => {
    const previous = existing.find((item) => item.id === definition.id);
    if (definition.env === undefined) {
      // No env field in the payload: keep the stored secrets.
      return { ...definition, env: previous?.env ?? {} };
    }
    const env: Record<string, string> = {};
    for (const [key, value] of Object.entries(definition.env)) {
      if (value === '' && previous?.env?.[key]) env[key] = previous.env[key];
      else env[key] = value;
    }
    return { ...definition, env };
  });
}

/** The subset of fields needed to build a launch argv. */
export interface LaunchableAgent {
  bin: string;
  args?: string[];
  launch?: string;
}

/** The full argv used to launch: launch template (or bin) followed by extra args. */
export function resolveAgentArgv(definition: LaunchableAgent): string[] {
  const head = definition.launch?.trim() ? tokenizeArgs(definition.launch) : [definition.bin];
  const base = head.length ? head : [definition.bin];
  return [...base, ...(definition.args ?? [])];
}

/** A shell-safe command line for the PTY. Every token is quoted individually. */
export function buildLaunchCommand(definition: LaunchableAgent, kind: ShellKind = 'posix'): string {
  return resolveAgentArgv(definition)
    .map((token) => quoteShellToken(token, kind))
    .join(' ');
}
