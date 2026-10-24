import { useEffect, useMemo, useState } from 'react';
import {
  Activity,
  Boxes,
  ChevronRight,
  Copy,
  FolderPlus,
  MoreHorizontal,
  PanelLeftClose,
  PanelLeftOpen,
  Pencil,
  Plus,
  Power,
  RotateCcw,
  Server,
  Settings as SettingsIcon,
  SquareTerminal,
  Trash2,
  X,
} from 'lucide-react';
import type { SessionMeta, Workspace } from '@shared/types';
import { findLeaf, findPaneForSession, useApp } from '../store';
import { STATUS, shortDuration } from '../lib/format';
import { useMediaQuery } from '../lib/hooks';
import { t } from '../lib/t';
import { ActivityBars, StatusDot, useNow } from './common';
import { MenuButton } from './Menu';

export function Sidebar() {
  const prefOpen = useApp((s) => s.sidebarOpen);
  const narrow = useMediaQuery('(max-width: 899px)');
  const [narrowOpen, setNarrowOpen] = useState(false);
  const info = useApp((s) => s.info);
  const workspaces = useApp((s) => s.workspaces);
  const activeWorkspaceId = useApp((s) => s.activeWorkspaceId);
  const sessions = useApp((s) => s.sessions);
  const agents = useApp((s) => s.agents);
  const agentsLoading = useApp((s) => s.agentsLoading);
  const launchAgent = useApp((s) => s.launchAgent);
  const selectWorkspace = useApp((s) => s.selectWorkspace);
  const openDialog = useApp((s) => s.openDialog);
  const openSettings = useApp((s) => s.openSettings);
  const setSidebarOpen = useApp((s) => s.setSidebarOpen);
  const newShell = useApp((s) => s.newShell);
  const toast = useApp((s) => s.toast);
  const open = narrow ? narrowOpen : prefOpen;
  const setOpen = (value: boolean) => {
    if (narrow) setNarrowOpen(value);
    else setSidebarOpen(value);
  };
  const activeSessionId = useApp((s) => {
    if (!s.activePaneId || !s.layout) return null;
    for (const tab of s.layout.tabs) {
      const leaf = findLeaf(tab.root, s.activePaneId);
      if (leaf) return leaf.sessionId;
    }
    return null;
  });

  // Below 900px the sidebar starts as a rail; expanding it is an overlay.
  useEffect(() => {
    if (!narrow) setNarrowOpen(false);
  }, [narrow]);

  return (
    <>
      <aside className={`sidebar ${open ? '' : 'collapsed'}`} aria-label={t('侧栏')}>
        <div className="sidebar-section workspaces-section">
          <div className="section-head">
            <span className="section-title">{t('工作区')}</span>
            <span className="section-icon" aria-hidden="true">
              <Boxes size={14} />
            </span>
            <button
              className="mini-btn"
              title={t('添加工作区')}
              aria-label={t('添加工作区')}
              onClick={() => openDialog('add-workspace')}
            >
              <FolderPlus size={13} />
            </button>
          </div>
          <div className="workspace-list">
            {workspaces.map((workspace) => (
              <WorkspaceRow
                key={workspace.id}
                workspace={workspace}
                active={workspace.id === activeWorkspaceId}
                sessions={workspace.id === activeWorkspaceId ? sessions : []}
                onSelect={() => void selectWorkspace(workspace.id)}
              />
            ))}
            {!workspaces.length ? (
              <button className="workspace-add" onClick={() => openDialog('add-workspace')}>
                <Plus size={13} /> {t('添加第一个工作区')}
              </button>
            ) : null}
          </div>
        </div>

        <div className="sidebar-section agents-section">
          <div className="section-head">
            <span className="section-title">Agents</span>
            <span className="section-count">{sessions.length}</span>
            <span className="section-icon" aria-hidden="true">
              <Activity size={14} />
            </span>
          </div>
          <div className="agent-launchers">
            {agents
              .filter((agent) => agent.enabled)
              .slice(0, 8)
              .map((agent) => (
                <button
                  key={agent.id}
                  type="button"
                  className="agent-launch-chip"
                  title={`${agent.name}${agent.path ? `\n${agent.path}` : ''}\n${t('启动新会话')}`}
                  onClick={() =>
                    void launchAgent(agent.id).catch((err: unknown) =>
                      toast('error', err instanceof Error ? err.message : t('启动 Agent 失败')),
                    )
                  }
                >
                  <span className="agent-launch-dot" style={{ background: agent.color }} />
                  <span className="agent-launch-label">{agent.icon || agent.name}</span>
                </button>
              ))}
            <button
              type="button"
              className="agent-launch-chip manage"
              title={t('管理 Agent')}
              onClick={() => openSettings('agents')}
            >
              {agentsLoading ? <span className="agent-launch-dot muted" /> : <Plus size={12} />}
            </button>
          </div>
          <div className="agent-list">
            {sessions.map((session) => (
              <AgentRow key={session.id} session={session} active={session.id === activeSessionId} />
            ))}
            {!sessions.length ? (
              <div className="agents-empty">
                {t('还没有会话。')}
                <button
                  onClick={() =>
                    void newShell({ mode: 'tab' }).catch((err: unknown) =>
                      toast('error', err instanceof Error ? err.message : t('打开终端失败')),
                    )
                  }
                >
                  <Plus size={12} /> {t('打开一个 Shell')}
                </button>
              </div>
            ) : null}
          </div>
        </div>

        {open ? (
          <div className="sidebar-foot">
            <Server size={13} aria-hidden="true" />
            <div className="sidebar-foot-copy">
              <div className="mono">{info?.hostname || '—'}</div>
              <div className="sidebar-foot-hint">{t('关闭浏览器后 Agent 继续运行')}</div>
            </div>
            <button
              className="icon-btn tiny"
              title={t('收起侧栏')}
              aria-label={t('收起侧栏')}
              onClick={() => setOpen(false)}
            >
              <PanelLeftClose size={14} />
            </button>
            <button
              className="icon-btn tiny"
              title={t('设置')}
              aria-label={t('设置')}
              onClick={() => openSettings('general')}
            >
              <SettingsIcon size={14} />
            </button>
          </div>
        ) : (
          <div className="sidebar-foot sidebar-foot-rail">
            <button
              className="icon-btn tiny"
              title={t('展开侧栏')}
              aria-label={t('展开侧栏')}
              aria-expanded={open}
              onClick={() => setOpen(true)}
            >
              <PanelLeftOpen size={14} />
            </button>
            <button
              className="icon-btn tiny"
              title={t('设置')}
              aria-label={t('设置')}
              onClick={() => openSettings('general')}
            >
              <SettingsIcon size={14} />
            </button>
            <span className={`mini-led ${info?.remote ? 'remote' : ''}`} aria-hidden="true" />
          </div>
        )}
      </aside>
      {narrow && open ? (
        <div className="a11y-scrim" aria-hidden="true" onClick={() => setOpen(false)} />
      ) : null}
    </>
  );
}

