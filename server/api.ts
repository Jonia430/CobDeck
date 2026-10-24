import fs from 'node:fs';
import fsp from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import type { IncomingMessage, ServerResponse } from 'node:http';
import type { AppSettings, WorkspaceLayout } from '../shared/types.ts';
import { normalizeAgentDefinition } from '../shared/agents.ts';
import { AGENT_CATALOG, discoverAgents } from './agents.ts';
import { SlidingWindowLimiter, audit, clientIp, type AuditResult } from './auth.ts';
import { config } from './config.ts';
import type { EventHub } from './events.ts';
import {
  deleteEntry,
  findFiles,
  invalidateFileList,
  listDirectory,
  makeDirectory,
  maxUploadBytes,
  readFileContent,
  renameEntry,
  resolveDownloadTarget,
  touchFile,
  uploadFile,
  writeFileContent,
} from './files.ts';
import {
  gitBranches,
  gitCommit,
  gitDiff,
  gitDiscard,
  gitFetch,
  gitHunks,
  gitLog,
  gitPull,
  gitPush,
  gitShow,
  gitStage,
  gitStageHunk,
  gitStatus,
  gitSwitch,
  gitUnstage,
  gitUnstageHunk,
} from './git.ts';
import { searchWorkspace } from './search.ts';
import type { SessionManager } from './sessions.ts';
import type { Store } from './state.ts';
import { negotiateLanguage } from './i18n.ts';
import {
  HttpError,
  execCollect,
  findGit,
  isImageFile,
  json,
  mimeFor,
  readJson,
  resolveInWorkspace,
  sendError,
  timingSafeEqual,
} from './util.ts';

export interface ApiContext {
  store: Store;
  sessions: SessionManager;
  hub: EventHub;
  startedAt: number;
  /** Set by index.ts after the WS server exists; closes live sockets on rotation. */
  closeSockets?: () => void;
}

const authLimiter = new SlidingWindowLimiter(30, 60_000);
const writeLimiter = new SlidingWindowLimiter(120, 60_000);

function getHeader(req: IncomingMessage, name: string): string {
  const value = req.headers[name.toLowerCase()];
  return Array.isArray(value) ? value[0] || '' : value || '';
}

function extractToken(req: IncomingMessage): string {
  const auth = getHeader(req, 'authorization');
  if (auth.toLowerCase().startsWith('bearer ')) return auth.slice(7).trim();
  return getHeader(req, 'x-hive-token').trim();
}

function isAuthed(req: IncomingMessage, store: Store): boolean {
  const token = extractToken(req);
  return token.length > 0 && timingSafeEqual(token, store.getToken());
}

function isLoopback(req: IncomingMessage): boolean {
  const addr = req.socket.remoteAddress || '';
  return addr === '127.0.0.1' || addr === '::1' || addr === '::ffff:127.0.0.1';
}

function requestIp(req: IncomingMessage): string {
  return clientIp(req, config.trustProxy);
}

/** Audit helper: IP/event/result only; the current token is passed as a secret to scrub. */
function auditApi(
  req: IncomingMessage,
  ctx: ApiContext,
  pathname: string,
  event: string,
  result: AuditResult,
  detail?: string,
): void {
  audit(
    {
      event,
      result,
      ip: requestIp(req),
      method: (req.method || 'GET').toUpperCase(),
      path: pathname,
      detail,
    },
    [ctx.store.getToken()],
  );
}

export function serverInfo(req: IncomingMessage, ctx: ApiContext) {
  return {
    name: config.name,
    version: config.version,
    hostname: os.hostname(),
    platform: process.platform,
    arch: process.arch,
    node: process.version,
    cwd: process.cwd(),
    home: os.homedir(),
    shell: config.shell,
    git: findGit(),
    remote: !isLoopback(req),
    startedAt: ctx.startedAt,
    stateDir: config.stateDir,
  };
}

