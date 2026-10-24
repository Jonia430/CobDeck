import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import type {
  AgentDefinition,
  AgentHealth,
  AgentRef,
  AppSettings,
  DiscoveredAgent,
} from '../shared/types.ts';
import { buildLaunchCommand, tokenizeArgs, type ShellKind } from '../shared/agents.ts';
import { config } from './config.ts';
import type { Store } from './state.ts';
import { detectShellKind, execCollect, HttpError, isInside, whichSync } from './util.ts';

interface CatalogAgent {
  id: string;
  name: string;
  command: string;
  aliases: string[];
  description: string;
  color: string;
  builtin?: boolean;
}

/**
 * Built-in defaults. Users can disable these and can override an entry with the
 * same id (display name, color, aliases, args/env/launch) from Settings.
 * Detection is by executable name, not by guessing from output.
 */
export const AGENT_CATALOG: CatalogAgent[] = [
  {
    id: 'claude',
    name: 'Claude Code',
    command: 'claude',
    aliases: ['claude', 'claude-code', '@anthropic-ai/claude-code'],
    description: 'Anthropic 的终端编程 Agent',
    color: '#d97757',
  },
  {
    id: 'codex',
    name: 'Codex',
    command: 'codex',
    aliases: ['codex', '@openai/codex'],
    description: 'OpenAI Codex CLI',
    color: '#9ae6b4',
  },
  {
    id: 'aider',
    name: 'Aider',
    command: 'aider',
    aliases: ['aider', 'aider-chat'],
    description: 'Aider 结对编程 Agent',
    color: '#8bd49c',
  },
  {
    id: 'gemini',
    name: 'Gemini CLI',
    command: 'gemini',
    aliases: ['gemini', '@google/gemini-cli'],
    description: 'Google Gemini 命令行 Agent',
    color: '#7cc4ff',
  },
  {
    id: 'opencode',
    name: 'OpenCode',
    command: 'opencode',
    aliases: ['opencode'],
    description: '开源终端 Agent',
    color: '#c0a4ff',
  },
  {
    id: 'crush',
    name: 'Crush',
    command: 'crush',
    aliases: ['crush'],
    description: 'Charm 的终端 Agent',
    color: '#f0b866',
  },
  {
    id: 'cursor-agent',
    name: 'Cursor Agent',
    command: 'cursor-agent',
    aliases: ['cursor-agent'],
    description: 'Cursor CLI Agent',
    color: '#7de0ff',
  },
  {
    id: 'amp',
    name: 'Amp',
    command: 'amp',
    aliases: ['amp'],
    description: 'Sourcegraph Amp',
    color: '#ff9b9b',
  },
  {
    id: 'goose',
    name: 'Goose',
    command: 'goose',
    aliases: ['goose'],
    description: 'Block 的本地 Agent',
    color: '#a9e6b8',
  },
  {
    id: 'qwen',
    name: 'Qwen Code',
    command: 'qwen',
    aliases: ['qwen', 'qwen-code'],
    description: 'Qwen 命令行 Agent',
    color: '#7aa2f7',
  },
  {
    id: 'hive-demo',
    name: 'Hive Demo',
    command: 'hive-demo',
    aliases: ['hive-demo', 'demo-agent'],
    description: '仓库内置的脚本化演示 Agent，不调用模型',
    color: '#c8f56a',
    builtin: true,
  },
];

/** A registry entry after merging the built-in catalog with user overrides. */
export interface RegistryAgent {
  id: string;
  name: string;
  command: string;
  aliases: string[];
  description: string;
  color: string;
  icon?: string;
  args: string[];
  launch?: string;
  env: Record<string, string>;
  builtin: boolean;
  /** Repository-shipped demo agent (hive-demo): version is not probed. */
  demo: boolean;
  overridden: boolean;
  source: 'builtin' | 'user';
  /** User intent (definition.enabled); disabledAgents is applied on top. */
  enabled: boolean;
}

