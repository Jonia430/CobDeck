import type { SessionStatus } from '../shared/types.ts';
import { stripAnsi } from './util.ts';

const ACTIVITY_BUCKETS = 48;
// Keep the approval hint alive long enough for the 45s "blocked" escalation to
// be reachable. 20s was shorter than the escalation threshold, so blocked could
// never fire.
const WAIT_WINDOW = 5 * 60_000;

const WAIT_PATTERNS: RegExp[] = [
  /\[[yY]\/[nN]\]/,
  /\([yY]\/[nN]\)/,
  /\[[yY]es\/[nN]o\]/i,
  /\[[aA]llow\]/,
  /\[[dD]eny\]/,
  /\b(allow|approve|permit|continue|proceed|overwrite|delete)\b[^\n]{0,80}\?/i,
  /do you want to (allow|continue|proceed|run|overwrite|delete)/i,
  /press (enter|any key) to continue/i,
  /waiting for (your )?(input|approval|confirmation)/i,
  /^\s*[❯›]\s*\d+[.)]/m,
  /^\s*\d+[.)]\s*(yes|no|allow|deny)\b/im,
  /are you sure\?/i,
  /\[[a-zA-Z ]{2,20}\]\s*$/m,
];

interface OscScanResult {
  title?: string;
  state?: string;
  task?: string;
  progress?: number;
  shellEvent?: { kind: 'prompt' | 'start' | 'done'; code?: number };
}

class OscScanner {
  private buf = '';

  feed(chunk: string): OscScanResult[] {
    this.buf += chunk;
    const results: OscScanResult[] = [];
    let guard = 0;
    while (guard++ < 2000) {
      const start = this.buf.indexOf('\x1b]');
      if (start < 0) {
        // Keep only a small tail in case an OSC is split across chunks.
        if (this.buf.length > 16) this.buf = this.buf.slice(-16);
        break;
      }
      if (start > 0) this.buf = this.buf.slice(start);
      const bel = this.buf.indexOf('\x07', 2);
      const st = this.buf.indexOf('\x1b\\', 2);
      let end = -1;
      let termLen = 0;
      if (bel >= 0 && (st < 0 || bel < st)) {
        end = bel;
        termLen = 1;
      } else if (st >= 0) {
        end = st;
        termLen = 2;
      }
      if (end < 0) {
        if (this.buf.length > 8192) this.buf = this.buf.slice(-2048);
        break;
      }
      const payload = this.buf.slice(2, end);
      this.buf = this.buf.slice(end + termLen);
      const parsed = parseOsc(payload);
      if (parsed) results.push(parsed);
    }
    return results;
  }

  reset(): void {
    this.buf = '';
  }
}

function parseOsc(payload: string): OscScanResult | null {
  const semi = payload.indexOf(';');
  const code = semi >= 0 ? payload.slice(0, semi) : payload;
  const rest = semi >= 0 ? payload.slice(semi + 1) : '';
  if (code === '0' || code === '1' || code === '2') {
    const title = rest.replace(/[\x00-\x1f\x7f]/g, '').trim().slice(0, 160);
    return title ? { title } : null;
  }
  if (code === '7501') {
    try {
      const data = JSON.parse(rest) as Record<string, unknown>;
      return {
        state: typeof data.state === 'string' ? data.state : typeof data.status === 'string' ? data.status : undefined,
        task: typeof data.task === 'string' ? data.task : typeof data.label === 'string' ? data.label : undefined,
        progress: typeof data.progress === 'number' ? data.progress : undefined,
      };
    } catch {
      const text = rest.trim();
      return text ? { task: text.slice(0, 160) } : null;
    }
  }
  if (code === '133') {
    const kind = rest.slice(0, 1);
    if (kind === 'A') return { shellEvent: { kind: 'prompt' } };
    if (kind === 'C') return { shellEvent: { kind: 'start' } };
    if (kind === 'D') {
      const codeNum = Number(rest.split(';')[1]);
      return { shellEvent: { kind: 'done', code: Number.isFinite(codeNum) ? codeNum : undefined } };
    }
  }
  return null;
}

const OSC_STATE_MAP: Record<string, SessionStatus> = {
  working: 'working',
  running: 'working',
  busy: 'working',
  thinking: 'thinking',
  waiting: 'waiting',
  blocked: 'blocked',
  idle: 'idle',
  done: 'idle',
  error: 'error',
};

export interface TrackerSnapshot {
  status: SessionStatus;
  statusSince: number;
  lastOutputAt: number;
  lastInputAt: number;
  bytesOut: number;
  title: string | null;
  currentTask: string | null;
  exitCode: number | null;
  endedAt: number | null;
  activity: number[];
}

export class StatusTracker {
  private createdAt: number;
  private status: SessionStatus = 'starting';
  private statusSince = Date.now();
  private lastOutputAt = 0;
  private lastInputAt = 0;
  private bytesOut = 0;
  private title: string | null = null;
  private currentTask: string | null;
  private exitCode: number | null = null;
  private endedAt: number | null = null;
  private activity: number[] = new Array(ACTIVITY_BUCKETS).fill(0);
  private lastActivitySecond = Math.floor(Date.now() / 1000);
  private scanner = new OscScanner();
  private tail = '';
  private waiting = false;
  private lastWaitingAt = 0;
  private oscState: SessionStatus | null = null;
  private oscStateAt = 0;
  private onChange: (snapshot: TrackerSnapshot) => void;

