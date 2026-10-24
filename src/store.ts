import { create } from 'zustand';
import type {
  AgentDefinition,
  AppSettings,
  DiscoveredAgent,
  EventMessage,
  FileContent,
  GitCommitDiff,
  GitDiff,
  LayoutNode,
  SessionMeta,
  ServerInfo,
  Workspace,
  WorkspaceLayout,
} from '@shared/types';
import { DEFAULT_SHORTCUTS } from '@shared/shortcuts';
import { ApiError, api, clearToken, getToken, setToken, wsUrl } from './lib/api';
import { clamp, randomId } from './lib/format';
import { t } from './lib/t';

export type DockPanel = 'files' | 'git' | 'agents' | null;
export type DialogKind = 'add-workspace' | 'palette' | null;
export type SettingsSection = 'general' | 'agents' | 'shortcuts' | 'about';
export type SocketState = 'connecting' | 'online' | 'offline';

export interface EditorReveal {
  line: number;
  column: number;
  length: number;
  /** Monotonic id so repeated jumps to the same line still re-scroll. */
  nonce: number;
}

export interface EditorCommitInfo {
  hash: string;
  shortHash: string;
  author: string;
  date: string;
  subject: string;
}

export interface EditorTab {
  /** Stable key: `file:<path>`, `diff:<path>:<staged>` or `commit:<rev>`. */
  id: string;
  kind: 'file' | 'diff';
  path: string;
  staged: boolean;
  loading: boolean;
  error: string | null;
  file: FileContent | null;
  diff: GitDiff | null;
  /** Set when the diff belongs to a historical commit instead of the index. */
  commit?: EditorCommitInfo | null;
  readonly: boolean;
  dirty: boolean;
  /** Current buffer, including unsaved edits, so tab switches keep them. */
  text: string;
  reveal: EditorReveal | null;
}

export interface ShellContext {
  mode: 'split' | 'tab';
  paneId?: string;
  dir?: 'row' | 'col';
  /** Launch a registered agent instead of a bare shell. */
  agentId?: string;
}

export interface ConfirmOptions {
  title: string;
  message: string;
  confirmLabel?: string;
  danger?: boolean;
}

interface ConfirmState extends ConfirmOptions {
  resolve: (value: boolean) => void;
}

interface Toast {
  id: string;
  kind: 'info' | 'success' | 'error';
  text: string;
}

const PREFS_KEY = 'hive.prefs';
const ACTIVE_KEY = 'hive.activeWorkspace';
const LANGUAGE_KEY = 'hive.language';

function loadLanguageOverride(): string | null {
  try {
    return localStorage.getItem(LANGUAGE_KEY) || null;
  } catch {
    return null;
  }
}

interface Prefs {
  dockPanel: DockPanel;
  dockWidth: number;
  editorWidth: number;
  fontSize: number;
  showHidden: boolean;
  sidebarOpen: boolean;
}

function loadPrefs(): Prefs {
  const fallback: Prefs = {
    dockPanel: 'files',
    dockWidth: 288,
    editorWidth: 580,
    fontSize: 13,
    showHidden: false,
    sidebarOpen: true,
  };
  try {
    const raw = localStorage.getItem(PREFS_KEY);
    if (!raw) return fallback;
    return { ...fallback, ...(JSON.parse(raw) as Partial<Prefs>) };
  } catch {
    return fallback;
  }
}

function savePrefs(prefs: Prefs): void {
  try {
    localStorage.setItem(PREFS_KEY, JSON.stringify(prefs));
  } catch {
    /* ignore */
  }
}

const prefs = loadPrefs();

export interface AppState {
  phase: 'boot' | 'login' | 'ready';
  booting: boolean;
  authError: string | null;
  info: ServerInfo | null;
  socket: SocketState;
  workspaces: Workspace[];
  activeWorkspaceId: string | null;
  sessions: SessionMeta[];
  layout: WorkspaceLayout | null;
  activePaneId: string | null;
  editors: EditorTab[];
  activeEditorId: string | null;
  editorFullscreen: boolean;
  dockPanel: DockPanel;
  dockWidth: number;
  editorWidth: number;
  sidebarOpen: boolean;
  fontSize: number;
  showHidden: boolean;
  dialog: DialogKind;
  settings: AppSettings;
  /** Language saved on the server (the default for clients without a local override). */
  serverLanguage: string;
  /** Per-browser override persisted in localStorage; null follows the server. */
  languageOverride: string | null;
  agents: DiscoveredAgent[];
  agentsLoading: boolean;
  settingsOpen: boolean;
  settingsSection: SettingsSection;
  shortcutRecording: boolean;
  confirm: ConfirmState | null;
  toasts: Toast[];
  prefixActive: boolean;
  treeVersion: number;
  gitVersion: number;

  boot: () => Promise<void>;
  login: (token: string) => Promise<void>;
  logout: () => void;
  rotateToken: () => Promise<string>;

  connectEvents: () => void;
  refreshWorkspaces: () => Promise<void>;
  refreshSessions: () => Promise<void>;
  selectWorkspace: (id: string) => Promise<void>;
  addWorkspace: (path: string, name?: string) => Promise<Workspace>;
  removeWorkspace: (id: string) => Promise<void>;

  newShell: (context?: ShellContext) => Promise<SessionMeta>;
  launchAgent: (agentId: string) => Promise<SessionMeta>;
  openSession: (id: string) => Promise<void>;
  renameSession: (id: string, name: string) => Promise<void>;
  restartSession: (id: string) => Promise<void>;
  killSession: (id: string) => Promise<void>;
  removeSession: (id: string) => Promise<void>;
  clearAgent: (id: string) => Promise<void>;

  setLayout: (layout: WorkspaceLayout, persist?: boolean) => void;
  closePane: (paneId: string) => void;
  closeTab: (tabId: string) => void;
  selectTab: (tabId: string) => void;
  renameTab: (tabId: string, title: string) => void;
  renamePane: (paneId: string, title: string) => void;
  swapPanes: (a: string, b: string) => void;
  focusPane: (paneId: string) => void;

  openFile: (path: string, reveal?: { line?: number; column?: number; length?: number }) => Promise<void>;
  openDiff: (path: string, staged: boolean) => Promise<void>;
  activateEditor: (id: string) => void;
  openCommitDiff: (rev: string) => Promise<void>;
  reloadEditor: (id?: string) => Promise<void>;
  closeEditor: (id?: string) => void;
  saveEditor: (id: string, text: string, force?: boolean) => Promise<void>;
  markEditorDirty: (id: string, dirty: boolean, text: string) => void;
  setEditorFullscreen: (fullscreen: boolean) => void;
  setEditorWidth: (width: number) => void;