function toRegistryEntry(agent: CatalogAgent): RegistryAgent {
  return {
    id: agent.id,
    name: agent.name,
    command: agent.command,
    aliases: [...agent.aliases],
    description: agent.description,
    color: agent.color,
    args: [],
    env: {},
    builtin: true,
    demo: !!agent.builtin,
    overridden: false,
    source: 'builtin',
    enabled: true,
  };
}

/**
 * Merge built-ins with persisted definitions. A user definition with a built-in
 * id overrides display fields and extends aliases instead of hiding the
 * built-in command set.
 */
export function resolveRegistry(settings: AppSettings): RegistryAgent[] {
  const registry = new Map<string, RegistryAgent>();
  for (const agent of AGENT_CATALOG) registry.set(agent.id, toRegistryEntry(agent));
  for (const def of settings.agents ?? []) {
    const base = registry.get(def.id);
    if (base) {
      registry.set(def.id, {
        ...base,
        name: def.name || base.name,
        command: def.bin || base.command,
        aliases: [...new Set([...base.aliases, ...(def.aliases ?? [])])],
        description: def.description || base.description,
        color: def.color || base.color,
        ...(def.icon ? { icon: def.icon } : {}),
        args: def.args ?? [],
        ...(def.launch ? { launch: def.launch } : {}),
        env: def.env ?? {},
        overridden: true,
        enabled: def.enabled !== false,
        source: 'builtin',
      });
      continue;
    }
    registry.set(def.id, {
      id: def.id,
      name: def.name,
      command: def.bin,
      // Aliases are explicit for custom agents; the executable name is matched
      // separately (`entry.command`), so a generic `echo` never becomes one.
      aliases: [...new Set(def.aliases?.length ? def.aliases : [def.bin])],
      description: def.description || '',
      color: def.color || '#8b9bb4',
      ...(def.icon ? { icon: def.icon } : {}),
      args: def.args ?? [],
      ...(def.launch ? { launch: def.launch } : {}),
      env: def.env ?? {},
      builtin: false,
      demo: false,
      overridden: false,
      source: 'user',
      enabled: def.enabled !== false,
    });
  }
  const disabled = new Set(settings.disabledAgents ?? []);
  for (const entry of registry.values()) {
    entry.enabled = entry.enabled && !disabled.has(entry.id);
  }
  return [...registry.values()];
}

export function agentRefFor(entry: RegistryAgent): AgentRef {
  return { id: entry.id, name: entry.name, command: entry.command, color: entry.color };
}

export function agentById(id: string, store: Store): AgentRef | null {
  const entry = resolveRegistry(store.getInternalSettings()).find((item) => item.id === id);
  return entry ? agentRefFor(entry) : null;
}

// ---------------------------------------------------------------------------
// executable discovery + version probing
// ---------------------------------------------------------------------------

interface InstalledInfo {
  installed: boolean;
  path: string | null;
  version: string | null;
  health: AgentHealth;
  probeError: string | null;
}

const installCache = new Map<string, { at: number; info: InstalledInfo }>();
/** Task requirement: cache probes for 5 minutes; refresh bypasses the cache. */
const CACHE_MS = 5 * 60_000;

function extraDirs(): string[] {
  const dirs = [
    path.join(config.projectRoot, 'bin'),
    path.join(config.projectRoot, 'node_modules', '.bin'),
    path.join(os.homedir(), '.local', 'bin'),
    path.join(os.homedir(), '.npm-global', 'bin'),
  ];
  if (process.platform === 'win32') {
    dirs.push(
      process.env.APPDATA ? path.join(process.env.APPDATA, 'npm') : '',
      process.env.LOCALAPPDATA ? path.join(process.env.LOCALAPPDATA, 'Programs', 'cursor', 'resources', 'app', 'bin') : '',
    );
  } else {
    dirs.push('/usr/local/bin', '/opt/homebrew/bin');
  }
  if (process.env.HIVE_AGENT_PATH) dirs.push(...process.env.HIVE_AGENT_PATH.split(path.delimiter));
  return dirs.filter(Boolean);
}

