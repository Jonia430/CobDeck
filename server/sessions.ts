import fsp from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { createRequire } from 'node:module';
import { spawn as spawnPty, type IPty } from 'node-pty';
import type { AgentRef, SessionMeta, SessionStatus, TermServerMessage } from '../shared/types.ts';
import { config } from './config.ts';
import { agentById, matchAgentCommand, resolveAgentEnv, resolveAgentLaunch } from './agents.ts';
import type { PersistedSession, Store } from './state.ts';
import { SnapshotStore, type SnapshotRecord } from './snapshots.ts';
import { StatusTracker } from './status.ts';
import {
  HttpError,
  clamp,
  detectShellKind,
  findGit,
  isInside,
  log,
  normalizeRel,
  resolveInWorkspace,
  rid,
  whichSync,
} from './util.ts';

const require = createRequire(import.meta.url);
// @xterm/headless and the serialize addon ship CJS bundles whose named exports
// are not statically detectable by Node's ESM loader, so load them via require.
const { Terminal: HeadlessTerminal } = require('@xterm/headless') as {
  Terminal: new (options: Record<string, unknown>) => any;
};
const { SerializeAddon: SerializeAddonCtor } = require('@xterm/addon-serialize') as {
  SerializeAddon: new () => any;
};

export interface TermConnection {
  send(message: TermServerMessage): void;
}

export interface SessionEvents {
  onUpdate(meta: SessionMeta): void;
  onRemoved(id: string, workspaceId: string): void;
}

interface SessionHooks extends SessionEvents {
  resolveAgent(line: string): AgentRef | null;
  resolveAgentById(id: string): AgentRef | null;
  uniqueName(base: string, excludeId: string): string;
}

interface ShellSpec {
  file: string;
  args: string[];
  kind: 'posix' | 'powershell' | 'cmd';
}

function resolveShell(): ShellSpec {
  const configured = config.shell;
  const candidates: string[] = [];
  if (process.platform === 'win32') {
    candidates.push(configured, 'pwsh.exe', 'powershell.exe', 'cmd.exe');
  } else {
    candidates.push(configured, '/bin/bash', '/bin/zsh', '/bin/sh');
  }
  for (const candidate of candidates) {
    if (!candidate) continue;
    const resolved = path.isAbsolute(candidate)
      ? candidate
      : whichSync(candidate) || (process.platform === 'win32' ? whichSync(candidate.replace(/\.exe$/i, '')) : null);
    if (!resolved) continue;
    const kind = detectShellKind(resolved);
    if (kind === 'powershell') return { file: resolved, args: ['-NoLogo'], kind };
    if (kind === 'cmd') return { file: resolved, args: ['/Q'], kind };
    return { file: resolved, args: [], kind };
  }
  throw new HttpError(500, '找不到可用的 shell', 'NO_SHELL');
}

function buildEnv(
  sessionId: string,
  workspaceRoot: string,
  extra: Record<string, string> = {},
): NodeJS.ProcessEnv {
  const env: NodeJS.ProcessEnv = { ...process.env };
  const git = findGit();
  const parts = [
    path.dirname(process.execPath),
    path.join(config.projectRoot, 'bin'),
    path.join(config.projectRoot, 'node_modules', '.bin'),
    git ? path.dirname(git) : '',
    path.join(os.homedir(), '.local', 'bin'),
    process.platform === 'win32' && process.env.APPDATA ? path.join(process.env.APPDATA, 'npm') : '',
    process.platform === 'win32' ? '' : '/usr/local/bin',
    env.PATH || env.Path || '',
  ].filter(Boolean);
  // Windows treats environment names case-insensitively but Node's env object is
  // a plain object. Avoid keeping both "Path" and "PATH": the child may use the
  // original one and silently drop our Git/Node entries.
  const pathKey = Object.keys(env).find((key) => key.toUpperCase() === 'PATH') || 'PATH';
  for (const key of Object.keys(env)) {
    if (key.toUpperCase() === 'PATH' && key !== pathKey) delete env[key];
  }
  env[pathKey] = parts.join(path.delimiter);
  env.TERM = 'xterm-256color';
  env.COLORTERM = 'truecolor';
  env.TERM_PROGRAM = 'Hive';
  env.TERM_PROGRAM_VERSION = config.version;
  env.HIVE = '1';
  env.HIVE_SESSION_ID = sessionId;
  env.HIVE_WORKSPACE = workspaceRoot;
  delete env.HIVE_TOKEN;
  // Agent-specific env comes last so it can extend PATH/tokens; HIVE_* stays
  // reserved by normalizeAgentDefinition, and the token is never inherited.
  for (const [key, value] of Object.entries(extra)) {
    if (typeof value === 'string') env[key] = value;
  }
  delete env.HIVE_TOKEN;
  return env;
}

