import { useCallback, useEffect, useMemo, useState } from 'react';
import {
  ArrowDown,
  ArrowUp,
  Check,
  CircleDot,
  GitBranch,
  GitCommitHorizontal,
  Loader2,
  Minus,
  Plus,
  RefreshCw,
  RotateCcw,
  Trash2,
} from 'lucide-react';
import type { GitFile, GitStatus } from '@shared/types';
import { api } from '../lib/api';
import { t } from '../lib/t';
import { useApp } from '../store';
import { Spinner } from './common';

export function GitPanel() {
  const workspaceId = useApp((s) => s.activeWorkspaceId);
  const bumpGit = useApp((s) => s.bumpGit);
  const bumpTree = useApp((s) => s.bumpTree);
  const openDiff = useApp((s) => s.openDiff);
  const toast = useApp((s) => s.toast);
  const askConfirm = useApp((s) => s.askConfirm);
  const gitVersion = useApp((s) => s.gitVersion);
  const [status, setStatus] = useState<GitStatus | null>(null);
  const [loading, setLoading] = useState(false);
  const [busy, setBusy] = useState<string | null>(null);
  const [message, setMessage] = useState('');
  const [committing, setCommitting] = useState(false);

  const refresh = useCallback(
    async (fresh = false) => {
      if (!workspaceId) return;
      setLoading(true);
      try {
        const result = await api<GitStatus>(
          `/api/git/status?workspace=${encodeURIComponent(workspaceId)}${fresh ? '&fresh=1' : ''}`,
        );
        setStatus(result);
      } catch (err) {
        setStatus({
          isRepo: false,
          root: null,
          branch: null,
          ahead: 0,
          behind: 0,
          files: [],
          error: err instanceof Error ? err.message : t('读取 git 状态失败'),
        });
      } finally {
        setLoading(false);
      }
    },
    [workspaceId],
  );

  useEffect(() => {
    void refresh(false);
  }, [refresh, gitVersion]);

  useEffect(() => {
    if (!workspaceId) return;
    const timer = setInterval(() => void refresh(false), 9000);
    const onFocus = () => void refresh(false);
    window.addEventListener('focus', onFocus);
    return () => {
      clearInterval(timer);
      window.removeEventListener('focus', onFocus);
    };
  }, [refresh, workspaceId]);

  const staged = useMemo(() => status?.files.filter((f) => f.staged) || [], [status]);
  const changes = useMemo(() => status?.files.filter((f) => f.unstaged || f.kind === 'untracked') || [], [status]);

  const run = async (label: string, path: string, body: Record<string, unknown>) => {
    if (!workspaceId) return;
    setBusy(label);
    try {
      const result = await api<{ ok: boolean; status: GitStatus; output?: string }>(path, {
        method: 'POST',
        json: { workspace: workspaceId, ...body },
      });
      if (result.status) setStatus(result.status);
      bumpGit();
      bumpTree();
      return result;
    } finally {
      setBusy(null);
    }
  };

  const stage = async (paths: string[]) => {
    try {
      await run('stage', '/api/git/stage', { paths });
    } catch (err) {
      toast('error', err instanceof Error ? err.message : t('暂存失败'));
    }
  };

  const unstage = async (paths: string[]) => {
    try {
      await run('unstage', '/api/git/unstage', { paths });
    } catch (err) {
      toast('error', err instanceof Error ? err.message : t('取消暂存失败'));
    }
  };

  const discard = async (files: GitFile[]) => {
    const ok = await askConfirm({
      title: t('放弃 {count} 个文件的修改？', { count: files.length }),
      message: t('已跟踪文件的改动会恢复，未跟踪文件会被删除。这个操作不可撤销。'),
      confirmLabel: t('放弃修改'),
      danger: true,
    });
    if (!ok) return;
    try {
      await run('discard', '/api/git/discard', { paths: files.map((f) => f.path) });
      toast('info', t('已放弃修改'));
    } catch (err) {
      toast('error', err instanceof Error ? err.message : t('操作失败'));
    }
  };

  const commit = async () => {
    if (!message.trim() || !staged.length) return;
    setCommitting(true);
    try {
      const result = await run('commit', '/api/git/commit', { message });
      setMessage('');
      toast('success', result?.output?.split('\n')[0] || t('提交成功'));
    } catch (err) {
      toast('error', err instanceof Error ? err.message : t('提交失败'));
    } finally {
      setCommitting(false);
    }
  };

  if (status && !status.isRepo) {
    return (
      <div className="git-panel">
        <div className="panel-toolbar">
          <div className="panel-title">
            <GitBranch size={14} />
            <span>Git</span>
          </div>
          <button className="icon-btn tiny" onClick={() => void refresh(true)} title={t('刷新')} aria-label={t('刷新')}>
            <RefreshCw size={14} className={loading ? 'spin' : ''} />
          </button>
        </div>
        <div className="panel-empty">
          <div className="panel-empty-icon">
            <GitBranch size={22} />
          </div>
          <h3>{t('不是 Git 仓库')}</h3>
          <p>{status.error || t('当前工作区没有 .git 目录。')}</p>
          <code className="inline-code">git init</code>
        </div>
      </div>
    );
  }

  const hasChanges = (status?.files.length || 0) > 0;

  return (
    <div className="git-panel">
      <div className="panel-toolbar">
        <div className="panel-title">
          <GitBranch size={14} />
          <span>{status?.branch || 'Git'}</span>
          {status?.ahead ? (
            <span className="ahead-badge" title={t('领先远端')}>
              <ArrowUp size={10} />
              {status.ahead}
            </span>
          ) : null}
          {status?.behind ? (
            <span className="behind-badge" title={t('落后远端')}>
              <ArrowDown size={10} />
              {status.behind}
            </span>
          ) : null}
        </div>
        <div className="panel-actions">
          <button className="icon-btn tiny" title={t('刷新')} aria-label={t('刷新')} onClick={() => void refresh(true)}>
            <RefreshCw size={14} className={loading ? 'spin' : ''} />
          </button>
        </div>
      </div>

      <div className="git-scroll">
        <div className="commit-box">
          <textarea
            value={message}
            onChange={(event) => setMessage(event.target.value)}
            placeholder={
              staged.length
                ? t('提交信息（{count} 个已暂存文件）', { count: staged.length })
                : t('先在下方暂存文件')
            }
            rows={2}
            onKeyDown={(event) => {
              if ((event.ctrlKey || event.metaKey) && event.key === 'Enter') void commit();
            }}
          />
          <button className="primary-btn commit-btn" disabled={!message.trim() || !staged.length || committing} onClick={() => void commit()}>
            {committing ? <Loader2 size={13} className="spin" /> : <GitCommitHorizontal size={13} />}
            {t('提交')}
          </button>
        </div>

        {loading && !status ? (
          <div className="tree-loading">
            <Spinner size={12} /> {t('读取 Git 状态…')}
          </div>
        ) : null}

        {!hasChanges && status ? (
          <div className="git-clean">
            <Check size={14} />
            <span>{t('工作区干净')}</span>
          </div>
        ) : null}

        {staged.length ? (
          <div className="git-section">
            <div className="git-section-head">
              <span>{t('已暂存')}</span>
              <span className="git-count">{staged.length}</span>
              <button className="link-btn" onClick={() => void unstage(staged.map((f) => f.path))}>
                {t('全部取消')}
              </button>
            </div>
            {staged.map((file) => (
              <GitRow
                key={`staged-${file.path}`}
                file={file}
                staged
                busy={busy === 'unstage'}
                onOpen={() => void openDiff(file.path, true)}
                onPrimary={() => void unstage([file.path])}
                onDiscard={() => void discard([file])}
                primaryTitle={t('取消暂存')}
              />
            ))}
          </div>
        ) : null}

        {changes.length ? (
          <div className="git-section">
            <div className="git-section-head">
              <span>{t('更改')}</span>
              <span className="git-count">{changes.length}</span>
              <button className="link-btn" onClick={() => void stage(changes.map((f) => f.path))}>
                {t('全部暂存')}
              </button>
            </div>
            {changes.map((file) => (
              <GitRow
                key={`change-${file.path}`}
                file={file}
                busy={busy === 'stage'}
                onOpen={() => void openDiff(file.path, false)}
                onPrimary={() => void stage([file.path])}
                onDiscard={() => void discard([file])}
                primaryTitle={t('暂存')}
              />
            ))}
          </div>
        ) : null}
      </div>

      <div className="panel-foot">
        <CircleDot size={12} />
        <span>{status?.root ? status.root : t('点击文件查看 unified diff')}</span>
      </div>
    </div>
  );
}

