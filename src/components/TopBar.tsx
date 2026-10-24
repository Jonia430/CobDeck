import { Copy, FolderPlus, Keyboard, PanelLeftClose, PanelLeftOpen, Plus, Wifi, WifiOff } from 'lucide-react';
import { useApp } from '../store';
import { Logo } from './Logo';

export function TopBar() {
  const info = useApp((s) => s.info);
  const socket = useApp((s) => s.socket);
  const workspace = useApp((s) => s.workspaces.find((w) => w.id === s.activeWorkspaceId));
  const sidebarOpen = useApp((s) => s.sidebarOpen);
  const setSidebarOpen = useApp((s) => s.setSidebarOpen);
  const openDialog = useApp((s) => s.openDialog);
  const toast = useApp((s) => s.toast);

  const copyRoot = async () => {
    if (!workspace) return;
    try {
      await navigator.clipboard.writeText(workspace.root);
      toast('success', '已复制工作区路径');
    } catch {
      toast('error', '复制失败');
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

      <button
        className="icon-btn topbar-toggle"
        title={sidebarOpen ? '收起侧栏' : '展开侧栏'}
        onClick={() => setSidebarOpen(!sidebarOpen)}
      >
        {sidebarOpen ? <PanelLeftClose size={16} /> : <PanelLeftOpen size={16} />}
      </button>

      <div className="topbar-divider" />

      {workspace ? (
        <button className="crumb" onClick={copyRoot} title={`${workspace.root}（点击复制）`}>
          <span className="crumb-name">{workspace.name}</span>
          <span className="crumb-path mono">{workspace.root}</span>
          <Copy size={12} className="crumb-copy" />
        </button>
      ) : (
        <span className="crumb crumb-empty">未选择工作区</span>
      )}

      <div className="topbar-spacer" />

      <div className={`conn-badge ${socket}`} title={socket === 'online' ? '事件流已连接' : socket === 'connecting' ? '正在连接事件流' : '事件流已断开，正在重试'}>
        {socket === 'online' ? <Wifi size={12} /> : <WifiOff size={12} />}
        <span>{socket === 'online' ? 'LIVE' : socket === 'connecting' ? 'SYNC' : 'OFF'}</span>
      </div>
      {info ? (
        <div className="host-badge" title={`${info.hostname} · ${info.platform}/${info.arch} · node ${info.node}`}>
          <span className={`host-dot ${info.remote ? 'remote' : ''}`} />
          <span className="mono">{info.hostname}</span>
          <span className="host-plat">{info.platform}/{info.arch}</span>
        </div>
      ) : null}

      <button className="icon-btn" title="快捷键 (?)" onClick={() => openDialog('shortcuts')}>
        <Keyboard size={16} />
      </button>
      <button className="icon-btn" title="添加工作区" onClick={() => openDialog('add-workspace')}>
        <FolderPlus size={16} />
      </button>
      <button
        className="primary-btn topbar-new"
        disabled={!workspace}
        onClick={() => openDialog('new-agent', { mode: 'tab' })}
      >
        <Plus size={14} />
        新 Agent
      </button>
    </header>
  );
}