function defaultSessionName(command: string): string {
  if (!command.trim()) return 'shell';
  const first = command.trim().split(/\s+/)[0];
  const base = path.basename(first).replace(/\.(exe|cmd|bat|ps1)$/i, '');
  return base || 'agent';
}

function uniqueName(base: string, existing: Iterable<string>): string {
  const used = new Set(existing);
  if (!used.has(base)) return base;
  let n = 2;
  while (used.has(`${base} #${n}`)) n += 1;
  return `${base} #${n}`;
}

export class Session {
  readonly id: string;
  readonly workspaceId: string;
  readonly createdAt: number;
  readonly workspaceRoot: string;
  name: string;
  readonly command: string;
  readonly cwd: string;
  readonly cwdRel: string;
  cols: number;
  rows: number;

  private store: Store;
  private hooks: SessionHooks;
  private pty: IPty | null = null;
  private term: any;
  private serialize: any;
  private tracker: StatusTracker;
  private clients = new Set<TermConnection>();
  private ring: string[] = [];
  private ringSize = 0;
  private readonly ringMax = 2 * 1024 * 1024;
  private commandTimer: NodeJS.Timeout | null = null;
  private encodingTimer: NodeJS.Timeout | null = null;
  private disposed = false;
  private dead: boolean;
  private deadSince: number;
  private shellSpec: ShellSpec | null = null;
  private agent: AgentRef | null = null;
  private agentSince: number | null = null;
  /** Agent chosen at launch time (as opposed to one recognized from input). */
  private launchAgentId: string | null = null;
  private extraEnv: Record<string, string> = {};
  private autoName: boolean;
  private inputLine = '';
  private escState: 0 | 1 | 2 = 0;
  private snapshots: SnapshotStore;
  private recovery: 'snapshot' | null = null;
  private recoveredAt: number | null = null;
  private snapshotAt: number | null = null;
  private snapshotFile: string | null = null;
  private snapshotTimer: NodeJS.Timeout | null = null;
  private snapshotDirty = false;
  private snapshotSaving = false;
  private snapshotGeneration = 0;
  private snapshotMetaSaved = false;

