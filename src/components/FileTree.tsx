import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ChevronDown,
  ChevronRight,
  Copy,
  Download,
  Eye,
  EyeOff,
  FilePlus,
  FileSearch,
  FolderOpen,
  FolderPlus,
  MousePointer2,
  Pencil,
  Plus,
  RefreshCw,
  RotateCcw,
  Search,
  TerminalSquare,
  Trash2,
  Upload,
  X,
} from 'lucide-react';
import type { FindResult, FsEntry, FsList } from '@shared/types';
import { ApiError, api, getToken } from '../lib/api';
import { dirName } from '../lib/format';
import { t } from '../lib/t';
import { sessionForPane, useApp } from '../store';
import { FileGlyph, Spinner } from './common';
import { Modal } from './Dialogs';
import { ContextMenu, MenuButton, type MenuItem } from './Menu';

interface DirState {
  entries: FsEntry[];
  loading: boolean;
  error: string | null;
}

type TreeTarget = { kind: 'root' } | { kind: 'entry'; entry: FsEntry };

interface FilePromptState {
  kind: 'file' | 'dir' | 'rename';
  dir: string;
  entry: FsEntry | null;
  title: string;
  label: string;
  confirmLabel: string;
  value: string;
}

interface UploadState {
  name: string;
  index: number;
  total: number;
  percent: number;
}

interface SaveWritable {
  write(data: Uint8Array): Promise<void>;
  close(): Promise<void>;
  abort?: () => Promise<void>;
}

interface SaveHandle {
  createWritable(): Promise<SaveWritable>;
}

interface SavePickerWindow {
  showSaveFilePicker?: (options?: { suggestedName?: string }) => Promise<SaveHandle>;
}

function joinRel(dir: string, name: string): string {
  return dir ? `${dir}/${name}` : name;
}

function errorText(err: unknown, fallback: string): string {
  return err instanceof Error && err.message ? err.message : fallback;
}

function uploadRequest(
  workspaceId: string,
  dir: string,
  file: File,
  overwrite: boolean,
  onProgress: (percent: number) => void,
): Promise<void> {
  return new Promise((resolve, reject) => {
    const params = new URLSearchParams({ workspace: workspaceId, path: dir, name: file.name });
    if (overwrite) params.set('overwrite', '1');
    const xhr = new XMLHttpRequest();
    xhr.open('POST', `/api/fs/upload?${params.toString()}`);
    xhr.setRequestHeader('x-hive-token', getToken());
    xhr.upload.onprogress = (event) => {
      if (event.lengthComputable && event.total > 0) {
        onProgress(Math.max(0, Math.min(100, Math.round((event.loaded / event.total) * 100))));
      }
    };
    xhr.onload = () => {
      let body: Record<string, unknown> = {};
      try {
        body = JSON.parse(xhr.responseText || '{}') as Record<string, unknown>;
      } catch {
        body = {};
      }
      if (xhr.status >= 200 && xhr.status < 300) {
        resolve();
        return;
      }
      const message = typeof body.error === 'string' ? body.error : t('上传失败');
      reject(new ApiError(xhr.status, message, body));
    };
    xhr.onerror = () => reject(new ApiError(0, t('网络错误'), { code: 'NETWORK' }));
    xhr.onabort = () => reject(new ApiError(0, t('上传已取消'), { code: 'ABORTED' }));
    xhr.send(file);
  });
}

