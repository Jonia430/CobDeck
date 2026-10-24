import { useEffect, useState } from 'react';
import { AlertCircle, File, FileCode2, FileImage, FileJson2, FileText, Folder, FolderOpen, Loader2 } from 'lucide-react';
import type { SessionStatus } from '@shared/types';
import { STATUS, fileKind } from '../lib/format';
import { t } from '../lib/t';

export function StatusDot({ status, size = 8 }: { status: SessionStatus; size?: number }) {
  const meta = STATUS[status];
  return (
    <span
      className={`status-dot status-${status}`}
      style={{ width: size, height: size, background: meta.color, boxShadow: `0 0 0 3px ${meta.color}18` }}
      role="img"
      aria-label={t('状态：{label}', { label: t(meta.label) })}
      title={t(meta.description)}
    />
  );
}

export function useNow(interval = 1000): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), interval);
    return () => clearInterval(timer);
  }, [interval]);
  return now;
}

export function Kbd({ children }: { children: React.ReactNode }) {
  return <kbd className="kbd">{children}</kbd>;
}

export function Spinner({ size = 14 }: { size?: number }) {
  return <Loader2 size={size} className="spin" />;
}

export function FileGlyph({ name, folder, open, size = 14 }: { name: string; folder?: boolean; open?: boolean; size?: number }) {
  if (folder) {
    const Icon = open ? FolderOpen : Folder;
    return <Icon size={size} className="glyph glyph-dir" strokeWidth={1.7} />;
  }
  const kind = fileKind(name);
  const cls = `glyph glyph-${kind}`;
  if (kind === 'ts' || kind === 'js' || kind === 'code') return <FileCode2 size={size} className={cls} strokeWidth={1.7} />;
  if (kind === 'json') return <FileJson2 size={size} className={cls} strokeWidth={1.7} />;
  if (kind === 'img') return <FileImage size={size} className={cls} strokeWidth={1.7} />;
  if (kind === 'md' || kind === 'txt') return <FileText size={size} className={cls} strokeWidth={1.7} />;
  return <File size={size} className={cls} strokeWidth={1.7} />;
}

export function ErrorBox({ title, message }: { title: string; message: string }) {
  return (
    <div className="error-box">
      <AlertCircle size={16} />
      <div>
        <strong>{title}</strong>
        <p>{message}</p>
      </div>
    </div>
  );
}

export function EmptyHint({ title, children }: { title: string; children?: React.ReactNode }) {
  return (
    <div className="empty-hint">
      <div className="empty-orbit">
        <span />
        <span />
        <span />
      </div>
      <h3>{title}</h3>
      {children ? <div className="empty-copy">{children}</div> : null}
    </div>
  );
}

export function ActivityBars({ activity, color }: { activity: number[]; color?: string }) {
  const data = activity.slice(-18);
  const max = Math.max(1, ...data);
  return (
    <span className="activity-bars" aria-hidden>
      {data.map((value, index) => (
        <span
          key={index}
          style={{
            height: `${Math.max(2, Math.round((value / max) * 14))}px`,
            background: color || 'var(--accent)',
            opacity: value > 0 ? 0.35 + (value / max) * 0.65 : 0.12,
          }}
        />
      ))}
    </span>
  );
}