  constructor(
    record: PersistedSession,
    store: Store,
    hooks: SessionHooks,
    dead = false,
    extraEnv: Record<string, string> = {},
    snapshots?: SnapshotStore,
    snapshot: SnapshotRecord | null = null,
  ) {
    this.id = record.id;
    this.workspaceId = record.workspaceId;
    this.name = record.name;
    this.command = record.command;
    this.cwdRel = record.cwdRel;
    this.workspaceRoot = store.getWorkspace(record.workspaceId)?.root ?? config.seedRoot;
    this.cwd = path.resolve(this.workspaceRoot, record.cwdRel || '.');
    this.createdAt = record.createdAt;
    this.cols = clamp(record.cols || 120, 20, 500);
    this.rows = clamp(record.rows || 32, 5, 300);
    this.store = store;
    this.hooks = hooks;
    this.snapshots = snapshots ?? new SnapshotStore(store.dir);
    this.snapshotFile = record.snapshotFile ?? null;
    this.snapshotAt = record.snapshotAt ?? null;
    this.dead = dead;
    this.deadSince = Date.now();
    this.extraEnv = { ...extraEnv };
    this.launchAgentId = record.agentId ?? null;
    if (this.launchAgentId) {
      // Reseed the agent for a persisted/dead session so the sidebar still
      // explains what this session ran, and recover its env after a restart
      // (extraEnv used to exist only on the freshly-created Session instance).
      this.agent = hooks.resolveAgentById(this.launchAgentId);
      this.agentSince = this.agent ? Date.now() : null;
      if (!Object.keys(this.extraEnv).length) {
        this.extraEnv = resolveAgentEnv(store, this.launchAgentId);
      }
    }
    this.autoName = /^shell( #\d+)?$/i.test(record.name) || !record.name.trim();
    this.term = new HeadlessTerminal({
      cols: this.cols,
      rows: this.rows,
      scrollback: 5000,
      allowProposedApi: true,
    });
    this.serialize = new SerializeAddonCtor();
    this.term.loadAddon(this.serialize as never);
    if (snapshot) {
      // A snapshot means the previous process is gone. Replay the last frame
      // into the headless terminal so reconnects get history instead of blank.
      this.recovery = 'snapshot';
      this.recoveredAt = snapshot.at;
      if (snapshot.corrupted) {
        log(`会话 ${this.id} 的快照损坏，已回退为空终端`);
      } else if (snapshot.data) {
        try {
          this.term.write(snapshot.data);
          this.appendRing(snapshot.data);
        } catch {
          /* headless terminal rejected the payload; keep an empty screen */
        }
      }
    }
    this.tracker = new StatusTracker(this.command, () => {
      if (this.disposed) return;
      const meta = this.meta();
      this.hooks.onUpdate(meta);
      this.broadcast({ t: 'status', meta });
    });
  }

  isRunning(): boolean {
    return !!this.pty && !this.disposed;
  }

  meta(): SessionMeta {
    const snap = this.tracker.snapshot();
    const isDead = this.dead || (!this.pty && snap.endedAt === null);
    return {
      id: this.id,
      workspaceId: this.workspaceId,
      name: this.name,
      command: this.command,
      cwd: this.cwd,
      cwdRel: this.cwdRel,
      shell: this.shellSpec?.file || config.shell,
      createdAt: this.createdAt,
      status: (isDead ? 'exited' : snap.status) as SessionStatus,
      statusSince: isDead ? this.deadSince : snap.statusSince,
      lastOutputAt: isDead ? 0 : snap.lastOutputAt,
      lastInputAt: snap.lastInputAt,
      bytesOut: snap.bytesOut,
      title: snap.title,
      currentTask: snap.currentTask,
      exitCode: isDead ? null : snap.exitCode,
      pid: this.pty?.pid ?? null,
      cols: this.cols,
      rows: this.rows,
      activity: isDead ? new Array(snap.activity.length).fill(0) : snap.activity,
      endedAt: isDead ? this.deadSince : snap.endedAt,
      agent: this.agent,
      agentSince: this.agentSince,
      recovery: this.recovery,
      recoveredAt: this.recoveredAt,
    };
  }

  start(): void {
    if (this.disposed) throw new HttpError(410, '会话已关闭', 'DISPOSED');
    this.recovery = null;
    this.recoveredAt = null;
    const spec = resolveShell();
    this.shellSpec = spec;
    let child: IPty;
    try {
      child = spawnPty(spec.file, spec.args, {
        name: 'xterm-256color',
        cols: this.cols,
        rows: this.rows,
        cwd: this.cwd,
        env: buildEnv(this.id, this.workspaceRoot, this.extraEnv),
      });
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      throw new HttpError(400, `无法启动终端: ${message}`, 'SPAWN_FAILED', {}, { detail: message.slice(0, 300) });
    }
    this.pty = child;
    this.dead = false;
    this.tracker.reset(this.command);
    child.onData((data) => this.onData(data));
    child.onExit(({ exitCode }) => this.onExit(child, exitCode));
    if (process.platform === 'win32') {
      // Windows conhost defaults to the OEM code page (often 936); force UTF-8 so
      // Agent output, box drawing and CJK text survive the ConPTY round trip.
      const encodingCommand =
        spec.kind === 'cmd'
          ? 'chcp 65001>nul\r'
          : 'chcp 65001 > $null; [Console]::OutputEncoding = [System.Text.Encoding]::UTF8; $OutputEncoding = [Console]::OutputEncoding\r';
      const encodingTimer = setTimeout(() => {
        if (this.pty && !this.disposed) {
          try {
            this.pty.write(encodingCommand);
          } catch {
            /* ignore */
          }
        }
      }, 180);
      encodingTimer.unref?.();
      this.encodingTimer = encodingTimer;
    }
    if (this.command.trim()) {
      const delay = spec.kind === 'posix' ? 320 : 760;
      this.commandTimer = setTimeout(() => {
        this.commandTimer = null;
        if (this.pty && !this.disposed) {
          try {
            this.pty.write(this.command + '\r');
          } catch {
            /* process may have exited */
          }
        }
      }, delay);
    }
  }

  private onData(data: string): void {
    if (this.disposed) return;
    this.appendRing(data);
    try {
      this.term.write(data);
    } catch {
      /* headless terminal may be disposed */
    }
    this.tracker.feed(data);
    this.broadcast({ t: 'data', data });
    this.snapshotDirty = true;
    this.scheduleSnapshot();
  }

  private onExit(child: IPty, code: number): void {
    // A restart/kill may have replaced this PTY already; ignore stale exits so
    // they cannot null out the fresh process or snapshot its screen.
    if (this.disposed || this.pty !== child) return;
    this.pty = null;
    if (this.commandTimer) {
      clearTimeout(this.commandTimer);
      this.commandTimer = null;
    }
    this.tracker.exit(code);
    const meta = this.meta();
    this.hooks.onUpdate(meta);
    this.broadcast({ t: 'exit', code, meta });
    // Capture the final frame (prompt, error output) shortly after exit.
    this.snapshotDirty = true;
    this.scheduleSnapshot(120);
  }

  private appendRing(data: string): void {
    this.ring.push(data);
    this.ringSize += data.length;
    while (this.ringSize > this.ringMax && this.ring.length > 1) {
      const removed = this.ring.shift()!;
      this.ringSize -= removed.length;
    }
  }

  private ringText(): string {
    return this.ring.join('');
  }

  addClient(conn: TermConnection): () => void {
    this.clients.add(conn);
    return () => this.clients.delete(conn);
  }

  private broadcast(message: TermServerMessage): void {
    for (const client of this.clients) {
      try {
        client.send(message);
      } catch {
        this.clients.delete(client);
      }
    }
  }

  private serializeTerm(): Promise<string> {
    const serializeNow = (): string => {
      try {
        return this.serialize.serialize({ scrollback: 2000 }) || this.ringText();
      } catch {
        return this.ringText();
      }
    };
    return new Promise<string>((resolve) => {
      let settled = false;
      const finish = (value: string) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        resolve(value);
      };
      const timer = setTimeout(() => finish(serializeNow()), 700);
      try {
        // An empty write flushes the terminal's pending write queue first.
        this.term.write('', () => finish(serializeNow()));
      } catch {
        finish(serializeNow());
      }
    });
  }