export function FileTree() {
  const workspaceId = useApp((s) => s.activeWorkspaceId);
  const workspace = useApp((s) => s.workspaces.find((w) => w.id === s.activeWorkspaceId));
  const showHidden = useApp((s) => s.showHidden);
  const setShowHidden = useApp((s) => s.setShowHidden);
  const treeVersion = useApp((s) => s.treeVersion);
  const openFile = useApp((s) => s.openFile);
  const toast = useApp((s) => s.toast);
  const askConfirm = useApp((s) => s.askConfirm);
  const handleFileTreeChange = useApp((s) => s.handleFileTreeChange);
  const activeSession = useApp((s) => sessionForPane(s, s.activePaneId));

  const [dirs, setDirs] = useState<Record<string, DirState>>({});
  const [expanded, setExpanded] = useState<Set<string>>(new Set(['']));
  const [filter, setFilter] = useState('');
  const [findResults, setFindResults] = useState<FindResult[] | null>(null);
  const [finding, setFinding] = useState(false);
  const [rootError, setRootError] = useState<string | null>(null);
  const [context, setContext] = useState<{ x: number; y: number; target: TreeTarget } | null>(null);
  const [prompt, setPrompt] = useState<FilePromptState | null>(null);
  const [promptBusy, setPromptBusy] = useState(false);
  const [promptError, setPromptError] = useState<string | null>(null);
  const [upload, setUpload] = useState<UploadState | null>(null);
  const expandedRef = useRef(expanded);
  expandedRef.current = expanded;
  const fileInputRef = useRef<HTMLInputElement>(null);
  const uploadTargetRef = useRef('');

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

  const expandDir = (path: string) => {
    setExpanded((prev) => {
      if (prev.has(path)) return prev;
      const next = new Set(prev);
      next.add(path);
      return next;
    });
  };

  const dropDirsUnder = (path: string) => {
    setDirs((prev) => {
      const next: Record<string, DirState> = {};
      for (const [key, value] of Object.entries(prev)) {
        if (key === path || key.startsWith(`${path}/`)) continue;
        next[key] = value;
      }
      return next;
    });
  };

  const remapExpanded = (from: string, to: string) => {
    setExpanded((prev) => {
      const next = new Set<string>();
      for (const path of prev) {
        if (path === from || path.startsWith(`${from}/`)) next.add(to + path.slice(from.length));
        else next.add(path);
      }
      return next;
    });
  };

  const removeExpandedUnder = (path: string) => {
    setExpanded((prev) => {
      const next = new Set<string>();
      for (const p of prev) {
        if (p === path || p.startsWith(`${path}/`)) continue;
        next.add(p);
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

  const targetDirFor = (target: TreeTarget): string => {
    if (target.kind === 'root') return '';
    return target.entry.type === 'dir' ? target.entry.path : dirName(target.entry.path);
  };

  const openCreate = (kind: 'file' | 'dir', dir: string) => {
    const isFile = kind === 'file';
    setPrompt({
      kind,
      dir,
      entry: null,
      title: isFile ? t('新建文件') : t('新建目录'),
      label: isFile ? t('文件名') : t('目录名'),
      confirmLabel: t('创建'),
      value: '',
    });
    setPromptError(null);
  };

  const openRename = async (entry: FsEntry) => {
    const state = useApp.getState();
    const editor = state.editors.find((tab) => tab.id === state.activeEditorId) ?? null;
    const affectsEditor =
      !!editor && editor.kind === 'file' && (editor.path === entry.path || editor.path.startsWith(`${entry.path}/`));
    if (affectsEditor && editor?.dirty) {
      const proceed = await askConfirm({
        title: t('重命名会影响打开的文件'),
        message: t('该文件有未保存的修改，重命名后会重新载入磁盘内容，未保存的修改会丢失。'),
        confirmLabel: t('继续重命名'),
        danger: true,
      });
      if (!proceed) return;
    }
    setPrompt({
      kind: 'rename',
      dir: dirName(entry.path),
      entry,
      title: t('重命名 {name}', { name: entry.name }),
      label: t('新名称'),
      confirmLabel: t('重命名'),
      value: entry.name,
    });
    setPromptError(null);
  };

  const submitPrompt = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!prompt || promptBusy || !workspaceId) return;
    const name = prompt.value.trim();
    if (!name) {
      setPromptError(t('文件名不能为空'));
      return;
    }
    if (/[\\/]/.test(name)) {
      setPromptError(t('文件名不能包含 / 或 \\'));
      return;
    }
    setPromptBusy(true);
    setPromptError(null);
    try {
      if (prompt.kind === 'rename' && prompt.entry) {
        const entry = prompt.entry;
        const to = joinRel(prompt.dir, name);
        if (to === entry.path) {
          setPrompt(null);
          return;
        }
        const result = await api<{ ok: boolean; to: string; absPath: string }>('/api/fs/rename', {
          method: 'POST',
          json: { workspace: workspaceId, from: entry.path, to },
        });
        if (entry.type === 'dir') {
          dropDirsUnder(entry.path);
          remapExpanded(entry.path, result.to);
        }
        const change = handleFileTreeChange(entry.path, result.to, result.absPath);
        await loadDir(prompt.dir, true);
        toast('success', t('已重命名为 {name}', { name }));
        if (change === 'updated') toast('info', t('打开的文件路径已更新'));
      } else if (prompt.kind === 'dir') {
        await api('/api/fs/mkdir', {
          method: 'POST',
          json: { workspace: workspaceId, path: joinRel(prompt.dir, name) },
        });
        await loadDir(prompt.dir, true);
        toast('success', t('已创建目录 {name}', { name }));
      } else {
        await api('/api/fs/touch', {
          method: 'POST',
          json: { workspace: workspaceId, path: joinRel(prompt.dir, name) },
        });
        await loadDir(prompt.dir, true);
        toast('success', t('已创建文件 {name}', { name }));
      }
      setPrompt(null);
    } catch (err) {
      setPromptError(errorText(err, t('操作失败')));
    } finally {
      setPromptBusy(false);
    }
  };

  const requestDelete = async (entry: FsEntry) => {
    if (!workspaceId) return;
    const isDir = entry.type === 'dir';
    const state = useApp.getState();
    const editor = state.editors.find((tab) => tab.id === state.activeEditorId) ?? null;
    const affectsEditor =
      !!editor && editor.kind === 'file' && (editor.path === entry.path || editor.path.startsWith(`${entry.path}/`));
    const message = `${isDir ? t('目录及其内容会被永久删除。此操作不可撤销。') : t('文件将被永久删除。此操作不可撤销。')}${
      affectsEditor && editor?.dirty ? `\n${t('该文件在编辑器中有未保存的修改，删除后这些修改会丢失。')}` : ''
    }`;
    const ok = await askConfirm({
      title: t('删除 {name}？', { name: entry.name }),
      message,
      confirmLabel: t('删除'),
      danger: true,
    });
    if (!ok) return;
    try {
      await api('/api/fs', {
        method: 'DELETE',
        json: { workspace: workspaceId, path: entry.path, recursive: isDir },
      });
      if (isDir) {
        dropDirsUnder(entry.path);
        removeExpandedUnder(entry.path);
      }
      const change = handleFileTreeChange(entry.path, null);
      await loadDir(dirName(entry.path), true);
      toast('success', t('已删除 {name}', { name: entry.name }));
      if (change === 'closed') toast('info', t('打开的文件已被删除，编辑器已关闭'));
    } catch (err) {
      toast('error', t('删除失败：{error}', { error: errorText(err, t('删除失败')) }));
    }
  };

  const startUpload = (dir: string) => {
    if (upload) return;
    uploadTargetRef.current = dir;
    fileInputRef.current?.click();
  };

  const uploadFiles = async (event: React.ChangeEvent<HTMLInputElement>) => {
    const files = Array.from(event.target.files || []);
    event.target.value = '';
    if (!files.length || !workspaceId) return;
    const dir = uploadTargetRef.current;
    let uploaded = 0;
    let uploadedName = '';
    for (let index = 0; index < files.length; index += 1) {
      const file = files[index];
      const progress = (percent: number) => setUpload({ name: file.name, index: index + 1, total: files.length, percent });
      progress(0);
      try {
        try {
          await uploadRequest(workspaceId, dir, file, false, progress);
        } catch (err) {
          if (!(err instanceof ApiError) || err.code !== 'EXISTS') throw err;
          const overwrite = await askConfirm({
            title: t('覆盖已有文件？'),
            message: t('{name} 已存在。上传会覆盖它。', { name: file.name }),
            confirmLabel: t('覆盖'),
            danger: true,
          });
          if (!overwrite) continue;
          await uploadRequest(workspaceId, dir, file, true, progress);
        }
        uploaded += 1;
        uploadedName = file.name;
      } catch (err) {
        toast('error', t('上传 {name} 失败：{error}', { name: file.name, error: errorText(err, t('上传失败')) }));
      }
    }
    setUpload(null);
    if (!uploaded) return;
    await loadDir(dir, true);
    if (dir) expandDir(dir);
    toast('success', uploaded === 1 ? t('已上传 {name}', { name: uploadedName }) : t('已上传 {count} 个文件', { count: uploaded }));
  };

  const downloadEntry = async (entry: FsEntry) => {
    if (!workspaceId) return;
    const pickerWindow = window as unknown as SavePickerWindow;
    let handle: SaveHandle | null = null;
    if (pickerWindow.showSaveFilePicker) {
      try {
        handle = await pickerWindow.showSaveFilePicker.call(window, { suggestedName: entry.name });
      } catch (err) {
        if (err instanceof DOMException && err.name === 'AbortError') return;
        handle = null;
      }
    }
    try {
      const url = `/api/fs/download?workspace=${encodeURIComponent(workspaceId)}&path=${encodeURIComponent(entry.path)}`;
      const response = await fetch(url, { headers: { 'x-hive-token': getToken() } });
      if (!response.ok) {
        let body: Record<string, unknown> = {};
        try {
          body = (await response.json()) as Record<string, unknown>;
        } catch {
          body = {};
        }
        const message = typeof body.error === 'string' ? body.error : t('下载失败 ({status})', { status: response.status });
        throw new ApiError(response.status, message, body);
      }
      if (handle && response.body) {
        const writable = await handle.createWritable();
        const reader = response.body.getReader();
        try {
          for (;;) {
            const { done, value } = await reader.read();
            if (done) break;
            if (value) await writable.write(value);
          }
          await writable.close();
        } catch (err) {
          await writable.abort?.().catch(() => {});
          throw err;
        }
        toast('success', t('已下载 {name}', { name: entry.name }));
        return;
      }
      // Fallback for browsers without the File System Access API. Note: this
      // path buffers the file in memory; the server still streams it.
      const blob = await response.blob();
      const objectUrl = URL.createObjectURL(blob);
      const link = document.createElement('a');
      link.href = objectUrl;
      link.download = entry.name;
      document.body.appendChild(link);
      link.click();
      link.remove();
      setTimeout(() => URL.revokeObjectURL(objectUrl), 10_000);
      toast('success', t('下载已开始'));
    } catch (err) {
      toast('error', t('下载失败：{error}', { error: errorText(err, t('下载失败')) }));
    }
  };

  const buildMenuItems = (target: TreeTarget): MenuItem[] => {
    const items: MenuItem[] = [];
    const busy = upload !== null;
    if (target.kind === 'entry') {
      const entry = target.entry;
      const isDir = entry.type === 'dir';
      items.push({
        label: t('打开'),
        icon: isDir ? <FolderOpen size={13} /> : <FileSearch size={13} />,
        onClick: () => (isDir ? toggleDir(entry.path) : void openFile(entry.path)),
      });
      items.push({
        label: t('插入路径到终端'),
        icon: <TerminalSquare size={13} />,
        onClick: () => void insertPath(entry.shellPath, entry.name),
      });
      items.push({
        label: t('复制绝对路径'),
        icon: <Copy size={13} />,
        onClick: () => void copyPath(entry.absPath),
      });
      items.push({ label: '', separator: true, onClick: () => {} });
    }
    const dir = targetDirFor(target);
    items.push({
      label: t('新建文件'),
      icon: <FilePlus size={13} />,
      disabled: busy,
      onClick: () => openCreate('file', dir),
    });
    items.push({
      label: t('新建目录'),
      icon: <FolderPlus size={13} />,
      disabled: busy,
      onClick: () => openCreate('dir', dir),
    });
    items.push({
      label: t('上传文件'),
      icon: <Upload size={13} />,
      disabled: busy,
      onClick: () => startUpload(dir),
    });
    if (target.kind === 'entry') {
      items.push({ label: '', separator: true, onClick: () => {} });
      items.push({
        label: t('重命名'),
        icon: <Pencil size={13} />,
        disabled: busy,
        onClick: () => void openRename(target.entry),
      });
      items.push({
        label: t('删除'),
        icon: <Trash2 size={13} />,
        danger: true,
        disabled: busy,
        onClick: () => void requestDelete(target.entry),
      });
      if (target.entry.type !== 'dir') {
        items.push({
          label: t('下载'),
          icon: <Download size={13} />,
          onClick: () => void downloadEntry(target.entry),
        });
      }
    }
    return items;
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
          onContextMenu={(event) => {
            event.preventDefault();
            event.stopPropagation();
            setContext({ x: event.clientX, y: event.clientY, target: { kind: 'entry', entry } });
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
              items={buildMenuItems({ kind: 'entry', entry })}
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
          <MenuButton
            className="icon-btn tiny"
            title={t('新建')}
            items={buildMenuItems({ kind: 'root' })}
          >
            <Plus size={14} />
          </MenuButton>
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

      {upload ? (
        <div className="file-ops-progress" role="status" aria-live="polite">
          <Upload size={12} />
          <span className="file-ops-progress-name" title={upload.name}>
            {upload.name}
          </span>
          <span className="file-ops-progress-count">
            {upload.index}/{upload.total}
          </span>
          <span className="file-ops-progress-track">
            <span style={{ width: `${upload.percent}%` }} />
          </span>
          <span className="file-ops-progress-pct">{upload.percent}%</span>
        </div>
      ) : null}

      <div
        className="tree-scroll"
        onContextMenu={(event) => {
          event.preventDefault();
          setContext({ x: event.clientX, y: event.clientY, target: { kind: 'root' } });
        }}
      >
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

      <input ref={fileInputRef} type="file" multiple hidden onChange={(event) => void uploadFiles(event)} />

      {context ? (
        <ContextMenu
          x={context.x}
          y={context.y}
          items={buildMenuItems(context.target)}
          onClose={() => setContext(null)}
        />
      ) : null}

      {prompt ? (
        <Modal
          onClose={() => {
            if (!promptBusy) setPrompt(null);
          }}
        >
          <form className="dialog file-ops-dialog" onSubmit={submitPrompt}>
            <div className="dialog-head">
              <div>
                <div className="dialog-eyebrow">FILES</div>
                <h2>{prompt.title}</h2>
              </div>
              <button type="button" className="icon-btn" disabled={promptBusy} onClick={() => setPrompt(null)}>
                <X size={16} />
              </button>
            </div>
            <p className="dialog-desc">
              {prompt.kind === 'rename'
                ? t('输入新的名称；文件会立即重命名。')
                : t('名称相对于当前目录，不能包含路径分隔符。')}
            </p>
            <label className="field">
              <span>{prompt.label}</span>
              <input
                autoFocus
                className="mono"
                value={prompt.value}
                onChange={(event) => setPrompt({ ...prompt, value: event.target.value })}
                placeholder={prompt.kind === 'file' ? 'notes.md' : prompt.kind === 'dir' ? 'src' : prompt.value}
                spellCheck={false}
              />
            </label>
            {promptError ? <div className="form-error">{promptError}</div> : null}
            <div className="dialog-actions">
              <button type="button" className="ghost-btn" disabled={promptBusy} onClick={() => setPrompt(null)}>
                {t('取消')}
              </button>
              <button type="submit" className="primary-btn" disabled={promptBusy || !prompt.value.trim()}>
                {promptBusy ? t('处理中…') : prompt.confirmLabel}
              </button>
            </div>
          </form>
        </Modal>
      ) : null}
    </div>
  );
}
