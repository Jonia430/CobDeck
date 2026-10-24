import { useEffect, useMemo, useState } from 'react';
import {
  Bot,
  Check,
  Info,
  KeyRound,
  Keyboard,
  RefreshCw,
  RotateCcw,
  Server,
  SlidersHorizontal,
  Terminal,
  X,
} from 'lucide-react';
import type { ShortcutDef } from '@shared/shortcuts';
import { DEFAULT_SHORTCUTS, SHORTCUT_BY_ID, SHORTCUT_DEFS } from '@shared/shortcuts';
import { LOCALES } from '../lib/i18n';
import { eventToChord, isModifierOnly, keyLabel } from '../lib/keys';
import { t } from '../lib/t';
import { useApp } from '../store';
import { Logo } from './Logo';
import { Kbd, Spinner } from './common';

const NAV = [
  { id: 'general' as const, label: '常规', icon: <SlidersHorizontal size={16} /> },
  { id: 'agents' as const, label: 'Agents', icon: <Bot size={16} /> },
  { id: 'shortcuts' as const, label: '快捷键', icon: <Keyboard size={16} /> },
  { id: 'about' as const, label: '关于', icon: <Info size={16} /> },
];

export function Settings() {
  const section = useApp((s) => s.settingsSection);
  const setSection = useApp((s) => s.setSettingsSection);
  const close = useApp((s) => s.closeSettings);
  const info = useApp((s) => s.info);
  const settings = useApp((s) => s.settings);
  const agents = useApp((s) => s.agents);
  const agentsLoading = useApp((s) => s.agentsLoading);
  const loadAgents = useApp((s) => s.loadAgents);
  const updateSettings = useApp((s) => s.updateSettings);
  const setShortcutRecording = useApp((s) => s.setShortcutRecording);
  const [recording, setRecording] = useState<string | null>(null);

  useEffect(() => {
    if (section === 'agents' && !agents.length && !agentsLoading) void loadAgents(false);
  }, [section, agents.length, agentsLoading, loadAgents]);

  useEffect(() => {
    return () => setShortcutRecording(false);
  }, [setShortcutRecording]);

  const shortcutDef = recording ? SHORTCUT_BY_ID[recording as keyof typeof SHORTCUT_BY_ID] : null;

  useEffect(() => {
    if (!shortcutDef) return;
    const capture = (event: KeyboardEvent) => {
      event.preventDefault();
      event.stopPropagation();
      if (event.key === 'Escape') {
        setRecording(null);
        setShortcutRecording(false);
        return;
      }
      if (isModifierOnly(event)) return;
      if (shortcutDef.scope === 'global' && !event.ctrlKey && !event.metaKey && !event.altKey) {
        useApp.getState().toast('error', t('全局快捷键至少需要一个 Ctrl / Alt / Cmd 修饰键'));
        return;
      }
      let value: string;
      if (shortcutDef.scope === 'prefix') {
        if (event.ctrlKey || event.metaKey || event.altKey) return;
        value = event.key === ' ' ? 'Space' : event.key;
      } else {
        value = eventToChord(event);
      }
      const conflict = SHORTCUT_DEFS.find(
        (def) =>
          def.id !== shortcutDef.id &&
          def.scope === shortcutDef.scope &&
          (settings.shortcuts[def.id] || def.defaultKey).toLowerCase() === value.toLowerCase(),
      );
      if (conflict) {
        useApp.getState().toast('error', t('这个键已经被「{name}」使用', { name: t(conflict.label) }));
        return;
      }
      void updateSettings({ shortcuts: { ...settings.shortcuts, [shortcutDef.id]: value } });
      setRecording(null);
      setShortcutRecording(false);
    };
    window.addEventListener('keydown', capture, true);
    return () => window.removeEventListener('keydown', capture, true);
  }, [shortcutDef, settings.shortcuts, setShortcutRecording, updateSettings]);

  const startRecording = (def: ShortcutDef) => {
    setRecording(def.id);
    setShortcutRecording(true);
  };

  const cancelRecording = () => {
    setRecording(null);
    setShortcutRecording(false);
  };

  return (
    <div className="settings-screen">
      <header className="settings-top">
        <div className="settings-brand">
          <Logo size={22} />
          <span>HIVE</span>
          <em>SETTINGS</em>
        </div>
        <div className="settings-top-spacer" />
        {recording ? (
          <div className="recording-bar">
            <span className="record-dot" />
            {t('正在录制「{name}」——按下按键，', { name: shortcutDef ? t(shortcutDef.label) : '' })}<kbd>Esc</kbd> {t('取消')}
          </div>
        ) : null}
        <button
          className="icon-btn"
          title={t('关闭设置 (Esc)')}
          aria-label={t('关闭设置 (Esc)')}
          onClick={close}
        >
          <X size={17} />
        </button>
      </header>

      <div className="settings-layout">
        <nav className="settings-nav">
          <div className="settings-nav-label">PREFERENCES</div>
          {NAV.map((item) => (
            <button
              key={item.id}
              className={`settings-nav-item ${section === item.id ? 'active' : ''}`}
              onClick={() => {
                cancelRecording();
                setSection(item.id);
              }}
            >
              {item.icon}
              <span>{t(item.label)}</span>
            </button>
          ))}
          <div className="settings-nav-foot">
            <div className="mono">v{info?.version || '0.1.0'}</div>
            <div>{info?.hostname || 'local'}</div>
          </div>
        </nav>

        <main className="settings-content">
          {section === 'general' ? <GeneralPage /> : null}
          {section === 'agents' ? (
            <AgentsPage
              agents={agents}
              loading={agentsLoading}
              settings={settings}
              updateSettings={updateSettings}
              reload={() => void loadAgents(true)}
            />
          ) : null}
          {section === 'shortcuts' ? (
            <ShortcutsPage
              settings={settings}
              recording={recording}
              startRecording={startRecording}
              cancelRecording={cancelRecording}
              updateSettings={updateSettings}
            />
          ) : null}
          {section === 'about' ? <AboutPage /> : null}
        </main>
      </div>
    </div>
  );
}

