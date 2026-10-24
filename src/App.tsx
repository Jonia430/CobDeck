import { useEffect, useRef } from 'react';
import { useApp, activeEditor, activeTab, collectPanes } from './store';
import { resolveLocale } from './lib/i18n';
import { matchesChord, matchesPrefixKey } from './lib/keys';
import { setLanguage, t } from './lib/t';
import { TopBar } from './components/TopBar';
import { Sidebar } from './components/Sidebar';
import { TabStrip } from './components/TabStrip';
import { PaneTree } from './components/PaneTree';
import { RightDock } from './components/RightDock';
import { EditorPanel } from './components/EditorPanel';
import { StatusBar } from './components/StatusBar';
import { Dialogs } from './components/Dialogs';
import { Settings } from './components/Settings';
import { Toasts } from './components/Toasts';
import { Login } from './components/Login';
import { Splash } from './components/Splash';
import { CommandPalette } from './components/CommandPalette';

export default function App() {
  const phase = useApp((s) => s.phase);
  const editors = useApp((s) => s.editors);
  const editorFullscreen = useApp((s) => s.editorFullscreen);
  const boot = useApp((s) => s.boot);
  const dialog = useApp((s) => s.dialog);
  const prefixActive = useApp((s) => s.prefixActive);
  const settingsOpen = useApp((s) => s.settingsOpen);
  const language = useApp((s) => s.settings.language);
  const prefixTimer = useRef<ReturnType<typeof setTimeout> | null>(null);

  setLanguage(language);

  useEffect(() => {
    void boot();
  }, [boot]);

  // Language is per browser; expose it to CSS (dir) and the document so future
  // RTL locales only need a `dir: 'rtl'` entry in their locale file.
  useEffect(() => {
    const locale = resolveLocale(language);
    document.documentElement.lang = locale.meta.code;
    document.documentElement.dir = locale.meta.dir || 'ltr';
  }, [language]);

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
      // xterm keeps focus in a hidden textarea; prefix chords must still work there.
      if (el.closest('.xterm')) return false;
      if (el.closest('.cm-editor')) return true;
      const tag = el.tagName;
      return tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || el.isContentEditable;
    };

    const onKeyDown = (event: KeyboardEvent) => {
      const state = useApp.getState();
      if (state.phase !== 'ready') return;
      if (state.shortcutRecording) return;

      if (state.settingsOpen) {
        if (event.key === 'Escape') {
          event.preventDefault();
          state.closeSettings();
        }
        return;
      }

      const shortcuts = state.settings.shortcuts;
      const tab = activeTab(state);
      const paneId = state.activePaneId;
      const spawnShell = (mode: 'split' | 'tab', dir: 'row' | 'col' = 'row') => {
        void state
          .newShell({ mode, paneId: mode === 'split' ? paneId || undefined : undefined, dir })
          .catch((err: unknown) => state.toast('error', err instanceof Error ? err.message : '打开终端失败'));
      };

      if (state.prefixActive) {
        event.preventDefault();
        event.stopPropagation();
        state.setPrefixActive(false);
        if (matchesPrefixKey(event, shortcuts.splitRight)) {
          if (paneId) spawnShell('split', 'row');
          return;
        }
        if (matchesPrefixKey(event, shortcuts.splitDown)) {
          if (paneId) spawnShell('split', 'col');
          return;
        }
        if (matchesPrefixKey(event, shortcuts.closePane)) {
          if (paneId) state.closePane(paneId);
          return;
        }
        if (matchesPrefixKey(event, shortcuts.newShell)) {
          spawnShell('tab');
          return;
        }
        if (matchesPrefixKey(event, shortcuts.nextTab)) {
          if (!state.layout || !tab) return;
          const index = state.layout.tabs.findIndex((t) => t.id === tab.id);
          const next = state.layout.tabs[(index + 1) % state.layout.tabs.length];
          if (next) state.selectTab(next.id);
          return;
        }
        if (matchesPrefixKey(event, shortcuts.prevTab)) {
          if (!state.layout || !tab) return;
          const index = state.layout.tabs.findIndex((t) => t.id === tab.id);
          const next = state.layout.tabs[(index - 1 + state.layout.tabs.length) % state.layout.tabs.length];
          if (next) state.selectTab(next.id);
          return;
        }
        if (matchesPrefixKey(event, shortcuts.focusNext)) {
          if (tab?.root) {
            const panes = collectPanes(tab.root);
            const index = panes.findIndex((p) => p.id === paneId);
            const next = panes[(index + 1) % panes.length];
            if (next) state.focusPane(next.id);
          }
          return;
        }
        if (matchesPrefixKey(event, shortcuts.focusPrev)) {
          if (tab?.root) {
            const panes = collectPanes(tab.root);
            const index = panes.findIndex((p) => p.id === paneId);
            const next = panes[(index - 1 + panes.length) % panes.length];
            if (next) state.focusPane(next.id);
          }
          return;
        }
        if (matchesPrefixKey(event, shortcuts.fullscreen)) {
          if (state.editors.length) state.setEditorFullscreen(!state.editorFullscreen);
          return;
        }
        return;
      }

      if (!isEditable(event.target) && matchesChord(event, shortcuts.prefix)) {
        event.preventDefault();
        event.stopPropagation();
        state.setPrefixActive(true);
        return;
      }
      if (matchesChord(event, shortcuts.palette)) {
        event.preventDefault();
        event.stopPropagation();
        state.openDialog('palette');
        return;
      }
      if (matchesChord(event, shortcuts.quickOpen)) {
        event.preventDefault();
        event.stopPropagation();
        state.openDialog('palette');
        return;
      }
      if (matchesChord(event, shortcuts.settings)) {
        event.preventDefault();
        event.stopPropagation();
        state.openSettings('general');
        return;
      }
      if (matchesChord(event, shortcuts.toggleSidebar)) {
        event.preventDefault();
        event.stopPropagation();
        state.setSidebarOpen(!state.sidebarOpen);
        return;
      }
      if (event.key === 'Escape') {
        // An open menu owns Escape: it closes itself and restores focus to its
        // trigger. Do not also close the editor/settings underneath it.
        if (document.querySelector('.popmenu')) return;
        if (state.confirm) {
          state.resolveConfirm(false);
          return;
        }
        if (state.dialog) {
          state.closeDialog();
          return;
        }
        if (state.editorFullscreen) {
          state.setEditorFullscreen(false);
          return;
        }
        const current = activeEditor(state);
        if (current) {
          if (current.dirty) {
            void state
              .askConfirm({
                title: t('放弃未保存的修改？'),
                message: t('当前文件有未保存的编辑，关闭后这些修改会丢失。'),
                confirmLabel: t('放弃并关闭'),
                danger: true,
              })
              .then((ok) => {
                if (ok) state.closeEditor(current.id);
              });
          } else {
            state.closeEditor(current.id);
          }
        }
      }
    };

    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, []);

  if (phase === 'boot') return <Splash />;
  if (phase === 'login') return <Login />;

  return (
    <div className={`app ${editorFullscreen ? 'editor-fullscreen' : ''}`}>
      <TopBar />
      <div className="app-body">
        <Sidebar />
        <main className="main">
          <TabStrip />
          <div className={`stage-row ${editors.length ? 'with-editor' : ''}`}>
            <div className="stage">
              <PaneTree />
            </div>
            {editors.length ? <EditorPanel /> : null}
          </div>
        </main>
        <RightDock />
      </div>
      <StatusBar />
      <Dialogs />
      {settingsOpen ? <Settings /> : null}
      <Toasts />
      {dialog === 'palette' ? <CommandPalette /> : null}
    </div>
  );
}