function findExecutable(command: string): string | null {
  if (!command || command.includes('\0')) return null;
  // A user may register an absolute path (e.g. C:\WINDOWS\system32\cmd.exe or
  // /usr/local/bin/agent). Resolve it directly instead of prefixing PATH dirs.
  if (path.isAbsolute(command)) {
    try {
      const real = fs.realpathSync(command);
      if (fs.statSync(real).isFile()) return real;
    } catch {
      /* missing */
    }
    return null;
  }
  const direct = whichSync(command);
  if (direct) return direct;
  // Relative paths are allowed only inside the project root; reject `..`
  // traversal so a registered name cannot execute an arbitrary PATH sibling.
  if (/[\\/]/.test(command)) {
    const resolved = path.resolve(config.projectRoot, command);
    if (!isInside(config.projectRoot, resolved)) return null;
    try {
      const real = fs.realpathSync(resolved);
      if (fs.statSync(real).isFile()) return real;
    } catch {
      /* missing */
    }
    return null;
  }
  const exts = process.platform === 'win32' ? (process.env.PATHEXT || '.EXE;.CMD;.BAT;.COM').split(';') : [''];
  const hasExt = path.extname(command) !== '';
  for (const dir of extraDirs()) {
    for (const ext of exts) {
      const candidate = path.join(dir, hasExt ? command : command + ext);
      try {
        if (fs.statSync(candidate).isFile()) return candidate;
      } catch {
        /* keep looking */
      }
    }
  }
  return null;
}

/** A minimal, secret-free environment for `--version` probes. */
function probeEnv(): NodeJS.ProcessEnv {
  const allowed = /^(path|pathext|systemroot|windir|comspec|temp|tmp|home|userprofile|appdata|localappdata|lang|lc_all|term|shell)$/i;
  const env: NodeJS.ProcessEnv = {};
  for (const [key, value] of Object.entries(process.env)) {
    if (value !== undefined && allowed.test(key)) env[key] = value;
  }
  return env;
}

export function resolveAgentEnv(store: Store, agentId: string | null | undefined): Record<string, string> {
  if (!agentId) return {};
  const entry = resolveRegistry(store.getInternalSettings()).find((item) => item.id === agentId);
  return entry?.env ? { ...entry.env } : {};
}

function demoBinary(): string | null {
  const win = path.join(config.projectRoot, 'bin', 'hive-demo.cmd');
  const unix = path.join(config.projectRoot, 'bin', 'hive-demo');
  return fs.existsSync(win) ? win : fs.existsSync(unix) ? unix : null;
}

function isDemo(entry: RegistryAgent): boolean {
  return entry.demo;
}

async function readVersion(
  file: string,
): Promise<{ version: string | null; error: string | null }> {
  try {
    // Probes are untrusted subprocesses: run them with a minimal environment so
    // they cannot read HIVE_TOKEN or other server secrets.
    const result = await execCollect(file, ['--version'], {
      timeoutMs: 1800,
      maxBytes: 64 * 1024,
      env: probeEnv(),
      replaceEnv: true,
    });
    if (result.code !== 0) {
      return { version: null, error: (result.stderr || result.stdout).trim().slice(0, 120) || 'exit' };
    }
    const line = (result.stdout || result.stderr)
      .split(/\r?\n/)
      .map((value) => value.trim())
      .find(Boolean);
    return { version: line ? line.slice(0, 80) : null, error: line ? null : 'empty' };
  } catch (err) {
    // A single timeout is not proof the agent is unavailable; keep it installed
    // and surface a non-blocking health state instead.
    const timeout = err instanceof HttpError && err.code === 'TIMEOUT';
    return { version: null, error: timeout ? 'timeout' : err instanceof Error ? err.message.slice(0, 120) : 'failed' };
  }
}

