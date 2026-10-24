import fs from 'node:fs';
import fsp from 'node:fs/promises';
import path from 'node:path';
import crypto from 'node:crypto';
import type { AgentDefinition, AppSettings, Workspace, WorkspaceLayout } from '../shared/types.ts';
import { mergeAgentDefinitions, normalizeAgentList, sanitizeAgentDefinition } from '../shared/agents.ts';
import { DEFAULT_SHORTCUTS, normalizeShortcuts } from '../shared/shortcuts.ts';
import { DEFAULT_LANGUAGE } from '../shared/settings.ts';
import { generateToken, hardenFileMode } from './auth.ts';
import { config } from './config.ts';
import { log, sha1 } from './util.ts';

export interface PersistedSession {
  id: string;
  workspaceId: string;
  name: string;
  command: string;
  cwdRel: string;
  shell: string;
  createdAt: number;
  cols: number;
  rows: number;
  /** Set when the session was started from a registered agent. */
  agentId?: string | null;
  /** Relative path of the persisted ANSI snapshot, e.g. snapshots/s_x.ansi. */
  snapshotFile?: string;
  /** Timestamp of the last snapshot write that was recorded in state.json. */
  snapshotAt?: number;
}

interface PersistedState {
  version: 1;
  token: string;
  workspaces: Workspace[];
  layouts: Record<string, WorkspaceLayout>;
  sessions: PersistedSession[];
  settings: AppSettings;
}

const EMPTY: PersistedState = {
  version: 1,
  token: '',
  workspaces: [],
  layouts: {},
  sessions: [],
  settings: { disabledAgents: [], shortcuts: { ...DEFAULT_SHORTCUTS }, language: DEFAULT_LANGUAGE, agents: [] },
};

export class Store {
  readonly dir: string;
  readonly statePath: string;
  private state: PersistedState = structuredClone(EMPTY);
  private token = '';
  private saveTimer: NodeJS.Timeout | null = null;
  private saving: Promise<void> | null = null;
  private dirty = false;
  private aclWarned = false;

  constructor(dir = config.stateDir) {
    this.dir = dir;
    this.statePath = path.join(dir, 'state.json');
  }

  async load(): Promise<void> {
    await fsp.mkdir(this.dir, { recursive: true });
    await this.hardenExistingStateFiles();
    let raw: string | null = null;
    try {
      raw = await fsp.readFile(this.statePath, 'utf8');
    } catch {
      raw = null;
    }
    if (raw) {
      try {
        const parsed = JSON.parse(raw) as Partial<PersistedState>;
        this.state = {
          version: 1,
          token: typeof parsed.token === 'string' ? parsed.token : '',
          workspaces: Array.isArray(parsed.workspaces) ? parsed.workspaces : [],
          layouts: parsed.layouts && typeof parsed.layouts === 'object' ? parsed.layouts : {},
          sessions: Array.isArray(parsed.sessions) ? parsed.sessions : [],
          settings: {
            disabledAgents: Array.isArray(parsed.settings?.disabledAgents)
              ? parsed.settings!.disabledAgents.filter((id): id is string => typeof id === 'string')
              : [],
            shortcuts: normalizeShortcuts(parsed.settings?.shortcuts),
            language:
              typeof parsed.settings?.language === 'string' && /^[A-Za-z-]{2,20}$/.test(parsed.settings.language)
                ? parsed.settings.language
                : DEFAULT_LANGUAGE,
            // Older state files only had disabledAgents; agents defaults to [].
            agents: normalizeAgentList(parsed.settings?.agents),
          },
        };
      } catch (err) {
        const backup = `${this.statePath}.broken-${Date.now()}`;
        await fsp.rename(this.statePath, backup).catch(() => {});
        log(`state.json 损坏，已备份到 ${backup}`);
        this.state = structuredClone(EMPTY);
      }
    }

    if (config.tokenOverride) {
      this.token = config.tokenOverride;
    } else if (this.state.token) {
      this.token = this.state.token;
    } else {
      this.token = generateToken();
    }
    this.state.token = this.token;

    if (!this.state.workspaces.length) {
      try {
        const root = await fsp.realpath(config.seedRoot);
        const st = await fsp.stat(root);
        if (st.isDirectory()) {
          this.state.workspaces.push(this.makeWorkspace(root, path.basename(root) || root));
        }
      } catch {
        /* no seed workspace */
      }
    }

    await this.writeTokenFile();
    this.dirty = true;
    await this.flush();
  }

  /**
   * Rotate the access token: old HTTP and WS credentials stop matching as soon
   * as `this.token` is replaced, before either file is written. Both files are
   * replaced atomically (write temp + rename) with 0600 on POSIX.
   */
  async rotateToken(): Promise<string> {
    this.token = generateToken();
    this.state.token = this.token;
    this.dirty = true;
    await this.writeTokenFile();
    await this.flush();
    return this.token;
  }

