import type { WebSocket } from 'ws';
import type { EventMessage } from '../shared/types.ts';

export class EventHub {
  private clients = new Set<WebSocket>();

  add(ws: WebSocket): void {
    this.clients.add(ws);
    ws.on('close', () => this.clients.delete(ws));
    ws.on('error', () => this.clients.delete(ws));
  }

  broadcast(message: EventMessage): void {
    const payload = JSON.stringify(message);
    for (const ws of this.clients) {
      if (ws.readyState !== 1) {
        this.clients.delete(ws);
        continue;
      }
      try {
        ws.send(payload);
      } catch {
        this.clients.delete(ws);
      }
    }
  }

  closeAll(code = 1000, reason = ''): void {
    for (const ws of this.clients) {
      try {
        ws.close(code, reason);
      } catch {
        /* ignore */
      }
    }
    this.clients.clear();
  }
}
