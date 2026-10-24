import { useEffect, useRef } from 'react';
import { useApp, activeTab, collectPanes } from './store';
import { TopBar } from './components/TopBar';
import { Sidebar } from './components/Sidebar';
import { TabStrip } from './components/TabStrip';
import { PaneTree } from './components/PaneTree';
import { RightDock } from './components/RightDock';
import { EditorPanel } from './components/EditorPanel';
import { StatusBar } from './components/StatusBar';
import { Dialogs } from './components/Dialogs';
import { Toasts } from './components/Toasts';
import { Login } from './components/Login';
import { Splash } from './components/Splash';
import { CommandPalette } from './components/CommandPalette';

export default function App() {
  const phase = useApp((s) => s.phase);
  const editor = useApp((s) => s.editor);
  const boot = useApp((s) => s.boot);
  const dialog = useApp((s) => s.dialog);
  const confirm = useApp((s) => s.confirm);
  const prefixActive = useApp((s) => s.prefixActive);
  const prefixTimer = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    void boot();
  }, [boot]);

  useEffect(() => {
    if (!prefixActive) return;
    if (prefixTimer.current) clearTimeout(prefixTimer.current);
    prefixTimer.current = setTimeout(() => useApp.getState().setPrefixActive(false), 1800);
    return () => {
      if (prefixTimer.current) clearTimeout(prefixTimer.current);
    };
  }, [prefixActive]);

  useEffect(() => {
    const isEditable = (target: EventTarget | null) => {
      const el = target as HTMLElement | null;
      if (!el) return false;
      const tag = el.tagName;
      return tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || el.isContentEditable;
    };

    const onKeyDown = (event: KeyboardEvent) => {
      const state = useApp.getState();
      if (state.phase !== 'ready') return;
      const key = event.key;
      const lower = key.toLowerCase();
      const mod = event.ctrlKey || event.metaKey;

      if (state.prefixActive) {
        event.preventDefault();
        state.setPrefixActive(false);
        const tab = activeTab(state);
        const paneId = state.activePaneId;
        if (key === '%') {
          if (paneId) state.splitPane(paneId, 'row');
          return;
        }
        if (key === '"' || key === "'") {
          if (paneId) state.splitPane(paneId, 'col');
          return;
        }
        if (lower === 'x') {
          if (paneId) state.closePane(paneId);
          return;
        }
        if (lower === 'c') {
          state.openDialog('new-agent', { mode: 'tab' });
          return;
        }
        if (lower === 'n' || key === 'ArrowRight') {
          if (!state.layout || !tab) return;
          const index = state.layout.tabs.findIndex((t) => t.id === tab.id);
          const next = state.layout.tabs[(index + 1) % state.layout.tabs.length];
          if (next) state.selectTab(next.id);
          return;
        }
        if (lower === 'p' || key === 'ArrowLeft') {
          if (!state.layout || !tab) return;
          const index = state.layout.tabs.findIndex((t) => t.id === tab.id);
          const next = state.layout.tabs[(index - 1 + state.layout.tabs.length) % state.layout.tabs.length];
          if (next) state.selectTab(next.id);
          return;
        }
        if (key === 'ArrowDown' || key === 'ArrowUp') {
          if (tab?.root) {
            const panes = collectPanes(tab.root);
            const index = panes.findIndex((p) => p.id === paneId);
            const next = panes[(index + (key === 'ArrowDown' ? 1 : -1) + panes.length) % panes.length];
            if (next) state.focusPane(next.id);
          }
          return;
        }
        if (lower === 'z') {
          if (state.editor) state.setEditorFullscreen(!state.editor.fullscreen);
          return;
        }
        if (key === '?') {
          state.openDialog('shortcuts');
          return;
        }
        if (/^[0-9]$/.test(key) && state.layout) {
          const target = state.layout.tabs[Number(key) - 1];
          if (target) state.selectTab(target.id);
          return;
        }
        return;
      }

      if (mod && !event.altKey && lower === 'b' && !isEditable(event.target)) {
        event.preventDefault();
        state.setPrefixActive(true);
        return;
      }
      if (mod && !event.altKey && lower === 'k') {
        event.preventDefault();
        state.openDialog('palette');
        return;
      }
      if (mod && !event.altKey && lower === 'p') {
        event.preventDefault();
        state.openDialog('palette');
        return;
      }
      if (key === 'Escape') {
        if (state.confirm) {
          state.resolveConfirm(false);
          return;
        }
        if (state.dialog) {
          state.closeDialog();
          return;
        }
        if (state.editor?.fullscreen) {
          state.setEditorFullscreen(false);
          return;
        }
        if (state.editor) {
          if (state.editor.dirty) {
            void state
              .askConfirm({
                title: '放弃未保存的修改？',
                message: '当前文件有未保存的编辑，关闭后这些修改会丢失。',
                confirmLabel: '放弃并关闭',
                danger: true,
              })
              .then((ok) => {
                if (ok) state.closeEditor();
              });
          } else {
            state.closeEditor();
          }
        }
      }
      if (event.key === '?' && event.shiftKey && !isEditable(event.target)) {
        event.preventDefault();
        state.openDialog('shortcuts');
      }
    };

    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, []);

  if (phase === 'boot') return <Splash />;
  if (phase === 'login') return <Login />;

  return (
    <div className={`app ${editor?.fullscreen ? 'editor-fullscreen' : ''}`}>
      <TopBar />
      <div className="app-body">
        <Sidebar />
        <main className="main">
          <TabStrip />
          <div className={`stage-row ${editor ? 'with-editor' : ''}`}>
            <div className="stage">
              <PaneTree />
            </div>
            {editor && <EditorPanel />}
          </div>
        </main>
        <RightDock />
      </div>
      <StatusBar />
      <Dialogs />
      <Toasts />
      {dialog === 'palette' ? <CommandPalette /> : null}
    </div>
  );
}