  private async hardenExistingStateFiles(): Promise<void> {
    if (process.platform === 'win32') {
      if (!this.aclWarned) {
        this.aclWarned = true;
        log(
          `[安全提示] Windows 无法设置 POSIX 0600 权限；请确认状态目录 ${this.dir} 仅当前用户可访问（ACL 由文件系统继承）。`,
        );
      }
      return;
    }
    await hardenFileMode(this.statePath);
    await hardenFileMode(path.join(this.dir, 'token'));
  }

  private async writeTokenFile(): Promise<void> {
    const tokenPath = path.join(this.dir, 'token');
    const tmp = path.join(this.dir, `.token-${process.pid}-${Date.now()}`);
    try {
      await fsp.writeFile(tmp, this.token + '\n', { mode: 0o600 });
      try {
        await fsp.rename(tmp, tokenPath);
      } catch {
        await fsp.rm(tokenPath, { force: true }).catch(() => {});
        await fsp.rename(tmp, tokenPath);
      }
      await hardenFileMode(tokenPath);
    } catch (err) {
      await fsp.rm(tmp, { force: true }).catch(() => {});
      log('无法写入 token 文件:', err);
    }
  }

  getToken(): string {
    return this.token;
  }

  getSettings(): AppSettings {
    return {
      disabledAgents: [...this.state.settings.disabledAgents],
      shortcuts: { ...DEFAULT_SHORTCUTS, ...this.state.settings.shortcuts },
      language: this.state.settings.language || DEFAULT_LANGUAGE,
      // env values stay on the server; the browser only receives key names.
      agents: this.state.settings.agents.map(sanitizeAgentDefinition),
    };
  }

  /** Full definitions including env values; server-side use only. */
  getAgentDefinitions(): AgentDefinition[] {
    return this.state.settings.agents.map((agent) => ({
      ...agent,
      aliases: [...agent.aliases],
      args: [...(agent.args ?? [])],
      env: { ...(agent.env ?? {}) },
    }));
  }

  /**
   * Internal settings view that keeps env values. Never serialized to a client
   * response; use getSettings() for the wire format.
   */
  getInternalSettings(): AppSettings {
    return {
      disabledAgents: [...this.state.settings.disabledAgents],
      shortcuts: { ...DEFAULT_SHORTCUTS, ...this.state.settings.shortcuts },
      language: this.state.settings.language || DEFAULT_LANGUAGE,
      agents: this.getAgentDefinitions(),
    };
  }

  updateSettings(patch: {
    disabledAgents?: unknown;
    shortcuts?: unknown;
    language?: unknown;
    agents?: unknown;
  }): AppSettings {
    if (Array.isArray(patch.disabledAgents)) {
      const values = patch.disabledAgents.filter((id): id is string => typeof id === 'string' && id.length < 80);
      this.state.settings.disabledAgents = [...new Set(values)];
    }
    if (patch.shortcuts && typeof patch.shortcuts === 'object') {
      this.state.settings.shortcuts = normalizeShortcuts({
        ...this.state.settings.shortcuts,
        ...(patch.shortcuts as Record<string, unknown>),
      });
    }
    if (typeof patch.language === 'string' && /^[A-Za-z-]{2,20}$/.test(patch.language)) {
      this.state.settings.language = patch.language;
    }
    if (Array.isArray(patch.agents)) {
      // Empty env values keep the stored secret; see mergeAgentDefinitions.
      this.state.settings.agents = mergeAgentDefinitions(
        this.state.settings.agents,
        normalizeAgentList(patch.agents),
      );
    }
    this.saveSoon();
    return this.getSettings();
  }

  listWorkspaces(): Workspace[] {
    return this.state.workspaces.map((w) => ({ ...w }));
  }

  getWorkspace(id: string): Workspace | undefined {
    const w = this.state.workspaces.find((x) => x.id === id);
    return w ? { ...w } : undefined;
  }

  private makeWorkspace(root: string, name: string): Workspace {
    return {
      id: `w_${sha1(root).slice(0, 12)}`,
      name: name || path.basename(root) || root,
      root,
      createdAt: Date.now(),
    };
  }

  async addWorkspace(inputPath: string, name?: string): Promise<Workspace> {
    const abs = path.resolve(config.projectRoot, inputPath.trim());
    let real: string;
    try {
      real = await fsp.realpath(abs);
    } catch {
      throw new Error(`目录不存在: ${abs}`);
    }
    const st = await fsp.stat(real);
    if (!st.isDirectory()) throw new Error('不是目录');
    const existing = this.state.workspaces.find((w) => w.root === real);
    if (existing) return { ...existing };
    const ws = this.makeWorkspace(real, (name || path.basename(real) || real).trim());
    this.state.workspaces.push(ws);
    this.saveSoon();
    return { ...ws };
  }

