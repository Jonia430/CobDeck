import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ChevronDown,
  ChevronRight,
  Copy,
  Eye,
  EyeOff,
  FileSearch,
  FolderOpen,
  MousePointer2,
  RefreshCw,
  RotateCcw,
  Search,
  TerminalSquare,
  X,
} from 'lucide-react';
import type { FileContent, FindResult, FsEntry, FsList } from '@shared/types';
import { api } from '../lib/api';
import { baseName } from '../lib/format';
import { t } from '../lib/t';
import { sessionForPane, useApp } from '../store';
import { FileGlyph, Spinner } from './common';
import { MenuButton } from './Menu';

interface DirState {
  entries: FsEntry[];
  loading: boolean;
  error: string | null;
}

export function FileTree() {
  const workspaceId = useApp((s) => s.activeWorkspaceId);
  const workspace = useApp((s) => s.workspaces.find((w) => w.id === s.activeWorkspaceId));
  const showHidden = useApp((s) => s.showHidden);
  const setShowHidden = useApp((s) => s.setShowHidden);
  const treeVersion = useApp((s) => s.treeVersion);
  const openFile = useApp((s) => s.openFile);
  const toast = useApp((s) => s.toast);
  const activeSession = useApp((s) => sessionForPane(s, s.activePaneId));

  const [dirs, setDirs] = useState<Record<string, DirState>>({});
  const [expanded, setExpanded] = useState<Set<string>>(new Set(['']));
  const [filter, setFilter] = useState('');
  const [findResults, setFindResults] = useState<FindResult[] | null>(null);
  const [finding, setFinding] = useState(false);
  const [rootError, setRootError] = useState<string | null>(null);
  const expandedRef = useRef(expanded);
  expandedRef.current = expanded;

  const loadDir = useCallback(
    async (path: string, force = false) => {
      if (!workspaceId) return;
      if (!force && dirs[path] && !dirs[path].error) return;
      setDirs((prev) => ({
        ...prev,
        [path]: { entries: prev[path]?.entries || [], loading: true, error: null },
      }));
      try {
        const result = await api<FsList>(
          `/api/fs/list?workspace=${encodeURIComponent(workspaceId)}&path=${encodeURIComponent(path)}&hidden=${showHidden ? 1 : 0}`,
        );
        if (path === '') setRootError(null);
        setDirs((prev) => ({ ...prev, [path]: { entries: result.entries, loading: false, error: null } }));
      } catch (err) {
        const message = err instanceof Error ? err.message : t('读取目录失败');
        if (path === '') setRootError(message);
        setDirs((prev) => ({ ...prev, [path]: { entries: [], loading: false, error: message } }));
      }
    },
    [workspaceId, showHidden, dirs],
  );

  // Reset and load whenever workspace, visibility or filesystem generation changes.
  useEffect(() => {
    setDirs({});
    setRootError(null);
    setExpanded(new Set(['']));
    void loadDir('', true);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [workspaceId, showHidden, treeVersion]);

  useEffect(() => {
    for (const path of expandedRef.current) {
      if (path === '') continue;
      void loadDir(path, false);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [expanded, workspaceId, showHidden]);

  useEffect(() => {
    if (!filter.trim() || !workspaceId) {
      setFindResults(null);
      setFinding(false);
      return;
    }
    setFinding(true);
    const timer = setTimeout(() => {
      void api<FindResult[]>(
        `/api/fs/find?workspace=${encodeURIComponent(workspaceId)}&q=${encodeURIComponent(filter.trim())}`,
      )
        .then((results) => setFindResults(results))
        .catch(() => setFindResults([]))
        .finally(() => setFinding(false));
    }, 160);
    return () => clearTimeout(timer);
  }, [filter, workspaceId]);

  const toggleDir = (path: string) => {
    setExpanded((prev) => {
      const next = new Set(prev);
      if (next.has(path)) next.delete(path);
      else {
        next.add(path);
        if (!dirs[path]) void loadDir(path);
      }
      return next;
    });
  };

  const dragPayload = (entry: FsEntry) => {
    const payload = { path: entry.path, absPath: entry.absPath, shellPath: entry.shellPath, name: entry.name };
    return JSON.stringify(payload);
  };

  const insertPath = async (shellPath: string, label: string) => {
    if (!activeSession) {
      toast('error', t('当前没有聚焦的终端，先把鼠标移到一个窗格里'));
      return;
    }
    try {
      await api(`/api/sessions/${encodeURIComponent(activeSession.id)}/input`, {
        method: 'POST',
        json: { data: shellPath + ' ' },
      });
      toast('success', t('已插入 {name}', { name: label }));
    } catch (err) {
      toast('error', err instanceof Error ? err.message : t('插入失败'));
    }
  };

  const copyPath = async (text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      toast('success', t('已复制路径'));
    } catch {
      toast('error', t('复制失败'));
    }
  };

  const root = dirs[''];
  const totalEntries = useMemo(
    () => Object.values(dirs).reduce((sum, state) => sum + state.entries.length, 0),
    [dirs],
  );

  const renderEntry = (entry: FsEntry, depth: number) => {
    const isDir = entry.type === 'dir';
    const isOpen = expanded.has(entry.path);
    const state = dirs[entry.path];
    return (
      <div key={entry.path} className="tree-branch">
        <div
          className={`tree-row ${isDir ? 'is-dir' : ''}`}
          style={{ paddingLeft: 8 + depth * 13 }}
          draggable
          onDragStart={(event) => {
            event.dataTransfer.setData('application/x-hive-path', dragPayload(entry));
            event.dataTransfer.setData('text/plain', entry.shellPath);
            event.dataTransfer.effectAllowed = 'copy';
          }}
          onClick={() => {
            if (isDir) toggleDir(entry.path);
            else void openFile(entry.path);
          }}
          title={`${entry.absPath}\n${t('拖动到终端可插入路径')}`}
        >
          <span className="tree-chevron">
            {isDir ? isOpen ? <ChevronDown size={12} /> : <ChevronRight size={12} /> : null}
          </span>
          <FileGlyph name={entry.name} folder={isDir} open={isOpen} />
          <span className="tree-name">{entry.name}</span>
          {entry.git ? <span className={`git-badge git-${entry.git}`}>{entry.git}</span> : null}
          <span className="tree-actions">
            <MenuButton
              className="icon-btn tiny tree-menu"
              title={t('文件操作')}
              items={[
                {
                  label: t('打开'),
                  icon: isDir ? <FolderOpen size={13} /> : <FileSearch size={13} />,
                  onClick: () => (isDir ? toggleDir(entry.path) : void openFile(entry.path)),
                },
                {
                  label: t('插入路径到终端'),
                  icon: <TerminalSquare size={13} />,
                  onClick: () => void insertPath(entry.shellPath, entry.name),
                },
                {
                  label: t('复制绝对路径'),
                  icon: <Copy size={13} />,
                  onClick: () => void copyPath(entry.absPath),
                },
              ]}
            >
              <span className="tree-more">···</span>
            </MenuButton>
          </span>
        </div>
        {isDir && isOpen ? (
          <div className="tree-children">
            {state?.loading && !state.entries.length ? (
              <div className="tree-loading" style={{ paddingLeft: 26 + depth * 13 }}>
                <Spinner size={11} /> {t('读取中')}
              </div>
            ) : null}
            {state?.error ? (
              <div className="tree-error" style={{ paddingLeft: 26 + depth * 13 }}>
                {state.error}
              </div>
            ) : null}
            {state?.entries.map((child) => renderEntry(child, depth + 1))}
            {state && !state.loading && !state.error && state.entries.length === 0 ? (
              <div className="tree-empty-dir" style={{ paddingLeft: 26 + depth * 13 }}>
                {t('空目录')}
              </div>
            ) : null}
          </div>
        ) : null}
      </div>
    );
  };

  return (
    <div className="files-panel">
      <div className="panel-toolbar">
        <div className="panel-title">
          <FolderOpen size={14} />
          <span>{workspace?.name || t('文件')}</span>
          <span className="panel-count">{totalEntries}</span>
        </div>
        <div className="panel-actions">
          <button
            className={`icon-btn tiny ${showHidden ? 'on' : ''}`}
            title={showHidden ? t('隐藏点文件') : t('显示点文件')}
            aria-label={showHidden ? t('隐藏点文件') : t('显示点文件')}
            aria-pressed={showHidden}
            onClick={() => setShowHidden(!showHidden)}
          >
            {showHidden ? <Eye size={14} /> : <EyeOff size={14} />}
          </button>
          <button
            className="icon-btn tiny"
            title={t('刷新文件树')}
            aria-label={t('刷新文件树')}
            onClick={() => useApp.getState().bumpTree()}
          >
            <RefreshCw size={14} />
          </button>
        </div>
      </div>

      <div className="panel-search">
        <Search size={13} />
        <input
          value={filter}
          onChange={(event) => setFilter(event.target.value)}
          placeholder={t('按文件名搜索（Ctrl+P 快速打开）')}
          aria-label={t('按文件名搜索')}
          spellCheck={false}
        />
        {filter ? (
          <button className="icon-btn tiny" onClick={() => setFilter('')} title={t('清空')} aria-label={t('清空')}>
            <X size={12} />
          </button>
        ) : null}
      </div>

      <div className="tree-scroll">
        {rootError ? (
          <div className="panel-error">
            <strong>{t('无法读取工作区')}</strong>
            <p>{rootError}</p>
            <button className="ghost-btn" onClick={() => void loadDir('', true)}>
              <RotateCcw size={13} /> {t('重试')}
            </button>
          </div>
        ) : filter.trim() ? (
          <div className="find-results">
            {finding ? (
              <div className="tree-loading">
                <Spinner size={12} /> {t('搜索中…')}
              </div>
            ) : null}
            {findResults?.map((result) => (
              <div
                key={result.path}
                className="find-row"
                onClick={() => void openFile(result.path)}
                title={result.path}
                draggable
                onDragStart={(event) => {
                  event.dataTransfer.setData(
                    'application/x-hive-path',
                    JSON.stringify({
                      path: result.path,
                      absPath: result.absPath,
                      shellPath: result.shellPath,
                      name: result.name,
                    }),
                  );
                  event.dataTransfer.setData('text/plain', result.shellPath);
                  event.dataTransfer.effectAllowed = 'copy';
                }}
              >
                <FileGlyph name={result.name} />
                <span className="find-name">{result.name}</span>
                <span className="find-dir mono">{result.dir}</span>
              </div>
            ))}
            {!finding && findResults?.length === 0 ? <div className="tree-empty-dir">{t('没有匹配的文件')}</div> : null}
          </div>
        ) : root?.loading && !root.entries.length ? (
          <div className="tree-loading">
            <Spinner size={12} /> {t('读取工作区…')}
          </div>
        ) : (
          root?.entries.map((entry) => renderEntry(entry, 0))
        )}
      </div>

      <div className="panel-foot">
        <MousePointer2 size={12} />
        <span>{t('拖动文件到终端，插入服务端绝对路径')}</span>
      </div>
    </div>
  );
}