  async snapshot(cols: number, rows: number): Promise<{ data: string; cols: number; rows: number }> {
    this.cols = clamp(Math.round(cols), 20, 500);
    this.rows = clamp(Math.round(rows), 5, 300);
    try {
      this.term.resize(this.cols, this.rows);
    } catch {
      /* ignore */
    }
    if (this.pty) {
      try {
        this.pty.resize(this.cols, this.rows);
      } catch {
        /* ignore */
      }
    }
    const data = await this.serializeTerm();
    return { data, cols: this.cols, rows: this.rows };
  }

  /** Debounced snapshot flush: at most one serialize+write per ~800 ms. */
  private scheduleSnapshot(delay = 800): void {
    if (this.disposed || this.snapshotTimer) return;
    const timer = setTimeout(() => {
      this.snapshotTimer = null;
      void this.flushSnapshot();
    }, Math.max(0, Math.round(delay)));
    timer.unref?.();
    this.snapshotTimer = timer;
  }

  private async flushSnapshot(): Promise<void> {
    if (this.disposed || !this.snapshotDirty || this.snapshotSaving) return;
    this.snapshotDirty = false;
    this.snapshotSaving = true;
    const generation = this.snapshotGeneration;
    try {
      const data = await this.serializeTerm();
      if (this.disposed || generation !== this.snapshotGeneration) return;
      if (this.snapshotDirty) this.scheduleSnapshot();
      if (!data) return;
      const ok = await this.snapshots.save(this.id, data);
      if (!ok) return;
      this.snapshotAt = Date.now();
      // Record only the small pointer in state.json, never the ANSI payload.
      if (!this.snapshotMetaSaved && !this.recovery) {
        this.snapshotMetaSaved = true;
        this.snapshotFile = this.snapshots.relativePath(this.id);
        this.store.upsertSession(this.record());
      }
    } catch (err) {
      // Snapshot persistence must never take a PTY down with it.
      log(`保存会话 ${this.id} 快照失败:`, err);
    } finally {
      this.snapshotSaving = false;
      if (this.snapshotDirty && !this.disposed && !this.snapshotTimer) this.scheduleSnapshot();
    }
  }

