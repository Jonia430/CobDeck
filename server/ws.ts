import type { IncomingMessage, Server } from 'node:http';
import type { Duplex } from 'node:stream';
import { WebSocketServer, WebSocket } from 'ws';
import type { TermClientMessage, TermServerMessage } from '../shared/types.ts';
import { audit, checkRequestAuthority, clientIp } from './auth.ts';
import { config } from './config.ts';
import type { EventHub } from './events.ts';
import { errorMessage, negotiateLanguage } from './i18n.ts';
import type { SessionManager, TermConnection } from './sessions.ts';
import type { Store } from './state.ts';
import { clamp, HttpError, timingSafeEqual } from './util.ts';

interface AliveSocket extends WebSocket {
  isAlive?: boolean;
}

function headerValue(value: string | string[] | undefined): string {
  return Array.isArray(value) ? value[0] || '' : value || '';
}

function reject(socket: Duplex, status: number, code: string, language: string): void {
  const body = JSON.stringify({ error: errorMessage(language, code, undefined, code), code });
  socket.write(
    `HTTP/1.1 ${status} ${status === 401 ? 'Unauthorized' : 'Error'}\r\n` +
      'Content-Type: application/json\r\n' +
      `Content-Length: ${Buffer.byteLength(body)}\r\n` +
      'Connection: close\r\n\r\n' +
      body,
  );
  socket.destroy();
}

function authToken(url: URL, store: Store): boolean {
  const token = url.searchParams.get('token') || '';
  return token.length > 0 && timingSafeEqual(token, store.getToken());
}

export function setupWebSockets(server: Server, store: Store, sessions: SessionManager, hub: EventHub): WebSocketServer {
  const wss = new WebSocketServer({ noServer: true, clientTracking: true });

  server.on('upgrade', (req: IncomingMessage, socket: Duplex, head: Buffer) => {
    let url: URL;
    const headerLanguage = negotiateLanguage('', headerValue(req.headers['accept-language']));
    try {
      url = new URL(req.url || '/', 'http://localhost');
    } catch {
      reject(socket, 400, 'BAD_PATH', headerLanguage);
      return;
    }
    const language = negotiateLanguage(url.searchParams.get('lang') || '', headerValue(req.headers['accept-language']));
    if (!url.pathname.startsWith('/ws/')) {
      reject(socket, 404, 'NOT_FOUND', language);
      return;
    }
    const authorityError = checkRequestAuthority(req, {
      remote: config.remote,
      allowedOrigins: config.allowedOrigins,
      listenHost: config.host,
    });
    if (authorityError) {
      audit({
        event: 'ws.rejected',
        result: 'denied',
        ip: clientIp(req, config.trustProxy),
        method: 'GET',
        path: url.pathname,
        detail: authorityError,
      });
      reject(socket, 403, 'BAD_ORIGIN', language);
      return;
    }
    if (!authToken(url, store)) {
      audit({
        event: 'auth.failed',
        result: 'denied',
        ip: clientIp(req, config.trustProxy),
        method: 'GET',
        path: url.pathname,
        detail: 'ws unauthorized',
      });
      reject(socket, 401, 'UNAUTHORIZED', language);
      return;
    }
    const sessionId = url.searchParams.get('session') || '';
    if (url.pathname === '/ws/term' && !sessionId) {
      reject(socket, 400, 'BAD_BODY', language);
      return;
    }
    wss.handleUpgrade(req, socket, head, (ws) => {
      const alive = ws as AliveSocket;
      alive.isAlive = true;
      ws.on('pong', () => {
        alive.isAlive = true;
      });
      if (url.pathname === '/ws/events') {
        hub.add(ws);
        ws.send(JSON.stringify({ t: 'hello', serverTime: Date.now() }));
        return;
      }
      if (url.pathname === '/ws/term') {
        handleTerm(ws as AliveSocket, sessionId, sessions, language);
        return;
      }
      ws.close(4404, 'not found');
    });
  });

  const heartbeat = setInterval(() => {
    for (const client of wss.clients) {
      const ws = client as AliveSocket;
      if (ws.isAlive === false) {
        ws.terminate();
        continue;
      }
      ws.isAlive = false;
      try {
        ws.ping();
      } catch {
        /* ignore */
      }
    }
  }, 30_000);
  heartbeat.unref?.();

  wss.on('close', () => clearInterval(heartbeat));
  return wss;
}