function GeneralPage() {
  const settings = useApp((s) => s.settings);
  const updateSettings = useApp((s) => s.updateSettings);
  const rotateToken = useApp((s) => s.rotateToken);
  const askConfirm = useApp((s) => s.askConfirm);
  const [rotating, setRotating] = useState(false);

  const rotate = async () => {
    const ok = await askConfirm({
      title: t('轮换访问 token？'),
      message: t(
        '旧 token 会立即失效，当前终端和其他设备都会断开连接。其他设备需要重新输入新 token 才能继续使用。',
      ),
      confirmLabel: t('轮换 token'),
      danger: true,
    });
    if (!ok) return;
    setRotating(true);
    try {
      await rotateToken();
    } catch (err) {
      useApp.getState().toast('error', t('轮换 token 失败：{error}', { error: err instanceof Error ? err.message : String(err) }));
    } finally {
      setRotating(false);
    }
  };

  return (
    <section className="settings-page">
      <div className="settings-page-head">
        <div>
          <div className="settings-eyebrow">GENERAL</div>
          <h1>{t('常规')}</h1>
          <p>{t('界面语言保存在服务器，切换后立即生效，并同步给同一服务器的其他客户端。')}</p>
        </div>
      </div>

      <div className="settings-section-card">
        <div className="settings-section-title">
          <span>{t('语言')}</span>
          <em>{t('Language')}</em>
        </div>
        <p className="settings-section-desc">
          {t('选择界面语言。语言文件放在 src/locales/ 下，新增一个文件即可被自动发现；缺少的条目会回退到中文。')}
        </p>
        <div className="language-grid">
          {LOCALES.map((locale) => {
            const active = locale.meta.code === settings.language;
            return (
              <button
                key={locale.meta.code}
                className={`language-card ${active ? 'active' : ''}`}
                onClick={() => void updateSettings({ language: locale.meta.code })}
              >
                <span className="language-code mono">{locale.meta.code}</span>
                <span className="language-name">{locale.meta.name}</span>
                <span className="language-native">{locale.meta.englishName}</span>
                {active ? (
                  <span className="language-check">
                    <Check size={12} />
                  </span>
                ) : null}
              </button>
            );
          })}
        </div>
      </div>

      <div className="settings-section-card auth-security-card">
        <div className="settings-section-title">
          <span>{t('访问 token')}</span>
          <em>SECURITY</em>
        </div>
        <p className="settings-section-desc">
          {t('token 等同于全部权限。如果怀疑泄露，轮换后旧 token 立即失效；当前设备会自动切换到新 token。')}
        </p>
        <div className="auth-rotate-row">
          <div className="auth-rotate-meta">
            <span className="auth-rotate-label">
              <KeyRound size={13} /> {t('轮换 token')}
            </span>
            <span className="auth-rotate-hint">{t('其他设备会断开，需要用新 token 重新登录。')}</span>
          </div>
          <button className="ghost-btn auth-rotate-btn" type="button" disabled={rotating} onClick={() => void rotate()}>
            {rotating ? <Spinner size={13} /> : <KeyRound size={13} />}
            {rotating ? t('正在轮换…') : t('轮换 token')}
          </button>
        </div>
      </div>

      <div className="settings-note">
        <Info size={14} />
        <span>{t('添加语言：复制 src/locales/en-US.ts，修改 meta 和 messages，然后重新构建前端即可。')}</span>
      </div>
    </section>
  );
}