export async function handleApi(req: IncomingMessage, res: ServerResponse, url: URL, ctx: ApiContext): Promise<boolean> {
  const { pathname } = url;
  if (!pathname.startsWith('/api/')) return false;
  const method = (req.method || 'GET').toUpperCase();
  const language = negotiateLanguage(getHeader(req, 'x-hive-language'), getHeader(req, 'accept-language'));

  try {
    if (pathname === '/api/health') {
      json(res, 200, { ok: true, name: config.name, version: config.version });
      return true;
    }

    if (pathname === '/api/auth' && method === 'POST') {
      const ip = requestIp(req);
      if (!authLimiter.allow(ip)) {
        auditApi(req, ctx, pathname, 'auth.failed', 'denied', 'rate limited');
        throw new HttpError(429, '尝试次数过多，请稍后再试', 'RATE_LIMIT');
      }
      const body = await readJson<{ token?: string }>(req, 64 * 1024);
      const token = typeof body.token === 'string' ? body.token.trim() : '';
      if (!token || !timingSafeEqual(token, ctx.store.getToken())) {
        auditApi(req, ctx, pathname, 'auth.failed', 'denied', 'invalid token');
        throw new HttpError(401, 'Token 不正确', 'UNAUTHORIZED');
      }
      auditApi(req, ctx, pathname, 'auth.success', 'ok');
      json(res, 200, { ok: true, info: serverInfo(req, ctx) });
      return true;
    }

    if (!isAuthed(req, ctx.store)) {
      auditApi(req, ctx, pathname, 'auth.failed', 'denied', 'missing or invalid token');
      throw new HttpError(401, '未授权', 'UNAUTHORIZED');
    }

    // Health checks and reads are unlimited; mutations share a per-IP budget.
    if (method !== 'GET' && method !== 'HEAD' && method !== 'OPTIONS' && !writeLimiter.allow(requestIp(req))) {
      auditApi(req, ctx, pathname, 'api.write_rate_limited', 'denied', 'rate limited');
      throw new HttpError(429, '请求过于频繁，请稍后再试', 'RATE_LIMIT');
    }

    if (pathname === '/api/auth/rotate' && method === 'POST') {
      try {
        const token = await ctx.store.rotateToken();
        ctx.closeSockets?.();
        auditApi(req, ctx, pathname, 'auth.rotate', 'ok');
        json(res, 200, { ok: true, token });
        return true;
      } catch (err) {
        auditApi(req, ctx, pathname, 'auth.rotate', 'error', err instanceof Error ? err.message : 'rotate failed');
        throw err;
      }
    }

    if (pathname === '/api/info' && method === 'GET') {
      json(res, 200, serverInfo(req, ctx));
      return true;
    }

    if (pathname === '/api/settings' && method === 'GET') {
      json(res, 200, { settings: ctx.store.getSettings() });
      return true;
    }

    if (pathname === '/api/settings' && method === 'PATCH') {
      const body = await readJson<{
        disabledAgents?: unknown;
        shortcuts?: unknown;
        language?: unknown;
        agents?: unknown;
      }>(req, 256 * 1024);
      const agentDefinitions =
        body.agents === undefined ? undefined : requireAgentList(body.agents);
      const known = new Set(AGENT_CATALOG.map((agent) => agent.id));
      for (const definition of ctx.store.getAgentDefinitions()) known.add(definition.id);
      for (const definition of agentDefinitions ?? []) known.add(definition.id);
      const disabledAgents = Array.isArray(body.disabledAgents)
        ? body.disabledAgents.filter((id): id is string => typeof id === 'string' && known.has(id))
        : undefined;
      const settings = ctx.store.updateSettings({
        disabledAgents,
        shortcuts: body.shortcuts,
        language: body.language,
        agents: agentDefinitions,
      });
      ctx.hub.broadcast({ t: 'settings:update', settings });
      auditApi(req, ctx, pathname, 'settings.update', 'ok');
      json(res, 200, { settings });
      return true;
    }

    if (pathname === '/api/agents' && method === 'GET') {
      const agents = await discoverAgents(ctx.store, url.searchParams.get('refresh') === '1');
      json(res, 200, { agents, settings: ctx.store.getSettings() });
      return true;
    }

    if (pathname === '/api/agents' && method === 'POST') {
      const body = await readJson<unknown>(req, 256 * 1024);
      const result = normalizeAgentDefinition(body);
      if (!result.ok) throw badAgent(result.field);
      const definition = result.value;
      const next = ctx.store.getAgentDefinitions().filter((agent) => agent.id !== definition.id);
      next.push(definition);
      const settings = ctx.store.updateSettings({ agents: next });
      ctx.hub.broadcast({ t: 'settings:update', settings });
      const agents = await discoverAgents(ctx.store, true);
      json(res, 200, { settings, agents });
      return true;
    }

    const agentDelete = pathname.match(/^\/api\/agents\/([^/]+)$/);
    if (agentDelete && method === 'DELETE') {
      const id = decodeURIComponent(agentDelete[1]);
      const definitions = ctx.store.getAgentDefinitions();
      if (!definitions.some((agent) => agent.id === id)) {
        throw new HttpError(404, 'Agent 不存在', 'NOT_FOUND');
      }
      const settings = ctx.store.updateSettings({
        agents: definitions.filter((agent) => agent.id !== id),
        disabledAgents: ctx.store.getSettings().disabledAgents.filter((value) => value !== id),
      });
      ctx.hub.broadcast({ t: 'settings:update', settings });
      const agents = await discoverAgents(ctx.store, true);
      json(res, 200, { settings, agents });
      return true;
    }

    if (pathname === '/api/workspaces') {
      if (method === 'GET') {
        json(
          res,
          200,
          ctx.store.listWorkspaces().map((w) => {
            const sessions = ctx.sessions.list(w.id);
            return {
              ...w,
              sessionCount: sessions.length,
              agentCount: sessions.filter((session) => !!session.agent).length,
            };
          }),
        );
        return true;
      }
      if (method === 'POST') {
        const body = await readJson<{ path?: string; name?: string }>(req);
        if (typeof body.path !== 'string' || !body.path.trim()) throw new HttpError(400, '请输入目录路径', 'BAD_PATH');
        let workspace;
        try {
          workspace = await ctx.store.addWorkspace(body.path, typeof body.name === 'string' ? body.name : undefined);
        } catch (err) {
          throw new HttpError(400, err instanceof Error ? err.message : '无法添加工作区', 'BAD_PATH');
        }
        ctx.hub.broadcast({ t: 'workspace:created', workspace });
        auditApi(req, ctx, pathname, 'workspace.add', 'ok', workspace.name);
        json(res, 201, workspace);
        return true;
      }
    }

    const wsDelete = pathname.match(/^\/api\/workspaces\/([^/]+)$/);
    if (wsDelete && method === 'DELETE') {
      const id = decodeURIComponent(wsDelete[1]);
      const workspace = ctx.store.getWorkspace(id);
      if (!workspace) throw new HttpError(404, '工作区不存在', 'NOT_FOUND');
      for (const session of ctx.sessions.list(id)) {
        try {
          await ctx.sessions.remove(session.id);
        } catch {
          /* ignore */
        }
      }
      ctx.store.removeWorkspace(id);
      invalidateFileList(workspace.root);
      ctx.hub.broadcast({ t: 'workspace:removed', workspaceId: id });
      auditApi(req, ctx, pathname, 'workspace.remove', 'ok', workspace.name);
      json(res, 200, { ok: true });
      return true;
    }

    if (pathname === '/api/sessions') {
      if (method === 'GET') {
        const workspaceId = url.searchParams.get('workspace') || undefined;
        json(res, 200, ctx.sessions.list(workspaceId));
        return true;
      }
      if (method === 'POST') {
        const body = await readJson<{
          workspaceId?: string;
          name?: string;
          command?: string;
          cwdRel?: string;
          cols?: number;
          rows?: number;
          agentId?: string;
        }>(req);
        if (typeof body.workspaceId !== 'string') throw new HttpError(400, '缺少工作区', 'BAD_BODY');
        const meta = await ctx.sessions.create({
          workspaceId: body.workspaceId,
          name: typeof body.name === 'string' ? body.name : undefined,
          command: typeof body.command === 'string' ? body.command : '',
          cwdRel: typeof body.cwdRel === 'string' ? body.cwdRel : '',
          cols: typeof body.cols === 'number' ? body.cols : undefined,
          rows: typeof body.rows === 'number' ? body.rows : undefined,
          agentId: typeof body.agentId === 'string' ? body.agentId : undefined,
        });
        json(res, 201, meta);
        return true;
      }
    }

    const sessionMatch = pathname.match(/^\/api\/sessions\/([^/]+)(?:\/(restart|kill|input|clear-agent|snapshot))?$/);
    if (sessionMatch) {
      const id = decodeURIComponent(sessionMatch[1]);
      const action = sessionMatch[2];
      if (!action && method === 'GET') {
        const session = ctx.sessions.get(id);
        if (!session) throw new HttpError(404, '会话不存在', 'NOT_FOUND');
        json(res, 200, session.meta());
        return true;
      }
      if (!action && method === 'PATCH') {
        const body = await readJson<{ name?: string }>(req);
        if (typeof body.name !== 'string') throw new HttpError(400, '缺少名称', 'BAD_BODY');
        json(res, 200, ctx.sessions.rename(id, body.name));
        return true;
      }
      if (!action && method === 'DELETE') {
        const { workspaceId } = await ctx.sessions.remove(id);
        const layout = ctx.store.getLayout(workspaceId);
        ctx.hub.broadcast({ t: 'layout:update', layout });
        auditApi(req, ctx, pathname, 'session.remove', 'ok', id);
        json(res, 200, { ok: true });
        return true;
      }
      if (action === 'snapshot' && method === 'GET') {
        const session = ctx.sessions.get(id);
        if (!session) throw new HttpError(404, '会话不存在', 'NOT_FOUND');
        const snapshot = await session.snapshot(session.cols, session.rows);
        json(res, 200, { ...snapshot, meta: session.meta() });
        return true;
      }
      if (action === 'restart' && method === 'POST') {
        const target = ctx.sessions.get(id);
        if (!target) throw new HttpError(404, '会话不存在', 'NOT_FOUND');
        const meta = await ctx.sessions.restart(id);
        const layout = ctx.store.getLayout(meta.workspaceId);
        ctx.hub.broadcast({ t: 'layout:update', layout });
        json(res, 200, meta);
        return true;
      }
      if (action === 'kill' && method === 'POST') {
        auditApi(req, ctx, pathname, 'session.kill', 'ok', id);
        json(res, 200, ctx.sessions.kill(id));
        return true;
      }
      if (action === 'input' && method === 'POST') {
        const body = await readJson<{ data?: string }>(req, 512 * 1024);
        const session = ctx.sessions.get(id);
        if (!session) throw new HttpError(404, '会话不存在', 'NOT_FOUND');
        const ok = session.writeInput(String(body.data ?? ''));
        if (!ok) throw new HttpError(409, '会话已退出', 'SESSION_EXITED');
        json(res, 200, { ok: true });
        return true;
      }
      if (action === 'clear-agent' && method === 'POST') {
        json(res, 200, ctx.sessions.clearAgent(id));
        return true;
      }
    }

    if (pathname === '/api/layout') {
      if (method === 'GET') {
        const workspaceId = url.searchParams.get('workspace') || '';
        if (!workspaceId) throw new HttpError(400, '缺少工作区', 'BAD_WORKSPACE');
        if (!ctx.store.getWorkspace(workspaceId)) throw new HttpError(404, '工作区不存在', 'NOT_FOUND');
        json(res, 200, ctx.store.getLayout(workspaceId));
        return true;
      }
      if (method === 'PUT') {
        const body = await readJson<WorkspaceLayout>(req);
        const layout = validateLayout(body, ctx, ctx.sessions);
        ctx.store.setLayout(layout);
        ctx.hub.broadcast({ t: 'layout:update', layout });
        json(res, 200, layout);
        return true;
      }
    }

    if (pathname === '/api/fs/list' && method === 'GET') {
      const workspace = requireWorkspace(ctx, url.searchParams.get('workspace'));
      const list = await listDirectory(workspace.root, url.searchParams.get('path') || '', url.searchParams.get('hidden') === '1');
      json(res, 200, list);
      return true;
    }

    if (pathname === '/api/fs/read' && method === 'GET') {
      const workspace = requireWorkspace(ctx, url.searchParams.get('workspace'));
      const file = await readFileContent(workspace.root, url.searchParams.get('path') || '');
      json(res, 200, file);
      return true;
    }

    if (pathname === '/api/fs/raw' && method === 'GET') {
      const workspace = requireWorkspace(ctx, url.searchParams.get('workspace'));
      const rel = url.searchParams.get('path') || '';
      const resolved = await resolveInWorkspace(workspace.root, rel, { mustExist: true });
      const stat = await fsp.stat(resolved.abs);
      if (!stat.isFile()) throw new HttpError(400, '不是文件', 'NOT_FILE');
      if (stat.size > 30 * 1024 * 1024) throw new HttpError(413, '文件过大', 'TOO_LARGE', {}, { limit: '30 MB' });
      res.writeHead(200, {
        'content-type': isImageFile(resolved.abs) ? mimeFor(resolved.abs) : 'application/octet-stream',
        'content-length': String(stat.size),
        'cache-control': 'no-store',
        'content-disposition': 'inline',
      });
      fs.createReadStream(resolved.abs).pipe(res);
      return true;
    }

    if (pathname === '/api/fs/write' && method === 'PUT') {
      const body = await readJson<{ workspace?: string; path?: string; text?: string; etag?: string; force?: boolean }>(
        req,
        MAX_WRITE_BODY,
      );
      const workspace = requireWorkspace(ctx, body.workspace || null);
      if (typeof body.path !== 'string') throw new HttpError(400, '缺少路径', 'BAD_PATH');
      const result = await writeFileContent(
        workspace.root,
        body.path,
        typeof body.text === 'string' ? body.text : '',
        body.etag,
        body.force === true,
      );
      invalidateFileList(workspace.root);
      json(res, 200, { ok: true, ...result });
      return true;
    }

    if (pathname === '/api/fs/mkdir' && method === 'POST') {
      const body = await readJson<{ workspace?: string; path?: string }>(req, 64 * 1024);
      const workspace = requireWorkspace(ctx, body.workspace || null);
      if (typeof body.path !== 'string') throw new HttpError(400, '缺少路径', 'BAD_PATH');
      json(res, 200, { ok: true, ...(await makeDirectory(workspace.root, body.path)) });
      return true;
    }

    if (pathname === '/api/fs/touch' && method === 'POST') {
      const body = await readJson<{ workspace?: string; path?: string }>(req, 64 * 1024);
      const workspace = requireWorkspace(ctx, body.workspace || null);
      if (typeof body.path !== 'string') throw new HttpError(400, '缺少路径', 'BAD_PATH');
      json(res, 200, { ok: true, ...(await touchFile(workspace.root, body.path)) });
      return true;
    }

    if (pathname === '/api/fs/rename' && method === 'POST') {
      const body = await readJson<{ workspace?: string; from?: string; to?: string }>(req, 64 * 1024);
      const workspace = requireWorkspace(ctx, body.workspace || null);
      if (typeof body.from !== 'string' || typeof body.to !== 'string') {
        throw new HttpError(400, '缺少路径', 'BAD_PATH');
      }
      json(res, 200, { ok: true, ...(await renameEntry(workspace.root, body.from, body.to)) });
      return true;
    }

    if (pathname === '/api/fs' && method === 'DELETE') {
      const body = await readJson<{ workspace?: string; path?: string; recursive?: boolean }>(req, 64 * 1024);
      const workspace = requireWorkspace(ctx, body.workspace || null);
      if (typeof body.path !== 'string') throw new HttpError(400, '缺少路径', 'BAD_PATH');
      json(res, 200, { ok: true, ...(await deleteEntry(workspace.root, body.path, body.recursive === true)) });
      return true;
    }

    if (pathname === '/api/fs/upload' && method === 'POST') {
      const workspace = requireWorkspace(ctx, url.searchParams.get('workspace'));
      const dir = url.searchParams.get('path') || '';
      const declaredRaw = getHeader(req, 'content-length');
      const declared = declaredRaw ? Number(declaredRaw) : NaN;
      const limit = maxUploadBytes();
      if (Number.isFinite(declared) && declared > limit) {
        res.setHeader('connection', 'close');
        throw new HttpError(413, '文件超过上传大小限制', 'TOO_LARGE', { maxBytes: limit });
      }
      const result = await uploadFile(workspace.root, dir, url.searchParams.get('name') || '', req, {
        maxBytes: limit,
        overwrite: url.searchParams.get('overwrite') === '1',
      });
      json(res, 200, { ok: true, ...result });
      return true;
    }

    if (pathname === '/api/fs/download' && method === 'GET') {
      const workspace = requireWorkspace(ctx, url.searchParams.get('workspace'));
      const target = await resolveDownloadTarget(workspace.root, url.searchParams.get('path') || '');
      res.writeHead(200, {
        'content-type': target.mime,
        'content-length': String(target.size),
        'last-modified': new Date(target.mtime).toUTCString(),
        'cache-control': 'no-store',
        'x-content-type-options': 'nosniff',
        'content-disposition': contentDisposition(target.name),
      });
      const stream = fs.createReadStream(target.abs);
      stream.on('error', () => res.destroy());
      res.on('close', () => stream.destroy());
      stream.pipe(res);
      return true;
    }

    if (pathname === '/api/fs/find' && method === 'GET') {
      const workspace = requireWorkspace(ctx, url.searchParams.get('workspace'));
      const q = url.searchParams.get('q') || '';
      const limit = Math.max(1, Math.min(100, Number(url.searchParams.get('limit') || 50)));
      json(res, 200, await findFiles(workspace.root, q, limit));
      return true;
    }

    if (pathname === '/api/fs/search' && method === 'GET') {
      const workspace = requireWorkspace(ctx, url.searchParams.get('workspace'));
      let aborted = false;
      const onClose = () => {
        // The client aborted the fetch; stop scanning instead of finishing the
        // whole tree just to discard the response.
        if (!res.writableEnded) aborted = true;
      };
      res.on('close', onClose);
      try {
        const limitParam = url.searchParams.get('limit');
        const timeoutParam = url.searchParams.get('timeout');
        const numberParam = (raw: string | null): number | undefined => {
          if (raw === null || raw.trim() === '') return undefined;
          const value = Number(raw);
          return Number.isFinite(value) ? value : undefined;
        };
        const response = await searchWorkspace(workspace.root, {
          query: url.searchParams.get('q') || '',
          caseSensitive: url.searchParams.get('case') === '1',
          regex: url.searchParams.get('regex') === '1',
          includeHidden: url.searchParams.get('hidden') === '1',
          limit: numberParam(limitParam),
          timeoutMs: numberParam(timeoutParam),
          shouldStop: () => aborted,
        });
        json(res, 200, response);
      } finally {
        res.off('close', onClose);
      }
      return true;
    }

    if (pathname === '/api/git/status' && method === 'GET') {
      const workspace = requireWorkspace(ctx, url.searchParams.get('workspace'));
      const fresh = url.searchParams.get('fresh') === '1';
      json(res, 200, await gitStatus(workspace.root, fresh));
      return true;
    }

    if (pathname === '/api/git/diff' && method === 'GET') {
      const workspace = requireWorkspace(ctx, url.searchParams.get('workspace'));
      const rel = url.searchParams.get('path') || '';
      const staged = url.searchParams.get('staged') === '1';
      json(res, 200, await gitDiff(workspace.root, rel, staged));
      return true;
    }

    if (pathname === '/api/git/branches' && method === 'GET') {
      const workspace = requireWorkspace(ctx, url.searchParams.get('workspace'));
      json(res, 200, await gitBranches(workspace.root));
      return true;
    }

    if (pathname === '/api/git/log' && method === 'GET') {
      const workspace = requireWorkspace(ctx, url.searchParams.get('workspace'));
      const limit = Number(url.searchParams.get('limit') || 20);
      json(res, 200, await gitLog(workspace.root, limit));
      return true;
    }

    if (pathname === '/api/git/show' && method === 'GET') {
      const workspace = requireWorkspace(ctx, url.searchParams.get('workspace'));
      json(res, 200, await gitShow(workspace.root, url.searchParams.get('rev')));
      return true;
    }

    if (pathname === '/api/git/hunks' && method === 'GET') {
      const workspace = requireWorkspace(ctx, url.searchParams.get('workspace'));
      const rel = url.searchParams.get('path') || '';
      const staged = url.searchParams.get('staged') === '1';
      json(res, 200, await gitHunks(workspace.root, rel, staged));
      return true;
    }

    if (pathname.startsWith('/api/git/') && method === 'POST') {
      const body = await readJson<{
        workspace?: string;
        paths?: unknown;
        message?: string;
        branch?: unknown;
        path?: unknown;
        index?: unknown;
        patch?: unknown;
      }>(req);
      const workspace = requireWorkspace(ctx, body.workspace || null);
      if (pathname === '/api/git/stage') {
        await gitStage(workspace.root, body.paths);
      } else if (pathname === '/api/git/unstage') {
        await gitUnstage(workspace.root, body.paths);
      } else if (pathname === '/api/git/commit') {
        const output = await gitCommit(workspace.root, body.message);
        json(res, 200, { ok: true, output, status: await gitStatus(workspace.root, true) });
        return true;
      } else if (pathname === '/api/git/discard') {
        await gitDiscard(workspace.root, body.paths);
      } else if (pathname === '/api/git/switch') {
        const status = await gitSwitch(workspace.root, body.branch);
        json(res, 200, { ok: true, status });
        return true;
      } else if (pathname === '/api/git/stage-hunk') {
        await gitStageHunk(workspace.root, body.path, { index: body.index, patch: body.patch });
      } else if (pathname === '/api/git/unstage-hunk') {
        await gitUnstageHunk(workspace.root, body.path, { index: body.index, patch: body.patch });
      } else if (pathname === '/api/git/fetch') {
        const output = await gitFetch(workspace.root);
        json(res, 200, { ok: true, output, status: await gitStatus(workspace.root, true) });
        return true;
      } else if (pathname === '/api/git/pull') {
        const output = await gitPull(workspace.root);
        json(res, 200, { ok: true, output, status: await gitStatus(workspace.root, true) });
        return true;
      } else if (pathname === '/api/git/push') {
        const output = await gitPush(workspace.root);
        json(res, 200, { ok: true, output, status: await gitStatus(workspace.root, true) });
        return true;
      } else {
        return false;
      }
      json(res, 200, { ok: true, status: await gitStatus(workspace.root, true) });
      return true;
    }

    return false;
  } catch (err) {
    sendError(res, err, language);
    return true;
  }
}

