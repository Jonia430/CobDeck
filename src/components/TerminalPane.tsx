import { useEffect, useRef, useState } from 'react';
import { Terminal } from '@xterm/xterm';
import { FitAddon } from '@xterm/addon-fit';
import { SearchAddon } from '@xterm/addon-search';
import { Unicode11Addon } from '@xterm/addon-unicode11';
import { WebLinksAddon } from '@xterm/addon-web-links';
import '@xterm/xterm/css/xterm.css';
import {
  Activity,
  AlertTriangle,
  CaseSensitive,
  ChevronDown,
  ChevronUp,
  Copy,
  Eraser,
  GripVertical,
  MoreHorizontal,
  Pencil,
  Power,
  RotateCcw,
  Search,
  SplitSquareHorizontal,
  SplitSquareVertical,
  X,
} from 'lucide-react';
import type { TermServerMessage } from '@shared/types';
import { api, wsUrl } from '../lib/api';
import { translateError } from '../lib/i18n';
import { useLongPress } from '../lib/hooks';
import { matchesChord } from '../lib/keys';
import { STATUS, duration, shortDuration } from '../lib/format';
import { getLanguage, t } from '../lib/t';
import { collectPanes, useApp } from '../store';
import { StatusDot, useNow } from './common';
import { ContextMenu, type MenuItem } from './Menu';

const TERM_THEME = {
  background: '#080a0d',
  foreground: '#d6dbe2',
  cursor: '#c8f56a',
  cursorAccent: '#080a0d',
  selectionBackground: '#2a3a1f',
  selectionForeground: '#f2ffe0',
  black: '#151a20',
  red: '#ff6b6b',
  green: '#8bd49c',
  yellow: '#e6c07b',
  blue: '#7aa2f7',
  magenta: '#bb9af7',
  cyan: '#7dcfff',
  white: '#c8d0da',
  brightBlack: '#4a5566',
  brightRed: '#ff8787',
  brightGreen: '#a9e6b8',
  brightYellow: '#f2d29b',
  brightBlue: '#9ab8ff',
  brightMagenta: '#d0b5ff',
  brightCyan: '#a4e4ff',
  brightWhite: '#eef3f8',
};

interface PathDragPayload {
  path: string;
  absPath: string;
  shellPath: string;
  name: string;
}