/**
 * Close every live WebSocket after a token rotation. Old credentials are
 * already invalid, so reconnecting clients must present the new token.
 */
export function closeAllWebSockets(wss: WebSocketServer, hub: EventHub): void {
  for (const client of wss.clients) {
    try {
      client.close(4401, 'token rotated');
    } catch {
      /* socket already gone */
    }
  }
  // The event hub may still reference sockets that were not in wss.clients
  // yet; close those with the same code so clients can tell this apart.
  hub.closeAll(4401, 'token rotated');
}

function handleTerm(ws: WebSocket, sessionId: string, sessions: SessionManager, language: string): void {
  const session = sessions.get(sessionId);
  if (!session) {
    ws.close(4404, 'session not found');
    return;
  }

  let ready = false;
  let attached = false;
  let detach: (() => void) | null = null;
  const pending: string[] = [];
  let pendingBytes = 0;

  const sendRaw = (message: TermServerMessage) => {
    if (ws.readyState !== WebSocket.OPEN) return;
    try {
      ws.send(JSON.stringify(message));
    } catch {
      /* socket is going away */
    }
  };

  const conn: TermConnection = {
    send(message) {
      if (!ready && message.t === 'data') {
        pendingBytes += message.data.length;
        if (pendingBytes <= 4 * 1024 * 1024) pending.push(message.data);
        return;
      }
      if (message.t === 'data' && ws.bufferedAmount > 8 * 1024 * 1024) return;
      sendRaw(message);
    },
  };

  const attachTimeout = setTimeout(() => {
    if (!attached) ws.close(4408, 'attach timeout');
  }, 10_000);
  attachTimeout.unref?.();

  ws.on('message', (raw) => {
    let msg: TermClientMessage;
    try {
      msg = JSON.parse(String(raw)) as TermClientMessage;
    } catch {
      sendRaw({ t: 'error', code: 'BAD_WS_MESSAGE', message: errorMessage(language, 'BAD_WS_MESSAGE') });
      return;
    }
    if (msg.t === 'attach') {
      if (attached) return;
      attached = true;
      clearTimeout(attachTimeout);
      const cols = clamp(Number(msg.cols) || 120, 20, 500);
      const rows = clamp(Number(msg.rows) || 32, 5, 300);
      session.resize(cols, rows);
      detach = session.addClient(conn);
      void session.snapshot(cols, rows).then((snap) => {
        if (ws.readyState !== WebSocket.OPEN) {
          detach?.();
          return;
        }
        sendRaw({ t: 'snapshot', data: snap.data, cols: snap.cols, rows: snap.rows, meta: session.meta() });
        ready = true;
        for (const chunk of pending.splice(0)) sendRaw({ t: 'data', data: chunk });
        pendingBytes = 0;
      });
      return;
    }
    if (msg.t === 'input') {
      if (!attached) return;
      try {
        const ok = session.writeInput(String(msg.data ?? ''));
        if (!ok) sendRaw({ t: 'error', code: 'SESSION_EXITED', message: errorMessage(language, 'SESSION_EXITED') });
      } catch (err) {
        if (err instanceof HttpError) {
          sendRaw({
            t: 'error',
            code: err.code,
            params: err.params,
            message: errorMessage(language, err.code, err.params, err.message),
          });
        } else {
          sendRaw({
            t: 'error',
            code: 'WRITE_FAILED',
            message: errorMessage(language, 'WRITE_FAILED', {
              detail: err instanceof Error ? err.message : String(err),
            }),
          });
        }
      }
      return;
    }
    if (msg.t === 'resize') {
      if (!attached) return;
      session.resize(Number(msg.cols) || 120, Number(msg.rows) || 32);
      return;
    }
    if (msg.t === 'ping') {
      sendRaw({ t: 'status', meta: session.meta() });
    }
  });

  const cleanup = () => {
    clearTimeout(attachTimeout);
    detach?.();
    detach = null;
  };
  ws.on('close', cleanup);
  ws.on('error', cleanup);
}
