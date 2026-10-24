import fs from 'node:fs';
import fsp from 'node:fs/promises';
import http from 'node:http';
import path from 'node:path';
import { handleApi, type ApiContext } from './api.ts';
import { applySecurityHeaders, audit, checkRequestAuthority, clientIp } from './auth.ts';
import { config } from './config.ts';
import { EventHub } from './events.ts';
import { discoverLocales, errorMessage, negotiateLanguage } from './i18n.ts';
import { SessionManager } from './sessions.ts';
import { Store } from './state.ts';
import { isInside, json, log, mimeFor } from './util.ts';
import { closeAllWebSockets, setupWebSockets } from './ws.ts';

// Populate the server-side error dictionaries from shared/locales. New locale
// files are picked up here without code changes.
await discoverLocales();

const startedAt = Date.now();
const store = new Store();
await store.load();
const hub = new EventHub();
const sessions = new SessionManager(store, {
  onUpdate(meta) {
    hub.broadcast({ t: 'session:update', session: meta });
  },
  onRemoved(sessionId, workspaceId) {
    hub.broadcast({ t: 'session:removed', sessionId, workspaceId });
    hub.broadcast({ t: 'layout:update', layout: store.getLayout(workspaceId) });
  },
});
await sessions.init();

const ctx: ApiContext = { store, sessions, hub, startedAt };

function headerValue(value: string | string[] | undefined): string {
  return Array.isArray(value) ? value[0] || '' : value || '';
}

const server = http.createServer((req, res) => {
  void (async () => {
    applySecurityHeaders(res);
    let url: URL;
    try {
      url = new URL(req.url || '/', `http://${req.headers.host || 'localhost'}`);
    } catch {
      res.writeHead(400, { 'content-type': 'text/plain; charset=utf-8' });
      res.end('bad request');
      return;
    }
    const language = negotiateLanguage(
      headerValue(req.headers['x-hive-language']),
      headerValue(req.headers['accept-language']),
    );
    const isApi = url.pathname.startsWith('/api/');
    if (isApi) res.setHeader('cache-control', 'no-store');

    const authorityError = checkRequestAuthority(req, {
      remote: config.remote,
      allowedOrigins: config.allowedOrigins,
      listenHost: config.host,
    });
    if (authorityError) {
      audit(
        {
          event: 'request.rejected',
          result: 'denied',
          ip: clientIp(req, config.trustProxy),
          method: req.method,
          path: url.pathname,
          detail: authorityError,
        },
        [store.getToken()],
      );
      if (isApi) {
        json(res, 403, {
          error: errorMessage(language, 'BAD_ORIGIN', undefined, '请求来源不被允许'),
          code: 'BAD_ORIGIN',
        });
      } else {
        res.writeHead(403, { 'content-type': 'text/plain; charset=utf-8' });
        res.end('forbidden');
      }
      return;
    }

    if (isApi) {
      const handled = await handleApi(req, res, url, ctx);
      if (!handled) {
        json(res, 404, {
          error: errorMessage(language, 'NOT_FOUND', undefined, '接口不存在'),
          code: 'NOT_FOUND',
        });
      }
      return;
    }
    await serveStatic(req, res, url, language);
  })().catch((err) => {
    console.error('[hive] unhandled request error:', err);
    if (!res.headersSent) json(res, 500, { error: '服务器错误', code: 'INTERNAL' });
    else res.end();
  });
});

const wss = setupWebSockets(server, store, sessions, hub);
ctx.closeSockets = () => closeAllWebSockets(wss, hub);