function AgentsPage({
  agents,
  loading,
  settings,
  updateSettings,
  reload,
}: {
  agents: ReturnType<typeof useApp.getState>['agents'];
  loading: boolean;
  settings: ReturnType<typeof useApp.getState>['settings'];
  updateSettings: ReturnType<typeof useApp.getState>['updateSettings'];
  reload: () => void;
}) {
  const installed = agents.filter((agent) => agent.installed);
  const enabled = installed.filter((agent) => !settings.disabledAgents.includes(agent.id));
  const sorted = [...agents].sort((a, b) => Number(b.installed) - Number(a.installed) || a.name.localeCompare(b.name));

  const toggle = (id: string, nextEnabled: boolean) => {
    const disabled = nextEnabled
      ? settings.disabledAgents.filter((value) => value !== id)
      : [...settings.disabledAgents, id];
    void updateSettings({ disabledAgents: disabled });
  };

  return (
    <section className="settings-page">
      <div className="settings-page-head">
        <div>
          <div className="settings-eyebrow">AGENT DISCOVERY</div>
          <h1>{t('Agent 发现')}</h1>
          <p>
            {t('Hive 会扫描服务器的 PATH、常见安装目录和项目')} <span className="mono">bin/</span>
            {t('，把已安装的 Agent 自动注册到工作区。之后你只要在终端里输入')}{' '}
            <span className="mono">claude</span>, <span className="mono">codex</span>{' '}
            {t('等命令，会话就会被识别。')}
          </p>
        </div>
        <button className="ghost-btn" onClick={reload} disabled={loading}>
          <RefreshCw size={14} className={loading ? 'spin' : ''} /> {t('重新扫描')}
        </button>
      </div>

      <div className="settings-stats">
        <span>
          <strong>{installed.length}</strong> {t('已安装')}
        </span>
        <span>
          <strong>{enabled.length}</strong> {t('已注册')}
        </span>
        <span>
          <strong>{agents.length - installed.length}</strong> {t('未检测到')}
        </span>
      </div>

      <div className="agent-discovery-list">
        {sorted.map((agent) => {
          const on = agent.installed && !settings.disabledAgents.includes(agent.id);
          return (
            <div key={agent.id} className={`discovery-row ${agent.installed ? '' : 'missing'}`}>
              <div className="discovery-icon" style={{ color: agent.color, borderColor: `${agent.color}33` }}>
                <Bot size={17} />
              </div>
              <div className="discovery-main">
                <div className="discovery-title">
                  <span className="discovery-name">{agent.name}</span>
                  {agent.builtin ? <span className="discovery-badge">{t('内置演示')}</span> : null}
                  {agent.installed ? (
                    <span className="discovery-installed">
                      <Check size={10} /> {t('已安装')}
                    </span>
                  ) : (
                    <span className="discovery-missing">{t('未检测到')}</span>
                  )}
                </div>
                <div className="discovery-desc">{t(agent.description)}</div>
                <div className="discovery-meta mono">
                  <span>{agent.command}</span>
                  {agent.version ? <span>{agent.version}</span> : null}
                  {agent.path ? <span className="discovery-path">{agent.path}</span> : null}
                </div>
              </div>
              <label className={`switch ${on ? 'on' : ''} ${agent.installed ? '' : 'disabled'}`} title={t('是否自动识别')}>
                <input
                  type="checkbox"
                  checked={on}
                  disabled={!agent.installed}
                  onChange={(event) => toggle(agent.id, event.target.checked)}
                />
                <span />
              </label>
            </div>
          );
        })}
        {loading && !agents.length ? (
          <div className="settings-loading">
            <Spinner size={14} /> {t('正在扫描已安装的 Agent…')}
          </div>
        ) : null}
      </div>

      <div className="settings-note">
        <Terminal size={14} />
        <span>
          {t('识别发生在命令回车之后，不改写你的 shell。Agent 运行结束后，可在会话菜单里「清除 Agent 识别」。')}
        </span>
      </div>
    </section>
  );
}