const MAX_WRITE_BODY = 12 * 1024 * 1024;

function badAgent(field: string): HttpError {
  return new HttpError(400, `Agent 定义有误: ${field}`, 'BAD_AGENT', {}, { field });
}

function requireAgentList(value: unknown) {
  if (!Array.isArray(value)) throw badAgent('agents');
  return value.map((item) => {
    const result = normalizeAgentDefinition(item);
    if (!result.ok) throw badAgent(result.field);
    return result.value;
  });
}

function contentDisposition(filename: string): string {
  const ascii = filename
    .replace(/[\r\n]/g, '_')
    .replace(/[^\x20-\x7e]/g, '_')
    .replace(/["\\]/g, '_');
  return `attachment; filename="${ascii}"; filename*=UTF-8''${encodeURIComponent(filename)}`;
}

function requireWorkspace(ctx: ApiContext, id: string | null) {
  if (!id) throw new HttpError(400, '缺少工作区', 'BAD_WORKSPACE');
  const workspace = ctx.store.getWorkspace(id);
  if (!workspace) throw new HttpError(404, '工作区不存在', 'NOT_FOUND');
  return workspace;
}

function validateLayout(body: WorkspaceLayout, ctx: ApiContext, sessions: SessionManager): WorkspaceLayout {
  if (!body || typeof body !== 'object') throw new HttpError(400, '布局格式错误', 'BAD_LAYOUT');
  if (typeof body.workspaceId !== 'string') throw new HttpError(400, '缺少工作区', 'BAD_LAYOUT');
  const workspace = ctx.store.getWorkspace(body.workspaceId);
  if (!workspace) throw new HttpError(404, '工作区不存在', 'NOT_FOUND');
  if (!Array.isArray(body.tabs) || body.tabs.length > 20) throw new HttpError(400, '标签页过多', 'BAD_LAYOUT');
  const tabIds = new Set<string>();
  const sessionIds = new Set(sessions.list(workspace.id).map((s) => s.id));
  let nodeCount = 0;

  const walk = (node: unknown, depth: number): WorkspaceLayout['tabs'][number]['root'] => {
    if (node === null) return null;
    if (!node || typeof node !== 'object') throw new HttpError(400, '布局节点错误', 'BAD_LAYOUT');
    nodeCount += 1;
    if (nodeCount > 200) throw new HttpError(400, '布局节点过多', 'BAD_LAYOUT');
    const n = node as {
      type?: string;
      id?: string;
      sessionId?: string;
      title?: string;
      dir?: string;
      ratio?: number;
      a?: unknown;
      b?: unknown;
    };
    if (typeof n.id !== 'string') throw new HttpError(400, '布局缺少 id', 'BAD_LAYOUT');
    if (n.type === 'leaf') {
      if (typeof n.sessionId !== 'string' || !sessionIds.has(n.sessionId)) {
        throw new HttpError(400, '布局引用了不存在的会话', 'BAD_LAYOUT');
      }
      const title = typeof n.title === 'string' ? n.title.trim().slice(0, 80) : '';
      return { type: 'leaf', id: n.id, sessionId: n.sessionId, ...(title ? { title } : {}) };
    }
    if (n.type === 'split') {
      if (depth > 16) throw new HttpError(400, '布局嵌套过深', 'BAD_LAYOUT');
      if (n.dir !== 'row' && n.dir !== 'col') throw new HttpError(400, '分屏方向错误', 'BAD_LAYOUT');
      const ratio = typeof n.ratio === 'number' && Number.isFinite(n.ratio) ? Math.min(0.85, Math.max(0.15, n.ratio)) : 0.5;
      const a = walk(n.a, depth + 1);
      const b = walk(n.b, depth + 1);
      if (!a || !b) throw new HttpError(400, '分屏节点缺少子节点', 'BAD_LAYOUT');
      return { type: 'split', id: n.id, dir: n.dir, ratio, a, b };
    }
    throw new HttpError(400, '未知布局节点', 'BAD_LAYOUT');
  };

  const tabs = body.tabs.map((tab) => {
    if (!tab || typeof tab !== 'object') throw new HttpError(400, '标签页格式错误', 'BAD_LAYOUT');
    if (typeof tab.id !== 'string' || tabIds.has(tab.id)) throw new HttpError(400, '标签页 id 重复', 'BAD_LAYOUT');
    tabIds.add(tab.id);
    return {
      id: tab.id,
      title: typeof tab.title === 'string' ? tab.title.slice(0, 80) : 'tab',
      root: walk(tab.root, 0),
    };
  });

  const activeTabId =
    typeof body.activeTabId === 'string' && tabIds.has(body.activeTabId) ? body.activeTabId : (tabs[0]?.id ?? null);

  return { workspaceId: workspace.id, tabs, activeTabId };
}

export async function runGitHealth(): Promise<string | null> {
  const git = findGit();
  if (!git) return null;
  const res = await execCollect(git, ['--version']).catch(() => null);
  return res?.code === 0 ? res.stdout.trim() : null;
}