  /** Force a final write, used on graceful shutdown. */
  async flushSnapshotNow(): Promise<void> {
    if (this.disposed || !this.pty) return;
    for (let attempt = 0; attempt < 40 && this.snapshotSaving; attempt += 1) {
      await new Promise((resolve) => setTimeout(resolve, 25));
    }
    this.snapshotDirty = true;
    await this.flushSnapshot();
  }

  writeInput(data: string): boolean {
    if (!this.pty || this.disposed) return false;
    if (typeof data !== 'string' || !data.length) return true;
    if (data.length > 256 * 1024) throw new HttpError(413, '输入过大', 'PAYLOAD_TOO_LARGE');
    this.observeInput(data);
    this.pty.write(data);
    this.tracker.input();
    return true;
  }

  /**
   * A tiny line editor over the bytes the user types. We only need the command
   * on Enter, to notice "claude" / "codex" / ... after the fact. Escape
   * sequences (arrows, mouse, bracketed paste) never enter the buffer.
   */
  private observeInput(data: string): void {
    for (const ch of data) {
      if (this.escState === 1) {
        this.escState = ch === '[' ? 2 : 0;
        continue;
      }
      if (this.escState === 2) {
        if (ch >= '@' && ch <= '~') this.escState = 0;
        continue;
      }
      if (ch === '\x1b') {
        this.escState = 1;
        continue;
      }
      if (ch === '\r' || ch === '\n') {
        const line = this.inputLine;
        this.inputLine = '';
        if (line.trim()) this.onCommandLine(line);
        continue;
      }
      if (ch === '\x7f' || ch === '\b') {
        this.inputLine = this.inputLine.slice(0, -1);
        continue;
      }
      if (ch === '\x03' || ch === '\x15') {
        this.inputLine = '';
        continue;
      }
      if (ch >= ' ' && this.inputLine.length < 2048) {
        this.inputLine += ch;
      }
    }
  }

