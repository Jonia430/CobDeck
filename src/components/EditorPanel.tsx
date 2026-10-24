import { useEffect, useRef, useState } from 'react';
import {
  Check,
  Copy,
  FileWarning,
  GitCompareArrows,
  Maximize2,
  Minimize2,
  RotateCcw,
  Save,
  X,
} from 'lucide-react';
import { ApiError, getToken } from '../lib/api';
import { baseName, bytes, dirName } from '../lib/format';
import { t } from '../lib/t';
import { activeEditor, useApp, type EditorTab } from '../store';
import { CodeEditor } from './CodeEditor';
import { DiffView } from './DiffView';
import { ErrorBox, FileGlyph, Spinner } from './common';
import { HunkList } from './HunkList';

export function EditorPanel() {
  const editors = useApp((s) => s.editors);
  const activeId = useApp((s) => s.activeEditorId);
  const editor = useApp(activeEditor);
  const workspaceId = useApp((s) => s.activeWorkspaceId);
  const width = useApp((s) => s.editorWidth);
  const fullscreen = useApp((s) => s.editorFullscreen);
  const setWidth = useApp((s) => s.setEditorWidth);
  const activateEditor = useApp((s) => s.activateEditor);
  const closeEditor = useApp((s) => s.closeEditor);
  const setFullscreen = useApp((s) => s.setEditorFullscreen);
  const saveEditor = useApp((s) => s.saveEditor);
  const reloadEditor = useApp((s) => s.reloadEditor);
  const markDirty = useApp((s) => s.markEditorDirty);
  const toast = useApp((s) => s.toast);
  const askConfirm = useApp((s) => s.askConfirm);

  const panelRef = useRef<HTMLDivElement>(null);
  const saveRef = useRef<() => void>(() => {});
  const dragWidthRef = useRef<number | null>(null);
  const [dragWidth, setDragWidth] = useState<number | null>(null);
  const [conflict, setConflict] = useState<{ id: string; text: string } | null>(null);
  const [imageUrl, setImageUrl] = useState<string | null>(null);

  const file = editor?.file;
  const diff = editor?.diff;

  useEffect(() => {
    setConflict(null);
  }, [activeId]);

  useEffect(() => {
    if (!editor?.file?.image || !workspaceId) {
      setImageUrl(null);
      return;
    }
    let cancelled = false;
    let objectUrl: string | null = null;
    const url = new URL('/api/fs/raw', location.origin);
    url.searchParams.set('workspace', workspaceId);
    url.searchParams.set('path', editor.path);
    void fetch(url, { headers: { 'x-hive-token': getToken() } })
      .then((response) => {
        if (!response.ok) throw new Error(t('图片加载失败 ({status})', { status: response.status }));
        return response.blob();
      })
      .then((blob) => {
        if (cancelled) return;
        objectUrl = URL.createObjectURL(blob);
        setImageUrl(objectUrl);
      })
      .catch(() => setImageUrl(null));
    return () => {
      cancelled = true;
      if (objectUrl) URL.revokeObjectURL(objectUrl);
    };
  }, [editor?.path, editor?.file?.image, workspaceId]);

  const save = async (tab: EditorTab | null, force = false) => {
    if (!tab || tab.kind !== 'file' || !tab.file) return;
    try {
      await saveEditor(tab.id, tab.text, force);
      setConflict(null);
      toast('success', t('已保存'));
    } catch (err) {
      if (err instanceof ApiError && (err.code === 'CONFLICT' || err.status === 409)) {
        setConflict({ id: tab.id, text: tab.text });
        return;
      }
      toast('error', err instanceof Error ? err.message : t('保存失败'));
    }
  };

  saveRef.current = () => void save(editor);

  useEffect(() => {
    if (!editor) return;
    const handler = (event: KeyboardEvent) => {
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 's') {
        // CodeMirror owns Mod-s while it has focus; handling it here too would
        // fire two PUTs with the same etag and turn the second one into a 409.
        const target = event.target as HTMLElement | null;
        if (target?.closest('.cm-editor')) return;
        event.preventDefault();
        saveRef.current();
      }
    };
    window.addEventListener('keydown', handler, true);
    return () => window.removeEventListener('keydown', handler, true);
  }, [editor?.id, editor?.kind]);

  const requestClose = async (tab: EditorTab) => {
    if (tab.dirty) {
      const ok = await askConfirm({
        title: t('放弃未保存的修改？'),
        message: t('「{name}」有未保存的编辑，关闭后这些修改会丢失。', { name: baseName(tab.path) }),
        confirmLabel: t('放弃并关闭'),
        danger: true,
      });
      if (!ok) return;
    }
    closeEditor(tab.id);
  };

  const startResize = (event: React.PointerEvent) => {
    event.preventDefault();
    const rect = panelRef.current?.getBoundingClientRect();
    if (!rect) return;
    const max = Math.min(1100, Math.max(420, window.innerWidth * 0.68));
    const move = (e: PointerEvent) => {
      const next = Math.max(340, Math.min(max, rect.right - e.clientX));
      dragWidthRef.current = next;
      setDragWidth(next);
    };
    const up = () => {
      if (dragWidthRef.current !== null) setWidth(dragWidthRef.current);
      dragWidthRef.current = null;
      setDragWidth(null);
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', up);
    };
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', up);
  };

  if (!editor) return null;

  const title = baseName(editor.path);
  const dir = dirName(editor.path);
  const isDiff = editor.kind === 'diff';
  const commit = editor.commit ?? null;
  const headerTitle = commit?.shortHash || title;
  const actualWidth = dragWidth ?? width;
  const canSave = !isDiff && !!file && !file.binary;

  return (
    <section
      ref={panelRef}
      className={`editor-panel ${fullscreen ? 'fullscreen' : ''} ${dragWidth !== null ? 'resizing' : ''}`}
      style={fullscreen ? undefined : { width: `min(${actualWidth}px, 64vw)` }}
    >
      {!fullscreen ? <div className="editor-resizer" onPointerDown={startResize} title={t('拖动调整编辑器宽度')} /> : null}

      <div className="editor-tabs" role="tablist" aria-label={t('打开的文件')}>
        {editors.map((tab) => {
          const active = tab.id === editor.id;
          return (
            <div
              key={tab.id}
              role="tab"
              tabIndex={active ? 0 : -1}
              aria-selected={active}
              className={`editor-tab ${active ? 'active' : ''} ${tab.dirty ? 'dirty' : ''}`}
              title={`${tab.path}${tab.dirty ? ` · ${t('未保存')}` : ''}`}
              onPointerDown={() => activateEditor(tab.id)}
              onKeyDown={(event) => {
                if (event.key === 'Enter' || event.key === ' ') {
                  event.preventDefault();
                  activateEditor(tab.id);
                }
              }}
            >
              {tab.kind === 'diff' ? (
                <GitCompareArrows size={11} className="editor-tab-icon" />
              ) : (
                <FileGlyph name={baseName(tab.path)} size={11} />
              )}
              <span className="editor-tab-name">{baseName(tab.path)}</span>
              {tab.kind === 'diff' ? (
                <span className={`editor-tab-badge ${tab.staged ? 'staged' : ''}`}>{tab.staged ? 'S' : 'W'}</span>
              ) : null}
              {tab.dirty ? <span className="editor-tab-dot" aria-label={t('未保存')} /> : null}
              <button
                type="button"
                className="editor-tab-close"
                title={t('关闭')}
                onPointerDown={(event) => event.stopPropagation()}
                onClick={(event) => {
                  event.stopPropagation();
                  void requestClose(tab);
                }}
              >
                <X size={10} />
              </button>
            </div>
          );
        })}
      </div>

      <div className="editor-head">
        <div className="editor-head-main">
          {isDiff ? <GitCompareArrows size={16} className="glyph" /> : <FileGlyph name={title} size={16} />}
          <div className="editor-title-block">
            <div className="editor-title-row">
              <span className="editor-title">{headerTitle}</span>
              {isDiff ? (
                <span className={`editor-badge ${!commit && diff?.staged ? 'staged' : ''}`}>
                  {commit ? 'COMMIT DIFF' : diff?.staged ? 'STAGED DIFF' : 'UNSTAGED DIFF'}
                </span>
              ) : null}
              {editor.dirty ? <span className="editor-badge dirty">{t('未保存')}</span> : null}
            </div>
            <div className="editor-subtitle mono" title={editor.path}>
              {commit ? (
                <>
                  <span className="mono">{commit.hash.slice(0, 10)}</span>
                  <span className="editor-dot">·</span>
                  <span className="git-workflow-editor-subject">{commit.subject}</span>
                  <span className="editor-dot">·</span>
                  {commit.author}
                  <span className="editor-dot">·</span>
                  {commit.date.replace('T', ' ').slice(0, 16)}
                </>
              ) : (
                <>
                  {dir ? <span className="editor-dir">{dir}/</span> : null}
                  {title}
                  {file ? (
                    <>
                      <span className="editor-dot">·</span>
                      {t('{count} 行', { count: file.lineCount })}
                      <span className="editor-dot">·</span>
                      {bytes(file.size)}
                      <span className="editor-dot">·</span>
                      {file.language}
                    </>
                  ) : null}
                  {diff ? (
                    <>
                      <span className="editor-dot">·</span>
                      {diff.staged ? t('已暂存') : t('工作区（未暂存）')}
                    </>
                  ) : null}
                </>
              )}
            </div>
          </div>
        </div>
        <div className="editor-actions">
          {canSave ? (
            <button
              className="icon-btn"
              title={t('保存 (Ctrl+S)')}
              aria-label={t('保存 (Ctrl+S)')}
              disabled={!editor.dirty}
              onClick={() => void save(editor)}
            >
              <Save size={15} />
            </button>
          ) : null}
          <button
            className="icon-btn"
            title={fullscreen ? t('退出全屏 (Esc)') : t('全屏查看')}
            aria-label={fullscreen ? t('退出全屏 (Esc)') : t('全屏查看')}
            onClick={() => setFullscreen(!fullscreen)}
          >
            {fullscreen ? <Minimize2 size={15} /> : <Maximize2 size={15} />}
          </button>
          <button
            className="icon-btn"
            title={t('关闭')}
            aria-label={t('关闭')}
            onClick={() => void requestClose(editor)}
          >
            <X size={16} />
          </button>
        </div>
      </div>

      <div className="editor-body">
        {editor.loading ? (
          <div className="editor-loading">
            <Spinner size={16} /> {t('载入中…')}
          </div>
        ) : null}

        {editor.error ? (
          <div className="editor-pad">
            <ErrorBox title={t('无法打开文件')} message={editor.error} />
            <button className="ghost-btn" onClick={() => void reloadEditor(editor.id)}>
              <RotateCcw size={13} /> {t('重试')}
            </button>
          </div>
        ) : null}

        {!editor.loading && !editor.error && isDiff && diff ? (
          <div className="editor-diff">
            {diff.truncated ? <div className="editor-notice">{t('Diff 过长，仅显示前 2 MB。')}</div> : null}
            {!commit && workspaceId ? (
              <HunkList
                workspaceId={workspaceId}
                path={editor.path}
                staged={!!diff.staged}
                onApplied={() => void reloadEditor()}
              />
            ) : null}
            <DiffView diff={diff.diff} binary={diff.binary} />
          </div>
        ) : null}

        {!editor.loading && !editor.error && !isDiff && file ? (
          file.image ? (
            <div className="image-preview">
              {imageUrl ? <img src={imageUrl} alt={title} /> : <Spinner size={16} />}
              <div className="image-meta mono">
                {file.size ? bytes(file.size) : ''} · {t('服务器绝对路径')} {file.absPath}
              </div>
            </div>
          ) : file.binary ? (
            <div className="binary-preview">
              <FileWarning size={30} />
              <strong>{t('二进制文件')}</strong>
              <p>
                {bytes(file.size)} · {t('无法以文本显示')}
              </p>
              <button
                className="ghost-btn"
                onClick={() => {
                  void navigator.clipboard.writeText(file.absPath);
                  toast('success', t('已复制路径'));
                }}
              >
                <Copy size={13} /> {t('复制路径')}
              </button>
            </div>
          ) : (
            <>
              {file.truncated ? <div className="editor-notice">{t('文件超过 5 MB，仅载入前 5 MB。')}</div> : null}
              <CodeEditor
                key={editor.id}
                value={editor.text}
                path={editor.path}
                readonly={editor.readonly}
                reveal={editor.reveal}
                onChange={(text) => {
                  const normalize = (value: string) => value.replace(/\r\n/g, '\n');
                  markDirty(editor.id, normalize(text) !== normalize(file.text), text);
                }}
                onSave={() => void save(editor)}
              />
            </>
          )
        ) : null}
      </div>

      {conflict && conflict.id === editor.id ? (
        <div className="conflict-overlay">
          <div className="conflict-dialog">
            <div className="conflict-icon">
              <FileWarning size={18} />
            </div>
            <h3>{t('文件已被外部修改')}</h3>
            <p>
              {t('你打开之后，')}<span className="mono">{editor.path}</span>{' '}
              {t('的 mtime 或内容变了——可能是 Agent 写的。直接覆盖会丢掉它的修改。')}
            </p>
            <div className="conflict-actions">
              <button
                className="ghost-btn"
                onClick={() => {
                  setConflict(null);
                  void reloadEditor(editor.id);
                }}
              >
                <RotateCcw size={13} /> {t('重新载入')}
              </button>
              <button
                className="danger-btn"
                onClick={() => {
                  void save(editor, true);
                }}
              >
                <Check size={13} /> {t('强制覆盖')}
              </button>
              <button className="ghost-btn" onClick={() => setConflict(null)}>
                {t('取消')}
              </button>
            </div>
          </div>
        </div>
      ) : null}
    </section>
  );
}