function ShortcutsPage({
  settings,
  recording,
  startRecording,
  cancelRecording,
  updateSettings,
}: {
  settings: ReturnType<typeof useApp.getState>['settings'];
  recording: string | null;
  startRecording: (def: ShortcutDef) => void;
  cancelRecording: () => void;
  updateSettings: ReturnType<typeof useApp.getState>['updateSettings'];
}) {
  const shortcuts = { ...DEFAULT_SHORTCUTS, ...settings.shortcuts };
  const prefix = shortcuts.prefix || DEFAULT_SHORTCUTS.prefix;
  const groups = useMemo(() => {
    const order = ['前缀键', '窗格', '标签', '全局'];
    return order.map((group) => ({ group, defs: SHORTCUT_DEFS.filter((def) => def.group === group) }));
  }, []);

  return (
    <section className="settings-page">
      <div className="settings-page-head">
        <div>
          <div className="settings-eyebrow">KEYMAP</div>
          <h1>{t('快捷键')}</h1>
          <p>
            {t('点击「修改」后按下按键即可。窗格/标签操作先按前缀键')} <Kbd>{keyLabel(prefix)}</Kbd>
            {t('，再按动作键。所有值保存在服务器，换一台设备打开也生效。')}
          </p>
        </div>
        <button
          className="ghost-btn"
          onClick={() => {
            cancelRecording();
            void updateSettings({ shortcuts: { ...DEFAULT_SHORTCUTS } });
          }}
        >
          <RotateCcw size={14} /> {t('恢复默认')}
        </button>
      </div>

      <div className="shortcut-groups">
        {groups.map(({ group, defs }) => (
          <div key={group} className="shortcut-config-group">
            <h2>{t(group)}</h2>
            {defs.map((def) => {
              const value = shortcuts[def.id] || def.defaultKey;
              const active = recording === def.id;
              return (
                <div key={def.id} className={`shortcut-config-row ${active ? 'recording' : ''}`}>
                  <div className="shortcut-config-main">
                    <div className="shortcut-config-label">{t(def.label)}</div>
                    <div className="shortcut-config-desc">{t(def.description)}</div>
                  </div>
                  <div className="shortcut-config-keys">
                    {def.scope === 'prefix' ? (
                      <>
                        <Kbd>{keyLabel(prefix)}</Kbd>
                        <span className="shortcut-arrow">→</span>
                        <Kbd>{keyLabel(value)}</Kbd>
                      </>
                    ) : (
                      <Kbd>{keyLabel(value)}</Kbd>
                    )}
                  </div>
                  <button
                    className={`ghost-btn tiny-btn ${active ? 'recording' : ''}`}
                    onClick={() => (active ? cancelRecording() : startRecording(def))}
                  >
                    {active ? t('按下按键…') : t('修改')}
                  </button>
                </div>
              );
            })}
          </div>
        ))}
      </div>
    </section>
  );
}

function AboutPage() {
  const info = useApp((s) => s.info);
  return (
    <section className="settings-page">
      <div className="settings-page-head">
        <div>
          <div className="settings-eyebrow">ABOUT</div>
          <h1>{t('关于 Hive')}</h1>
          <p>
            {t('多 Agent 终端工作台。Agent 跑在服务器上，浏览器只负责显示和输入；关掉页面后会话继续运行。这一版是 Web-first 原型，用来先验证交互和状态模型。')}
          </p>
        </div>
      </div>

      <div className="about-grid">
        <div className="about-card">
          <Server size={16} />
          <span>{t('服务器')}</span>
          <strong className="mono">{info?.hostname || '—'}</strong>
          <em className="mono">
            {info?.platform}/{info?.arch} · node {info?.node}
          </em>
        </div>
        <div className="about-card">
          <Terminal size={16} />
          <span>{t('默认 shell')}</span>
          <strong className="mono">{info?.shell || '—'}</strong>
          <em className="mono">{info?.git || 'git not found'}</em>
        </div>
      </div>

      <div className="about-table">
        <div>
          <span>{t('版本')}</span>
          <span className="mono">{info?.version || '0.1.0'}</span>
        </div>
        <div>
          <span>{t('状态目录')}</span>
          <span className="mono">{info?.stateDir || '—'}</span>
        </div>
        <div>
          <span>{t('服务端 cwd')}</span>
          <span className="mono">{info?.cwd || '—'}</span>
        </div>
        <div>
          <span>{t('访问方式')}</span>
          <span className="mono">{info?.remote ? t('远端 / 受控网络') : t('本机（127.0.0.1）')}</span>
        </div>
      </div>

      <div className="settings-note">
        <Info size={14} />
        <span>
          {t('关闭浏览器后 Agent 继续运行；服务端进程重启会保留布局和会话记录，但 PTY 会结束，可以一键重启命令。')}
        </span>
      </div>
    </section>
  );
}