  private onCommandLine(line: string): void {
    const agent = this.hooks.resolveAgent(line);
    if (agent) {
      this.setAgent(agent);
      return;
    }
    if (this.agent && /^\s*(exit|logout)\s*$/i.test(line)) {
      this.clearAgent();
    }
  }

  setAgent(agent: AgentRef): void {
    if (this.agent?.id === agent.id) return;
    this.agent = agent;
    this.agentSince = Date.now();
    if (this.autoName) {
      const next = this.hooks.uniqueName(agent.name, this.id);
      if (next !== this.name) {
        this.name = next;
        this.store.upsertSession(this.record());
      }
    }
    this.emitMeta();
  }

  clearAgent(): void {
    if (!this.agent) return;
    this.agent = null;
    this.agentSince = null;
    this.emitMeta();
  }

  private emitMeta(): void {
    const meta = this.meta();
    this.hooks.onUpdate(meta);
    this.broadcast({ t: 'status', meta });
  }

  resize(cols: number, rows: number): void {
    const c = clamp(Math.round(cols), 20, 500);
    const r = clamp(Math.round(rows), 5, 300);
    if (c === this.cols && r === this.rows) return;
    this.cols = c;
    this.rows = r;
    try {
      this.term.resize(c, r);
    } catch {
      /* ignore */
    }
    if (this.pty) {
      try {
        this.pty.resize(c, r);
      } catch {
        /* ignore */
      }
    }
    // Reflow changes the serialized screen; persist it after the resize settles.
    this.snapshotDirty = true;
    this.scheduleSnapshot();
  }

  tick(): void {
    if (this.disposed) return;
    this.tracker.tick();
  }

  rename(name: string): SessionMeta {
    const trimmed = name.trim().slice(0, 80);
    if (!trimmed) throw new HttpError(400, '名称不能为空', 'BAD_NAME');
    this.name = trimmed;
    this.autoName = false;
    const record = this.record();
    this.store.upsertSession(record);
    this.emitMeta();
    return this.meta();
  }

  async restart(): Promise<SessionMeta> {
    if (this.disposed) throw new HttpError(410, '会话已关闭', 'DISPOSED');
    // Invalidate any in-flight snapshot write before clearing the file.
    this.snapshotGeneration += 1;
    this.snapshotDirty = false;
    if (this.snapshotTimer) {
      clearTimeout(this.snapshotTimer);
      this.snapshotTimer = null;
    }
    this.recovery = null;
    this.recoveredAt = null;
    this.snapshotAt = null;
    this.snapshotFile = null;
    this.snapshotMetaSaved = false;
    this.agent = null;
    this.agentSince = null;
    this.inputLine = '';
    this.escState = 0;
    if (this.pty) {
      try {
        this.pty.kill();
      } catch {
        /* ignore */
      }
      this.pty = null;
    }
    if (this.commandTimer) {
      clearTimeout(this.commandTimer);
      this.commandTimer = null;
    }
    if (this.encodingTimer) {
      clearTimeout(this.encodingTimer);
      this.encodingTimer = null;
    }
    await this.snapshots.remove(this.id);
    this.ring = [];
    this.ringSize = 0;
    try {
      this.term.reset();
    } catch {
      /* ignore */
    }
    this.broadcast({ t: 'reset' });
    this.start();
    if (this.launchAgentId) {
      this.agent = this.hooks.resolveAgentById(this.launchAgentId);
      this.agentSince = this.agent ? Date.now() : null;
    }
    const meta = this.meta();
    this.store.upsertSession(this.record());
    this.hooks.onUpdate(meta);
    return meta;
  }

