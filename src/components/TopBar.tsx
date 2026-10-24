import { Copy, Wifi, WifiOff } from 'lucide-react';
import { useApp } from '../store';
import { t } from '../lib/t';
import { Logo } from './Logo';

export function TopBar() {
  const info = useApp((s) => s.info);
  const socket = useApp((s) => s.socket);
  const workspace = useApp((s) => s.workspaces.find((w) => w.id === s.activeWorkspaceId));
  const toast = useApp((s) => s.toast);

  const copyRoot = async () => {
    if (!workspace) return;
    try {
      await navigator.clipboard.writeText(workspace.root);
      toast('success', t('已复制工作区路径'));
    } catch {
      toast('error', t('复制失败'));
    }
  };

  return (
    <header className="topbar">
      <div className="brand">
        <Logo size={24} />
        <div className="brand-text">
          <span className="brand-name">HIVE</span>
          <span className="brand-sub">AGENT WORKSPACE</span>
        </div>
      </div>

      <div className="topbar-divider" />

      {workspace ? (
        <button className="crumb" onClick={copyRoot} title={t('{path}（点击复制）', { path: workspace.root })}>
          <span className="crumb-name">{workspace.name}</span>
          <span className="crumb-path mono">{workspace.root}</span>
          <Copy size={12} className="crumb-copy" />
        </button>
      ) : (
        <span className="crumb crumb-empty">{t('未选择工作区')}</span>
      )}

      <div className="topbar-spacer" />

      <div
        className={`conn-badge ${socket}`}
        role="status"
        aria-live="polite"
        title={
          socket === 'online'
            ? t('事件流已连接')
            : socket === 'connecting'
              ? t('正在连接事件流')
              : t('事件流已断开，正在重试')
        }
      >
        {socket === 'online' ? <Wifi size={12} aria-hidden="true" /> : <WifiOff size={12} aria-hidden="true" />}
        <span>{socket === 'online' ? 'LIVE' : socket === 'connecting' ? 'SYNC' : 'OFF'}</span>
      </div>
      {info ? (
        <div className="host-badge" title={`${info.hostname} · ${info.platform}/${info.arch} · node ${info.node}`}>
          <span className={`host-dot ${info.remote ? 'remote' : ''}`} aria-hidden="true" />
          <span className="mono">{info.hostname}</span>
          <span className="host-plat">{info.platform}/{info.arch}</span>
        </div>
      ) : null}
    </header>
  );
}
