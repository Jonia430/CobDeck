import { useState } from 'react';
import { Pencil, Plus, SplitSquareHorizontal, SplitSquareVertical, X } from 'lucide-react';
import { collectPanes, useApp } from '../store';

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

  const tabs = layout?.tabs || [];

  const openTab = () => {
    void newShell({ mode: 'tab' }).catch((err: unknown) =>
      toast('error', err instanceof Error ? err.message : '打开终端失败'),
    );
  };

  const split = (dir: 'row' | 'col') => {
    if (!activePaneId) return;
    void newShell({ mode: 'split', paneId: activePaneId, dir }).catch((err: unknown) =>
      toast('error', err instanceof Error ? err.message : '打开终端失败'),
    );
  };

  return (
    <div className="tabstrip">
      <div className="tab-list">
        {tabs.map((tab, index) => {
          const panes = tab.root ? collectPanes(tab.root) : [];
          const active = tab.id === layout?.activeTabId;
          return (
            <div
              key={tab.id}
              className={`tab ${active ? 'active' : ''}`}
              onClick={() => selectTab(tab.id)}
              onDoubleClick={() => {
                setEditing(tab.id);
                setValue(tab.title);
              }}
              onAuxClick={(event) => {
                if (event.button === 1) closeTab(tab.id);
              }}
              title={`${tab.title} · ${panes.length} 个窗格 · 双击重命名`}
            >
              <span className="tab-index mono">{index + 1}</span>
              {editing === tab.id ? (
                <input
                  className="tab-rename"
                  autoFocus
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
                    }
                    if (e.key === 'Escape') setEditing(null);
                  }}
                  onClick={(e) => e.stopPropagation()}
                />
              ) : (
                <span className="tab-title">{tab.title}</span>
              )}
              {panes.length > 1 ? <span className="tab-count mono">{panes.length}</span> : null}
              <button
                className="tab-rename-btn"
                title="重命名标签"
                onClick={(e) => {
                  e.stopPropagation();
                  setEditing(tab.id);
                  setValue(tab.title);
                }}
              >
                <Pencil size={11} />
              </button>
              <button
                className="tab-close"
                title="关闭标签页"
                onClick={(e) => {
                  e.stopPropagation();
                  closeTab(tab.id);
                }}
              >
                <X size={12} />
              </button>
            </div>
          );
        })}
        <button className="tab-add" title="新建 Shell 标签" onClick={openTab}>
          <Plus size={14} />
        </button>
      </div>

      <div className="tab-actions">
        <button className="icon-btn" title="向右分屏" disabled={!activePaneId} onClick={() => split('row')}>
          <SplitSquareHorizontal size={15} />
        </button>
        <button className="icon-btn" title="向下分屏" disabled={!activePaneId} onClick={() => split('col')}>
          <SplitSquareVertical size={15} />
        </button>
      </div>
    </div>
  );
}