  constructor(command: string, onChange: (snapshot: TrackerSnapshot) => void) {
    this.createdAt = Date.now();
    this.currentTask = command || null;
    this.onChange = onChange;
  }

  feed(data: string): void {
    const now = Date.now();
    this.bytesOut += data.length;
    this.lastOutputAt = now;
    const sec = Math.floor(now / 1000);
    if (sec !== this.lastActivitySecond) {
      const shift = Math.min(ACTIVITY_BUCKETS, sec - this.lastActivitySecond);
      this.activity = [...this.activity.slice(shift), ...new Array(shift).fill(0)];
      this.lastActivitySecond = sec;
    }
    this.activity[this.activity.length - 1] += data.length;

    for (const hit of this.scanner.feed(data)) {
      if (hit.title) this.title = hit.title;
      if (hit.task) this.currentTask = hit.task.slice(0, 200);
      if (hit.state) {
        const mapped = OSC_STATE_MAP[hit.state.toLowerCase()];
        if (mapped) {
          this.oscState = mapped;
          this.oscStateAt = now;
        }
      }
      if (hit.shellEvent) {
        if (hit.shellEvent.kind === 'prompt') {
          this.waiting = false;
        } else if (hit.shellEvent.kind === 'start') {
          this.oscState = 'working';
          this.oscStateAt = now;
        } else if (hit.shellEvent.kind === 'done') {
          this.oscState = 'idle';
          this.oscStateAt = now;
        }
      }
    }

    const clean = stripAnsi(data);
    if (clean) {
      this.tail = (this.tail + clean).slice(-6000);
      const tail = this.tail.slice(-2400);
      const matches = WAIT_PATTERNS.some((re) => re.test(tail));
      this.waiting = matches;
      if (matches) this.lastWaitingAt = now;
    }

    const prev = this.status;
    this.evaluate(now);
    if (this.status !== prev) this.emit();
  }

  input(): void {
    this.lastInputAt = Date.now();
    if (this.status === 'waiting' || this.status === 'blocked') {
      this.status = 'working';
      this.statusSince = Date.now();
      this.waiting = false;
      this.emit();
    }
  }

  exit(code: number | null): void {
    this.endedAt = Date.now();
    this.exitCode = code;
    this.status = code === 0 ? 'exited' : 'error';
    this.statusSince = Date.now();
    this.emit();
  }

  reset(command: string): void {
    this.createdAt = Date.now();
    this.status = 'starting';
    this.statusSince = Date.now();
    this.lastOutputAt = 0;
    this.lastInputAt = 0;
    this.bytesOut = 0;
    this.title = null;
    this.currentTask = command || null;
    this.exitCode = null;
    this.endedAt = null;
    this.activity = new Array(ACTIVITY_BUCKETS).fill(0);
    this.lastActivitySecond = Math.floor(Date.now() / 1000);
    this.scanner.reset();
    this.tail = '';
    this.waiting = false;
    this.oscState = null;
    this.emit();
  }

  tick(now = Date.now()): void {
    const sec = Math.floor(now / 1000);
    if (sec !== this.lastActivitySecond) {
      const shift = Math.min(ACTIVITY_BUCKETS, sec - this.lastActivitySecond);
      this.activity = [...this.activity.slice(shift), ...new Array(shift).fill(0)];
      this.lastActivitySecond = sec;
    }
    const prev = this.status;
    this.evaluate(now);
    if (this.status !== prev) this.emit();
  }

  private evaluate(now: number): void {
    if (this.endedAt !== null) {
      this.status = this.exitCode === 0 ? 'exited' : 'error';
      return;
    }
    const sinceOutput = now - (this.lastOutputAt || this.createdAt);
    if (this.bytesOut === 0 && now - this.createdAt < 2500) {
      this.setStatus('starting', now);
      return;
    }
    // OSC 7501 wins for a few seconds: agents that support it know better than heuristics.
    if (this.oscState && now - this.oscStateAt < 8000) {
      this.setStatus(this.oscState, now);
      return;
    }
    if (sinceOutput < 2200) {
      this.setStatus('working', now);
      return;
    }
    if (this.waiting && now - this.lastWaitingAt < WAIT_WINDOW) {
      this.setStatus(sinceOutput > 45_000 ? 'blocked' : 'waiting', now);
      return;
    }
    if (sinceOutput < 45_000) {
      this.setStatus('thinking', now);
      return;
    }
    this.setStatus('idle', now);
  }

  private setStatus(status: SessionStatus, now: number): void {
    if (this.status !== status) {
      this.status = status;
      this.statusSince = now;
    }
  }

  private emit(): void {
    this.onChange(this.snapshot());
  }

  snapshot(): TrackerSnapshot {
    return {
      status: this.status,
      statusSince: this.statusSince,
      lastOutputAt: this.lastOutputAt,
      lastInputAt: this.lastInputAt,
      bytesOut: this.bytesOut,
      title: this.title,
      currentTask: this.currentTask,
      exitCode: this.exitCode,
      endedAt: this.endedAt,
      activity: [...this.activity],
    };
  }
}
