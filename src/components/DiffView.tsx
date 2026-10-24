import { useMemo } from 'react';
import { t } from '../lib/t';

interface DiffRow {
  type: 'add' | 'del' | 'ctx' | 'hunk' | 'meta';
  text: string;
  oldNo?: number;
  newNo?: number;
}

export function DiffView({ diff, binary }: { diff: string; binary: boolean }) {
  const rows = useMemo(() => parseDiff(diff), [diff]);

  if (binary) {
    return (
      <div className="diff-empty">
        <strong>{t('二进制文件')}</strong>
        <p>{t('无法以文本形式显示差异。')}</p>
      </div>
    );
  }
  if (!diff.trim()) {
    return (
      <div className="diff-empty">
        <strong>{t('没有差异')}</strong>
        <p>{t('这个文件与索引/HEAD 的内容一致。')}</p>
      </div>
    );
  }

  return (
    <div className="diff-view">
      <div className="diff-head">
        <span>UNIFIED DIFF</span>
        <span className="mono">{rows.filter((r) => r.type === 'add').length}+ / {rows.filter((r) => r.type === 'del').length}−</span>
      </div>
      <div className="diff-body">
        {rows.map((row, index) => (
          <div key={index} className={`diff-row diff-${row.type}`}>
            <span className="diff-no">{row.oldNo ?? ''}</span>
            <span className="diff-no">{row.newNo ?? ''}</span>
            <span className="diff-sign">{row.type === 'add' ? '+' : row.type === 'del' ? '−' : row.type === 'hunk' ? '' : ' '}</span>
            <span className="diff-text">{row.text}</span>
          </div>
        ))}
      </div>
    </div>
  );
}

function parseDiff(diff: string): DiffRow[] {
  const rows: DiffRow[] = [];
  let oldNo = 0;
  let newNo = 0;
  const lines = diff.split('\n');
  for (const line of lines) {
    if (line.startsWith('@@')) {
      const match = line.match(/^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/);
      if (match) {
        oldNo = Number(match[1]);
        newNo = Number(match[2]);
      }
      rows.push({ type: 'hunk', text: line });
      continue;
    }
    if (
      line.startsWith('diff --git') ||
      line.startsWith('index ') ||
      line.startsWith('new file') ||
      line.startsWith('deleted file') ||
      line.startsWith('similarity index') ||
      line.startsWith('rename from') ||
      line.startsWith('rename to') ||
      line.startsWith('--- ') ||
      line.startsWith('+++ ')
    ) {
      rows.push({ type: 'meta', text: line });
      continue;
    }
    if (line.startsWith('+')) {
      rows.push({ type: 'add', text: line.slice(1), newNo });
      newNo += 1;
      continue;
    }
    if (line.startsWith('-')) {
      rows.push({ type: 'del', text: line.slice(1), oldNo });
      oldNo += 1;
      continue;
    }
    if (line.startsWith('\\')) {
      rows.push({ type: 'meta', text: line });
      continue;
    }
    rows.push({ type: 'ctx', text: line.startsWith(' ') ? line.slice(1) : line, oldNo: oldNo || undefined, newNo: newNo || undefined });
    if (oldNo) oldNo += 1;
    if (newNo) newNo += 1;
    if (rows.length > 6000) {
      rows.push({ type: 'meta', text: t('… diff 过长，已截断显示') });
      break;
    }
  }
  return rows;
}
