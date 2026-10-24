import { useEffect, useRef, useState } from 'react';
import { MoreHorizontal, Pencil, Plus, SplitSquareHorizontal, SplitSquareVertical, X } from 'lucide-react';
import { collectPanes, useApp } from '../store';
import { useLongPress } from '../lib/hooks';
import { t } from '../lib/t';
import { ContextMenu, type MenuItem } from './Menu';

interface TabMenuState {
  tabId: string;
  x: number;
  y: number;
  touch: boolean;
  returnFocus: HTMLElement | null;
}

export function TabStrip() {
  const layout = useApp((s) => s.layout);
  const activePaneId = useApp((s) => s.activePaneId);
  const selectTab = useApp((s) => s.selectTab);
  const closeTab = useApp((s) => s.closeTab);
  const renameTab = useApp((s) => s.renameTab);
  const newShell = useApp((s) => s.newShell);
  const toast = useApp((s) => s.toast);
  const [editing, setEditing] = useState<string | null>(null);
  const [value, setValue] = useState('');
  const [menu, setMenu] = useState<TabMenuState | null>(null);
  const tabRefs = useRef(new Map<string, HTMLDivElement>());

  const tabs = layout?.tabs || [];

  const focusTab = (tabId: string) => {
    requestAnimationFrame(() => tabRefs.current.get(tabId)?.focus({ preventScroll: true }));
  };

  const beginRename = (tabId: string) => {
    const tab = tabs.find((item) => item.id === tabId);
    if (!tab) return;
    setEditing(tab.id);
    setValue(tab.title);
  };
  const beginRenameRef = useRef(beginRename);
  beginRenameRef.current = beginRename;

  const openMenu = (tabId: string, x: number, y: number, touch: boolean) => {
    const element = tabRefs.current.get(tabId) ?? null;
    element?.focus({ preventScroll: true });
    setMenu({ tabId, x, y, touch, returnFocus: element });
  };
  const openMenuRef = useRef(openMenu);
  openMenuRef.current = openMenu;

  const openTab = () => {
    void newShell({ mode: 'tab' }).catch((err: unknown) =>
      toast('error', err instanceof Error ? err.message : t('打开终端失败')),
    );
  };

  const split = (dir: 'row' | 'col') => {
    if (!activePaneId) return;
    void newShell({ mode: 'split', paneId: activePaneId, dir }).catch((err: unknown) =>
      toast('error', err instanceof Error ? err.message : t('打开终端失败')),
    );
  };

  // Touch / pen only: holding a tab opens the same menu as right click. The
  // hook ignores mouse pointers, so desktop right-click keeps working as before.
  const longPress = useLongPress({
    onLongPress: ({ x, y, target }) => {
      const tabId = target.dataset.tabId;
      if (tabId) openMenuRef.current(tabId, x, y, true);
    },
  });

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented) return;
      if (event.ctrlKey || event.altKey || event.metaKey) return;
      const isRename = event.key === 'F2';
      const isMenuKey = (event.key === 'F10' && event.shiftKey) || event.key === 'ContextMenu';
      if (!isRename && !isMenuKey) return;
      const target = event.target as HTMLElement | null;
      if (target?.closest('.popmenu, .modal-backdrop, .palette-backdrop, .settings-screen, .cm-editor')) return;

      const active = target ?? (document.activeElement as HTMLElement | null);
      const tabElement = active?.closest<HTMLElement>('.tab');
      const paneElement = active?.closest('.pane');

      if (isRename) {
        // A focused terminal pane owns F2 (TerminalPane renames the pane).
        if (paneElement && !tabElement) return;
        const inTabStrip = !!active?.closest('.tabstrip');
        if (!tabElement && !inTabStrip && active && active !== document.body) return;
        const tabId = tabElement?.dataset.tabId || useApp.getState().layout?.activeTabId;
        if (!tabId) return;
        event.preventDefault();
        event.stopPropagation();
        beginRenameRef.current(tabId);
        return;
      }

      if (tabElement?.dataset.tabId) {
        event.preventDefault();
        event.stopPropagation();
        const rect = tabElement.getBoundingClientRect();
        openMenuRef.current(tabElement.dataset.tabId, rect.left + 12, rect.bottom + 4, false);
        return;
      }
      if (paneElement) return;
      const activeTabId = useApp.getState().layout?.activeTabId;
      const element = activeTabId ? tabRefs.current.get(activeTabId) : null;
      if (!activeTabId || !element) return;
      event.preventDefault();
      event.stopPropagation();
      const rect = element.getBoundingClientRect();
      openMenuRef.current(activeTabId, rect.left + 12, rect.bottom + 4, false);
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, []);

  useEffect(() => {
    if (!menu) return;
    if (!tabs.some((tab) => tab.id === menu.tabId)) setMenu(null);
  }, [menu, tabs]);

  const focusAfterClose = (closedTabId: string) => {
    requestAnimationFrame(() => {
      const state = useApp.getState();
      const nextId = state.layout?.activeTabId;
      if (nextId && nextId !== closedTabId) tabRefs.current.get(nextId)?.focus({ preventScroll: true });
      else document.querySelector<HTMLElement>('.tab-add')?.focus({ preventScroll: true });
    });
  };

  const menuTab = menu ? tabs.find((tab) => tab.id === menu.tabId) : undefined;
  const menuItems: MenuItem[] =
    menu && menuTab
      ? [
          {
            label: t('重命名'),
            icon: <Pencil size={13} />,
            onClick: () => {
              beginRename(menuTab.id);
            },
          },
          { separator: true, label: '', onClick: () => {} },
          {
            label: t('关闭标签页'),
            icon: <X size={13} />,
            danger: true,
            onClick: () => {
              closeTab(menuTab.id);
              focusAfterClose(menuTab.id);
            },
          },
        ]
      : [];

  const onTabKeyDown = (event: React.KeyboardEvent<HTMLDivElement>, tabId: string) => {
    if (event.key === 'Enter' || event.key === ' ') {
      event.preventDefault();
      selectTab(tabId);
      return;
    }
    if (event.key !== 'ArrowLeft' && event.key !== 'ArrowRight' && event.key !== 'Home' && event.key !== 'End') return;
    const currentIndex = Math.max(0, tabs.findIndex((tab) => tab.id === tabId));
    let nextIndex = currentIndex;
    if (event.key === 'Home') nextIndex = 0;
    else if (event.key === 'End') nextIndex = tabs.length - 1;
    else if (event.key === 'ArrowLeft') nextIndex = (currentIndex - 1 + tabs.length) % tabs.length;
    else nextIndex = (currentIndex + 1) % tabs.length;
    const next = tabs[nextIndex];
    if (!next) return;
    event.preventDefault();
    event.stopPropagation();
    selectTab(next.id);
    focusTab(next.id);
  };

  return (
    <div className="tabstrip">
      <div className="tab-list" role="tablist" aria-label={t('终端标签页')}>
        {tabs.map((tab, index) => {
          const panes = tab.root ? collectPanes(tab.root) : [];
          const active = tab.id === layout?.activeTabId;
          return (
            <div
              key={tab.id}
              ref={(element) => {
                if (element) tabRefs.current.set(tab.id, element);
                else tabRefs.current.delete(tab.id);
              }}
              className={`tab ${active ? 'active' : ''}`}
              role="tab"
              aria-selected={active}
              tabIndex={active ? 0 : -1}
              data-tab-id={tab.id}
              aria-label={
                panes.length > 1
                  ? t('{title} · {count} 个窗格', { title: tab.title, count: panes.length })
                  : tab.title
              }
              onClick={(event) => {
                if (longPress.consumeClick()) return;
                selectTab(tab.id);
                // Mouse/touch activation hands focus back to the terminal. Keyboard
                // activation (Enter/arrows) keeps focus on the tab strip.
                if (document.activeElement === event.currentTarget) event.currentTarget.blur();
              }}
              onDoubleClick={() => {
                beginRename(tab.id);
              }}
              onContextMenu={(event) => {
                // A long press already opened the menu; swallow the synthetic
                // browser context menu instead of opening it a second time.
                if (longPress.suppressContextMenu(event)) return;
                event.preventDefault();
                event.stopPropagation();
                openMenu(tab.id, event.clientX, event.clientY, false);
              }}
              onAuxClick={(event) => {
                if (event.button === 1) closeTab(tab.id);
              }}
              onKeyDown={(event) => onTabKeyDown(event, tab.id)}
              title={t('{title} · {count} 个窗格 · 双击重命名，右键菜单', { title: tab.title, count: panes.length })}
              {...longPress.handlers}
            >
              <span className="tab-index mono">{index + 1}</span>
              {editing === tab.id ? (
                <input
                  className="tab-rename"
                  autoFocus
                  aria-label={t('重命名标签页')}
                  value={value}
                  onChange={(e) => setValue(e.target.value)}
                  onBlur={() => {
                    renameTab(tab.id, value.trim() || tab.title);
                    setEditing(null);
                  }}
                  onKeyDown={(e) => {
                    e.stopPropagation();
                    if (e.key === 'Enter') {
                      renameTab(tab.id, value.trim() || tab.title);
                      setEditing(null);
                      focusTab(tab.id);
                    }
                    if (e.key === 'Escape') {
                      setEditing(null);
                      focusTab(tab.id);
                    }
                  }}
                  onClick={(e) => e.stopPropagation()}
                />
              ) : (
                <span className="tab-title">{tab.title}</span>
              )}
              {panes.length > 1 ? <span className="tab-count mono">{panes.length}</span> : null}
              <span
                className="touch-more"
                aria-hidden="true"
                onPointerDown={(event) => event.stopPropagation()}
                onClick={(event) => {
                  event.stopPropagation();
                  const rect = event.currentTarget.closest<HTMLElement>('.tab')?.getBoundingClientRect();
                  openMenu(tab.id, (rect?.left ?? 0) + 12, (rect?.bottom ?? 0) + 4, true);
                }}
              >
                <MoreHorizontal size={13} />
              </span>
            </div>
          );
        })}
      </div>
      <button className="tab-add" title={t('新建 Shell 标签')} aria-label={t('新建 Shell 标签')} onClick={openTab}>
        <Plus size={14} />
      </button>

      <div className="tab-actions">
        <button
          className="icon-btn"
          title={t('向右分屏')}
          aria-label={t('向右分屏')}
          disabled={!activePaneId}
          onClick={() => split('row')}
        >
          <SplitSquareHorizontal size={15} />
        </button>
        <button
          className="icon-btn"
          title={t('向下分屏')}
          aria-label={t('向下分屏')}
          disabled={!activePaneId}
          onClick={() => split('col')}
        >
          <SplitSquareVertical size={15} />
        </button>
      </div>

      {menu && menuTab ? (
        <ContextMenu
          items={menuItems}
          x={menu.x}
          y={menu.y}
          label={t('{title} · 标签页菜单', { title: menuTab.title })}
          touch={menu.touch}
          returnFocus={menu.returnFocus}
          onClose={() => setMenu(null)}
        />
      ) : null}
    </div>
  );
}