  setDockPanel: (panel: DockPanel) => void;
  setDockWidth: (width: number) => void;
  setSidebarOpen: (open: boolean) => void;
  setFontSize: (size: number) => void;
  setShowHidden: (hidden: boolean) => void;

  openDialog: (dialog: DialogKind) => void;
  closeDialog: () => void;
  openSettings: (section?: SettingsSection) => void;
  closeSettings: () => void;
  setSettingsSection: (section: SettingsSection) => void;
  setShortcutRecording: (recording: boolean) => void;
  loadAgents: (refresh?: boolean) => Promise<void>;
  saveAgent: (definition: AgentDefinition) => Promise<void>;
  deleteAgent: (id: string) => Promise<void>;
  updateSettings: (patch: Partial<AppSettings>) => Promise<void>;
  clearLanguageOverride: () => void;
  setPrefixActive: (active: boolean) => void;
  bumpTree: () => void;
  bumpGit: () => void;
  toast: (kind: Toast['kind'], text: string) => void;
  dismissToast: (id: string) => void;
  askConfirm: (options: ConfirmOptions) => Promise<boolean>;
  resolveConfirm: (value: boolean) => void;
  patchSession: (meta: SessionMeta) => void;
  updateWorkspaceCount: () => void;
  /** Keep the editor in sync after a tree rename/delete; returns null when unaffected. */
  handleFileTreeChange: (from: string, to: string | null, absPath?: string) => 'updated' | 'closed' | null;
}

/* ------------------------------ layout helpers ----------------------------- */

export function findLeaf(node: LayoutNode | null, paneId: string): Extract<LayoutNode, { type: 'leaf' }> | null {
  if (!node) return null;
  if (node.type === 'leaf') return node.id === paneId ? node : null;
  return findLeaf(node.a, paneId) || findLeaf(node.b, paneId);
}

export function findPaneForSession(node: LayoutNode | null, sessionId: string): string | null {
  if (!node) return null;
  if (node.type === 'leaf') return node.sessionId === sessionId ? node.id : null;
  return findPaneForSession(node.a, sessionId) || findPaneForSession(node.b, sessionId);
}

export function collectPanes(node: LayoutNode | null): Array<Extract<LayoutNode, { type: 'leaf' }>> {
  if (!node) return [];
  if (node.type === 'leaf') return [node];
  return [...collectPanes(node.a), ...collectPanes(node.b)];
}

function replaceLeaf(
  node: LayoutNode,
  paneId: string,
  replacement: LayoutNode,
): LayoutNode {
  if (node.type === 'leaf') return node.id === paneId ? replacement : node;
  const a = replaceLeaf(node.a, paneId, replacement);
  const b = replaceLeaf(node.b, paneId, replacement);
  return { ...node, a, b };
}

function removeLeaf(node: LayoutNode, paneId: string): LayoutNode | null {
  if (node.type === 'leaf') return node.id === paneId ? null : node;
  const a = removeLeaf(node.a, paneId);
  const b = removeLeaf(node.b, paneId);
  if (!a && !b) return null;
  if (!a) return b;
  if (!b) return a;
  return { ...node, a, b };
}

function pruneSessions(node: LayoutNode | null, valid: Set<string>): LayoutNode | null {
  if (!node) return null;
  if (node.type === 'leaf') return valid.has(node.sessionId) ? node : null;
  const a = pruneSessions(node.a, valid);
  const b = pruneSessions(node.b, valid);
  if (!a && !b) return null;
  if (!a) return b;
  if (!b) return a;
  return { ...node, a, b };
}

export function normalizeLayout(
  layout: WorkspaceLayout | null,
  sessions: SessionMeta[],
  workspaceId: string,
  seed = true,
): WorkspaceLayout {
  const valid = new Set(sessions.map((s) => s.id));
  const tabs = (layout?.tabs || [])
    .map((tab) => ({ ...tab, root: pruneSessions(tab.root, valid) }))
    .filter((tab) => tab.root !== null);
  if (!tabs.length && sessions.length && seed) {
    const first = sessions[0];
    const tab = { id: randomId('tab'), title: 'main', root: { type: 'leaf' as const, id: randomId('pane'), sessionId: first.id } };
    return { workspaceId, tabs: [tab], activeTabId: tab.id };
  }
  const activeTabId =
    layout?.activeTabId && tabs.some((t) => t.id === layout.activeTabId) ? layout.activeTabId : (tabs[0]?.id ?? null);
  return { workspaceId, tabs, activeTabId };
}

function addSessionToLayout(
  layout: WorkspaceLayout | null,
  workspaceId: string,
  sessionId: string,
  context: ShellContext,
  activePaneId: string | null,
): { layout: WorkspaceLayout; paneId: string } {
  const leaf: LayoutNode = { type: 'leaf', id: randomId('pane'), sessionId };
  const base = layout ? { ...layout, tabs: [...layout.tabs] } : { workspaceId, tabs: [], activeTabId: null };
  if (!base.tabs.length) {
    const tab = { id: randomId('tab'), title: 'main', root: leaf };
    return { layout: { workspaceId, tabs: [tab], activeTabId: tab.id }, paneId: leaf.id };
  }
  const tabIndex = Math.max(0, base.tabs.findIndex((t) => t.id === base.activeTabId));
  const tab = base.tabs[tabIndex];
  if (context.mode === 'split') {
    const targetPane = context.paneId || activePaneId || (tab.root ? collectPanes(tab.root)[0]?.id : null);
    const targetLeaf = targetPane && tab.root ? findLeaf(tab.root, targetPane) : null;
    if (targetLeaf && tab.root) {
      // Split the leaf itself. Using the whole tab root here would duplicate the
      // existing subtree inside the new split.
      const split: LayoutNode = {
        type: 'split',
        id: randomId('split'),
        dir: context.dir || 'row',
        ratio: 0.5,
        a: targetLeaf,
        b: leaf,
      };
      base.tabs[tabIndex] = { ...tab, root: replaceLeaf(tab.root, targetLeaf.id, split) };
      return { layout: { ...base, activeTabId: tab.id }, paneId: leaf.id };
    }
  }
  // New tab
  const title = base.tabs.length === 0 ? 'main' : `shell ${base.tabs.length + 1}`;
  const newTab = { id: randomId('tab'), title, root: leaf };
  base.tabs.push(newTab);
  return { layout: { ...base, activeTabId: newTab.id }, paneId: leaf.id };
}

/* ---------------------------------- socket --------------------------------- */

let eventSocket: WebSocket | null = null;
let eventTimer: ReturnType<typeof setTimeout> | null = null;
let eventRetry = 0;
let layoutTimer: ReturnType<typeof setTimeout> | null = null;
let pollTimer: ReturnType<typeof setInterval> | null = null;
let toastSeq = 0;