function WorkspaceRow({
  workspace,
  active,
  sessions,
  onSelect,
}: {
  workspace: Workspace;
  active: boolean;
  sessions: SessionMeta[];
  onSelect: () => void;
}) {
  const toast = useApp((s) => s.toast);
  const removeWorkspace = useApp((s) => s.removeWorkspace);
  const running = sessions.filter((s) => s.status === 'working' || s.status === 'thinking').length;
  const blocked = sessions.filter((s) => s.status === 'blocked' || s.status === 'waiting').length;
  const agents = sessions.filter((s) => !!s.agent).length;

  return (
    <div
      className={`workspace-row ${active ? 'active' : ''}`}
      onClick={onSelect}
      onKeyDown={(event) => {
        if (event.key === 'Enter' || event.key === ' ') {
          event.preventDefault();
          onSelect();
        }
      }}
      role="button"
      tabIndex={0}
      aria-label={`${workspace.name} · ${workspace.root}`}
      title={`${workspace.name}\n${workspace.root}${agents ? `\n${t('{n} 个已识别 Agent', { n: agents })}` : ''}`}
    >
      <span className="workspace-icon">
        <SquareTerminal size={14} />
      </span>
      <span className="workspace-main">
        <span className="workspace-name">
          {workspace.name}
          {agents ? <span className="workspace-agent-count">{t('{n} agent', { n: agents })}</span> : null}
        </span>
        <span className="workspace-path mono">{workspace.root}</span>
      </span>
      <span className="workspace-meta">
        {blocked > 0 ? (
          <span className="count-badge alert" aria-label={t('{n} 待确认', { n: blocked })}>
            {blocked}
          </span>
        ) : null}
        {running > 0 ? (
          <span className="count-badge live" aria-label={t('{n} 活跃', { n: running })}>
            {running}
          </span>
        ) : null}
        <span className="workspace-count" aria-label={t('{n} 个会话', { n: sessions.length })}>
          {sessions.length}
        </span>
      </span>
      <MenuButton
        className="row-menu-btn"
        title={t('工作区操作')}
        items={[
          {
            label: t('复制路径'),
            icon: <Copy size={13} />,
            onClick: () => {
              void navigator.clipboard.writeText(workspace.root);
              toast('success', t('已复制工作区路径'));
            },
          },
          {
            label: t('移除工作区'),
            icon: <Trash2 size={13} />,
            danger: true,
            separator: true,
            onClick: () => void removeWorkspace(workspace.id),
          },
        ]}
      >
        <MoreHorizontal size={14} />
      </MenuButton>
    </div>
  );
}

