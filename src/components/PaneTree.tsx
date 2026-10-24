import { useRef, useState } from 'react';
import type { LayoutNode, WorkspaceLayout } from '@shared/types';
import { t } from '../lib/t';
import { useApp } from '../store';
import { Logo } from './Logo';
import { TerminalPane } from './TerminalPane';
import { FolderPlus, Plus, SplitSquareHorizontal, SplitSquareVertical } from 'lucide-react';

export function PaneTree() {
  const layout = useApp((s) => s.layout);
  const activePaneId = useApp((s) => s.activePaneId);
  const openDialog = useApp((s) => s.openDialog);
  const newShell = useApp((s) => s.newShell);
  const toast = useApp((s) => s.toast);
  const sessions = useApp((s) => s.sessions);
  const workspace = useApp((s) => s.workspaces.find((w) => w.id === s.activeWorkspaceId));
  const openSession = useApp((s) => s.openSession);

  const tab = layout?.tabs.find((t) => t.id === layout.activeTabId) || layout?.tabs[0];
  if (!layout || !tab?.root) {
    const hasSessions = sessions.length > 0;
    return (
      <div className="stage-empty">
        <div className="stage-empty-grid" />
        <Logo size={46} glow />
        <h2>
          {hasSessions
            ? t('所有窗格都已关闭')
            : workspace
              ? t('打开一个终端')
              : t('添加一个工作区')}
        </h2>
        <p>
          {hasSessions
            ? t('会话仍在后台运行。重新打开一个会话，或再开一个 Shell。')
            : workspace
              ? t('在 {name} 里打开 shell，然后直接输入 claude、codex、aider 等命令；Settings 会自动识别这就是一个 Agent。', {
                  name: workspace.name,
                })
              : t('工作区指向 agent 服务器上的目录，文件、Git 与终端都在那里。')}
        </p>
        <div className="stage-empty-actions">
          {hasSessions ? (
            <button className="primary-btn" onClick={() => void openSession(sessions[0].id)}>
              <SplitSquareHorizontal size={14} /> {t('重新打开 {name}', { name: sessions[0].name })}
            </button>
          ) : null}
          <button
            className="primary-btn"
            disabled={!workspace}
            onClick={() =>
              void newShell({ mode: 'tab' }).catch((err: unknown) =>
                toast('error', err instanceof Error ? err.message : t('打开终端失败')),
              )
            }
          >
            <Plus size={14} /> {t('打开 Shell')}
          </button>
          {!workspace ? (
            <button className="ghost-btn" onClick={() => openDialog('add-workspace')}>
              <FolderPlus size={14} /> {t('添加工作区')}
            </button>
          ) : null}
        </div>
        <div className="stage-empty-features">
          <span><SplitSquareHorizontal size={12} /> {t('可拖拽分屏')}</span>
          <span><SplitSquareVertical size={12} /> {t('会话断线不丢')}</span>
          <span><span className="mono">Ctrl+B</span> {t('前缀键')}</span>
        </div>
      </div>
    );
  }

  return (
    <div className="pane-tree">
      <NodeView node={tab.root} activePaneId={activePaneId} />
    </div>
  );
}

function NodeView({ node, activePaneId }: { node: LayoutNode; activePaneId: string | null }) {
  if (node.type === 'leaf') {
    return (
      <TerminalPane
        key={node.sessionId}
        paneId={node.id}
        sessionId={node.sessionId}
        active={node.id === activePaneId}
        paneTitle={node.title}
      />
    );
  }
  return <SplitView node={node} activePaneId={activePaneId} />;
}

function SplitView({ node, activePaneId }: { node: Extract<LayoutNode, { type: 'split' }>; activePaneId: string | null }) {
  const setLayout = useApp((s) => s.setLayout);
  const layout = useApp((s) => s.layout);
  const containerRef = useRef<HTMLDivElement>(null);
  const [dragRatio, setDragRatio] = useState<number | null>(null);
  const ratio = dragRatio ?? node.ratio;

  const commit = (nextRatio: number) => {
    if (!layout) return;
    setLayout(updateRatio(layout, node.id, nextRatio));
  };

  const startDrag = (event: React.PointerEvent) => {
    event.preventDefault();
    event.stopPropagation();
    const container = containerRef.current;
    if (!container) return;
    const rect = container.getBoundingClientRect();
    const move = (e: PointerEvent) => {
      if (!containerRef.current) return;
      const value =
        node.dir === 'row' ? (e.clientX - rect.left) / rect.width : (e.clientY - rect.top) / rect.height;
      setDragRatio(Math.min(0.85, Math.max(0.15, value)));
    };
    const up = (e: PointerEvent) => {
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', up);
      const value =
        node.dir === 'row' ? (e.clientX - rect.left) / rect.width : (e.clientY - rect.top) / rect.height;
      const finalRatio = Math.min(0.85, Math.max(0.15, value));
      setDragRatio(null);
      commit(finalRatio);
    };
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', up);
  };

  return (
    <div
      ref={containerRef}
      className={`split split-${node.dir}`}
      style={{ flexDirection: node.dir === 'row' ? 'row' : 'column' }}
    >
      <div className="split-child" style={{ flex: `0 0 calc(${ratio * 100}% - 3px)` }}>
        <NodeView node={node.a} activePaneId={activePaneId} />
      </div>
      <div
        className={`split-divider split-divider-${node.dir}`}
        onPointerDown={startDrag}
        onDoubleClick={() => commit(0.5)}
        role="separator"
        title={t('拖动调整大小，双击复位')}
      >
        <span />
      </div>
      <div className="split-child split-child-b" style={{ flex: 1 }}>
        <NodeView node={node.b} activePaneId={activePaneId} />
      </div>
    </div>
  );
}

function updateRatio(layout: WorkspaceLayout, splitId: string, ratio: number): WorkspaceLayout {
  const walk = (node: LayoutNode): LayoutNode => {
    if (node.type === 'leaf') return node;
    const next = { ...node, ratio: node.id === splitId ? Math.min(0.85, Math.max(0.15, ratio)) : node.ratio };
    return { ...next, a: walk(node.a), b: walk(node.b) };
  };
  return {
    ...layout,
    tabs: layout.tabs.map((tab) => ({ ...tab, root: tab.root ? walk(tab.root) : null })),
  };
}
