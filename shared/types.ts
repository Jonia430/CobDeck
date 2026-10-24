/**
 * Shared wire types between the Hive server and the browser client.
 * Keep this file dependency-free so both sides can import it.
 */

export type SessionStatus =
  | 'starting'
  | 'working'
  | 'thinking'
  | 'waiting'
  | 'blocked'
  | 'idle'
  | 'exited'
  | 'error';

export interface ServerInfo {
  name: string;
  version: string;
  hostname: string;
  platform: NodeJS.Platform;
  arch: string;
  node: string;
  cwd: string;
  home: string;
  shell: string;
  git: string | null;
  remote: boolean;
  startedAt: number;
  stateDir: string;
}

export interface Workspace {
  id: string;
  name: string;
  /** Absolute path on the machine running the agent server. */
  root: string;
  createdAt: number;
  sessionCount?: number;
  agentCount?: number;
}

export interface SessionMeta {
  id: string;
  workspaceId: string;
  name: string;
  /** Command injected into the interactive shell, empty for a plain shell. */
  command: string;
  /** Absolute cwd on the server. */
  cwd: string;
  cwdRel: string;
  shell: string;
  createdAt: number;
  status: SessionStatus;
  statusSince: number;
  lastOutputAt: number;
  lastInputAt: number;
  bytesOut: number;
  title: string | null;
  currentTask: string | null;
  exitCode: number | null;
  pid: number | null;
  cols: number;
  rows: number;
  activity: number[];
  /** Agent recognized from a command typed in this terminal. */
  agent: AgentRef | null;
  agentSince: number | null;
  /** Set when the process is gone but the record is kept for restart. */
  endedAt: number | null;
  /**
   * Set when the screen was restored from a persisted snapshot after a server
   * restart. `null`/absent means the terminal is live or was never recovered.
   */
  recovery?: 'snapshot' | null;
  /** Timestamp of the snapshot file used for recovery. */
  recoveredAt?: number | null;
}

export interface AgentRef {
  id: string;
  name: string;
  command: string;
  color: string;
}

/**
 * A user-defined agent, persisted in settings. Built-in catalog entries use the
 * same shape when they are overridden (same `id`, only display fields change).
 *
 * `env` values are server-side only; GET /api/settings replaces them with
 * `envKeys` so the browser never echoes a secret back into the page.
 */
export interface AgentDefinition {
  id: string;
  name: string;
  /** Executable name or path on the agent server. */
  bin: string;
  aliases: string[];
  /** Extra argv appended after `bin` (or after the launch template). */
  args?: string[];
  /** Optional launch template, e.g. `npx -y @scope/agent`; tokenized as argv, never run through a shell. */
  launch?: string;
  env?: Record<string, string>;
  /** Read-only view returned by the server: environment variable names only. */
  envKeys?: string[];
  description?: string;
  color?: string;
  /** Emoji or short letter shown in the sidebar/settings. */
  icon?: string;
  enabled?: boolean;
  workspaceId?: string;
}

export type AgentHealth = 'ok' | 'missing' | 'probe-failed';

export interface DiscoveredAgent {
  id: string;
  name: string;
  command: string;
  aliases: string[];
  description: string;
  color: string;
  icon?: string;
  builtin: boolean;
  installed: boolean;
  enabled: boolean;
  path: string | null;
  version: string | null;
  args: string[];
  launch?: string;
  envKeys: string[];
  source: 'builtin' | 'user';
  overridden: boolean;
  health: AgentHealth;
  probeError?: string | null;
}

export interface AppSettings {
  disabledAgents: string[];
  shortcuts: Record<string, string>;
  language: string;
  agents: AgentDefinition[];
}

export type LayoutNode =
  | { type: 'leaf'; id: string; sessionId: string; title?: string }
  | {
      type: 'split';
      id: string;
      dir: 'row' | 'col';
      ratio: number;
      a: LayoutNode;
      b: LayoutNode;
    };

export interface LayoutTab {
  id: string;
  title: string;
  root: LayoutNode | null;
}

export interface WorkspaceLayout {
  workspaceId: string;
  tabs: LayoutTab[];
  activeTabId: string | null;
}

export type GitChangeKind =
  | 'modified'
  | 'added'
  | 'deleted'
  | 'renamed'
  | 'copied'
  | 'untracked'
  | 'conflicted'
  | 'ignored';

export interface GitFile {
  path: string;
  absPath: string;
  origPath?: string;
  index: string;
  worktree: string;
  staged: boolean;
  unstaged: boolean;
  kind: GitChangeKind;
  label: string;
}

