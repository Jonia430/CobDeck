import { useEffect, useMemo, useState } from 'react';
import {
  Bot,
  Check,
  Info,
  KeyRound,
  Keyboard,
  Pencil,
  Play,
  Plus,
  RefreshCw,
  RotateCcw,
  Server,
  SlidersHorizontal,
  Terminal,
  Trash2,
  X,
} from 'lucide-react';
import type { ShortcutDef } from '@shared/shortcuts';
import { DEFAULT_SHORTCUTS, SHORTCUT_BY_ID, SHORTCUT_DEFS } from '@shared/shortcuts';
import type { AgentDefinition, DiscoveredAgent } from '@shared/types';
import { formatArgsForEditing, normalizeAgentDefinition, slugifyAgentId, tokenizeArgs } from '@shared/agents';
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
          {section === 'agents' ? <AgentsPage /> : null}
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
  const serverLanguage = useApp((s) => s.serverLanguage);
  const languageOverride = useApp((s) => s.languageOverride);
  const updateSettings = useApp((s) => s.updateSettings);
  const clearLanguageOverride = useApp((s) => s.clearLanguageOverride);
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
          <p>{t('界面语言按浏览器保存，选择后会同时写为服务器默认；服务端错误消息也跟随浏览器语言。')}</p>
        </div>
      </div>

      <div className="settings-section-card">
        <div className="settings-section-title">
          <span>{t('语言')}</span>
          <em>{t('Language')}</em>
        </div>
        <p className="settings-section-desc">
          {t('选择界面语言。语言文件放在 shared/locales/ 下，新增一个文件即可被自动发现；缺少的条目会回退到中文。')}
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
        <div className="language-scope">
          <span className="mono">
            {languageOverride
              ? t('当前浏览器覆盖：{language}', { language: settings.language })
              : t('跟随服务器默认：{language}', { language: serverLanguage })}
          </span>
          {languageOverride ? (
            <button className="ghost-btn tiny-btn" onClick={clearLanguageOverride}>
              <RotateCcw size={12} /> {t('跟随服务器默认')}
            </button>
          ) : null}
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
        <span>{t('添加语言：复制 shared/locales/en-US.ts，修改 meta、messages 和 errors，然后重新构建前端即可。')}</span>
      </div>
    </section>
  );
}