function AgentRow({ session, active }: { session: SessionMeta; active: boolean }) {
  const now = useNow(1000);
  const openSession = useApp((s) => s.openSession);
  const killSession = useApp((s) => s.killSession);
  const restartSession = useApp((s) => s.restartSession);
  const removeSession = useApp((s) => s.removeSession);
  const renameSession = useApp((s) => s.renameSession);
  const clearAgent = useApp((s) => s.clearAgent);
  const askConfirm = useApp((s) => s.askConfirm);
  const toast = useApp((s) => s.toast);
  const visible = useApp((s) => !!s.layout?.tabs.some((tab) => (tab.root ? findPaneForSession(tab.root, session.id) : false)));
  const meta = STATUS[session.status];
  const elapsed = session.endedAt ? session.endedAt - session.createdAt : now - session.createdAt;

  const subtitle = useMemo(() => {
    if (session.status === 'exited' || session.status === 'error') {
      return session.exitCode === null ? t('进程已结束') : t('退出码 {code}', { code: session.exitCode });
    }
    if (session.currentTask && session.currentTask !== session.command) return session.currentTask;
    if (session.title && !/powershell|pwsh|cmd\.exe|bash/i.test(session.title)) return session.title;
    return session.command || t('interactive shell');
  }, [session]);

  const rename = () => {
    const value = window.prompt(t('重命名会话'), session.name);
    if (!value || value.trim() === session.name) return;
    void renameSession(session.id, value.trim()).catch((err: unknown) => {
      toast('error', err instanceof Error ? err.message : t('重命名失败'));
    });
  };

  const kill = async () => {
    const ok = await askConfirm({
      title: t('结束「{name}」的进程？', { name: session.name }),
      message: t('正在运行的命令会被终止，会话记录会保留，之后可以重新启动。'),
      confirmLabel: t('结束进程'),
      danger: true,
    });
    if (!ok) return;
    void killSession(session.id).catch((err: unknown) => toast('error', err instanceof Error ? err.message : t('操作失败')));
  };

  const initial = session.name.trim().slice(0, 1).toUpperCase() || 'S';
  const agentColor = session.agent?.color || meta.color;

  return (
    <div
      className={`agent-row ${active ? 'active' : ''} ${session.status === 'blocked' ? 'needs-attention' : ''}`}
      onClick={() => void openSession(session.id)}
      title={`${session.name}\n${session.agent ? `${t('Agent')}: ${session.agent.name}\n` : ''}${session.cwd}\n${t(meta.description)}`}
    >
      <div className="agent-leading">
        <StatusDot status={session.status} size={8} />
      </div>
      <div className="agent-main">
        <div className="agent-title-row">
          <span className="agent-name">{session.name}</span>
          {!visible ? (
            <span className="agent-hidden" title={t('未在任何窗格中显示')}>
              hidden
            </span>
          ) : null}
          <span className="agent-elapsed mono">{shortDuration(elapsed)}</span>
        </div>
        <div className="agent-sub">
          {session.agent && session.name !== session.agent.name ? (
            <>
              <span className="agent-tag" style={{ color: agentColor, borderColor: `${agentColor}44` }}>
                {session.agent.name}
              </span>
              <span className="agent-sub-sep">·</span>
            </>
          ) : null}
          <span className={`agent-status-label status-text-${session.status}`}>{t(meta.label)}</span>
          <span className="agent-sub-sep">·</span>
          <span className="agent-task">{subtitle}</span>
        </div>
      </div>
      <div className="agent-trailing">
        <ActivityBars activity={session.activity} color={meta.color} />
      </div>
      <div className="agent-initial" style={{ borderColor: `${agentColor}55`, color: agentColor }}>
        {initial}
      </div>
      <MenuButton
        className="row-menu-btn agent-menu"
        title={t('会话操作')}
        items={[
          { label: t('聚焦 / 打开'), icon: <ChevronRight size={13} />, onClick: () => void openSession(session.id) },
          { label: t('重命名'), icon: <Pencil size={13} />, onClick: rename },
          {
            label: t('重新启动'),
            icon: <RotateCcw size={13} />,
            disabled: session.status === 'working' || session.status === 'thinking',
            onClick: () => void restartSession(session.id).catch(() => toast('error', t('重启失败'))),
          },
          ...(session.agent
            ? [
                {
                  label: t('清除 Agent 识别'),
                  icon: <Activity size={13} />,
                  onClick: () => void clearAgent(session.id),
                },
              ]
            : []),
          {
            label: t('结束进程'),
            icon: <Power size={13} />,
            disabled: session.status === 'exited' || session.status === 'error',
            separator: true,
            onClick: () => void kill(),
          },
          {
            label: t('移除会话'),
            icon: <X size={13} />,
            danger: true,
            onClick: () => void removeSession(session.id),
          },
        ]}
      >
        <MoreHorizontal size={14} />
      </MenuButton>
    </div>
  );
}