function persistLayout(layout: WorkspaceLayout): void {
  if (layoutTimer) clearTimeout(layoutTimer);
  layoutTimer = setTimeout(() => {
    layoutTimer = null;
    void api('/api/layout', { method: 'PUT', json: layout }).catch((err) => {
      if (err instanceof ApiError) {
        // The layout referenced a stale session; refetch on next load.
        console.warn('[hive] layout save failed:', err.message);
      }
    });
  }, 260);
}

function describeError(err: unknown): string {
  if (err instanceof ApiError) return err.message;
  if (err instanceof Error) return err.message;
  return String(err);
}

const initialPrefs = prefs;

export const useApp = create<AppState>()((set, get) => ({
  phase: 'boot',
  booting: true,
  authError: null,
  info: null,
  socket: 'offline',
  workspaces: [],
  activeWorkspaceId: null,
  sessions: [],
  layout: null,
  activePaneId: null,
  editors: [],
  activeEditorId: null,
  editorFullscreen: false,
  dockPanel: initialPrefs.dockPanel,
  dockWidth: initialPrefs.dockWidth,
  editorWidth: initialPrefs.editorWidth,
  sidebarOpen: initialPrefs.sidebarOpen,
  fontSize: initialPrefs.fontSize,
  showHidden: initialPrefs.showHidden,
  dialog: null,
  settings: {
    disabledAgents: [],
    shortcuts: { ...DEFAULT_SHORTCUTS },
    language: loadLanguageOverride() || 'zh-CN',
    agents: [],
  },
  serverLanguage: 'zh-CN',
  languageOverride: loadLanguageOverride(),
  agents: [],
  agentsLoading: false,
  settingsOpen: false,
  settingsSection: 'general',
  shortcutRecording: false,
  confirm: null,
  toasts: [],
  prefixActive: false,
  treeVersion: 0,
  gitVersion: 0,

  async boot() {
    const token = getToken();
    if (!token) {
      set({ phase: 'login', booting: false });
      return;
    }
    set({ phase: 'boot', booting: true, authError: null });
    try {
      const [info, workspaces, settingsResponse] = await Promise.all([
        api<ServerInfo>('/api/info'),
        api<Workspace[]>('/api/workspaces'),
        api<{ settings: AppSettings }>('/api/settings').catch(() => null),
      ]);
      let active = localStorage.getItem(ACTIVE_KEY);
      if (!workspaces.some((w) => w.id === active)) active = workspaces[0]?.id ?? null;
      const serverSettings: AppSettings = settingsResponse?.settings || {
        disabledAgents: [],
        shortcuts: { ...DEFAULT_SHORTCUTS },
        language: 'zh-CN',
        agents: [],
      };
      const languageOverride = get().languageOverride;
      set({
        phase: 'ready',
        booting: false,
        info,
        workspaces,
        activeWorkspaceId: active,
        serverLanguage: serverSettings.language,
        // The browser preference wins after the first pick; otherwise the
        // server-wide default applies.
        settings: { ...serverSettings, language: languageOverride || serverSettings.language },
      });
      if (active) await get().selectWorkspace(active);
      get().connectEvents();
      void get().loadAgents(false);
      if (!pollTimer) {
        pollTimer = setInterval(() => {
          if (get().phase === 'ready') void get().refreshSessions();
        }, 3000);
      }
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) {
        clearToken();
        set({ phase: 'login', booting: false, authError: t('Token 已失效，请重新输入') });
        return;
      }
      set({ phase: 'login', booting: false, authError: t('无法连接服务器：{error}', { error: describeError(err) }) });
    }
  },

  async login(token: string) {
    set({ authError: null, booting: true });
    try {
      setToken(token);
      await api('/api/auth', { method: 'POST', json: { token } });
      await get().boot();
    } catch (err) {
      clearToken();
      set({ booting: false, phase: 'login', authError: describeError(err) });
    }
  },

  logout() {
    clearToken();
    if (eventSocket) {
      eventSocket.onclose = null;
      eventSocket.close();
      eventSocket = null;
    }
    if (pollTimer) {
      clearInterval(pollTimer);
      pollTimer = null;
    }
    set({
      phase: 'login',
      info: null,
      workspaces: [],
      activeWorkspaceId: null,
      sessions: [],
      layout: null,
      editors: [],
      activeEditorId: null,
      editorFullscreen: false,
      socket: 'offline',
      booting: false,
    });
  },

  async rotateToken() {
    const response = await api<{ token?: string }>('/api/auth/rotate', { method: 'POST' });
    const token = typeof response.token === 'string' ? response.token : '';
    if (!token) throw new Error(t('服务器没有返回新 token'));
    setToken(token);
    // The server closed every WS connection. Reconnect the event stream with
    // the new token now; terminal panes retry on their own and pick it up.
    get().connectEvents();
    get().toast('success', t('Token 已轮换，其他设备需要重新登录'));
    return token;
  },

  connectEvents() {
    if (eventSocket) {
      eventSocket.onclose = null;
      eventSocket.close();
      eventSocket = null;
    }
    if (eventTimer) {
      clearTimeout(eventTimer);
      eventTimer = null;
    }
    const token = getToken();
    if (!token) return;
    set({ socket: 'connecting' });
    const ws = new WebSocket(wsUrl('/ws/events'));
    eventSocket = ws;
    ws.onopen = () => {
      eventRetry = 0;
      set({ socket: 'online' });
      void get().refreshSessions();
      void get().refreshWorkspaces();
    };
    ws.onmessage = (event) => {
      let message: EventMessage;
      try {
        message = JSON.parse(String(event.data)) as EventMessage;
      } catch {
        return;
      }
      const state = get();
      if (message.t === 'session:update' || message.t === 'session:created') {
        if (message.session.workspaceId === state.activeWorkspaceId) {
          set({ sessions: upsertSession(state.sessions, message.session) });
        }
        return;
      }
      if (message.t === 'session:removed') {
        if (message.workspaceId === state.activeWorkspaceId) {
          const sessions = state.sessions.filter((s) => s.id !== message.sessionId);
          const layout = state.layout
            ? { ...state.layout, tabs: state.layout.tabs.map((t) => ({ ...t, root: stripLeafBySession(t.root, message.sessionId) })).filter((t) => t.root) }
            : null;
          set({ sessions, layout: layout ? normalizeLayout(layout, sessions, message.workspaceId, false) : null });
        }
        return;
      }
      if (message.t === 'workspace:created') {
        if (!state.workspaces.some((w) => w.id === message.workspace.id)) {
          set({ workspaces: [...state.workspaces, message.workspace] });
        }
        return;
      }
      if (message.t === 'workspace:removed') {
        const workspaces = state.workspaces.filter((w) => w.id !== message.workspaceId);
        set({ workspaces });
        if (state.activeWorkspaceId === message.workspaceId) {
          const next = workspaces[0]?.id ?? null;
          set({ activeWorkspaceId: next, sessions: [], layout: null, editors: [], activeEditorId: null });
          if (next) void get().selectWorkspace(next);
        }
        return;
      }
      if (message.t === 'layout:update') {
        if (message.layout.workspaceId !== state.activeWorkspaceId) return;
        const next = normalizeLayout(message.layout, state.sessions, message.layout.workspaceId, false);
        const currentJson = state.layout ? JSON.stringify(state.layout) : '';
        if (JSON.stringify(next) !== currentJson) {
          set({ layout: next });
        }
        return;
      }
      if (message.t === 'settings:update') {
        const languageOverride = state.languageOverride;
        set({
          serverLanguage: message.settings.language,
          settings: { ...message.settings, language: languageOverride || message.settings.language },
          agents: withAgentEnabled(state.agents, message.settings.disabledAgents),
        });
        return;
      }
      if (message.t === 'hello') {
        set({ socket: 'online' });
      }
    };
    ws.onerror = () => {
      ws.close();
    };
    ws.onclose = () => {
      if (eventSocket !== ws) return;
      eventSocket = null;
      set({ socket: 'offline' });
      if (get().phase !== 'ready') return;
      const delay = Math.min(15_000, 800 * 2 ** Math.min(eventRetry, 5));
      eventRetry += 1;
      eventTimer = setTimeout(() => {
        if (get().phase === 'ready') get().connectEvents();
      }, delay);
    };
  },

  async refreshWorkspaces() {
    try {
      const workspaces = await api<Workspace[]>('/api/workspaces');
      const state = get();
      let active = state.activeWorkspaceId;
      if (!workspaces.some((w) => w.id === active)) active = workspaces[0]?.id ?? null;
      set({ workspaces, activeWorkspaceId: active });
    } catch {
      /* offline */
    }
  },

  async refreshSessions() {
    const state = get();
    if (!state.activeWorkspaceId) return;
    try {
      const sessions = await api<SessionMeta[]>(`/api/sessions?workspace=${encodeURIComponent(state.activeWorkspaceId)}`);
      if (get().activeWorkspaceId !== state.activeWorkspaceId) return;
      const layout = get().layout
        ? normalizeLayout(get().layout, sessions, state.activeWorkspaceId, false)
        : null;
      set({ sessions, layout });
    } catch {
      /* offline */
    }
  },

  async selectWorkspace(id) {
    if (!id) return;
    localStorage.setItem(ACTIVE_KEY, id);
    set({ activeWorkspaceId: id, sessions: [], layout: null, activePaneId: null, editors: [], activeEditorId: null });
    try {
      const [sessions, rawLayout] = await Promise.all([
        api<SessionMeta[]>(`/api/sessions?workspace=${encodeURIComponent(id)}`),
        api<WorkspaceLayout>(`/api/layout?workspace=${encodeURIComponent(id)}`),
      ]);
      if (get().activeWorkspaceId !== id) return;
      const layout = normalizeLayout(rawLayout, sessions, id);
      const activeTab = layout.tabs.find((t) => t.id === layout.activeTabId) || layout.tabs[0];
      const firstPane = activeTab?.root ? collectPanes(activeTab.root)[0]?.id ?? null : null;
      set({ sessions, layout, activePaneId: firstPane });
      get().bumpTree();
      get().bumpGit();
      if (JSON.stringify(layout) !== JSON.stringify(rawLayout)) persistLayout(layout);
    } catch (err) {
      get().toast('error', t('加载工作区失败：{error}', { error: describeError(err) }));
    }
  },

  async addWorkspace(path, name) {
    const workspace = await api<Workspace>('/api/workspaces', { method: 'POST', json: { path, name } });
    const workspaces = [...get().workspaces.filter((w) => w.id !== workspace.id), { ...workspace, sessionCount: 0 }];
    set({ workspaces });
    await get().selectWorkspace(workspace.id);
    get().toast('success', t('已添加工作区 {name}', { name: workspace.name }));
    return workspace;
  },

  async removeWorkspace(id) {
    const workspace = get().workspaces.find((w) => w.id === id);
    if (!workspace) return;
    const ok = await get().askConfirm({
      title: t('移除工作区「{name}」？', { name: workspace.name }),
      message: t('会结束该工作区内的所有 Agent 会话，但不会删除磁盘上的任何文件。'),
      confirmLabel: t('移除工作区'),
      danger: true,
    });
    if (!ok) return;
    const currentId = get().activeWorkspaceId;
    await api(`/api/workspaces/${encodeURIComponent(id)}`, { method: 'DELETE' });
    const workspaces = get().workspaces.filter((w) => w.id !== id);
    set({ workspaces });
    if (currentId === id) {
      const next = workspaces[0]?.id ?? null;
      set({ activeWorkspaceId: next, sessions: [], layout: null, editors: [], activeEditorId: null, activePaneId: null });
      if (next) await get().selectWorkspace(next);
    }
    get().toast('info', t('工作区已移除'));
  },

  async newShell(context) {
    const state = get();
    const workspaceId = state.activeWorkspaceId;
    if (!workspaceId) throw new Error(t('请先选择工作区'));
    const shellContext: ShellContext = context || {
      mode: state.activePaneId ? 'split' : 'tab',
      paneId: state.activePaneId || undefined,
      dir: 'row',
    };
    const meta = await api<SessionMeta>('/api/sessions', {
      method: 'POST',
      json: {
        workspaceId,
        agentId: shellContext.agentId,
        cols: Math.max(60, Math.floor((window.innerWidth * 0.55) / 8)),
        rows: 32,
      },
    });
    const sessions = upsertSession(get().sessions, meta);
    const { layout, paneId } = addSessionToLayout(
      get().layout,
      workspaceId,
      meta.id,
      shellContext,
      get().activePaneId,
    );
    set({ sessions, layout, activePaneId: paneId });
    persistLayout(layout);
    get().bumpGit();
    return meta;
  },

  async launchAgent(agentId) {
    const agent = get().agents.find((item) => item.id === agentId);
    const meta = await get().newShell({ mode: 'tab', agentId });
    get().toast('success', t('正在启动 {name}', { name: agent?.name || agentId }));
    return meta;
  },

  async openSession(id) {
    const state = get();
    const meta = state.sessions.find((s) => s.id === id);
    if (meta && meta.workspaceId !== state.activeWorkspaceId) {
      await state.selectWorkspace(meta.workspaceId);
    }
    const layout = get().layout;
    if (layout) {
      for (const tab of layout.tabs) {
        const paneId = findPaneForSession(tab.root, id);
        if (paneId) {
          set({ layout: { ...layout, activeTabId: tab.id }, activePaneId: paneId });
          return;
        }
      }
      const paneId = state.activePaneId ?? (layout.tabs[0]?.root ? collectPanes(layout.tabs[0].root)[0]?.id ?? null : null);
      const added = addSessionToLayout(layout, layout.workspaceId, id, { mode: 'split', paneId: paneId || undefined, dir: 'row' }, paneId);
      set({ layout: added.layout, activePaneId: added.paneId });
      persistLayout(added.layout);
      return;
    }
    const added = addSessionToLayout(null, meta?.workspaceId || state.activeWorkspaceId || '', id, { mode: 'tab' }, null);
    set({ layout: added.layout, activePaneId: added.paneId });
    persistLayout(added.layout);
  },

  async renameSession(id, name) {
    const meta = await api<SessionMeta>(`/api/sessions/${encodeURIComponent(id)}`, { method: 'PATCH', json: { name } });
    set({ sessions: upsertSession(get().sessions, meta) });
  },

  async restartSession(id) {
    const meta = await api<SessionMeta>(`/api/sessions/${encodeURIComponent(id)}/restart`, { method: 'POST' });
    set({ sessions: upsertSession(get().sessions, meta) });
    get().toast('info', t('会话已重新启动'));
  },

  async killSession(id) {
    const meta = await api<SessionMeta>(`/api/sessions/${encodeURIComponent(id)}/kill`, { method: 'POST' });
    set({ sessions: upsertSession(get().sessions, meta) });
    get().toast('info', t('已结束会话进程，记录仍保留'));
  },

  async removeSession(id) {
    const meta = get().sessions.find((s) => s.id === id);
    const ok = await get().askConfirm({
      title: t('移除会话「{name}」？', { name: meta?.name || id }),
      message: t('会话会从列表和布局中删除，正在运行的进程会被结束。'),
      confirmLabel: t('移除会话'),
      danger: true,
    });
    if (!ok) return;
    await api(`/api/sessions/${encodeURIComponent(id)}`, { method: 'DELETE' });
    const sessions = get().sessions.filter((s) => s.id !== id);
    const layout = get().layout
      ? normalizeLayout(
          {
            ...get().layout!,
            tabs: get().layout!.tabs.map((t) => ({ ...t, root: stripLeafBySession(t.root, id) })).filter((t) => t.root),
          },
          sessions,
          get().activeWorkspaceId || '',
          false,
        )
      : null;
    set({ sessions, layout });
    if (layout) persistLayout(layout);
    get().toast('info', t('会话已移除'));
  },

  async clearAgent(id) {
    const meta = await api<SessionMeta>(`/api/sessions/${encodeURIComponent(id)}/clear-agent`, { method: 'POST' });
    set({ sessions: upsertSession(get().sessions, meta) });
  },

  setLayout(layout, persist = true) {
    set({ layout });
    if (persist) persistLayout(layout);
  },

  closePane(paneId) {
    const layout = get().layout;
    if (!layout) return;
    let activeTabId = layout.activeTabId;
    let tabs = layout.tabs
      .map((tab) => (tab.root ? { ...tab, root: removeLeaf(tab.root, paneId) } : tab))
      .filter((tab) => tab.root !== null);
    if (!tabs.length) {
      set({ layout: { ...layout, tabs: [], activeTabId: null }, activePaneId: null });
      persistLayout({ ...layout, tabs: [], activeTabId: null });
      return;
    }
    if (!tabs.some((t) => t.id === activeTabId)) activeTabId = tabs[0].id;
    const tab = tabs.find((t) => t.id === activeTabId) || tabs[0];
    const panes = tab.root ? collectPanes(tab.root) : [];
    const activePaneId = panes[0]?.id ?? null;
    set({ layout: { ...layout, tabs, activeTabId }, activePaneId });
    persistLayout({ ...layout, tabs, activeTabId });
  },

  closeTab(tabId) {
    const layout = get().layout;
    if (!layout) return;
    const tabs = layout.tabs.filter((t) => t.id !== tabId);
    const activeTabId =
      layout.activeTabId === tabId ? (tabs[0]?.id ?? null) : layout.activeTabId;
    const tab = tabs.find((t) => t.id === activeTabId);
    const activePaneId = tab?.root ? collectPanes(tab.root)[0]?.id ?? null : null;
    const next = { ...layout, tabs, activeTabId };
    set({ layout: next, activePaneId });
    persistLayout(next);
  },

  selectTab(tabId) {
    const layout = get().layout;
    if (!layout) return;
    const tab = layout.tabs.find((t) => t.id === tabId);
    if (!tab) return;
    const panes = tab.root ? collectPanes(tab.root) : [];
    set({ layout: { ...layout, activeTabId: tabId }, activePaneId: panes[0]?.id ?? null });
    persistLayout({ ...layout, activeTabId: tabId });
  },

  renameTab(tabId, title) {
    const layout = get().layout;
    if (!layout) return;
    const next = {
      ...layout,
      tabs: layout.tabs.map((t) => (t.id === tabId ? { ...t, title: title.trim().slice(0, 40) || 'tab' } : t)),
    };
    set({ layout: next });
    persistLayout(next);
  },

  renamePane(paneId, title) {
    const layout = get().layout;
    if (!layout) return;
    const trimmed = title.trim().slice(0, 80);
    let changed = false;
    const walk = (node: LayoutNode): LayoutNode => {
      if (node.type === 'leaf') {
        if (node.id !== paneId) return node;
        changed = true;
        const next = { ...node };
        if (trimmed) next.title = trimmed;
        else delete next.title;
        return next;
      }
      return { ...node, a: walk(node.a), b: walk(node.b) };
    };
    const next = {
      ...layout,
      tabs: layout.tabs.map((tab) => ({ ...tab, root: tab.root ? walk(tab.root) : null })),
    };
    if (!changed) return;
    set({ layout: next });
    persistLayout(next);
  },

  swapPanes(a, b) {
    const layout = get().layout;
    if (!layout || a === b) return;
    const tabs = layout.tabs.map((tab) => ({
      ...tab,
      root: tab.root ? swapSessionIds(tab.root, a, b) : null,
    }));
    const next = { ...layout, tabs };
    set({ layout: next });
    persistLayout(next);
  },

  focusPane(paneId) {
    const layout = get().layout;
    if (!layout) return;
    const tab = layout.tabs.find((t) => (t.root ? findLeaf(t.root, paneId) : null));
    if (tab) {
      if (layout.activeTabId !== tab.id) {
        set({ layout: { ...layout, activeTabId: tab.id }, activePaneId: paneId });
        persistLayout({ ...layout, activeTabId: tab.id });
      } else {
        set({ activePaneId: paneId });
      }
    }
  },

  async openFile(path, reveal) {
    const state = get();
    if (!state.activeWorkspaceId) return;
    const id = fileEditorId(path);
    const revealState = reveal ? makeReveal(reveal) : null;
    const existing = state.editors.find((tab) => tab.id === id);
    if (existing) {
      set((current) => ({
        activeEditorId: id,
        editors: current.editors.map((tab) =>
          tab.id === id ? { ...tab, reveal: revealState ?? tab.reveal } : tab,
        ),
      }));
      return;
    }
    const tab: EditorTab = {
      id,
      kind: 'file',
      path,
      staged: false,
      loading: true,
      error: null,
      file: null,
      diff: null,
      readonly: false,
      dirty: false,
      text: '',
      reveal: revealState,
    };
    set({ editors: [...state.editors, tab], activeEditorId: id });
    try {
      const file = await api<FileContent>(
        `/api/fs/read?workspace=${encodeURIComponent(state.activeWorkspaceId)}&path=${encodeURIComponent(path)}`,
      );
      set((current) => ({
        editors: current.editors.map((item) =>
          item.id === id
            ? { ...item, loading: false, file, text: file.text, readonly: file.binary }
            : item,
        ),
      }));
    } catch (err) {
      set((current) => ({
        editors: current.editors.map((item) =>
          item.id === id ? { ...item, loading: false, error: describeError(err) } : item,
        ),
      }));
    }
  },

  async openDiff(path, staged) {
    const state = get();
    if (!state.activeWorkspaceId) return;
    const id = diffEditorId(path, staged);
    const existing = state.editors.find((tab) => tab.id === id);
    if (existing) {
      set({ activeEditorId: id });
      return;
    }
    const tab: EditorTab = {
      id,
      kind: 'diff',
      path,
      staged,
      loading: true,
      error: null,
      file: null,
      diff: null,
      readonly: true,
      dirty: false,
      text: '',
      reveal: null,
    };
    set({ editors: [...state.editors, tab], activeEditorId: id });
    try {
      const diff = await api<GitDiff>(
        `/api/git/diff?workspace=${encodeURIComponent(state.activeWorkspaceId)}&path=${encodeURIComponent(path)}&staged=${staged ? 1 : 0}`,
      );
      set((current) => ({
        editors: current.editors.map((item) => (item.id === id ? { ...item, loading: false, diff } : item)),
      }));
    } catch (err) {
      set((current) => ({
        editors: current.editors.map((item) =>
          item.id === id ? { ...item, loading: false, error: describeError(err) } : item,
        ),
      }));
    }
  },

  activateEditor(id) {
    if (!get().editors.some((tab) => tab.id === id)) return;
    set({ activeEditorId: id });
  },

  async openCommitDiff(rev) {
    const state = get();
    if (!state.activeWorkspaceId) return;
    const id = `commit:${rev}`;
    const existing = state.editors.find((tab) => tab.id === id);
    if (existing) {
      set({ activeEditorId: id });
      return;
    }
    const tab: EditorTab = {
      id,
      kind: 'diff',
      path: rev,
      staged: false,
      loading: true,
      error: null,
      file: null,
      diff: null,
      commit: null,
      readonly: true,
      dirty: false,
      text: '',
      reveal: null,
    };
    set({ editors: [...state.editors, tab], activeEditorId: id });
    try {
      const show = await api<GitCommitDiff>(
        `/api/git/show?workspace=${encodeURIComponent(state.activeWorkspaceId)}&rev=${encodeURIComponent(rev)}`,
      );
      set((s) => ({
        editors: s.editors.map((item) =>
          item.id === id
            ? {
                ...item,
                loading: false,
                diff: {
                  path: rev,
                  staged: false,
                  diff: show.diff,
                  binary: show.binary,
                  truncated: show.truncated,
                },
                commit: {
                  hash: show.hash,
                  shortHash: show.shortHash,
                  author: show.author,
                  date: show.date,
                  subject: show.subject,
                },
              }
            : item,
        ),
      }));
    } catch (err) {
      set((s) => ({
        editors: s.editors.map((item) =>
          item.id === id ? { ...item, loading: false, error: describeError(err) } : item,
        ),
      }));
    }
  },

  async reloadEditor(id) {
    const state = get();
    const target = id ? state.editors.find((tab) => tab.id === id) : activeEditor(state);
    if (!target || !state.activeWorkspaceId) return;
    if (target.kind === 'diff' && target.commit) {
      await get().openCommitDiff(target.commit.hash);
      return;
    }
    const patch = (next: Partial<EditorTab>) => {
      set((current) => ({
        editors: current.editors.map((tab) => (tab.id === target.id ? { ...tab, ...next } : tab)),
      }));
    };
    patch({ loading: true, error: null });
    try {
      if (target.kind === 'diff') {
        const diff = await api<GitDiff>(
          `/api/git/diff?workspace=${encodeURIComponent(state.activeWorkspaceId)}&path=${encodeURIComponent(target.path)}&staged=${target.staged ? 1 : 0}`,
        );
        patch({ loading: false, diff });
        return;
      }
      const file = await api<FileContent>(
        `/api/fs/read?workspace=${encodeURIComponent(state.activeWorkspaceId)}&path=${encodeURIComponent(target.path)}`,
      );
      patch({ loading: false, file, text: file.text, dirty: false, error: null, readonly: file.binary });
    } catch (err) {
      patch({ loading: false, error: describeError(err) });
    }
  },

  closeEditor(id) {
    const state = get();
    const targetId = id ?? state.activeEditorId;
    if (!targetId) return;
    const index = state.editors.findIndex((tab) => tab.id === targetId);
    if (index < 0) return;
    const editors = state.editors.filter((tab) => tab.id !== targetId);
    const activeEditorId =
      state.activeEditorId === targetId
        ? (editors[Math.min(index, editors.length - 1)]?.id ?? null)
        : state.activeEditorId;
    set({
      editors,
      activeEditorId,
      editorFullscreen: editors.length ? state.editorFullscreen : false,
    });
  },

  async saveEditor(id, text, force = false) {
    const state = get();
    const editor = state.editors.find((tab) => tab.id === id);
    if (!editor || editor.kind !== 'file' || !editor.file || !state.activeWorkspaceId) return;
    const sentText = text;
    const result = await api<{ etag: string; mtime: number; size: number; lineCount: number }>('/api/fs/write', {
      method: 'PUT',
      json: {
        workspace: state.activeWorkspaceId,
        path: editor.path,
        text,
        etag: editor.file.etag,
        force,
      },
    });
    set((current) => ({
      editors: current.editors.map((tab) => {
        if (tab.id !== id || !tab.file) return tab;
        // Typing may have continued while the PUT was in flight. Keep that newer
        // buffer (and its dirty flag) instead of overwriting it with the snapshot
        // that was sent to disk.
        const unchanged = tab.text === sentText;
        return {
          ...tab,
          text: unchanged ? sentText : tab.text,
          dirty: unchanged ? false : true,
          file: {
            ...tab.file,
            text: sentText,
            etag: result.etag,
            mtime: result.mtime,
            size: result.size,
            lineCount: result.lineCount,
          },
        };
      }),
    }));
    get().bumpTree();
    get().bumpGit();
  },

  markEditorDirty(id, dirty, text) {
    set((current) => ({
      editors: current.editors.map((tab) => (tab.id === id ? { ...tab, dirty, text } : tab)),
    }));
  },

  setEditorFullscreen(fullscreen) {
    set({ editorFullscreen: fullscreen });
  },

  setEditorWidth(width) {
    const value = clamp(Math.round(width), 360, 1200);
    set({ editorWidth: value });
    savePrefs({ ...initialPrefs, dockPanel: get().dockPanel, dockWidth: get().dockWidth, editorWidth: value, fontSize: get().fontSize, showHidden: get().showHidden, sidebarOpen: get().sidebarOpen });
  },

  setDockPanel(panel) {
    const next = get().dockPanel === panel ? null : panel;
    set({ dockPanel: next });
    savePrefs({ ...initialPrefs, dockPanel: next, dockWidth: get().dockWidth, editorWidth: get().editorWidth, fontSize: get().fontSize, showHidden: get().showHidden, sidebarOpen: get().sidebarOpen });
  },

  setDockWidth(width) {
    const value = clamp(Math.round(width), 240, 560);
    set({ dockWidth: value });
    savePrefs({ ...initialPrefs, dockPanel: get().dockPanel, dockWidth: value, editorWidth: get().editorWidth, fontSize: get().fontSize, showHidden: get().showHidden, sidebarOpen: get().sidebarOpen });
  },

  setSidebarOpen(open) {
    set({ sidebarOpen: open });
    savePrefs({ ...initialPrefs, dockPanel: get().dockPanel, dockWidth: get().dockWidth, editorWidth: get().editorWidth, fontSize: get().fontSize, showHidden: get().showHidden, sidebarOpen: open });
  },

  setFontSize(size) {
    const value = clamp(Math.round(size), 10, 22);
    set({ fontSize: value });
    savePrefs({ ...initialPrefs, dockPanel: get().dockPanel, dockWidth: get().dockWidth, editorWidth: get().editorWidth, fontSize: value, showHidden: get().showHidden, sidebarOpen: get().sidebarOpen });
  },

  setShowHidden(hidden) {
    set({ showHidden: hidden });
    savePrefs({ ...initialPrefs, dockPanel: get().dockPanel, dockWidth: get().dockWidth, editorWidth: get().editorWidth, fontSize: get().fontSize, showHidden: hidden, sidebarOpen: get().sidebarOpen });
  },

  openDialog(dialog) {
    set({ dialog });
  },

  closeDialog() {
    set({ dialog: null });
  },

  openSettings(section = 'general') {
    set({ settingsOpen: true, settingsSection: section, dialog: null });
    if (section === 'agents') void get().loadAgents(false);
  },

  closeSettings() {
    set({ settingsOpen: false, shortcutRecording: false });
  },

  setSettingsSection(section) {
    set({ settingsSection: section });
    if (section === 'agents' && !get().agents.length) void get().loadAgents(false);
  },

  setShortcutRecording(recording) {
    set({ shortcutRecording: recording });
  },

  async loadAgents(refresh = false) {
    set({ agentsLoading: true });
    try {
      const response = await api<{ agents: DiscoveredAgent[]; settings: AppSettings }>(
        `/api/agents${refresh ? '?refresh=1' : ''}`,
      );
      const languageOverride = get().languageOverride;
      set({
        agents: response.agents,
        serverLanguage: response.settings.language,
        settings: { ...response.settings, language: languageOverride || response.settings.language },
        agentsLoading: false,
      });
    } catch (err) {
      set({ agentsLoading: false });
      get().toast('error', t('读取 Agent 列表失败：{error}', { error: describeError(err) }));
    }
  },

  async saveAgent(definition) {
    const response = await api<{ settings: AppSettings; agents: DiscoveredAgent[] }>('/api/agents', {
      method: 'POST',
      json: definition,
    });
    const languageOverride = get().languageOverride;
    set({
      settings: { ...response.settings, language: languageOverride || response.settings.language },
      serverLanguage: response.settings.language,
      agents: response.agents,
    });
    get().toast('success', t('已保存 Agent「{name}」', { name: definition.name }));
  },

  async deleteAgent(id) {
    const response = await api<{ settings: AppSettings; agents: DiscoveredAgent[] }>(
      `/api/agents/${encodeURIComponent(id)}`,
      { method: 'DELETE' },
    );
    const languageOverride = get().languageOverride;
    set({
      settings: { ...response.settings, language: languageOverride || response.settings.language },
      serverLanguage: response.settings.language,
      agents: response.agents,
    });
    get().toast('info', t('已删除自定义 Agent'));
  },

  async updateSettings(patch) {
    const previous = get().settings;
    const previousOverride = get().languageOverride;
    const previousServerLanguage = get().serverLanguage;
    const next: AppSettings = {
      disabledAgents: patch.disabledAgents ? [...patch.disabledAgents] : [...previous.disabledAgents],
      shortcuts: { ...previous.shortcuts, ...(patch.shortcuts || {}) },
      language: patch.language || previous.language,
      agents: patch.agents !== undefined ? [...patch.agents] : [...previous.agents],
    };
    const override = patch.language ? patch.language : previousOverride;
    set({
      settings: next,
      languageOverride: override,
      agents: withAgentEnabled(get().agents, next.disabledAgents),
    });
    if (patch.language) {
      try {
        localStorage.setItem(LANGUAGE_KEY, patch.language);
      } catch {
        /* ignore */
      }
    }
    try {
      const response = await api<{ settings: AppSettings }>('/api/settings', {
        method: 'PATCH',
        json: {
          disabledAgents: patch.disabledAgents,
          shortcuts: patch.shortcuts,
          language: patch.language,
          agents: patch.agents,
        },
      });
      set({
        settings: { ...response.settings, language: override || response.settings.language },
        serverLanguage: response.settings.language,
      });
      if (patch.agents !== undefined) void get().loadAgents(false);
    } catch (err) {
      set({ settings: previous, languageOverride: previousOverride, serverLanguage: previousServerLanguage });
      get().toast('error', t('保存设置失败：{error}', { error: describeError(err) }));
    }
  },

  clearLanguageOverride() {
    try {
      localStorage.removeItem(LANGUAGE_KEY);
    } catch {
      /* ignore */
    }
    set((s) => ({
      languageOverride: null,
      settings: { ...s.settings, language: s.serverLanguage },
    }));
  },

  setPrefixActive(active) {
    set({ prefixActive: active });
  },

  bumpTree() {
    set((s) => ({ treeVersion: s.treeVersion + 1 }));
  },

  bumpGit() {
    set((s) => ({ gitVersion: s.gitVersion + 1 }));
  },

  toast(kind, text) {
    const id = `t${++toastSeq}`;
    set((s) => ({ toasts: [...s.toasts.slice(-3), { id, kind, text }] }));
    setTimeout(() => get().dismissToast(id), kind === 'error' ? 7000 : 3800);
  },

  dismissToast(id) {
    set((s) => ({ toasts: s.toasts.filter((t) => t.id !== id) }));
  },

  askConfirm(options) {
    return new Promise<boolean>((resolve) => {
      set({ confirm: { ...options, resolve } });
    });
  },

  resolveConfirm(value) {
    const confirm = get().confirm;
    if (confirm) {
      confirm.resolve(value);
      set({ confirm: null });
    }
  },

  patchSession(meta) {
    if (meta.workspaceId !== get().activeWorkspaceId) return;
    set((s) => ({ sessions: upsertSession(s.sessions, meta) }));
  },

  updateWorkspaceCount() {
    const state = get();
    set({
      workspaces: state.workspaces.map((w) =>
        w.id === state.activeWorkspaceId ? { ...w, sessionCount: state.sessions.length } : w,
      ),
    });
  },

  handleFileTreeChange(from, to, absPath) {
    const state = get();
    if (!state.editors.length) return null;
    let changed: 'updated' | 'closed' | null = null;
    const touchedActive = state.editors.find((tab) => tab.id === state.activeEditorId);
    const editors: EditorTab[] = state.editors.flatMap((tab) => {
      if (tab.kind !== 'file') return [tab];
      if (tab.path !== from && !tab.path.startsWith(`${from}/`)) return [tab];
      if (!to) {
        changed = 'closed';
        return [];
      }
      changed = 'updated';
      const suffix = tab.path.slice(from.length);
      const nextPath = to + suffix;
      const sep = absPath && absPath.includes('\\') ? '\\' : '/';
      const nextAbs = absPath ? absPath + suffix.split('/').join(sep) : tab.file?.absPath;
      return [
        {
          ...tab,
          id: `file:${nextPath}`,
          path: nextPath,
          file: tab.file ? { ...tab.file, path: nextPath, absPath: nextAbs || tab.file.absPath } : null,
        },
      ];
    });
    if (!changed) return null;
    let activeEditorId = state.activeEditorId;
    const activeWasTouched =
      touchedActive?.kind === 'file' &&
      (touchedActive.path === from || touchedActive.path.startsWith(`${from}/`));
    if (activeWasTouched) {
      if (!to) {
        const index = state.editors.findIndex((tab) => tab.id === touchedActive.id);
        activeEditorId = editors[Math.min(index, editors.length - 1)]?.id ?? null;
      } else {
        const suffix = touchedActive.path.slice(from.length);
        const nextId = `file:${to}${suffix}`;
        activeEditorId = editors.some((tab) => tab.id === nextId) ? nextId : (editors[0]?.id ?? null);
      }
    }
    set({
      editors,
      activeEditorId,
      editorFullscreen: editors.length ? state.editorFullscreen : false,
    });
    return changed;
  },
}));

