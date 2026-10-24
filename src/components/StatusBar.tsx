import { Minus, Plus, Wifi, WifiOff } from 'lucide-react';
import { keyLabel } from '../lib/keys';
import { t } from '../lib/t';
import { activeEditor, activeWorkspace, useApp } from '../store';

export function StatusBar() {
  const socket = useApp((s) => s.socket);
  const info = useApp((s) => s.info);
  const workspace = useApp((s) => activeWorkspace(s));
  const sessions = useApp((s) => s.sessions);
  const prefixActive = useApp((s) => s.prefixActive);
  const fontSize = useApp((s) => s.fontSize);
  const setFontSize = useApp((s) => s.setFontSize);
  const editor = useApp(activeEditor);
  const shortcuts = useApp((s) => s.settings.shortcuts);

  const working = sessions.filter((s) => s.status === 'working' || s.status === 'thinking').length;
  const waiting = sessions.filter((s) => s.status === 'waiting' || s.status === 'blocked').length;

  return (
    <footer className="statusbar">
      <div className="status-left">
        <span
          className={`socket-dot ${socket}`}
          role="img"
          aria-label={
            socket === 'online'
              ? t('事件流已连接')
              : socket === 'connecting'
                ? t('正在连接事件流')
                : t('事件流已断开，正在重试')
          }
        >
          {socket === 'online' ? <Wifi size={11} aria-hidden="true" /> : <WifiOff size={11} aria-hidden="true" />}
        </span>
        <span className="mono">{info?.hostname || 'offline'}</span>
        <span className="status-sep">/</span>
        <span className="mono status-path" title={workspace?.root}>
          {workspace?.root || 'no workspace'}
        </span>
      </div>
      <div className="status-center">
        {prefixActive ? (
          <span className="prefix-hint">
            <kbd>{keyLabel(shortcuts.prefix || 'Ctrl+B')}</kbd> {t('前缀已激活')} — {t('按')}{' '}
            <kbd>{keyLabel(shortcuts.splitRight || '%')}</kbd>{' '}
            <kbd>{keyLabel(shortcuts.splitDown || '"')}</kbd>{' '}
            <kbd>{keyLabel(shortcuts.closePane || 'x')}</kbd>{' '}
            <kbd>{keyLabel(shortcuts.newShell || 'c')}</kbd>
          </span>
        ) : (
          <span>
            <kbd>{keyLabel(shortcuts.prefix || 'Ctrl+B')}</kbd> {t('窗格')} ·{' '}
            <kbd>{keyLabel(shortcuts.palette || 'Ctrl+K')}</kbd> {t('命令')} · {t('拖动文件插入路径')}
          </span>
        )}
      </div>
      <div className="status-right">
        {editor ? <span className="status-chip">{editor.kind === 'diff' ? 'DIFF' : editor.readonly ? 'READ' : 'EDIT'}</span> : null}
        {waiting ? <span className="status-chip attention">{t('{n} 待确认', { n: waiting })}</span> : null}
        {working ? <span className="status-chip live">{t('{n} 活跃', { n: working })}</span> : null}
        <span className="font-controls">
          <button
            className="icon-btn tiny"
            title={t('缩小字号')}
            aria-label={t('缩小字号')}
            onClick={() => setFontSize(fontSize - 1)}
          >
            <Minus size={11} />
          </button>
          <span className="mono font-size">{fontSize}px</span>
          <button
            className="icon-btn tiny"
            title={t('放大字号')}
            aria-label={t('放大字号')}
            onClick={() => setFontSize(fontSize + 1)}
          >
            <Plus size={11} />
          </button>
        </span>
        <span className="status-version mono">v{info?.version || '0.1.0'}</span>
      </div>
    </footer>
  );
}