function AgentsPage() {
  const agents = useApp((s) => s.agents);
  const loading = useApp((s) => s.agentsLoading);
  const settings = useApp((s) => s.settings);
  const updateSettings = useApp((s) => s.updateSettings);
  const loadAgents = useApp((s) => s.loadAgents);
  const saveAgent = useApp((s) => s.saveAgent);
  const deleteAgent = useApp((s) => s.deleteAgent);
  const launchAgent = useApp((s) => s.launchAgent);
  const toast = useApp((s) => s.toast);
  const askConfirm = useApp((s) => s.askConfirm);
  const [editing, setEditing] = useState<AgentDefinition | null>(null);
  const [creating, setCreating] = useState(false);

  const builtins = agents.filter((agent) => agent.builtin);
  const customs = agents.filter((agent) => !agent.builtin);
  const installed = agents.filter((agent) => agent.installed);
  const enabled = agents.filter((agent) => agent.enabled);

  const toggle = (agent: DiscoveredAgent, nextEnabled: boolean) => {
    const disabled = nextEnabled
      ? settings.disabledAgents.filter((value) => value !== agent.id)
      : [...settings.disabledAgents, agent.id];
    void updateSettings({ disabledAgents: disabled });
  };

  const launch = (agent: DiscoveredAgent) => {
    void launchAgent(agent.id).catch((err: unknown) =>
      toast('error', err instanceof Error ? err.message : t('启动 Agent 失败')),
    );
  };

  const definitionFor = (agent: DiscoveredAgent): AgentDefinition =>
    settings.agents.find((definition) => definition.id === agent.id) ?? {
      id: agent.id,
      name: agent.name,
      bin: agent.command,
      aliases: [...agent.aliases],
      args: [...agent.args],
      ...(agent.launch ? { launch: agent.launch } : {}),
      color: agent.color,
      description: agent.builtin ? '' : agent.description,
      envKeys: [...agent.envKeys],
    };

  const remove = async (agent: DiscoveredAgent) => {
    const ok = await askConfirm({
      title: t('删除 Agent「{name}」？', { name: agent.name }),
      message: agent.builtin
        ? t('只会删除对内置 Agent 的覆盖，内置条目本身会恢复默认。')
        : t('自定义 Agent 会从设置中移除，已经启动的会话不受影响。'),
      confirmLabel: t('删除'),
      danger: true,
    });
    if (!ok) return;
    try {
      await deleteAgent(agent.id);
    } catch (err) {
      toast('error', err instanceof Error ? err.message : t('删除 Agent 失败'));
    }
  };

  return (
    <section className="settings-page">
      <div className="settings-page-head">
        <div>
          <div className="settings-eyebrow">AGENT REGISTRY</div>
          <h1>{t('Agent 注册表')}</h1>
          <p>
            {t('Hive 会扫描服务器的 PATH、常见安装目录和项目')} <span className="mono">bin/</span>
            {t('，自动注册内置 Agent。你也可以添加自定义 Agent，配置别名、参数、启动模板和环境变量。')}
          </p>
        </div>
        <div className="agent-page-actions">
          <button className="ghost-btn" onClick={() => void loadAgents(true)} disabled={loading}>
            <RefreshCw size={14} className={loading ? 'spin' : ''} /> {t('重新扫描')}
          </button>
          <button
            className="primary-btn"
            onClick={() => {
              setEditing(null);
              setCreating(true);
            }}
          >
            <Plus size={14} /> {t('添加自定义 Agent')}
          </button>
        </div>
      </div>

      <div className="settings-stats">
        <span>
          <strong>{installed.length}</strong> {t('已安装')}
        </span>
        <span>
          <strong>{enabled.length}</strong> {t('已启用')}
        </span>
        <span>
          <strong>{customs.length}</strong> {t('自定义')}
        </span>
        <span>
          <strong>{agents.length - installed.length}</strong> {t('未检测到')}
        </span>
      </div>

      {creating ? (
        <AgentForm
          key="new"
          initial={null}
          onCancel={() => setCreating(false)}
          onSave={async (definition) => {
            await saveAgent(definition);
            setCreating(false);
          }}
        />
      ) : null}
      {editing ? (
        <AgentForm
          key={editing.id}
          initial={editing}
          onCancel={() => setEditing(null)}
          onSave={async (definition) => {
            await saveAgent(definition);
            setEditing(null);
          }}
        />
      ) : null}

      <div className="agent-config-group">
        <div className="agent-config-group-head">
          <span>{t('内置 Agent')}</span>
          <em>{t('只允许启用 / 禁用，或覆盖展示信息')}</em>
        </div>
        <div className="agent-discovery-list">
          {builtins.map((agent) => {
            const on = agent.enabled;
            return (
              <div key={agent.id} className={`discovery-row ${agent.installed ? '' : 'missing'}`}>
                <div className="discovery-icon" style={{ color: agent.color, borderColor: `${agent.color}33` }}>
                  {agent.icon ? <span>{agent.icon}</span> : <Bot size={17} />}
                </div>
                <div className="discovery-main">
                  <div className="discovery-title">
                    <span className="discovery-name">{agent.name}</span>
                    {agent.id === 'hive-demo' ? <span className="discovery-badge">{t('内置演示')}</span> : null}
                    {agent.overridden ? <span className="discovery-badge">{t('已覆盖')}</span> : null}
                    <AgentHealthBadge agent={agent} />
                  </div>
                  <div className="discovery-desc">{t(agent.description)}</div>
                  <AgentMeta agent={agent} />
                </div>
                <div className="agent-row-actions">
                  {on ? (
                    <button className="icon-btn tiny" title={t('启动新会话')} onClick={() => launch(agent)}>
                      <Play size={13} />
                    </button>
                  ) : null}
                  <button
                    className="icon-btn tiny"
                    title={agent.overridden ? t('编辑覆盖') : t('覆盖展示信息')}
                    onClick={() => {
                      setCreating(false);
                      setEditing(definitionFor(agent));
                    }}
                  >
                    <Pencil size={13} />
                  </button>
                  {agent.overridden ? (
                    <button className="icon-btn tiny danger-hover" title={t('恢复默认')} onClick={() => void remove(agent)}>
                      <RotateCcw size={13} />
                    </button>
                  ) : null}
                  <label
                    className={`switch ${on ? 'on' : ''} ${agent.installed ? '' : 'disabled'}`}
                    title={t('是否自动识别')}
                  >
                    <input
                      type="checkbox"
                      checked={on}
                      disabled={!agent.installed}
                      onChange={(event) => toggle(agent, event.target.checked)}
                    />
                    <span />
                  </label>
                </div>
              </div>
            );
          })}
        </div>
      </div>

      <div className="agent-config-group">
        <div className="agent-config-group-head">
          <span>{t('自定义 Agent')}</span>
          <em>{t('别名、参数、环境变量都保存在服务器')}</em>
        </div>
        <div className="agent-discovery-list">
          {customs.map((agent) => {
            const on = agent.enabled;
            return (
              <div key={agent.id} className={`discovery-row custom ${agent.installed ? '' : 'missing'}`}>
                <div className="discovery-icon" style={{ color: agent.color, borderColor: `${agent.color}33` }}>
                  {agent.icon ? <span>{agent.icon}</span> : <Bot size={17} />}
                </div>
                <div className="discovery-main">
                  <div className="discovery-title">
                    <span className="discovery-name">{agent.name}</span>
                    <span className="discovery-badge">{t('自定义')}</span>
                    <span className="discovery-id mono">{agent.id}</span>
                    <AgentHealthBadge agent={agent} />
                  </div>
                  {agent.description ? <div className="discovery-desc">{agent.description}</div> : null}
                  <AgentMeta agent={agent} />
                  {agent.envKeys.length ? (
                    <div className="discovery-meta mono">
                      <span>env: {agent.envKeys.join(', ')}</span>
                    </div>
                  ) : null}
                </div>
                <div className="agent-row-actions">
                  {on ? (
                    <button className="icon-btn tiny" title={t('启动新会话')} onClick={() => launch(agent)}>
                      <Play size={13} />
                    </button>
                  ) : null}
                  <button
                    className="icon-btn tiny"
                    title={t('编辑')}
                    onClick={() => {
                      setCreating(false);
                      setEditing(definitionFor(agent));
                    }}
                  >
                    <Pencil size={13} />
                  </button>
                  <button className="icon-btn tiny danger-hover" title={t('删除')} onClick={() => void remove(agent)}>
                    <Trash2 size={13} />
                  </button>
                  <label className={`switch ${on ? 'on' : ''}`} title={t('是否自动识别')}>
                    <input type="checkbox" checked={on} onChange={(event) => toggle(agent, event.target.checked)} />
                    <span />
                  </label>
                </div>
              </div>
            );
          })}
          {!customs.length ? (
            <div className="settings-loading">
              <Bot size={14} /> {t('还没有自定义 Agent。点击「添加自定义 Agent」注册一个。')}
            </div>
          ) : null}
        </div>
      </div>

      {loading && !agents.length ? (
        <div className="settings-loading">
          <Spinner size={14} /> {t('正在扫描已安装的 Agent…')}
        </div>
      ) : null}

      <div className="settings-note">
        <Terminal size={14} />
        <span>
          {t('启动 Agent 时只把参数拆成 argv 并逐个转义，不经过 shell 拼接；环境变量的值只保存在服务器，界面只显示键名。')}
        </span>
      </div>
    </section>
  );
}

