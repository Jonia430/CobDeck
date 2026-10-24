import { useEffect, useRef, useState } from 'react';
import { Activity, FolderTree, GitBranch, PanelRightClose, X } from 'lucide-react';
import { useMediaQuery } from '../lib/hooks';
import { t } from '../lib/t';
import { useApp } from '../store';
import { FileTree } from './FileTree';
import { GitPanel } from './GitPanel';
import { AgentsPanel } from './AgentsPanel';

type DockTab = 'files' | 'git' | 'agents';

export function RightDock() {
  const panel = useApp((s) => s.dockPanel);
  const width = useApp((s) => s.dockWidth);
  const setDockPanel = useApp((s) => s.setDockPanel);
  const setDockWidth = useApp((s) => s.setDockWidth);
  const narrow = useMediaQuery('(max-width: 899px)');
  const [narrowOpen, setNarrowOpen] = useState(false);
  const panelRef = useRef<HTMLDivElement>(null);
  const [dragging, setDragging] = useState(false);
  const attention = useApp(
    (s) => s.sessions.filter((x) => x.status === 'waiting' || x.status === 'blocked').length,
  );

  // On small screens the dock starts closed and, when opened, is an overlay.
  // The stored panel choice is preserved for the next desktop visit.
  useEffect(() => {
    if (!narrow) setNarrowOpen(false);
  }, [narrow]);

  const activePanel = narrow ? (narrowOpen ? panel : null) : panel;

  const selectPanel = (next: DockTab) => {
    if (narrow) {
      if (narrowOpen && panel === next) {
        setNarrowOpen(false);
        return;
      }
      if (panel !== next) setDockPanel(next);
      setNarrowOpen(true);
      return;
    }
    setDockPanel(next);
  };

  const closePanel = () => {
    if (narrow) setNarrowOpen(false);
    else if (panel) setDockPanel(panel);
  };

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
    <aside className={`dock ${activePanel ? 'open' : ''}`} aria-label={t('侧边面板')}>
      {activePanel ? (
        <div className={`dock-panel ${dragging ? 'dragging' : ''}`} style={{ width }} ref={panelRef}>
          {!narrow ? (
            <div className="dock-resizer" role="separator" aria-label={t('拖动调整面板宽度')} onPointerDown={startResize} />
          ) : (
            <button
              className="icon-btn tiny a11y-dock-close"
              title={t('关闭面板')}
              aria-label={t('关闭面板')}
              onClick={closePanel}
            >
              <X size={14} />
            </button>
          )}
          {activePanel === 'files' ? <FileTree /> : null}
          {activePanel === 'git' ? <GitPanel /> : null}
          {activePanel === 'agents' ? <AgentsPanel /> : null}
        </div>
      ) : null}
      <div className="dock-rail">
        <button
          className={`rail-btn ${activePanel === 'files' ? 'active' : ''}`}
          onClick={() => selectPanel('files')}
          title={t('文件')}
          aria-label={t('文件')}
          aria-expanded={activePanel === 'files'}
        >
          <FolderTree size={17} />
          <span>{t('文件')}</span>
        </button>
        <button
          className={`rail-btn ${activePanel === 'git' ? 'active' : ''}`}
          onClick={() => selectPanel('git')}
          title={t('Git')}
          aria-label={t('Git')}
          aria-expanded={activePanel === 'git'}
        >
          <GitBranch size={17} />
          <span>{t('Git')}</span>
        </button>
        <button
          className={`rail-btn ${activePanel === 'agents' ? 'active' : ''}`}
          onClick={() => selectPanel('agents')}
          title={t('Agent 状态')}
          aria-label={t('Agent 状态')}
          aria-expanded={activePanel === 'agents'}
        >
          <Activity size={17} />
          <span>{t('状态')}</span>
          {attention > 0 ? <span className="rail-badge">{attention}</span> : null}
        </button>
        <div className="rail-spacer" />
        {activePanel ? (
          <button
            className="rail-btn subtle"
            onClick={closePanel}
            title={t('收起面板')}
            aria-label={t('收起面板')}
          >
            <PanelRightClose size={16} />
          </button>
        ) : null}
      </div>
      {narrow && activePanel ? (
        <div className="a11y-scrim" aria-hidden="true" onClick={closePanel} />
      ) : null}
    </aside>
  );
}