export function TerminalPane({
  paneId,
  sessionId,
  active,
  paneTitle,
}: {
  paneId: string;
  sessionId: string;
  active: boolean;
  paneTitle?: string;
}) {
  const session = useApp((s) => s.sessions.find((x) => x.id === sessionId));
  const fontSize = useApp((s) => s.fontSize);
  const focusPane = useApp((s) => s.focusPane);
  const newShell = useApp((s) => s.newShell);
  const closePane = useApp((s) => s.closePane);
  const renamePane = useApp((s) => s.renamePane);
  const swapPanes = useApp((s) => s.swapPanes);
  const restartSession = useApp((s) => s.restartSession);
  const killSession = useApp((s) => s.killSession);
  const clearAgent = useApp((s) => s.clearAgent);
  const patchSession = useApp((s) => s.patchSession);
  const askConfirm = useApp((s) => s.askConfirm);
  const toast = useApp((s) => s.toast);
  const now = useNow(1000);

  const hostRef = useRef<HTMLDivElement>(null);
  const paneRootRef = useRef<HTMLDivElement>(null);
  const paneHeadRef = useRef<HTMLDivElement>(null);
  const paneNameRef = useRef<HTMLSpanElement>(null);
  const termRef = useRef<Terminal | null>(null);
  const fitRef = useRef<FitAddon | null>(null);
  const searchRef = useRef<SearchAddon | null>(null);
  const wsRef = useRef<WebSocket | null>(null);
  const renameCancelled = useRef(false);
  const [connection, setConnection] = useState<'connecting' | 'open' | 'closed'>('connecting');
  const [restoring, setRestoring] = useState(true);
  const [searchOpen, setSearchOpen] = useState(false);
  const [searchText, setSearchText] = useState('');
  const [caseSensitive, setCaseSensitive] = useState(false);
  const [searchCount, setSearchCount] = useState('');
  const [dragOver, setDragOver] = useState(false);
  const [swapOver, setSwapOver] = useState(false);
  const [editingName, setEditingName] = useState(false);
  const [nameDraft, setNameDraft] = useState('');
  const [contextMenu, setContextMenu] = useState<{
    x: number;
    y: number;
    touch: boolean;
    returnFocus: HTMLElement | null;
  } | null>(null);
  const beginRenameRef = useRef<() => void>(() => {});

  const openPaneMenu = (x: number, y: number, touch: boolean) => {
    const active = document.activeElement as HTMLElement | null;
    const returnFocus =
      active && paneRootRef.current?.contains(active) ? active : paneNameRef.current;
    focusPane(paneId);
    setContextMenu({ x, y, touch, returnFocus });
  };
  const openPaneMenuRef = useRef(openPaneMenu);
  openPaneMenuRef.current = openPaneMenu;

  // Touch / pen long press on the pane title only. The xterm body is untouched,
  // so terminal text selection and the browser paste callout keep working.
  const longPress = useLongPress({
    onLongPress: ({ x, y, target }) => {
      if (!paneRootRef.current?.contains(target)) return;
      paneNameRef.current?.focus({ preventScroll: true });
      openPaneMenuRef.current(x, y, true);
    },
  });

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented) return;
      if (event.ctrlKey || event.altKey || event.metaKey) return;
      const root = paneRootRef.current;
      const active = document.activeElement as HTMLElement | null;
      if (!root || !active || !root.contains(active)) return;
      if (active.closest('.term-search, .pane-name-input, .popmenu, .modal-backdrop, .palette-backdrop, .settings-screen')) return;
      if (event.key === 'F2') {
        event.preventDefault();
        event.stopPropagation();
        beginRenameRef.current();
        return;
      }
      if ((event.key === 'F10' && event.shiftKey) || event.key === 'ContextMenu') {
        event.preventDefault();
        event.stopPropagation();
        const rect = paneHeadRef.current?.getBoundingClientRect();
        openPaneMenuRef.current((rect?.left ?? 16) + 12, (rect?.bottom ?? 120) + 2, false);
      }
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, []);

  const sendInput = (text: string) => {
    if (!text) return;
    const ws = wsRef.current;
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify({ t: 'input', data: text }));
    } else {
      void api(`/api/sessions/${encodeURIComponent(sessionId)}/input`, { method: 'POST', json: { data: text } }).catch(
        (err: unknown) => toast('error', err instanceof Error ? err.message : t('发送失败')),
      );
    }
  };

  useEffect(() => {
    const host = hostRef.current;
    if (!host) return;
    const term = new Terminal({
      cols: 100,
      rows: 30,
      fontSize: useApp.getState().fontSize,
      fontFamily: "'JetBrains Mono', 'Cascadia Mono', 'SFMono-Regular', Consolas, 'Liberation Mono', monospace",
      fontWeight: '400',
      fontWeightBold: '600',
      lineHeight: 1.16,
      letterSpacing: 0,
      cursorBlink: true,
      cursorStyle: 'bar',
      scrollback: 5000,
      theme: TERM_THEME,
      allowProposedApi: true,
      macOptionIsMeta: true,
      rightClickSelectsWord: true,
      convertEol: false,
      smoothScrollDuration:
        typeof window !== 'undefined' &&
        typeof window.matchMedia === 'function' &&
        window.matchMedia('(prefers-reduced-motion: reduce)').matches
          ? 0
          : 80,
    });
    const fit = new FitAddon();
    const search = new SearchAddon();
    const unicode = new Unicode11Addon();
    term.loadAddon(fit);
    term.loadAddon(search);
    term.loadAddon(unicode);
    try {
      term.unicode.activeVersion = '11';
    } catch {
      /* unicode addon not available */
    }
    term.loadAddon(
      new WebLinksAddon((_event, uri) => {
        window.open(uri, '_blank', 'noopener,noreferrer');
      }),
    );
    term.open(host);
    termRef.current = term;
    fitRef.current = fit;
    searchRef.current = search;
    try {
      search.onDidChangeResults((result) => {
        setSearchCount(result.resultCount ? `${result.resultIndex + 1}/${result.resultCount}` : '0/0');
      });
    } catch {
      /* older addon */
    }

    const dataDisposable = term.onData((data) => sendInput(data));

    term.attachCustomKeyEventHandler((event) => {
      if (event.type !== 'keydown') return true;
      const key = event.key.toLowerCase();
      if (event.ctrlKey && event.shiftKey && key === 'c' && term.hasSelection()) {
        void navigator.clipboard.writeText(term.getSelection());
        return false;
      }
      if (event.ctrlKey && event.shiftKey && key === 'v') {
        void navigator.clipboard
          .readText()
          .then((text) => sendInput(text))
          .catch(() => toast('error', t('读取剪贴板失败')));
        return false;
      }
      if (matchesChord(event, useApp.getState().settings.shortcuts.search)) {
        setSearchOpen(true);
        return false;
      }
      return true;
    });

    let lastCols = 0;
    let lastRows = 0;
    let resizeTimer: ReturnType<typeof setTimeout> | null = null;
    const fitNow = () => {
      try {
        fit.fit();
      } catch {
        /* hidden pane */
      }
      const cols = term.cols;
      const rows = term.rows;
      if (cols !== lastCols || rows !== lastRows) {
        lastCols = cols;
        lastRows = rows;
        const ws = wsRef.current;
        if (ws && ws.readyState === WebSocket.OPEN) {
          ws.send(JSON.stringify({ t: 'resize', cols, rows }));
        }
      }
    };
    const ro = new ResizeObserver(() => {
      if (resizeTimer) clearTimeout(resizeTimer);
      resizeTimer = setTimeout(fitNow, 110);
    });
    ro.observe(host);
    requestAnimationFrame(fitNow);

    let closed = false;
    let retry = 0;
    let reconnectTimer: ReturnType<typeof setTimeout> | null = null;

    const connect = () => {
      if (closed) return;
      setConnection('connecting');
      const ws = new WebSocket(wsUrl('/ws/term', { session: sessionId }));
      wsRef.current = ws;
      ws.onopen = () => {
        if (closed) return;
        retry = 0;
        setConnection('open');
        fitNow();
        ws.send(JSON.stringify({ t: 'attach', cols: term.cols, rows: term.rows }));
      };
      ws.onmessage = (event) => {
        let message: TermServerMessage;
        try {
          message = JSON.parse(String(event.data)) as TermServerMessage;
        } catch {
          return;
        }
        if (message.t === 'snapshot') {
          term.reset();
          term.write(message.data, () => {
            term.scrollToBottom();
            setRestoring(false);
          });
          patchSession(message.meta);
          return;
        }
        if (message.t === 'data') {
          term.write(message.data);
          return;
        }
        if (message.t === 'reset') {
          term.reset();
          setRestoring(true);
          return;
        }
        if (message.t === 'status') {
          patchSession(message.meta);
          return;
        }
        if (message.t === 'exit') {
          patchSession(message.meta);
          setRestoring(false);
          return;
        }
        if (message.t === 'error') {
          toast('error', translateError(getLanguage(), message.code, message.params) ?? message.message);
        }
      };
      ws.onclose = () => {
        if (closed) return;
        setConnection('closed');
        wsRef.current = null;
        setRestoring(false);
        const delay = Math.min(15_000, 700 * 2 ** Math.min(retry, 5));
        retry += 1;
        reconnectTimer = setTimeout(connect, delay);
      };
      ws.onerror = () => {
        ws.close();
      };
    };
    connect();

    return () => {
      closed = true;
      dataDisposable.dispose();
      if (resizeTimer) clearTimeout(resizeTimer);
      if (reconnectTimer) clearTimeout(reconnectTimer);
      ro.disconnect();
      const ws = wsRef.current;
      if (ws) {
        ws.onclose = null;
        ws.close();
      }
      wsRef.current = null;
      term.dispose();
      termRef.current = null;
      fitRef.current = null;
      searchRef.current = null;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sessionId]);

  useEffect(() => {
    if (!active) return;
    const timer = setTimeout(() => {
      const term = termRef.current;
      if (!term) return;
      const activeEl = document.activeElement as HTMLElement | null;
      if (activeEl && (activeEl.tagName === 'INPUT' || activeEl.tagName === 'TEXTAREA' || activeEl.isContentEditable)) return;
      // Keyboard tab navigation keeps focus in the tab strip; do not steal it.
      if (activeEl?.closest('.tabstrip, .popmenu')) return;
      term.focus();
    }, 30);
    return () => clearTimeout(timer);
  }, [active]);

  useEffect(() => {
    const term = termRef.current;
    if (!term) return;
    term.options.fontSize = fontSize;
    requestAnimationFrame(() => {
      try {
        fitRef.current?.fit();
      } catch {
        /* ignore */
      }
    });
  }, [fontSize]);

  useEffect(() => {
    if (!searchOpen) return;
    const timer = setTimeout(() => {
      if (searchText) doSearch(searchText, false);
    }, 30);
    return () => clearTimeout(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [searchOpen]);

  const doSearch = (text: string, backwards: boolean) => {
    const search = searchRef.current;
    if (!search || !text) {
      search?.clearDecorations();
      setSearchCount('');
      return;
    }
    const options = {
      caseSensitive,
      decorations: {
        matchBackground: '#34401d',
        matchBorder: '#c8f56a',
        matchOverviewRuler: '#c8f56a',
        activeMatchBackground: '#c8f56a',
        activeMatchBorder: '#f4ffd6',
        activeMatchColorOverviewRuler: '#c8f56a',
      },
    };
    if (backwards) search.findPrevious(text, options);
    else search.findNext(text, options);
  };

  const closeSearch = () => {
    setSearchOpen(false);
    setSearchText('');
    searchRef.current?.clearDecorations();
    setSearchCount('');
    termRef.current?.focus();
  };

  const onDrop = (event: React.DragEvent) => {
    event.preventDefault();
    setDragOver(false);
    setSwapOver(false);
    const pathRaw = event.dataTransfer.getData('application/x-hive-path');
    if (pathRaw) {
      try {
        const payload = JSON.parse(pathRaw) as PathDragPayload;
        sendInput((payload.shellPath || payload.absPath) + ' ');
        toast('success', t('已插入 {name}', { name: payload.name }));
        termRef.current?.focus();
      } catch {
        toast('error', t('无法解析拖拽的路径'));
      }
    }
  };

  const onDragOver = (event: React.DragEvent) => {
    const types = Array.from(event.dataTransfer.types);
    if (types.includes('application/x-hive-path')) {
      event.preventDefault();
      event.dataTransfer.dropEffect = 'copy';
      setDragOver(true);
      return;
    }
    if (types.includes('application/x-hive-pane')) {
      event.preventDefault();
      event.dataTransfer.dropEffect = 'move';
      setSwapOver(true);
    }
  };

  const onDragLeave = (event: React.DragEvent) => {
    if (event.currentTarget.contains(event.relatedTarget as Node)) return;
    setDragOver(false);
    setSwapOver(false);
  };

  const onDropSwap = (event: React.DragEvent) => {
    const source = event.dataTransfer.getData('application/x-hive-pane');
    if (source && source !== paneId) {
      swapPanes(source, paneId);
      toast('info', t('已交换窗格'));
    }
    setSwapOver(false);
  };

  // Defined before the early return so keyboard handlers and the menu always
  // have a stable "begin rename" entry point.
  const beginRename = () => {
    setNameDraft(paneTitle?.trim() || session?.name || '');
    renameCancelled.current = false;
    setEditingName(true);
  };
  beginRenameRef.current = beginRename;

  if (!session) {
    return (
      <div className="pane pane-missing">
        <div className="pane-missing-inner">
          <AlertTriangle size={18} />
          <div>
            <strong>{t('会话不存在')}</strong>
            <p>{t('它可能已被其他客户端移除。')}</p>
          </div>
          <button className="ghost-btn" onClick={() => closePane(paneId)}>
            {t('关闭窗格')}
          </button>
        </div>
      </div>
    );
  }

  const meta = STATUS[session.status];
  const elapsed = now - session.createdAt;
  const title =
    session.title && !/powershell|pwsh|cmd\.exe|bash|zsh/i.test(session.title)
      ? session.title
      : session.command || 'interactive shell';
  const isExited = session.status === 'exited' || session.status === 'error';
  const displayName = paneTitle?.trim() || session.name;

  const finishRename = () => {
    if (renameCancelled.current) {
      renameCancelled.current = false;
      setEditingName(false);
      return;
    }
    const value = nameDraft.trim();
    renamePane(paneId, value && value !== session.name ? value : '');
    setEditingName(false);
  };

  const nextPane = () => {
    const state = useApp.getState();
    const tab = state.layout?.tabs.find((t) => t.id === state.layout?.activeTabId);
    if (!tab?.root) return null;
    const panes = collectPanes(tab.root);
    const index = panes.findIndex((p) => p.id === paneId);
    if (index < 0) return null;
    return panes[(index + 1) % panes.length];
  };

  const restart = async () => {
    try {
      await restartSession(session.id);
      setRestoring(true);
    } catch (err) {
      toast('error', err instanceof Error ? err.message : t('重启失败'));
    }
  };

  const split = (dir: 'row' | 'col') => {
    void newShell({ mode: 'split', paneId, dir }).catch((err: unknown) =>
      toast('error', err instanceof Error ? err.message : t('打开终端失败')),
    );
  };

  const stop = async () => {
    const ok = await askConfirm({
      title: t('结束「{name}」的进程？', { name: session.name }),
      message: t('正在运行的 Agent 会被终止，会话记录仍会保留。'),
      confirmLabel: t('结束进程'),
      danger: true,
    });
    if (!ok) return;
    try {
      await killSession(session.id);
    } catch (err) {
      toast('error', err instanceof Error ? err.message : t('操作失败'));
    }
  };

  const paneMenuItems: MenuItem[] = [
    {
      label: t('向右分屏'),
      hint: 'Ctrl+B %',
      icon: <SplitSquareHorizontal size={13} />,
      onClick: () => split('row'),
    },
    {
      label: t('向下分屏'),
      hint: 'Ctrl+B "',
      icon: <SplitSquareVertical size={13} />,
      onClick: () => split('col'),
    },
    {
      label: t('重命名'),
      icon: <Pencil size={13} />,
      onClick: beginRename,
    },
    {
      label: t('与下一个窗格交换'),
      icon: <ChevronDown size={13} />,
      disabled:
        collectPanes(useApp.getState().layout?.tabs.find((t) => t.id === useApp.getState().layout?.activeTabId)?.root ?? null)
          .length < 2,
      onClick: () => {
        const next = nextPane();
        if (next) swapPanes(paneId, next.id);
      },
    },
    { separator: true, label: '', onClick: () => {} },
    {
      label: t('清屏'),
      icon: <Eraser size={13} />,
      onClick: () => {
        termRef.current?.clear();
      },
    },
    {
      label: t('复制工作目录'),
      icon: <Copy size={13} />,
      onClick: () => {
        void navigator.clipboard.writeText(session.cwd);
        toast('success', t('已复制 cwd'));
      },
    },
    {
      label: t('清除 Agent 识别'),
      icon: <Activity size={13} />,
      disabled: !session.agent,
      onClick: () => void clearAgent(session.id),
    },
    { separator: true, label: '', onClick: () => {} },
    {
      label: t('重新启动'),
      icon: <RotateCcw size={13} />,
      onClick: () => void restart(),
    },
    {
      label: t('结束进程'),
      icon: <Power size={13} />,
      danger: true,
      disabled: isExited,
      onClick: () => void stop(),
    },
    {
      label: t('关闭窗格（保留会话）'),
      icon: <X size={13} />,
      onClick: () => closePane(paneId),
    },
  ];

  return (
    <div
      ref={paneRootRef}
      className={`pane ${active ? 'active' : ''} ${swapOver ? 'swap-over' : ''}`}
      onPointerDown={() => focusPane(paneId)}
      onContextMenuCapture={(event) => {
        // A long press on the pane title already opened the menu; swallow the
        // duplicate context menu without blocking normal right-click menus.
        if (longPress.suppressContextMenu(event)) return;
        event.preventDefault();
        event.stopPropagation();
        openPaneMenu(event.clientX, event.clientY, false);
      }}
      onDragOver={onDragOver}
      onDragLeave={onDragLeave}
      onDrop={(event) => {
        onDrop(event);
        onDropSwap(event);
      }}
    >
      <div className="pane-head" ref={paneHeadRef}>
        <span className="pane-grip" draggable title={t('拖动到另一个窗格以交换')} onDragStart={(event) => {
          event.dataTransfer.setData('application/x-hive-pane', paneId);
          event.dataTransfer.effectAllowed = 'move';
        }}>
          <GripVertical size={13} />
        </span>
        <StatusDot status={session.status} size={7} />
        {editingName ? (
          <input
            className="pane-name-input"
            autoFocus
            aria-label={t('重命名窗格')}
            value={nameDraft}
            onChange={(event) => setNameDraft(event.target.value)}
            onBlur={finishRename}
            onKeyDown={(event) => {
              event.stopPropagation();
              if (event.key === 'Enter') {
                event.preventDefault();
                finishRename();
                requestAnimationFrame(() => termRef.current?.focus());
              }
              if (event.key === 'Escape') {
                event.preventDefault();
                renameCancelled.current = true;
                setEditingName(false);
                requestAnimationFrame(() => paneNameRef.current?.focus({ preventScroll: true }));
              }
            }}
            placeholder={session.name}
            spellCheck={false}
          />
        ) : (
          <span
            ref={paneNameRef}
            className="pane-name"
            tabIndex={-1}
            title={t('{name} · 双击、长按或右键菜单重命名', { name: displayName })}
            onDoubleClick={(event) => {
              event.stopPropagation();
              beginRename();
            }}
            {...longPress.handlers}
          >
            {displayName}
          </span>
        )}
        {session.agent && session.name !== session.agent.name ? (
          <span
            className="pane-agent-tag"
            style={{ color: session.agent.color, borderColor: `${session.agent.color}44` }}
            title={t('识别为 {name}（{command}）', { name: session.agent.name, command: session.agent.command })}
          >
            {session.agent.name}
          </span>
        ) : null}
        <span className={`pane-status status-pill status-text-${session.status}`} title={t(meta.description)}>
          {t(meta.label)}
        </span>
        <span className="pane-title" title={title} {...longPress.handlers}>
          {title}
        </span>
        <span className="pane-spacer" />
        {connection !== 'open' ? (
          <span className={`pane-conn ${connection}`} title={connection === 'closed' ? t('连接已断开，正在重连') : t('正在连接')}>
            {connection === 'closed' ? t('重连中') : t('连接中')}
          </span>
        ) : null}
        <span className="pane-elapsed mono">{shortDuration(elapsed)}</span>
        <span
          className="touch-more"
          aria-hidden="true"
          onClick={(event) => {
            event.stopPropagation();
            const rect = paneHeadRef.current?.getBoundingClientRect();
            openPaneMenu((rect?.left ?? 16) + 12, (rect?.bottom ?? 120) + 2, true);
          }}
        >
          <MoreHorizontal size={14} />
        </span>
        <div className="pane-actions">
          <button
            className="icon-btn tiny"
            title={t('向右分屏（新 shell）')}
            aria-label={t('向右分屏（新 shell）')}
            onClick={() => split('row')}
          >
            <SplitSquareHorizontal size={13} />
          </button>
          <button
            className="icon-btn tiny"
            title={t('向下分屏（新 shell）')}
            aria-label={t('向下分屏（新 shell）')}
            onClick={() => split('col')}
          >
            <SplitSquareVertical size={13} />
          </button>
          <button
            className="icon-btn tiny"
            title={t('关闭窗格')}
            aria-label={t('关闭窗格')}
            onClick={() => closePane(paneId)}
          >
            <X size={13} />
          </button>
        </div>
      </div>

      <div className="pane-body">
        <div ref={hostRef} className="term-host" />
        {restoring && !isExited ? (
          <div className="term-restoring">
            <span className="restore-dot" /> {t('恢复画面…')}
          </div>
        ) : null}
        {searchOpen ? (
          <div className="term-search" onPointerDown={(e) => e.stopPropagation()}>
            <Search size={13} />
            <input
              autoFocus
              aria-label={t('在终端中查找')}
              value={searchText}
              placeholder={t('在终端中查找')}
              onChange={(event) => {
                setSearchText(event.target.value);
                doSearch(event.target.value, false);
              }}
              onKeyDown={(event) => {
                if (event.key === 'Enter') doSearch(searchText, event.shiftKey);
                if (event.key === 'Escape') closeSearch();
              }}
            />
            <span className="term-search-count mono">{searchCount}</span>
            <button
              className={`icon-btn tiny ${caseSensitive ? 'on' : ''}`}
              title={t('区分大小写')}
              aria-label={t('区分大小写')}
              aria-pressed={caseSensitive}
              onClick={() => {
                setCaseSensitive((v) => !v);
                doSearch(searchText, false);
              }}
            >
              <CaseSensitive size={14} />
            </button>
            <button
              className="icon-btn tiny"
              title={t('上一个 (Shift+Enter)')}
              aria-label={t('上一个 (Shift+Enter)')}
              onClick={() => doSearch(searchText, true)}
            >
              <ChevronUp size={14} />
            </button>
            <button
              className="icon-btn tiny"
              title={t('下一个 (Enter)')}
              aria-label={t('下一个 (Enter)')}
              onClick={() => doSearch(searchText, false)}
            >
              <ChevronDown size={14} />
            </button>
            <button className="icon-btn tiny" title={t('关闭')} aria-label={t('关闭')} onClick={closeSearch}>
              <X size={14} />
            </button>
          </div>
        ) : null}
        {dragOver ? (
          <div className="term-drop-veil">
            <span className="drop-path-icon">↳</span>
            {t('松开以插入路径（不回车）')}
          </div>
        ) : null}
        {isExited ? (
          <div className={`pane-exit ${session.recovery === 'snapshot' ? 'snapshot-exit' : ''}`}>
            <div className="pane-exit-card">
              <div className={`exit-icon ${session.status === 'error' ? 'error' : ''}`}>
                <Power size={16} />
              </div>
              <div>
                <strong>{session.status === 'error' ? t('进程异常退出') : t('进程已退出')}</strong>
                <p className={session.recovery === 'snapshot' ? 'snapshot-recovered' : undefined}>
                  {session.recovery === 'snapshot'
                    ? t('已恢复历史画面，进程在服务端重启时结束')
                    : session.exitCode !== null && session.exitCode !== undefined
                      ? t('退出码 {code}', { code: session.exitCode })
                      : t('服务器重启后，这个会话变为离线状态')}
                  <span className="exit-elapsed"> · {duration(elapsed)}</span>
                </p>
              </div>
              <button className="ghost-btn" onClick={() => void restart()}>
                <RotateCcw size={13} /> {t('重新启动')}
              </button>
            </div>
          </div>
        ) : null}
      </div>
      {contextMenu ? (
        <ContextMenu
          items={paneMenuItems}
          x={contextMenu.x}
          y={contextMenu.y}
          label={t('{name} · 窗格菜单', { name: displayName })}
          touch={contextMenu.touch}
          returnFocus={contextMenu.returnFocus}
          onClose={() => setContextMenu(null)}
        />
      ) : null}
    </div>
  );
}
