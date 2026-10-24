import { useCallback, useEffect, useMemo, useState } from 'react';
import {
  AlertCircle,
  ArrowDown,
  ArrowUp,
  Check,
  ChevronDown,
  CircleDot,
  Download,
  GitBranch,
  GitCommitHorizontal,
  Loader2,
  Minus,
  Plus,
  RefreshCw,
  RotateCcw,
  Trash2,
  X,
} from 'lucide-react';
import type { GitBranches, GitCommit, GitFile, GitStatus } from '@shared/types';
import { api } from '../lib/api';
import { t } from '../lib/t';
import { useApp } from '../store';
import { Spinner } from './common';

export function GitPanel() {
  const workspaceId = useApp((s) => s.activeWorkspaceId);
  const bumpGit = useApp((s) => s.bumpGit);
  const bumpTree = useApp((s) => s.bumpTree);
  const openDiff = useApp((s) => s.openDiff);
  const openCommitDiff = useApp((s) => s.openCommitDiff);
  const toast = useApp((s) => s.toast);
  const askConfirm = useApp((s) => s.askConfirm);
  const gitVersion = useApp((s) => s.gitVersion);
  const [status, setStatus] = useState<GitStatus | null>(null);
  const [branches, setBranches] = useState<GitBranches | null>(null);
  const [commits, setCommits] = useState<GitCommit[]>([]);
  const [loading, setLoading] = useState(false);
  const [busy, setBusy] = useState<string | null>(null);
  const [remoteBusy, setRemoteBusy] = useState<'fetch' | 'pull' | 'push' | null>(null);
  const [branchMenuOpen, setBranchMenuOpen] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);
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

  const refreshMeta = useCallback(async () => {
    if (!workspaceId) return;
    try {
      const [nextBranches, nextCommits] = await Promise.all([
        api<GitBranches>(`/api/git/branches?workspace=${encodeURIComponent(workspaceId)}`),
        api<GitCommit[]>(`/api/git/log?workspace=${encodeURIComponent(workspaceId)}&limit=20`),
      ]);
      setBranches(nextBranches);
      setCommits(nextCommits);
    } catch (err) {
      setActionError(err instanceof Error ? err.message : t('读取分支/历史失败'));
    }
  }, [workspaceId]);

  const refreshAll = useCallback(async () => {
    await Promise.all([refresh(true), refreshMeta()]);
  }, [refresh, refreshMeta]);

  useEffect(() => {
    void refresh(false);
  }, [refresh, gitVersion]);

  useEffect(() => {
    void refreshMeta();
  }, [refreshMeta, gitVersion]);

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

  const reportFailure = (err: unknown, fallback: string) => {
    const failure = err instanceof Error ? err.message : fallback;
    setActionError(failure);
    toast('error', failure);
  };

  const run = async (label: string, path: string, body: Record<string, unknown>) => {
    if (!workspaceId) return;
    setBusy(label);
    try {
      const result = await api<{ ok: boolean; status: GitStatus; output?: string }>(path, {
        method: 'POST',
        json: { workspace: workspaceId, ...body },
      });
      if (result.status) setStatus(result.status);
      setActionError(null);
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
      reportFailure(err, t('暂存失败'));
    }
  };

  const unstage = async (paths: string[]) => {
    try {
      await run('unstage', '/api/git/unstage', { paths });
    } catch (err) {
      reportFailure(err, t('取消暂存失败'));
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
      reportFailure(err, t('操作失败'));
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
      reportFailure(err, t('提交失败'));
    } finally {
      setCommitting(false);
    }
  };

  const switchBranch = async (branch: string) => {
    setBranchMenuOpen(false);
    if (!workspaceId || !branch || branch === status?.branch) return;
    if (status && status.files.length) {
      const blocked = t('工作区有 {count} 个未提交的更改，已阻止切换分支。请先提交、暂存或放弃这些更改。', {
        count: status.files.length,
      });
      setActionError(blocked);
      toast('error', t('工作区不干净，无法切换分支'));
      return;
    }
    const ok = await askConfirm({
      title: t('切换到分支 {branch}？', { branch }),
      message: t('当前工作区的文件会更新为该分支的内容。'),
      confirmLabel: t('切换'),
    });
    if (!ok) return;
    setBusy('switch');
    setActionError(null);
    try {
      await api<{ ok: boolean; status: GitStatus }>('/api/git/switch', {
        method: 'POST',
        json: { workspace: workspaceId, branch },
      });
      toast('success', t('已切换到分支 {branch}', { branch }));
      bumpGit();
      bumpTree();
      await refreshAll();
    } catch (err) {
      const failure = err instanceof Error ? err.message : t('切换分支失败');
      setActionError(failure);
      toast('error', failure);
    } finally {
      setBusy(null);
    }
  };

  const remoteAction = async (kind: 'fetch' | 'pull' | 'push') => {
    if (!workspaceId || remoteBusy) return;
    if (kind === 'pull' && status && status.files.length) {
      const blocked = t('工作区有 {count} 个未提交的更改，已阻止拉取。请先提交或放弃这些更改。', {
        count: status.files.length,
      });
      setActionError(blocked);
      toast('error', t('工作区不干净，无法拉取'));
      return;
    }
    if (kind !== 'fetch') {
      const ok = await askConfirm({
        title: kind === 'pull' ? t('从远端拉取（仅快进）？') : t('推送到远端？'),
        message:
          kind === 'pull'
            ? t('只在可以快进时更新工作区；无法快进时会报错并保留当前状态。')
            : t('使用仓库已有的远端配置；服务端不会保存任何凭据。'),
        confirmLabel: kind === 'pull' ? t('拉取') : t('推送'),
      });
      if (!ok) return;
    }
    setRemoteBusy(kind);
    setActionError(null);
    try {
      await api<{ ok: boolean; output?: string }>(`/api/git/${kind}`, {
        method: 'POST',
        json: { workspace: workspaceId },
      });
      toast(
        'success',
        kind === 'fetch' ? t('已获取远端更新') : kind === 'pull' ? t('拉取完成') : t('推送完成'),
      );
      bumpGit();
      bumpTree();
      await refreshAll();
    } catch (err) {
      const failure = err instanceof Error ? err.message : t('远端操作失败');
      setActionError(failure);
      toast('error', failure);
    } finally {
      setRemoteBusy(null);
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
          <div className="git-workflow-branch-wrap">
            <button
              className="git-workflow-branch-btn"
              title={t('切换分支')}
              onClick={() => setBranchMenuOpen((open) => !open)}
              disabled={busy === 'switch'}
            >
              <GitBranch size={13} />
              <span className="git-workflow-branch-name">
                {status?.branch === 'detached' ? t('detached HEAD') : status?.branch || 'Git'}
              </span>
              <ChevronDown size={11} />
            </button>
            {branchMenuOpen ? (
              <>
                <div className="git-workflow-backdrop" onClick={() => setBranchMenuOpen(false)} />
                <div className="git-workflow-branch-menu">
                  <div className="git-workflow-branch-menu-head">
                    <span>{t('本地分支')}</span>
                    {branches?.upstream ? (
                      <span className="git-workflow-upstream mono" title={t('上游分支')}>
                        {branches.upstream}
                      </span>
                    ) : null}
                  </div>
                  {(branches?.locals || []).map((branch) => (
                    <button
                      key={branch}
                      className={`git-workflow-branch-item ${branch === status?.branch ? 'is-current' : ''}`}
                      onClick={() => void switchBranch(branch)}
                      disabled={busy === 'switch'}
                    >
                      <span className="git-workflow-branch-item-name">{branch}</span>
                      {branch === status?.branch ? <Check size={12} /> : null}
                    </button>
                  ))}
                  {!branches?.locals.length ? (
                    <div className="git-workflow-branch-empty">{t('没有本地分支')}</div>
                  ) : null}
                  {branches?.current === 'detached' ? (
                    <div className="git-workflow-branch-empty">{t('处于 detached HEAD，选择分支可恢复')}</div>
                  ) : null}
                </div>
              </>
            ) : null}
          </div>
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
          {branches?.remote ? (
            <>
              <button
                className="icon-btn tiny"
                title={t('获取远端更新 (fetch)')}
                aria-label={t('获取远端更新 (fetch)')}
                disabled={remoteBusy !== null}
                onClick={() => void remoteAction('fetch')}
              >
                {remoteBusy === 'fetch' ? <Loader2 size={13} className="spin" /> : <Download size={13} />}
              </button>
              <button
                className="icon-btn tiny"
                title={branches.upstream ? t('拉取（仅快进）') : t('当前分支没有上游分支')}
                aria-label={branches.upstream ? t('拉取（仅快进）') : t('当前分支没有上游分支')}
                disabled={remoteBusy !== null || !branches.upstream}
                onClick={() => void remoteAction('pull')}
              >
                {remoteBusy === 'pull' ? <Loader2 size={13} className="spin" /> : <ArrowDown size={13} />}
              </button>
              <button
                className="icon-btn tiny"
                title={t('推送')}
                aria-label={t('推送')}
                disabled={remoteBusy !== null}
                onClick={() => void remoteAction('push')}
              >
                {remoteBusy === 'push' ? <Loader2 size={13} className="spin" /> : <ArrowUp size={13} />}
              </button>
            </>
          ) : null}
          <button className="icon-btn tiny" title={t('刷新')} aria-label={t('刷新')} onClick={() => void refreshAll()}>

            <RefreshCw size={14} className={loading ? 'spin' : ''} />
          </button>
        </div>
      </div>

      {actionError ? (
        <div className="git-workflow-error" role="alert">
          <AlertCircle size={13} />
          <div className="git-workflow-error-body">
            <strong>{t('Git 操作失败')}</strong>
            <div className="git-workflow-error-message">{actionError}</div>
          </div>
          <button className="icon-btn tiny" title={t('关闭')} onClick={() => setActionError(null)}>
            <X size={12} />
          </button>
        </div>
      ) : null}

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

        <div className="git-section git-workflow-history">
          <div className="git-section-head">
            <span>{t('最近提交')}</span>
            <span className="git-count">{commits.length}</span>
          </div>
          {commits.length ? (
            commits.map((entry) => (
              <button
                key={entry.hash}
                className="git-workflow-commit"
                title={`${entry.hash}\n${entry.author}\n${entry.date}`}
                onClick={() => void openCommitDiff(entry.hash)}
              >
                <span className="git-workflow-commit-hash mono">{entry.shortHash}</span>
                <span className="git-workflow-commit-subject">{entry.subject}</span>
                <span className="git-workflow-commit-meta mono">{shortDate(entry.date)}</span>
              </button>
            ))
          ) : (
            <div className="git-workflow-history-empty">{t('还没有提交')}</div>
          )}
        </div>
      </div>

      <div className="panel-foot">
        <CircleDot size={12} />
        <span>{status?.root ? status.root : t('点击文件查看 unified diff')}</span>
      </div>
    </div>
  );
}

function shortDate(iso: string): string {
  if (!iso) return '';
  return iso.replace('T', ' ').slice(0, 16);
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
