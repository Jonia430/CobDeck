import { useEffect, useMemo, useRef, useState } from 'react';
import {
  Activity,
  ArrowRight,
  Boxes,
  CornerDownLeft,
  File,
  FolderPlus,
  FolderTree,
  GitBranch,
  Keyboard,
  Maximize2,
  Plus,
  Search,
  Sidebar,
  Sparkles,
  SquareTerminal,
} from 'lucide-react';
import type { FindResult, SessionMeta } from '@shared/types';
import { api } from '../lib/api';
import { STATUS } from '../lib/format';
import { t } from '../lib/t';
import { activeWorkspace, collectPanes, useApp } from '../store';
import { FileGlyph, Spinner, StatusDot } from './common';

interface PaletteItem {
  id: string;
  section: string;
  label: string;
  sub?: string;
  icon: React.ReactNode;
  run: () => void;
}

export function CommandPalette() {
  const closeDialog = useApp((s) => s.closeDialog);
  const openDialog = useApp((s) => s.openDialog);
  const setDockPanel = useApp((s) => s.setDockPanel);
  const sessions = useApp((s) => s.sessions);
  const workspace = useApp((s) => activeWorkspace(s));
  const workspaceId = useApp((s) => s.activeWorkspaceId);
  const editor = useApp((s) => s.editor);
  const openFile = useApp((s) => s.openFile);
  const openSession = useApp((s) => s.openSession);
  const setSidebarOpen = useApp((s) => s.setSidebarOpen);
  const sidebarOpen = useApp((s) => s.sidebarOpen);
  const setEditorFullscreen = useApp((s) => s.setEditorFullscreen);
  const newShell = useApp((s) => s.newShell);
  const openSettings = useApp((s) => s.openSettings);
  const toast = useApp((s) => s.toast);
  const layout = useApp((s) => s.layout);
  const selectTab = useApp((s) => s.selectTab);
  const focusPane = useApp((s) => s.focusPane);

  const [query, setQuery] = useState('');
  const [files, setFiles] = useState<FindResult[]>([]);
  const [loading, setLoading] = useState(false);
  const [selected, setSelected] = useState(0);
  const inputRef = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    inputRef.current?.focus();
  }, []);

  useEffect(() => {
    if (!workspaceId || !query.trim()) {
      setFiles([]);
      setLoading(false);
      return;
    }
    setLoading(true);
    let cancelled = false;
    const timer = setTimeout(() => {
      void api<FindResult[]>(
        `/api/fs/find?workspace=${encodeURIComponent(workspaceId)}&q=${encodeURIComponent(query.trim())}&limit=30`,
      )
        .then((result) => {
          if (!cancelled) setFiles(result);
        })
        .catch(() => {
          if (!cancelled) setFiles([]);
        })
        .finally(() => {
          if (!cancelled) setLoading(false);
        });
    }, 140);
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [query, workspaceId]);

  const items = useMemo<PaletteItem[]>(() => {
    const q = query.trim().toLowerCase();
    const commands: PaletteItem[] = [
      {
        id: 'new-shell',
        section: t('命令'),
        label: t('打开新 Shell'),
        sub: t('在终端里输入 claude / codex 等命令'),
        icon: <Plus size={14} />,
        run: () =>
          void newShell({ mode: 'tab' }).catch((err: unknown) =>
            toast('error', err instanceof Error ? err.message : t('打开终端失败')),
          ),
      },
      {
        id: 'add-workspace',
        section: t('命令'),
        label: t('添加工作区'),
        icon: <FolderPlus size={14} />,
        run: () => openDialog('add-workspace'),
      },
      {
        id: 'files',
        section: t('命令'),
        label: t('打开文件面板'),
        icon: <FolderTree size={14} />,
        run: () => setDockPanel('files'),
      },
      {
        id: 'git',
        section: t('命令'),
        label: t('打开 Git 面板'),
        icon: <GitBranch size={14} />,
        run: () => setDockPanel('git'),
      },
      {
        id: 'agents',
        section: t('命令'),
        label: t('查看 Agent 状态'),
        icon: <Activity size={14} />,
        run: () => setDockPanel('agents'),
      },
      ...(editor
        ? [
            {
              id: 'fullscreen',
              section: t('命令'),
              label: editor.fullscreen ? t('退出编辑器全屏') : t('编辑器全屏'),
              icon: <Maximize2 size={14} />,
              run: () => setEditorFullscreen(!editor.fullscreen),
            },
          ]
        : []),
      {
        id: 'sidebar',
        section: t('命令'),
        label: sidebarOpen ? t('收起侧栏') : t('展开侧栏'),
        icon: <Sidebar size={14} />,
        run: () => setSidebarOpen(!sidebarOpen),
      },
      {
        id: 'settings',
        section: t('命令'),
        label: t('设置'),
        sub: t('Agent 发现 / 快捷键'),
        icon: <Keyboard size={14} />,
        run: () => openSettings('general'),
      },
    ];
    const layoutItems: PaletteItem[] = [];
    if (layout) {
      const sessionName = new Map(sessions.map((session) => [session.id, session.name]));
      for (const tab of layout.tabs) {
        const panes = tab.root ? collectPanes(tab.root) : [];
        layoutItems.push({
          id: `tab-${tab.id}`,
          section: t('布局'),
          label: tab.title,
          sub: t('标签 · {count} 个窗格', { count: panes.length }),
          icon: <Boxes size={14} />,
          run: () => selectTab(tab.id),
        });
        for (const leaf of panes) {
          const fallback = sessionName.get(leaf.sessionId) || 'shell';
          const custom = leaf.title?.trim();
          layoutItems.push({
            id: `pane-${leaf.id}`,
            section: t('布局'),
            label: custom || fallback,
            sub: custom ? t('窗格 · {tab} · {session}', { tab: tab.title, session: fallback }) : t('窗格 · {tab}', { tab: tab.title }),
            icon: <SquareTerminal size={14} />,
            run: () => {
              selectTab(tab.id);
              focusPane(leaf.id);
            },
          });
        }
      }
    }
    const agentItems: PaletteItem[] = sessions.map((session) => ({
      id: `agent-${session.id}`,
      section: t('Agents'),
      label: session.name,
      sub: `${t(STATUS[session.status].label)} · ${session.agent ? session.agent.name : session.command || 'shell'}`,
      icon: <StatusDot status={session.status} size={7} />,
      run: () => void openSession(session.id),
    }));
    const fileItems: PaletteItem[] = files.map((file) => ({
      id: `file-${file.path}`,
      section: t('文件'),
      label: file.name,
      sub: file.dir,
      icon: <FileGlyph name={file.name} size={13} />,
      run: () => void openFile(file.path),
    }));
    const filter = (item: PaletteItem) =>
      !q || item.label.toLowerCase().includes(q) || (item.sub || '').toLowerCase().includes(q);
    return [
      ...commands.filter(filter),
      ...layoutItems.filter(filter),
      ...agentItems.filter(filter),
      ...fileItems,
    ].slice(0, 40);
  }, [
    query,
    sessions,
    files,
    editor,
    sidebarOpen,
    layout,
    openDialog,
    setDockPanel,
    setSidebarOpen,
    setEditorFullscreen,
    openSession,
    openFile,
    newShell,
    openSettings,
    toast,
    selectTab,
    focusPane,
  ]);

  useEffect(() => {
    setSelected(0);
  }, [query]);

  useEffect(() => {
    const el = listRef.current?.querySelector<HTMLElement>(`[data-index="${selected}"]`);
    el?.scrollIntoView({ block: 'nearest' });
  }, [selected]);

  const runItem = (item: PaletteItem) => {
    closeDialog();
    setTimeout(item.run, 0);
  };

  const onKeyDown = (event: React.KeyboardEvent) => {
    if (event.key === 'ArrowDown') {
      event.preventDefault();
      setSelected((value) => Math.min(items.length - 1, value + 1));
    } else if (event.key === 'ArrowUp') {
      event.preventDefault();
      setSelected((value) => Math.max(0, value - 1));
    } else if (event.key === 'Enter') {
      event.preventDefault();
      if (items[selected]) runItem(items[selected]);
    } else if (event.key === 'Escape') {
      closeDialog();
    }
  };

  let lastSection = '';

  return (
    <div className="palette-backdrop" onPointerDown={closeDialog}>
      <div className="palette" onPointerDown={(event) => event.stopPropagation()}>
        <div className="palette-input">
          <Search size={16} />
          <input
            ref={inputRef}
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            onKeyDown={onKeyDown}
            placeholder={t('搜索文件、Agent 或命令…')}
            spellCheck={false}
          />
          {loading ? <Spinner size={14} /> : <span className="palette-workspace mono">{workspace?.name || ''}</span>}
        </div>
        <div className="palette-list" ref={listRef}>
          {items.map((item, index) => {
            const header = item.section !== lastSection ? item.section : null;
            lastSection = item.section;
            return (
              <div key={item.id}>
                {header ? <div className="palette-section">{header}</div> : null}
                <button
                  type="button"
                  data-index={index}
                  className={`palette-item ${index === selected ? 'active' : ''}`}
                  onPointerMove={() => setSelected(index)}
                  onClick={() => runItem(item)}
                >
                  <span className="palette-icon">{item.icon}</span>
                  <span className="palette-label">{item.label}</span>
                  {item.sub ? <span className="palette-sub mono">{item.sub}</span> : null}
                  {index === selected ? <CornerDownLeft size={13} className="palette-enter" /> : null}
                </button>
              </div>
            );
          })}
          {!items.length && !loading ? <div className="palette-empty">{t('没有结果')}</div> : null}
        </div>
        <div className="palette-foot">
          <span>
            <kbd>↑↓</kbd> {t('选择')}
          </span>
          <span>
            <kbd>↵</kbd> {t('打开')}
          </span>
          <span>
            <kbd>Esc</kbd> {t('关闭')}
          </span>
          <span className="palette-foot-right">
            <Boxes size={12} /> HIVE COMMAND
          </span>
        </div>
      </div>
    </div>
  );
}

// Reserved for future agent-preview rendering.
void Sparkles;
void ArrowRight;
void File;