export interface GitStatus {
  isRepo: boolean;
  root: string | null;
  branch: string | null;
  ahead: number;
  behind: number;
  files: GitFile[];
  error?: string;
}

export interface GitDiff {
  path: string;
  staged: boolean;
  diff: string;
  binary: boolean;
  truncated: boolean;
}

/** Branch overview for the Git workflow panel. */
export interface GitBranches {
  current: string | null;
  locals: string[];
  ahead: number;
  behind: number;
  detached: boolean;
  /** Upstream ref such as `origin/main`, null when the branch has none. */
  upstream: string | null;
  /** First configured remote name, null when the repo has no remote. */
  remote: string | null;
}

export interface GitCommit {
  hash: string;
  shortHash: string;
  author: string;
  /** ISO-8601 author date. */
  date: string;
  subject: string;
}

/**
 * One zero-context hunk. `patch` is generated on the server and is the exact
 * payload `git apply --cached --unidiff-zero` receives, so clients never get to
 * invent patch content.
 */
export interface GitHunk {
  index: number;
  header: string;
  patch: string;
  oldStart: number;
  oldLines: number;
  newStart: number;
  newLines: number;
}

export interface GitHunks {
  path: string;
  staged: boolean;
  hunks: GitHunk[];
  binary: boolean;
  truncated: boolean;
}

/** A single commit plus its patch, used by the history view. */
export interface GitCommitDiff {
  hash: string;
  shortHash: string;
  author: string;
  date: string;
  subject: string;
  diff: string;
  binary: boolean;
  truncated: boolean;
}

export interface FsEntry {
  name: string;
  /** Path relative to the workspace root, POSIX separators. */
  path: string;
  /** Absolute path on the agent host. */
  absPath: string;
  /** Path quoted for insertion into the session shell (server-computed). */
  shellPath: string;
  type: 'file' | 'dir' | 'symlink';
  size: number | null;
  mtime: number | null;
  git: string | null;
  hasChildren: boolean;
}

export interface FsList {
  path: string;
  absPath: string;
  entries: FsEntry[];
  truncated: boolean;
  ignored: boolean;
}

export interface FileContent {
  path: string;
  absPath: string;
  text: string;
  etag: string;
  mtime: number;
  size: number;
  language: string;
  binary: boolean;
  image: boolean;
  truncated: boolean;
  lineCount: number;
}

export interface FindResult {
  path: string;
  absPath: string;
  shellPath: string;
  name: string;
  dir: string;
  type: 'file' | 'dir';
}

/* --------------------------------- search -------------------------------- */

export interface SearchHit {
  /** Workspace-relative path, POSIX separators. */
  path: string;
  /** 1-based line number. */
  line: number;
  /** 1-based column of the match. */
  column: number;
  /** Trimmed window of the matched line containing the match. */
  preview: string;
  /** Match offset inside `preview`, for client-side highlighting. */
  matchStart: number;
  matchLength: number;
}

export interface SearchResponse {
  query: string;
  hits: SearchHit[];
  /** Hit limit reached (more matches may exist). */
  truncated: boolean;
  /** Time budget or file cap reached. */
  timedOut: boolean;
  filesScanned: number;
  filesSkipped: number;
  limit: number;
  elapsedMs: number;
  regex: boolean;
  caseSensitive: boolean;
}

/* ------------------------------- WebSocket ------------------------------- */

export type TermClientMessage =
  | { t: 'attach'; cols: number; rows: number }
  | { t: 'input'; data: string }
  | { t: 'resize'; cols: number; rows: number }
  | { t: 'ping' };

export type TermServerMessage =
  | { t: 'snapshot'; data: string; cols: number; rows: number; meta: SessionMeta }
  | { t: 'data'; data: string }
  | { t: 'reset' }
  | { t: 'status'; meta: SessionMeta }
  | { t: 'exit'; code: number | null; signal?: string | null; meta: SessionMeta }
  | { t: 'error'; message: string; code?: string; params?: Record<string, string | number> };

export type EventMessage =
  | { t: 'session:created'; session: SessionMeta }
  | { t: 'session:update'; session: SessionMeta }
  | { t: 'session:removed'; sessionId: string; workspaceId: string }
  | { t: 'workspace:created'; workspace: Workspace }
  | { t: 'workspace:removed'; workspaceId: string }
  | { t: 'layout:update'; layout: WorkspaceLayout }
  | { t: 'settings:update'; settings: AppSettings }
  | { t: 'hello'; serverTime: number };

export interface ApiErrorBody {
  error: string;
  code?: string;
  [key: string]: unknown;
}
