import { useCallback, useEffect, useState } from 'react';
import { AlertCircle, Check, GitCompareArrows, Loader2, RefreshCw } from 'lucide-react';
import type { GitHunk, GitHunks } from '@shared/types';
import { api } from '../lib/api';
import { t } from '../lib/t';
import { useApp } from '../store';

const MAX_RENDER_LINES = 300;
const FILE_HEADER_PREFIXES = [
  'diff --git ',
  'index ',
  'new file mode ',
  'deleted file mode ',
  'old mode ',
  'new mode ',
  'similarity index ',
  'dissimilarity index ',
  'rename from ',
  'rename to ',
  'copy from ',
  'copy to ',
  '--- ',
  '+++ ',
];

/**
 * Shows the server-generated zero-context hunks for one file and lets the user
 * stage/unstage them one at a time. The patch is always re-verified server side.
 */
export function HunkList({
  workspaceId,
  path,
  staged,
  onApplied,
}: {
  workspaceId: string;
  path: string;
  staged: boolean;
  onApplied?: () => void;
}) {
  const [data, setData] = useState<GitHunks | null>(null);
  const [loading, setLoading] = useState(false);
  const [busy, setBusy] = useState<number | null>(null);
  const [error, setError] = useState<string | null>(null);
  const toast = useApp((s) => s.toast);
  const bumpGit = useApp((s) => s.bumpGit);
  const bumpTree = useApp((s) => s.bumpTree);

  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const result = await api<GitHunks>(
        `/api/git/hunks?workspace=${encodeURIComponent(workspaceId)}&path=${encodeURIComponent(path)}&staged=${staged ? 1 : 0}`,
      );
      setData(result);
    } catch (err) {
      setData(null);
      setError(err instanceof Error ? err.message : t('读取 hunk 失败'));
    } finally {
      setLoading(false);
    }
  }, [workspaceId, path, staged]);

  useEffect(() => {
    void load();
  }, [load]);

  const apply = async (hunk: GitHunk) => {
    setBusy(hunk.index);
    setError(null);
    try {
      await api(staged ? '/api/git/unstage-hunk' : '/api/git/stage-hunk', {
        method: 'POST',
        json: { workspace: workspaceId, path, index: hunk.index, patch: hunk.patch },
      });
      bumpGit();
      bumpTree();
      toast('success', staged ? t('已取消暂存该 hunk') : t('已暂存该 hunk'));
      await load();
      onApplied?.();
    } catch (err) {
      setError(err instanceof Error ? err.message : t('hunk 操作失败'));
    } finally {
      setBusy(null);
    }
  };

  const count = data?.hunks.length ?? 0;
  return (
    <div className="git-workflow-hunks">
      <div className="git-workflow-hunks-head">
        <GitCompareArrows size={12} />
        <span>{t('按 hunk 操作')}</span>
        <span className="git-workflow-hunks-count">{count}</span>
        <span className="git-workflow-hunks-hint">
          {staged ? t('从暂存区移除单个 hunk') : t('只暂存选中的代码块')}
        </span>
        <button
          className="icon-btn tiny"
          title={t('刷新 hunk')}
          onClick={() => void load()}
          disabled={loading || busy !== null}
        >
          <RefreshCw size={12} className={loading ? 'spin' : ''} />
        </button>
      </div>

      {error ? (
        <div className="git-workflow-hunk-error">
          <AlertCircle size={12} />
          <span>{error}</span>
        </div>
      ) : null}

      {loading && !data ? (
        <div className="git-workflow-hunks-empty">
          <Loader2 size={12} className="spin" /> {t('读取 hunk…')}
        </div>
      ) : null}
      {!loading && data?.binary ? (
        <div className="git-workflow-hunks-empty">{t('二进制文件不支持按 hunk 操作')}</div>
      ) : null}
      {!loading && data && !data.binary && !count ? (
        <div className="git-workflow-hunks-empty">{t('没有可按 hunk 操作的差异')}</div>
      ) : null}

      {data?.hunks.map((hunk) => (
        <HunkBlock
          key={hunk.index}
          hunk={hunk}
          staged={staged}
          busy={busy}
          onApply={() => void apply(hunk)}
        />
      ))}
    </div>
  );
}

function HunkBlock({
  hunk,
  staged,
  busy,
  onApply,
}: {
  hunk: GitHunk;
  staged: boolean;
  busy: number | null;
  onApply: () => void;
}) {
  const body = hunk.patch
    .split('\n')
    .filter((line) => !FILE_HEADER_PREFIXES.some((prefix) => line.startsWith(prefix)));
  const visible = body.slice(0, MAX_RENDER_LINES);
  const truncated = body.length > MAX_RENDER_LINES;

  return (
    <div className="git-workflow-hunk">
      <div className="git-workflow-hunk-head">
        <span className="git-workflow-hunk-header mono">{hunk.header}</span>
        <span className="git-workflow-hunk-stat mono">
          {hunk.oldLines} → {hunk.newLines}
        </span>
        <button className="git-workflow-hunk-btn" disabled={busy !== null} onClick={onApply}>
          {busy === hunk.index ? <Loader2 size={11} className="spin" /> : <Check size={11} />}
          {staged ? t('取消暂存') : t('暂存')}
        </button>
      </div>
      <div className="git-workflow-hunk-body">
        {visible.map((line, index) => {
          const kind = line.startsWith('+')
            ? 'add'
            : line.startsWith('-')
              ? 'del'
              : line.startsWith('@@')
                ? 'hunk'
                : 'ctx';
          return (
            <div key={index} className={`git-workflow-hunk-line git-workflow-hunk-${kind}`}>
              {line || ' '}
            </div>
          );
        })}
        {truncated ? (
          <div className="git-workflow-hunk-line git-workflow-hunk-ctx">
            {t('… hunk 过长，仅显示前 {count} 行', { count: MAX_RENDER_LINES })}
          </div>
        ) : null}
      </div>
    </div>
  );
}
