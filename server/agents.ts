import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import type { AgentRef, DiscoveredAgent } from '../shared/types.ts';
import { config } from './config.ts';
import type { Store } from './state.ts';
import { execCollect, whichSync } from './util.ts';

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
 * A deliberately small catalog: these are the CLIs people actually run as
 * terminal agents today. Detection is by executable name, not by guessing from
 * output, so a session is only marked after the command really exists here.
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

interface InstalledInfo {
  installed: boolean;
  path: string | null;
  version: string | null;
}

const installCache = new Map<string, { at: number; info: InstalledInfo }>();
const CACHE_MS = 15_000;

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
  const direct = whichSync(command);
  if (direct) return direct;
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

async function readVersion(file: string, builtin: boolean): Promise<string | null> {
  if (builtin) return 'built-in';
  const result = await execCollect(file, ['--version'], { timeoutMs: 1800, maxBytes: 64 * 1024 }).catch(() => null);
  if (!result || result.code !== 0) return null;
  const line = (result.stdout || result.stderr).split(/\r?\n/).map((value) => value.trim()).find(Boolean);
  return line ? line.slice(0, 80) : null;
}

async function inspect(agent: CatalogAgent): Promise<InstalledInfo> {
  const cached = installCache.get(agent.id);
  if (cached && Date.now() - cached.at < CACHE_MS) return cached.info;
  let file: string | null = null;
  if (agent.builtin) {
    const win = path.join(config.projectRoot, 'bin', 'hive-demo.cmd');
    const unix = path.join(config.projectRoot, 'bin', 'hive-demo');
    file = fs.existsSync(win) ? win : fs.existsSync(unix) ? unix : null;
  }
  if (!file) {
    for (const candidate of [agent.command, ...agent.aliases]) {
      file = findExecutable(candidate);
      if (file) break;
    }
  }
  const info: InstalledInfo = {
    installed: !!file,
    path: file,
    version: file ? await readVersion(file, !!agent.builtin) : null,
  };
  installCache.set(agent.id, { at: Date.now(), info });
  return info;
}

export async function discoverAgents(store: Store, refresh = false): Promise<DiscoveredAgent[]> {
  if (refresh) installCache.clear();
  const settings = store.getSettings();
  return await Promise.all(
    AGENT_CATALOG.map(async (agent) => {
      const info = await inspect(agent);
      return {
        id: agent.id,
        name: agent.name,
        command: agent.command,
        aliases: [...agent.aliases],
        description: agent.description,
        color: agent.color,
        builtin: !!agent.builtin,
        installed: info.installed,
        enabled: info.installed && !settings.disabledAgents.includes(agent.id),
        path: info.path,
        version: info.version,
      };
    }),
  );
}

function shellTokens(line: string): string[] {
  const tokens: string[] = [];
  const regex = /"([^"]*)"|'([^']*)'|(\S+)/g;
  let match: RegExpExecArray | null;
  while ((match = regex.exec(line))) {
    tokens.push(match[1] ?? match[2] ?? match[3] ?? '');
  }
  return tokens;
}

function agentForToken(token: string, store: Store): AgentRef | null {
  const normalized = normalizedCommand(token);
  const settings = store.getSettings();
  for (const agent of AGENT_CATALOG) {
    if (settings.disabledAgents.includes(agent.id)) continue;
    const names = [agent.command, ...agent.aliases].map(normalizedCommand);
    if (!names.includes(normalized)) continue;
    const installed =
      agent.builtin
        ? fs.existsSync(path.join(config.projectRoot, 'bin', 'hive-demo.cmd')) ||
          fs.existsSync(path.join(config.projectRoot, 'bin', 'hive-demo'))
        : !!findExecutable(agent.command) || agent.aliases.some((alias) => !!findExecutable(alias));
    if (!installed) return null;
    return { id: agent.id, name: agent.name, command: agent.command, color: agent.color };
  }
  return null;
}

/**
 * Resolve the first executable of a shell line to a registered agent.
 * Runs on Enter, so interactive keystrokes inside an agent never match.
 * We also look at later segments so `cd repo && claude` is recognized.
 */
export function matchAgentCommand(line: string, store: Store): AgentRef | null {
  const segments = line
    .split(/&&|\|\||;|\n/)
    .map((segment) => segment.trim())
    .filter(Boolean);
  for (const segment of segments.reverse()) {
    const tokens = shellTokens(segment);
    const token = commandToken(tokens);
    if (!token) continue;
    const agent = agentForToken(token, store);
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
    if (['sudo', 'command', 'exec', 'env'].includes(token)) {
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

function normalizedCommand(value: string): string {
  return path.basename(value).replace(/\.(exe|cmd|bat|ps1)$/i, '').toLowerCase();
}

export function agentById(id: string): AgentRef | null {
  const agent = AGENT_CATALOG.find((item) => item.id === id);
  return agent ? { id: agent.id, name: agent.name, command: agent.command, color: agent.color } : null;
}