function AgentHealthBadge({ agent }: { agent: DiscoveredAgent }) {
  if (agent.health === 'missing') return <span className="discovery-missing">{t('未检测到')}</span>;
  if (agent.health === 'probe-failed') {
    return (
      <span className="discovery-warn" title={agent.probeError || ''}>
        {t('已找到，版本探测失败')}
      </span>
    );
  }
  return (
    <span className="discovery-installed">
      <Check size={10} /> {agent.installed ? t('已安装') : t('已注册')}
    </span>
  );
}

function AgentMeta({ agent }: { agent: DiscoveredAgent }) {
  return (
    <div className="discovery-meta mono">
      <span>{agent.command}</span>
      {agent.launch ? <span>{t('启动：{command}', { command: agent.launch })}</span> : null}
      {agent.version ? <span>{agent.version}</span> : null}
      {!agent.version && agent.health === 'probe-failed' ? <span>{t('版本未知')}</span> : null}
      {agent.path ? <span className="discovery-path">{agent.path}</span> : null}
    </div>
  );
}

const AGENT_FIELD_ERRORS: Record<string, string> = {
  id: 'ID 只能包含小写字母、数字、点、下划线和连字符',
  name: '请填写名称',
  bin: '请填写可执行命令',
  aliases: '别名格式不正确',
  args: '参数格式不正确',
  launch: '启动模板格式不正确',
  env: '环境变量格式不正确（HIVE_ 前缀保留）',
  description: '描述过长',
  agent: 'Agent 定义格式不正确',
};