function GitRow({
  file,
  staged,
  busy,
  onOpen,
  onPrimary,
  onDiscard,
  primaryTitle,
}: {
  file: GitFile;
  staged?: boolean;
  busy?: boolean;
  onOpen: () => void;
  onPrimary: () => void;
  onDiscard: () => void;
  primaryTitle: string;
}) {
  const name = file.path.slice(file.path.lastIndexOf('/') + 1);
  const dir = file.path.includes('/') ? file.path.slice(0, file.path.lastIndexOf('/')) : '';
  return (
    <div className={`git-row ${file.kind}`} onClick={onOpen} title={`${file.path}${file.origPath ? ` ← ${file.origPath}` : ''}`}>
      <span className={`git-file-badge kind-${file.kind}`}>{file.label}</span>
      <span className="git-file-name">{name}</span>
      <span className="git-file-dir mono">{dir}</span>
      <span className="git-row-actions" onClick={(event) => event.stopPropagation()}>
        <button
          className="icon-btn tiny"
          title={primaryTitle}
          aria-label={primaryTitle}
          onClick={onPrimary}
          disabled={busy}
        >
          {staged ? <Minus size={13} /> : <Plus size={13} />}
        </button>
        <button
          className="icon-btn tiny danger-hover"
          title={t('放弃修改')}
          aria-label={t('放弃修改')}
          onClick={onDiscard}
        >
          {file.kind === 'untracked' ? <Trash2 size={13} /> : <RotateCcw size={13} />}
        </button>
      </span>
    </div>
  );
}