  record(): PersistedSession {
    const record: PersistedSession = {
      id: this.id,
      workspaceId: this.workspaceId,
      name: this.name,
      command: this.command,
      cwdRel: this.cwdRel,
      shell: this.shellSpec?.file || config.shell,
      createdAt: this.createdAt,
      cols: this.cols,
      rows: this.rows,
      agentId: this.launchAgentId,
    };
    if (this.snapshotFile) record.snapshotFile = this.snapshotFile;
    if (this.snapshotAt) record.snapshotAt = this.snapshotAt;
    return record;
  }

  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    this.snapshotGeneration += 1;
    this.snapshotDirty = false;
    if (this.snapshotTimer) clearTimeout(this.snapshotTimer);
    this.snapshotTimer = null;
    if (this.commandTimer) clearTimeout(this.commandTimer);
    this.commandTimer = null;
    if (this.encodingTimer) clearTimeout(this.encodingTimer);
    this.encodingTimer = null;
    if (this.pty) {
      try {
        this.pty.kill();
      } catch {
        /* ignore */
      }
      this.pty = null;
    }
    this.clients.clear();
    try {
      this.term.dispose();
    } catch {
      /* ignore */
    }
  }
}

export class SessionManager {
  private sessions = new Map<string, Session>();
  private ticker: NodeJS.Timeout | null = null;
  private store: Store;
  private events: SessionEvents;
  private hooks: SessionHooks;
  private snapshots: SnapshotStore;

  constructor(store: Store, events: SessionEvents, snapshots = new SnapshotStore(store.dir)) {
    this.store = store;
    this.events = events;
    this.snapshots = snapshots;
    this.hooks = {
      ...events,
      resolveAgent: (line) => matchAgentCommand(line, this.store),
      resolveAgentById: (id) => agentById(id, this.store),
      uniqueName: (base, excludeId) => this.uniqueName(base, excludeId),
    };
  }

  private uniqueName(base: string, excludeId: string): string {
    const names = new Set(
      [...this.sessions.values()].filter((session) => session.id !== excludeId).map((session) => session.name),
    );
    return uniqueName(base, names);
  }

  clearAgent(id: string): SessionMeta {
    const session = this.sessions.get(id);
    if (!session) throw new HttpError(404, '会话不存在', 'NOT_FOUND');
    session.clearAgent();
    return session.meta();
  }

  async init(): Promise<void> {
    const records = this.store.listPersistedSessions();
    try {
      await this.snapshots.ensureDir();
      await this.snapshots.prune(records.map((record) => record.id));
    } catch (err) {
      // A broken snapshots directory must not stop the server from starting.
      log('初始化快照目录失败:', err);
    }
    for (const record of records) {
      let snapshot: SnapshotRecord | null = null;
      try {
        snapshot = await this.snapshots.load(record.id);
      } catch (err) {
        log(`读取会话 ${record.id} 的快照失败:`, err);
      }
      const session = new Session(record, this.store, this.hooks, true, {}, this.snapshots, snapshot);
      this.sessions.set(session.id, session);
    }
    this.ticker = setInterval(() => {
      for (const session of this.sessions.values()) session.tick();
    }, 1000);
    this.ticker.unref?.();
  }

  list(workspaceId?: string): SessionMeta[] {
    return [...this.sessions.values()]
      .filter((s) => !workspaceId || s.workspaceId === workspaceId)
      .map((s) => s.meta())
      .sort((a, b) => a.createdAt - b.createdAt);
  }

  get(id: string): Session | undefined {
    return this.sessions.get(id);
  }

  countFor(workspaceId: string): number {
    let n = 0;
    for (const s of this.sessions.values()) if (s.workspaceId === workspaceId) n += 1;
    return n;
  }