function AgentForm({
  initial,
  onCancel,
  onSave,
}: {
  initial: AgentDefinition | null;
  onCancel: () => void;
  onSave: (definition: AgentDefinition) => Promise<void>;
}) {
  const [name, setName] = useState(initial?.name ?? '');
  const [id, setId] = useState(initial?.id ?? '');
  const [idTouched, setIdTouched] = useState(!!initial);
  const [bin, setBin] = useState(initial?.bin ?? '');
  const [aliases, setAliases] = useState((initial?.aliases ?? []).join(', '));
  const [argsText, setArgsText] = useState(formatArgsForEditing(initial?.args ?? []));
  const [launch, setLaunch] = useState(initial?.launch ?? '');
  const [description, setDescription] = useState(initial?.description ?? '');
  const [color, setColor] = useState(initial?.color ?? '#8b9bb4');
  const [icon, setIcon] = useState(initial?.icon ?? '');
  const [envText, setEnvText] = useState((initial?.envKeys ?? []).map((key) => `${key}=`).join('\n'));
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const submit = async () => {
    setError(null);
    const env: Record<string, string> = {};
    for (const raw of envText.split('\n')) {
      const line = raw.trim();
      if (!line || line.startsWith('#')) continue;
      const index = line.indexOf('=');
      if (index <= 0) {
        setError(t('环境变量格式应为 KEY=VALUE，每行一个'));
        return;
      }
      env[line.slice(0, index).trim()] = line.slice(index + 1);
    }
    const candidate = {
      id: idTouched ? id.trim().toLowerCase() : slugifyAgentId(name),
      name: name.trim(),
      bin: bin.trim(),
      aliases: aliases
        .split(',')
        .map((value) => value.trim())
        .filter(Boolean),
      args: tokenizeArgs(argsText),
      ...(launch.trim() ? { launch: launch.trim() } : {}),
      // Always send env (even {}): an explicit empty map removes stored keys,
      // while empty values keep the existing secret on the server.
      env,
      ...(description.trim() ? { description: description.trim() } : {}),
      color,
      ...(icon.trim() ? { icon: icon.trim() } : {}),
    };
    const validation = normalizeAgentDefinition(candidate);
    if (!validation.ok) {
      setError(t(AGENT_FIELD_ERRORS[validation.field] ?? AGENT_FIELD_ERRORS.agent));
      return;
    }
    setSaving(true);
    try {
      await onSave(validation.value);
    } catch (err) {
      setError(err instanceof Error ? err.message : t('保存 Agent 失败'));
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="agent-form">
      <div className="agent-form-head">
        <div>
          <div className="settings-eyebrow">{initial ? 'EDIT AGENT' : 'NEW AGENT'}</div>
          <h2>{initial ? t('编辑 Agent') : t('添加自定义 Agent')}</h2>
        </div>
        <button className="icon-btn" title={t('取消')} onClick={onCancel}>
          <X size={15} />
        </button>
      </div>
      <div className="agent-form-grid">
        <label className="agent-field">
          <span>{t('名称')}</span>
          <input
            value={name}
            onChange={(event) => {
              setName(event.target.value);
              if (!idTouched) setId(slugifyAgentId(event.target.value));
            }}
            placeholder="My Agent"
          />
        </label>
        <label className="agent-field">
          <span>{t('ID')}</span>
          <input
            value={id}
            disabled={!!initial}
            onChange={(event) => {
              setIdTouched(true);
              setId(event.target.value);
            }}
            placeholder="my-agent"
            className="mono"
          />
        </label>
        <label className="agent-field">
          <span>{t('可执行命令')}</span>
          <input value={bin} onChange={(event) => setBin(event.target.value)} placeholder="my-agent" className="mono" />
        </label>
        <label className="agent-field">
          <span>{t('别名（逗号分隔）')}</span>
          <input
            value={aliases}
            onChange={(event) => setAliases(event.target.value)}
            placeholder="my-agent, ma"
            className="mono"
          />
        </label>
        <label className="agent-field">
          <span>{t('默认参数（空格分隔）')}</span>
          <input
            value={argsText}
            onChange={(event) => setArgsText(event.target.value)}
            placeholder="--model fast"
            className="mono"
          />
        </label>
        <label className="agent-field">
          <span>{t('启动模板（可选）')}</span>
          <input
            value={launch}
            onChange={(event) => setLaunch(event.target.value)}
            placeholder="npx -y @scope/agent"
            className="mono"
          />
          <em>{t('只做 argv 拆分，不执行 shell；填写后不再执行版本探测。')}</em>
        </label>
        <label className="agent-field">
          <span>{t('颜色')}</span>
          <span className="agent-color-row">
            <input type="color" value={color} onChange={(event) => setColor(event.target.value)} />
            <input value={color} onChange={(event) => setColor(event.target.value)} className="mono" />
          </span>
        </label>
        <label className="agent-field">
          <span>{t('图标（emoji 或字母）')}</span>
          <input value={icon} onChange={(event) => setIcon(event.target.value)} placeholder="🤖" />
        </label>
        <label className="agent-field wide">
          <span>{t('描述')}</span>
          <input value={description} onChange={(event) => setDescription(event.target.value)} />
        </label>
        <label className="agent-field wide">
          <span>{t('环境变量（每行 KEY=VALUE）')}</span>
          <textarea
            value={envText}
            onChange={(event) => setEnvText(event.target.value)}
            rows={3}
            className="mono"
            placeholder={'OPENAI_API_KEY=\nMY_FLAG=1'}
            spellCheck={false}
          />
          <em>{t('已保存的值不会回显；留空表示保持原值，删除整行表示移除该变量。')}</em>
        </label>
      </div>
      {error ? <div className="agent-form-error">{error}</div> : null}
      <div className="agent-form-actions">
        <button className="ghost-btn" onClick={onCancel} disabled={saving}>
          {t('取消')}
        </button>
        <button className="primary-btn" onClick={() => void submit()} disabled={saving}>
          {saving ? <Spinner size={13} /> : <Check size={14} />} {t('保存')}
        </button>
      </div>
    </div>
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