  removeWorkspace(id: string): boolean {
    const before = this.state.workspaces.length;
    this.state.workspaces = this.state.workspaces.filter((w) => w.id !== id);
    delete this.state.layouts[id];
    this.state.sessions = this.state.sessions.filter((s) => s.workspaceId !== id);
    const changed = this.state.workspaces.length !== before;
    if (changed) this.saveSoon();
    return changed;
  }

  getLayout(workspaceId: string): WorkspaceLayout {
    const found = this.state.layouts[workspaceId];
    if (found) return structuredClone(found);
    return { workspaceId, tabs: [], activeTabId: null };
  }

  setLayout(layout: WorkspaceLayout): void {
    this.state.layouts[layout.workspaceId] = structuredClone(layout);
    this.saveSoon();
  }

  removeSessionFromLayouts(sessionId: string): string[] {
    const touched: string[] = [];
    for (const [wsId, layout] of Object.entries(this.state.layouts)) {
      const next = stripSession(layout, sessionId);
      if (next.changed) {
        this.state.layouts[wsId] = next.layout;
        touched.push(wsId);
      }
    }
    if (touched.length) this.saveSoon();
    return touched;
  }

  listPersistedSessions(workspaceId?: string): PersistedSession[] {
    return this.state.sessions
      .filter((s) => !workspaceId || s.workspaceId === workspaceId)
      .map((s) => ({ ...s }));
  }

  getPersistedSession(id: string): PersistedSession | undefined {
    const s = this.state.sessions.find((x) => x.id === id);
    return s ? { ...s } : undefined;
  }

  upsertSession(record: PersistedSession): void {
    const i = this.state.sessions.findIndex((s) => s.id === record.id);
    if (i >= 0) this.state.sessions[i] = { ...record };
    else this.state.sessions.push({ ...record });
    this.saveSoon();
  }

  removeSession(id: string): void {
    const before = this.state.sessions.length;
    this.state.sessions = this.state.sessions.filter((s) => s.id !== id);
    if (this.state.sessions.length !== before) this.saveSoon();
  }

  saveSoon(): void {
    this.dirty = true;
    if (this.saveTimer) return;
    this.saveTimer = setTimeout(() => {
      this.saveTimer = null;
      void this.flush();
    }, 250);
  }

  async flush(): Promise<void> {
    if (this.saveTimer) {
      clearTimeout(this.saveTimer);
      this.saveTimer = null;
    }
    if (!this.dirty && fs.existsSync(this.statePath)) return;
    if (this.saving) {
      await this.saving;
      if (!this.dirty) return;
    }
    this.dirty = false;
    const payload = JSON.stringify(this.state, null, 2);
    this.saving = (async () => {
      const tmp = path.join(this.dir, `.state-${process.pid}-${Date.now()}.json`);
      await fsp.writeFile(tmp, payload, { mode: 0o600 });
      try {
        await fsp.rename(tmp, this.statePath);
      } catch {
        await fsp.rm(this.statePath, { force: true }).catch(() => {});
        await fsp.rename(tmp, this.statePath);
      }
      await hardenFileMode(this.statePath);
    })();
    try {
      await this.saving;
    } catch (err) {
      this.dirty = true;
      log('保存 state.json 失败:', err);
    } finally {
      this.saving = null;
    }
  }
}

function stripSession(layout: WorkspaceLayout, sessionId: string): { layout: WorkspaceLayout; changed: boolean } {
  let changed = false;
  const walk = (node: WorkspaceLayout['tabs'][number]['root']): WorkspaceLayout['tabs'][number]['root'] => {
    if (!node) return null;
    if (node.type === 'leaf') {
      if (node.sessionId === sessionId) {
        changed = true;
        return null;
      }
      return node;
    }
    const a = walk(node.a);
    const b = walk(node.b);
    if (!a && !b) return null;
    if (!a) return b;
    if (!b) return a;
    return { ...node, a, b };
  };
  const tabs = layout.tabs
    .map((tab) => ({ ...tab, root: walk(tab.root) }))
    .filter((tab) => tab.root !== null);
  if (tabs.length !== layout.tabs.length) changed = true;
  const activeTabId =
    layout.activeTabId && tabs.some((t) => t.id === layout.activeTabId)
      ? layout.activeTabId
      : (tabs[0]?.id ?? null);
  return { layout: { ...layout, tabs, activeTabId }, changed };
}