async function serveStatic(
  req: http.IncomingMessage,
  res: http.ServerResponse,
  url: URL,
  language: string,
): Promise<void> {
  if (req.method !== 'GET' && req.method !== 'HEAD') {
    res.writeHead(405, { allow: 'GET, HEAD' });
    res.end();
    return;
  }
  const dist = config.webDist;
  const indexFile = path.join(dist, 'index.html');
  const hasBuild = fs.existsSync(indexFile);

  if (!hasBuild) {
    if (url.pathname === '/' || url.pathname === '/index.html') {
      const devUrl = 'http://127.0.0.1:5173';
      res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
      res.end(`<!doctype html>
<html><head><meta charset="utf-8"><title>Hive</title>
<style>body{background:#0b0d10;color:#d7dce2;font:14px/1.6 ui-monospace,Consolas,monospace;padding:48px;max-width:720px;margin:auto}
h1{color:#d6f56a;font-size:20px;letter-spacing:.1em} code{background:#171b21;padding:2px 6px;border-radius:4px}
a{color:#9ad8ff}</style></head>
<body><h1>HIVE / AGENT WORKSPACE</h1>
<p>前端尚未构建。</p>
<p>开发模式：运行 <code>pnpm dev</code>，然后打开 <a href="${devUrl}">${devUrl}</a>。</p>
<p>生产模式：运行 <code>pnpm build</code>，再运行 <code>pnpm start</code>。</p>
<p>API 已在 <code>${config.host}:${config.port}</code> 上运行。</p>
</body></html>`);
      return;
    }
    json(res, 404, { error: errorMessage(language, 'NO_BUILD', undefined, '前端未构建'), code: 'NO_BUILD' });
    return;
  }

  let pathname: string;
  try {
    pathname = decodeURIComponent(url.pathname);
  } catch {
    res.writeHead(400);
    res.end('bad path');
    return;
  }
  let file = pathname === '/' ? indexFile : path.resolve(dist, '.' + pathname);
  if (!isInside(dist, file)) {
    res.writeHead(403);
    res.end('forbidden');
    return;
  }
  let stat: fs.Stats | null = null;
  try {
    stat = await fsp.stat(file);
  } catch {
    stat = null;
  }
  if (!stat || stat.isDirectory()) {
    const wantsHtml = (req.headers.accept || '').includes('text/html');
    if (!wantsHtml) {
      res.writeHead(404, { 'content-type': 'text/plain; charset=utf-8' });
      res.end('not found');
      return;
    }
    file = indexFile;
    stat = await fsp.stat(file);
  }
  const headers: Record<string, string> = {
    'content-type': mimeFor(file),
    'content-length': String(stat.size),
    'cache-control': pathname.startsWith('/assets/') ? 'public, max-age=31536000, immutable' : 'no-cache',
  };
  res.writeHead(200, headers);
  if (req.method === 'HEAD') {
    res.end();
    return;
  }
  fs.createReadStream(file).pipe(res);
}

server.on('error', (err: NodeJS.ErrnoException) => {
  if (err.code === 'EADDRINUSE') {
    console.error(`\n[hive] 端口 ${config.port} 已被占用。用 --port 指定其他端口，或停止占用进程。\n`);
  } else {
    console.error('[hive] server error:', err);
  }
  process.exit(1);
});

server.listen(config.port, config.host, () => {
  const token = store.getToken();
  const localUrl = `http://${config.host === '0.0.0.0' ? '127.0.0.1' : config.host}:${config.port}`;
  const lines = [
    '',
    '  ██╗  ██╗██╗██╗   ██╗███████╗',
    '  ██║  ██║██║██║   ██║██╔════╝',
    '  ███████║██║██║   ██║█████╗',
    '  ██╔══██║██║╚██╗ ██╔╝██╔══╝',
    '  ██║  ██║██║ ╚████╔╝ ███████╗',
    '  ╚═╝  ╚═╝╚═╝  ╚═══╝  ╚══════╝',
    '',
    `  Hive ${config.version} · agent workspace`,
    `  ${process.platform}/${process.arch} · node ${process.version}`,
    '',
    `  URL    ${localUrl}`,
    `  Token  ${token}`,
    `  State  ${config.stateDir}`,
    '',
    config.serveStatic ? '  模式   生产（静态资源由本进程提供）' : '  模式   开发（前端请打开 http://127.0.0.1:5173）',
    '',
  ];
  console.log(lines.join('\n'));
  if (config.remote) {
    console.log('  [注意] 正在监听非本机地址。请确保在受控网络内使用，或改用 SSH 隧道。\n');
  }
});

let closing = false;
async function shutdown(signal: string): Promise<void> {
  if (closing) return;
  closing = true;
  log(`收到 ${signal}，正在关闭…`);
  try {
    await sessions.flushSnapshots();
    sessions.disposeAll();
    hub.closeAll();
    wss.close();
    await new Promise<void>((resolve) => server.close(() => resolve()));
    await store.flush();
  } catch (err) {
    console.error('[hive] shutdown error:', err);
  }
  process.exit(0);
}

process.on('SIGINT', () => void shutdown('SIGINT'));
process.on('SIGTERM', () => void shutdown('SIGTERM'));
process.on('uncaughtException', (err) => {
  console.error('[hive] uncaught exception:', err);
});
process.on('unhandledRejection', (err) => {
  console.error('[hive] unhandled rejection:', err);
});