function isWindowsShim(file: string): boolean {
  return process.platform === 'win32' && /\.(cmd|bat)$/i.test(file);
}

function cacheKey(entry: RegistryAgent): string {
  return `${entry.id}|${entry.command}|${entry.launch ?? ''}|${(entry.args ?? []).join('\u0001')}`;
}

async function inspect(entry: RegistryAgent): Promise<InstalledInfo> {
  const key = cacheKey(entry);
  const cached = installCache.get(key);
  if (cached && Date.now() - cached.at < CACHE_MS) return cached.info;

  let file: string | null = null;
  if (isDemo(entry)) file = demoBinary();
  if (!file) {
    const launchTokens = entry.launch ? tokenizeArgs(entry.launch) : [];
    const executable = launchTokens[0] || entry.command;
    for (const candidate of [executable, entry.command]) {
      if (!candidate) continue;
      file = findExecutable(candidate);
      if (file) break;
    }
  }

  let info: InstalledInfo;
  if (!file) {
    info = { installed: false, path: null, version: null, health: 'missing', probeError: null };
  } else if (isDemo(entry)) {
    info = { installed: true, path: file, version: 'built-in', health: 'ok', probeError: null };
  } else if (entry.launch) {
    // Probing `<npx> --version` would be slow and misleading; the launch
    // template is considered healthy once its first token resolves.
    info = { installed: true, path: file, version: null, health: 'ok', probeError: null };
  } else if (isWindowsShim(file)) {
    // Node cannot spawn .cmd/.bat without a shell; report the resolved path
    // without probing instead of marking every npm shim probe-failed.
    info = { installed: true, path: file, version: null, health: 'ok', probeError: null };
  } else if (!entry.enabled) {
    // Disabled entries are not executed; show that the binary exists without
    // running an untrusted `--version` on every Settings load.
    info = { installed: true, path: file, version: null, health: 'ok', probeError: null };
  } else {
    const probe = await readVersion(file);
    info = {
      installed: true,
      path: file,
      version: probe.version,
      health: probe.version ? 'ok' : 'probe-failed',
      probeError: probe.error,
    };
  }
  installCache.set(key, { at: Date.now(), info });
  return info;
}

export function invalidateAgentCache(): void {
  installCache.clear();
}

export async function discoverAgents(store: Store, refresh = false): Promise<DiscoveredAgent[]> {
  if (refresh) installCache.clear();
  const settings = store.getInternalSettings();
  const registry = resolveRegistry(settings);
  return await Promise.all(
    registry.map(async (entry) => {
      const info = await inspect(entry);
      const enabled =
        entry.enabled && (entry.builtin ? info.installed : true);
      return {
        id: entry.id,
        name: entry.name,
        command: entry.command,
        aliases: [...entry.aliases],
        description: entry.description,
        color: entry.color,
        ...(entry.icon ? { icon: entry.icon } : {}),
        builtin: entry.builtin,
        installed: info.installed,
        enabled,
        path: info.path,
        version: info.version,
        args: [...(entry.args ?? [])],
        ...(entry.launch ? { launch: entry.launch } : {}),
        envKeys: Object.keys(entry.env ?? {}),
        source: entry.source,
        overridden: entry.overridden,
        health: info.health,
        probeError: info.probeError,
      } satisfies DiscoveredAgent;
    }),
  );
}

// ---------------------------------------------------------------------------
// command recognition
// ---------------------------------------------------------------------------

const wrapperCommands = new Set(['sudo', 'command', 'exec', 'env']);

function shellTokens(line: string): string[] {
  const tokens: string[] = [];
  const regex = /"([^"]*)"|'([^']*)'|(\S+)/g;
  let match: RegExpExecArray | null;
  while ((match = regex.exec(line))) {
    tokens.push(match[1] ?? match[2] ?? match[3] ?? '');
  }
  return tokens;
}

