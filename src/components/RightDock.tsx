import { useRef, useState } from 'react';
import { Activity, FolderTree, GitBranch, PanelRightClose } from 'lucide-react';
import { t } from '../lib/t';
import { useApp } from '../store';
import { FileTree } from './FileTree';
import { GitPanel } from './GitPanel';
import { AgentsPanel } from './AgentsPanel';

export function RightDock() {
  const panel = useApp((s) => s.dockPanel);
  const width = useApp((s) => s.dockWidth);
  const setDockPanel = useApp((s) => s.setDockPanel);
  const setDockWidth = useApp((s) => s.setDockWidth);
  const panelRef = useRef<HTMLDivElement>(null);
  const [dragging, setDragging] = useState(false);
  const attention = useApp(
    (s) => s.sessions.filter((x) => x.status === 'waiting' || x.status === 'blocked').length,
  );

  const startResize = (event: React.PointerEvent) => {
    event.preventDefault();
    const rect = panelRef.current?.getBoundingClientRect();
    if (!rect) return;
    setDragging(true);
    const move = (e: PointerEvent) => {
      setDockWidth(rect.right - e.clientX);
    };
    const up = () => {
      setDragging(false);
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', up);
    };
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', up);
  };

  return (
    <aside className={`dock ${panel ? 'open' : ''}`}>
      {panel ? (
        <div className={`dock-panel ${dragging ? 'dragging' : ''}`} style={{ width }} ref={panelRef}>
          <div className="dock-resizer" onPointerDown={startResize} title={t('拖动调整面板宽度')} />
          {panel === 'files' ? <FileTree /> : null}
          {panel === 'git' ? <GitPanel /> : null}
          {panel === 'agents' ? <AgentsPanel /> : null}
        </div>
      ) : null}
      <div className="dock-rail">
        <button
          className={`rail-btn ${panel === 'files' ? 'active' : ''}`}
          onClick={() => setDockPanel('files')}
          title={t('文件')}
        >
          <FolderTree size={17} />
          <span>{t('文件')}</span>
        </button>
        <button
          className={`rail-btn ${panel === 'git' ? 'active' : ''}`}
          onClick={() => setDockPanel('git')}
          title={t('Git')}
        >
          <GitBranch size={17} />
          <span>{t('Git')}</span>
        </button>
        <button
          className={`rail-btn ${panel === 'agents' ? 'active' : ''}`}
          onClick={() => setDockPanel('agents')}
          title={t('Agent 状态')}
        >
          <Activity size={17} />
          <span>{t('状态')}</span>
          {attention > 0 ? <span className="rail-badge">{attention}</span> : null}
        </button>
        <div className="rail-spacer" />
        {panel ? (
          <button className="rail-btn subtle" onClick={() => setDockPanel(panel)} title={t('收起面板')}>
            <PanelRightClose size={16} />
          </button>
        ) : null}
      </div>
    </aside>
  );
}