function upsertSession(list: SessionMeta[], meta: SessionMeta): SessionMeta[] {
  const idx = list.findIndex((s) => s.id === meta.id);
  if (idx < 0) return [...list, meta];
  const next = list.slice();
  next[idx] = meta;
  return next;
}

function withAgentEnabled(agents: DiscoveredAgent[], disabled: string[]): DiscoveredAgent[] {
  return agents.map((agent) => ({
    ...agent,
    enabled: !disabled.includes(agent.id) && (agent.builtin ? agent.installed : true),
  }));
}

function stripLeafBySession(node: LayoutNode | null, sessionId: string): LayoutNode | null {
  if (!node) return null;
  if (node.type === 'leaf') return node.sessionId === sessionId ? null : node;
  const a = stripLeafBySession(node.a, sessionId);
  const b = stripLeafBySession(node.b, sessionId);
  if (!a && !b) return null;
  if (!a) return b;
  if (!b) return a;
  return { ...node, a, b };
}

function swapSessionIds(node: LayoutNode, a: string, b: string): LayoutNode {
  if (node.type === 'leaf') {
    if (node.sessionId === a) return { ...node, sessionId: b };
    if (node.sessionId === b) return { ...node, sessionId: a };
    return node;
  }
  return { ...node, a: swapSessionIds(node.a, a, b), b: swapSessionIds(node.b, a, b) };
}