function normalizedCommand(value: string): string {
  return path.basename(value).replace(/\.(exe|cmd|bat|ps1)$/i, '').toLowerCase();
}

function isInstalled(entry: RegistryAgent): boolean {
  if (isDemo(entry)) return !!demoBinary();
  return [entry.command, ...entry.aliases].some((name) => !!findExecutable(name));
}

function agentForToken(token: string, registry: RegistryAgent[]): AgentRef | null {
  const normalized = normalizedCommand(token);
  for (const entry of registry) {
    if (!entry.enabled) continue;
    // Built-ins match their executable and aliases; custom agents match their
    // declared aliases only, so a custom entry with bin `node` cannot swallow
    // every `node` command typed in the terminal.
    const names = (entry.builtin ? [entry.command, ...entry.aliases] : entry.aliases).map(normalizedCommand);
    if (!names.length) names.push(normalizedCommand(entry.command));
    if (!names.includes(normalized)) continue;
    // Built-ins stay "installed-only" so a random shell command is never
    // misidentified. A user-defined agent is trusted: its binary may live in a
    // directory this server cannot see (remote shells, containers, npx).
    if (entry.builtin && !isInstalled(entry)) continue;
    return agentRefFor(entry);
  }
  return null;
}

/**
 * Resolve the first executable of a shell line to a registered agent.
 * Runs on Enter, so interactive keystrokes inside an agent never match.
 * Later segments are checked too so `cd repo && claude` is recognized.
 */
export function matchAgentCommand(line: string, store: Store): AgentRef | null {
  const registry = resolveRegistry(store.getInternalSettings());
  const segments = line
    .split(/&&|\|\||;|\n/)
    .map((segment) => segment.trim())
    .filter(Boolean);
  for (const segment of segments.reverse()) {
    const tokens = shellTokens(segment);
    const token = commandToken(tokens);
    if (!token) continue;
    const agent = agentForToken(token, registry);
    if (agent) return agent;
  }
  return null;
}

function commandToken(tokens: string[]): string | null {
  let index = 0;
  while (index < tokens.length) {
    const token = tokens[index];
    if (/^[A-Za-z_][A-Za-z0-9_]*=/.test(token)) {
      index += 1;
      continue;
    }
    if (wrapperCommands.has(token)) {
      index += 1;
      while (tokens[index]?.startsWith('-')) index += 1;
      continue;
    }
    break;
  }
  const first = tokens[index];
  if (!first) return null;
  if (['npx', 'bunx', 'pnpx'].includes(first)) {
    let next = index + 1;
    while (tokens[next]?.startsWith('-')) next += 1;
    return tokens[next] || null;
  }
  if (['pnpm', 'yarn'].includes(first) && ['dlx', 'exec'].includes(tokens[index + 1] || '')) {
    let next = index + 2;
    while (tokens[next]?.startsWith('-')) next += 1;
    return tokens[next] || null;
  }
  return first;
}

// ---------------------------------------------------------------------------
// launch
// ---------------------------------------------------------------------------

export interface AgentLaunchSpec {
  agent: AgentRef;
  definition: RegistryAgent;
  /** Shell-quoted argv, safe to write into an interactive PTY. */
  command: string;
  env: Record<string, string>;
}

/**
 * Build the launch command for a registered agent. Only argv quoting happens
 * here; the server never invokes a shell on the user's behalf.
 */
export function resolveAgentLaunch(
  store: Store,
  id: string,
  kind: ShellKind = detectShellKind(config.shell),
): AgentLaunchSpec | null {
  const settings = store.getInternalSettings();
  const entry = resolveRegistry(settings).find((item) => item.id === id);
  if (!entry) return null;
  return {
    agent: agentRefFor(entry),
    definition: entry,
    command: buildLaunchCommand({ bin: entry.command, args: entry.args, launch: entry.launch }, kind),
    env: { ...entry.env },
  };
}

/** Resolve a definition for a persisted session id (env values included). */
export type { AgentDefinition };
