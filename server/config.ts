import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseAllowedOrigins } from './auth.ts';

const projectRoot = path.resolve(fileURLToPath(new URL('..', import.meta.url)));
const pkg = JSON.parse(fs.readFileSync(path.join(projectRoot, 'package.json'), 'utf8')) as {
  version: string;
  name: string;
};

function arg(name: string): string | undefined {
  const i = process.argv.indexOf(`--${name}`);
  if (i >= 0 && i + 1 < process.argv.length) return process.argv[i + 1];
  const pref = `--${name}=`;
  const hit = process.argv.find((a) => a.startsWith(pref));
  return hit ? hit.slice(pref.length) : undefined;
}

function flag(name: string): boolean {
  return process.argv.includes(`--${name}`);
}

function defaultStateDir(): string {
  if (process.env.HIVE_STATE_DIR) return path.resolve(process.env.HIVE_STATE_DIR);
  if (process.platform === 'win32') {
    const base = process.env.LOCALAPPDATA || path.join(os.homedir(), 'AppData', 'Local');
    return path.join(base, 'hive');
  }
  const base = process.env.XDG_STATE_HOME || path.join(os.homedir(), '.local', 'state');
  return path.join(base, 'hive');
}

function resolveShellDefault(): string {
  if (process.env.HIVE_SHELL) return process.env.HIVE_SHELL;
  if (process.platform === 'win32') return 'powershell.exe';
  return process.env.SHELL || '/bin/bash';
}

/** HIVE_TRUST_PROXY=1 opts into X-Forwarded-For; any other value keeps it untrusted. */
function resolveTrustProxy(): boolean {
  return process.env.HIVE_TRUST_PROXY === '1';
}

export interface Config {
  name: string;
  version: string;
  projectRoot: string;
  webDist: string;
  host: string;
  port: number;
  stateDir: string;
  shell: string;
  serveStatic: boolean;
  seedRoot: string;
  tokenOverride?: string;
  remote: boolean;
  /** HIVE_ALLOWED_ORIGINS: comma separated browser origins or bare hosts. */
  allowedOrigins: string[];
  /** HIVE_TRUST_PROXY=1: read X-Forwarded-For for rate limits and audit IPs. */
  trustProxy: boolean;
}

const host = arg('host') || process.env.HIVE_HOST || '127.0.0.1';
const port = Number(arg('port') || process.env.HIVE_PORT || 7420);

export const config: Config = {
  name: 'Hive',
  version: pkg.version,
  projectRoot,
  webDist: path.join(projectRoot, 'web', 'dist'),
  host,
  port: Number.isFinite(port) ? port : 7420,
  stateDir: path.resolve(arg('state') || defaultStateDir()),
  shell: resolveShellDefault(),
  serveStatic: flag('serve') || process.env.HIVE_SERVE === '1',
  seedRoot: path.resolve(process.env.HIVE_WORKSPACE || process.cwd()),
  tokenOverride: process.env.HIVE_TOKEN,
  remote: host !== '127.0.0.1' && host !== 'localhost' && host !== '::1',
  allowedOrigins: parseAllowedOrigins(process.env.HIVE_ALLOWED_ORIGINS),
  trustProxy: resolveTrustProxy(),
};

export const isWindows = process.platform === 'win32';