let editorRevealSeq = 0;

function fileEditorId(path: string): string {
  return `file:${path}`;
}

function diffEditorId(path: string, staged: boolean): string {
  return `diff:${path}:${staged ? '1' : '0'}`;
}

function makeReveal(reveal: { line?: number; column?: number; length?: number }): EditorReveal {
  return {
    line: Math.max(1, Math.floor(reveal.line ?? 1)),
    column: Math.max(1, Math.floor(reveal.column ?? 1)),
    length: Math.max(0, Math.floor(reveal.length ?? 0)),
    nonce: (editorRevealSeq += 1),
  };
}

export function activeEditor(state: AppState): EditorTab | null {
  return state.editors.find((tab) => tab.id === state.activeEditorId) ?? state.editors[0] ?? null;
}

export function activeWorkspace(state: AppState): Workspace | undefined {
  return state.workspaces.find((w) => w.id === state.activeWorkspaceId);
}

export function activeTab(state: AppState) {
  return state.layout?.tabs.find((t) => t.id === state.layout?.activeTabId) || state.layout?.tabs[0] || null;
}

export function sessionForPane(state: AppState, paneId: string | null): SessionMeta | undefined {
  if (!paneId || !state.layout) return undefined;
  for (const tab of state.layout.tabs) {
    const leaf = tab.root ? findLeaf(tab.root, paneId) : null;
    if (leaf) return state.sessions.find((s) => s.id === leaf.sessionId);
  }
  return undefined;
}