  async create(input: {
    workspaceId: string;
    name?: string;
    command?: string;
    cwdRel?: string;
    cols?: number;
    rows?: number;
    agentId?: string;
  }): Promise<SessionMeta> {
    const workspace = this.store.getWorkspace(input.workspaceId);
    if (!workspace) throw new HttpError(404, '工作区不存在', 'WORKSPACE_MISSING');
    const launch = input.agentId ? resolveAgentLaunch(this.store, input.agentId) : null;
    if (input.agentId && !launch) throw new HttpError(404, 'Agent 不存在', 'NOT_FOUND');
    if (launch && !launch.definition.enabled) throw new HttpError(400, '该 Agent 已禁用', 'AGENT_DISABLED');
    const command = ((input.command || '').trim() || launch?.command || '').trim();
    if (command.length > 2000) throw new HttpError(400, '命令过长', 'BAD_COMMAND');
    const resolved = await resolveInWorkspace(workspace.root, input.cwdRel || '', { mustExist: true });
    const stat = await fsp.stat(resolved.abs);
    if (!stat.isDirectory()) throw new HttpError(400, '工作目录不是目录', 'BAD_CWD');
    if (!isInside(workspace.root, resolved.abs)) throw new HttpError(403, '工作目录越界', 'BAD_CWD');

    const base =
      (input.name || '').trim() || launch?.agent.name || defaultSessionName(command);
    const existingNames = [...this.sessions.values()].map((s) => s.name);
    const record: PersistedSession = {
      id: rid('s'),
      workspaceId: workspace.id,
      name: uniqueName(base.slice(0, 80), existingNames),
      command,
      cwdRel: normalizeRel(input.cwdRel || ''),
      shell: config.shell,
      createdAt: Date.now(),
      cols: clamp(Math.round(input.cols || 120), 20, 500),
      rows: clamp(Math.round(input.rows || 32), 5, 300),
      agentId: launch?.agent.id ?? null,
    };
    const session = new Session(record, this.store, this.hooks, false, launch?.env ?? {}, this.snapshots);
    try {
      session.start();
    } catch (err) {
      session.dispose();
      throw err;
    }
    this.sessions.set(session.id, session);
    this.store.upsertSession(record);
    const meta = session.meta();
    this.hooks.onUpdate(meta);
    return meta;
  }

  async restart(id: string): Promise<SessionMeta> {
    const session = this.sessions.get(id);
    if (!session) throw new HttpError(404, '会话不存在', 'NOT_FOUND');
    return await session.restart();
  }

  rename(id: string, name: string): SessionMeta {
    const session = this.sessions.get(id);
    if (!session) throw new HttpError(404, '会话不存在', 'NOT_FOUND');
    return session.rename(name);
  }

  kill(id: string): SessionMeta {
    const session = this.sessions.get(id);
    if (!session) throw new HttpError(404, '会话不存在', 'NOT_FOUND');
    if (session.isRunning()) {
      session.dispose();
      // Keep the record visible as an exited session by constructing a dead shell.
      const replacement = new Session(session.record(), this.store, this.hooks, true, {}, this.snapshots);
      this.sessions.set(id, replacement);
      const meta = replacement.meta();
      this.hooks.onUpdate(meta);
      return meta;
    }
    return session.meta();
  }

  async remove(id: string): Promise<{ workspaceId: string }> {
    const session = this.sessions.get(id);
    if (!session) throw new HttpError(404, '会话不存在', 'NOT_FOUND');
    const workspaceId = session.workspaceId;
    session.dispose();
    this.sessions.delete(id);
    this.store.removeSession(id);
    this.store.removeSessionFromLayouts(id);
    try {
      await this.snapshots.remove(id);
    } catch (err) {
      log(`清理会话 ${id} 的快照失败:`, err);
    }
    this.hooks.onRemoved(id, workspaceId);
    return { workspaceId };
  }

  /** Flush the last frame of every live session, used on graceful shutdown. */
  async flushSnapshots(): Promise<void> {
    await Promise.all(
      [...this.sessions.values()].map((session) =>
        session.flushSnapshotNow().catch((err: unknown) => {
          log(`关闭前保存会话 ${session.id} 快照失败:`, err);
        }),
      ),
    );
  }

  disposeAll(): void {
    if (this.ticker) clearInterval(this.ticker);
    this.ticker = null;
    for (const session of this.sessions.values()) session.dispose();
    this.sessions.clear();
  }
}
