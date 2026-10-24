import type { SessionStatus } from '@shared/types';

export interface StatusMeta {
  label: string;
  short: string;
  color: string;
  description: string;
}

export const STATUS: Record<SessionStatus, StatusMeta> = {
  starting: { label: '启动中', short: 'START', color: '#8a94a3', description: '进程正在启动' },
  working: { label: '运行中', short: 'RUN', color: '#c8f56a', description: '正在产出输出' },
  thinking: { label: '思考中', short: 'THINK', color: '#f0b866', description: '近期无输出，进程可能仍在思考' },
  waiting: { label: '等待确认', short: 'WAIT', color: '#7cc4ff', description: '看起来在等待你的输入或批准' },
  blocked: { label: '需要你', short: 'BLOCK', color: '#ff7a7a', description: '已静默超过 45 秒，可能卡在确认提示' },
  idle: { label: '空闲', short: 'IDLE', color: '#6c7686', description: '静默超过 45 秒' },
  exited: { label: '已退出', short: 'EXIT', color: '#78818d', description: '进程已正常退出' },
  error: { label: '异常退出', short: 'ERR', color: '#ff6b6b', description: '进程以非零状态退出' },
};

export function duration(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m ${s % 60}s`;
  const h = Math.floor(m / 60);
  return `${h}h ${m % 60}m`;
}

export function shortDuration(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m`;
  const h = Math.floor(m / 60);
  return `${h}h`;
}

export function ago(
  ts: number,
  now = Date.now(),
  translate?: (key: string, vars?: Record<string, string | number>) => string,
): string {
  if (!ts) return '—';
  const tr = translate || ((key: string) => key);
  const diff = Math.max(0, now - ts);
  if (diff < 5000) return tr('刚刚');
  if (diff < 60_000) return tr('{n}s 前', { n: Math.floor(diff / 1000) });
  if (diff < 3_600_000) return tr('{n}m 前', { n: Math.floor(diff / 60_000) });
  if (diff < 86_400_000) return tr('{n}h 前', { n: Math.floor(diff / 3_600_000) });
  return tr('{n}d 前', { n: Math.floor(diff / 86_400_000) });
}

export function bytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / 1024 / 1024).toFixed(1)} MB`;
}

export function baseName(p: string): string {
  const norm = p.replace(/\\/g, '/');
  const idx = norm.lastIndexOf('/');
  return idx >= 0 ? norm.slice(idx + 1) : norm;
}

export function dirName(p: string): string {
  const norm = p.replace(/\\/g, '/');
  const idx = norm.lastIndexOf('/');
  return idx > 0 ? norm.slice(0, idx) : '';
}

export function fileKind(name: string): string {
  const lower = name.toLowerCase();
  if (lower.endsWith('.ts') || lower.endsWith('.tsx')) return 'ts';
  if (lower.endsWith('.js') || lower.endsWith('.jsx') || lower.endsWith('.mjs') || lower.endsWith('.cjs')) return 'js';
  if (lower.endsWith('.json') || lower.endsWith('.jsonc')) return 'json';
  if (lower.endsWith('.md') || lower.endsWith('.mdx')) return 'md';
  if (lower.endsWith('.css') || lower.endsWith('.scss') || lower.endsWith('.less')) return 'css';
  if (/\.(png|jpe?g|gif|webp|svg|ico|bmp|avif)$/.test(lower)) return 'img';
  if (/\.(rs|go|py|rb|java|c|h|cpp|cs|php|swift|kt|lua|sh|ps1|sql|yml|yaml|toml|xml)$/.test(lower)) return 'code';
  return 'txt';
}

export function clamp(n: number, min: number, max: number): number {
  return Math.max(min, Math.min(max, n));
}

export function randomId(prefix: string): string {
  const value =
    typeof crypto !== 'undefined' && 'randomUUID' in crypto
      ? crypto.randomUUID().slice(0, 8)
      : Math.random().toString(36).slice(2, 10);
  return `${prefix}_${value}`;
}
