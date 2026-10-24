import { Activity, Bot, Clock, Cpu, ExternalLink, Power, RotateCcw, TerminalSquare, Trash2 } from 'lucide-react';
import { STATUS, ago, bytes, shortDuration } from '../lib/format';
import { t } from '../lib/t';
import { useApp } from '../store';
import { ActivityBars, StatusDot, useNow } from './common';

export function AgentsPanel() {
  const sessions = useApp((s) => s.sessions);
  const now = useNow(1000);
  const openSession = useApp((s) => s.openSession);
  const restartSession = useApp((s) => s.restartSession);
  const killSession = useApp((s) => s.killSession);
  const removeSession = useApp((s) => s.removeSession);
  const clearAgent = useApp((s) => s.clearAgent);
  const askConfirm = useApp((s) => s.askConfirm);
  const toast = useApp((s) => s.toast);

  const working = sessions.filter((s) => s.status === 'working' || s.status === 'thinking').length;
  const attention = sessions.filter((s) => s.status === 'waiting' || s.status === 'blocked').length;

  return (
    <div className="agents-panel">
      <div className="panel-toolbar">
        <div className="panel-title">
          <Activity size={14} />
          <span>{t('Agent 状态')}</span>
          <span className="panel-count">{sessions.length}</span>
        </div>
        <div className="agent-summary">
          <span className="summary-live">{t('{n} 活跃', { n: working })}</span>
          {attention ? <span className="summary-attention">{t('{n} 待确认', { n: attention })}</span> : null}
        </div>
      </div>

      <div className="agents-scroll">
        {sessions.map((session) => {
          const meta = STATUS[session.status];
          const elapsed = (session.endedAt || now) - session.createdAt;
          return (
            <div key={session.id} className={`agent-card status-border-${session.status}`}>
              <div className="agent-card-head">
                <StatusDot status={session.status} size={8} />
                <span className="agent-card-name">{session.name}</span>
                {session.agent && session.name !== session.agent.name ? (
                  <span
                    className="agent-tag"
                    style={{ color: session.agent.color, borderColor: `${session.agent.color}44` }}
                  >
                    {session.agent.name}
                  </span>
                ) : null}
                <span className={`agent-card-status status-text-${session.status}`}>{t(meta.label)}</span>
                <span className="agent-card-elapsed mono">{shortDuration(elapsed)}</span>
              </div>
              <div className="agent-card-cmd mono" title={session.agent ? session.agent.command : session.command || 'interactive shell'}>
                <TerminalSquare size={12} />
                <span>{session.agent ? session.agent.command : session.command || 'interactive shell'}</span>
              </div>
              <div className="agent-card-cwd mono" title={session.cwd}>
                {session.cwd}
              </div>
              <div className="agent-card-metrics">
                <span title={t('累计输出')}>
                  <Cpu size={11} /> {bytes(session.bytesOut)}
                </span>
                <span title={t('最后输出')}>
                  <Clock size={11} /> {ago(session.lastOutputAt, now, t)}
                </span>
                <span title={t('状态持续时间')}>
                  <Activity size={11} /> {shortDuration(now - session.statusSince)}
                </span>
                {session.pid ? <span className="mono">pid {session.pid}</span> : null}
              </div>
              <div className="agent-card-activity">
                <ActivityBars activity={session.activity} color={meta.color} />
              </div>
              <div className="agent-card-actions">
                <button className="ghost-btn tiny-btn" onClick={() => void openSession(session.id)}>
                  <ExternalLink size={12} /> {t('打开')}
                </button>
                {session.agent ? (
                  <button className="ghost-btn tiny-btn" title={t('清除 Agent 识别')} onClick={() => void clearAgent(session.id)}>
                    <Bot size={12} /> {t('清除识别')}
                  </button>
                ) : null}
                <button
                  className="ghost-btn tiny-btn"
                  disabled={session.status === 'working' || session.status === 'thinking'}
                  onClick={() =>
                    void restartSession(session.id).catch((err: unknown) =>
                      toast('error', err instanceof Error ? err.message : t('重启失败')),
                    )
                  }
                >
                  <RotateCcw size={12} /> {t('重启')}
                </button>
                <button
                  className="ghost-btn tiny-btn"
                  disabled={session.status === 'exited' || session.status === 'error'}
                  onClick={async () => {
                    const ok = await askConfirm({
                      title: t('结束「{name}」的进程？', { name: session.name }),
                      message: t('正在运行的 Agent 会被终止，记录会保留。'),
                      confirmLabel: t('结束进程'),
                      danger: true,
                    });
                    if (ok) void killSession(session.id).catch(() => toast('error', t('操作失败')));
                  }}
                >
                  <Power size={12} /> {t('结束')}
                </button>
                <button
                  className="icon-btn tiny danger-hover"
                  title={t('移除会话')}
                  aria-label={t('移除会话')}
                  onClick={() => void removeSession(session.id)}
                >
                  <Trash2 size={12} />
                </button>
              </div>
            </div>
          );
        })}
        {!sessions.length ? (
          <div className="panel-empty">{t('这个工作区还没有会话。打开一个 Shell，然后输入 Agent 命令。')}</div>
        ) : null}
      </div>

      <div className="panel-foot">
        <span>{t('Agent 由终端命令自动识别；状态来自 OSC 7501 / 133、输出活跃度与静默时间')}</span>
      </div>
    </div>
  );
}
