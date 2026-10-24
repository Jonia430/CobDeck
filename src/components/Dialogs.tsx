import { useEffect, useMemo, useRef, useState } from 'react';
import {
  Activity,
  Boxes,
  FolderPlus,
  GitBranch,
  Keyboard,
  Maximize2,
  Plus,
  Sparkles,
  SquareTerminal,
  Terminal,
  X,
} from 'lucide-react';
import { useApp, activeWorkspace } from '../store';
import { Kbd } from './common';

export function Dialogs() {
  const dialog = useApp((s) => s.dialog);
  const confirm = useApp((s) => s.confirm);
  return (
    <>
      {dialog === 'new-agent' ? <NewAgentDialog /> : null}
      {dialog === 'add-workspace' ? <AddWorkspaceDialog /> : null}
      {dialog === 'shortcuts' ? <ShortcutsDialog /> : null}
      {confirm ? <ConfirmDialog /> : null}
    </>
  );
}

function Modal({ children, onClose, wide }: { children: React.ReactNode; onClose: () => void; wide?: boolean }) {
  useEffect(() => {
    const handler = (event: KeyboardEvent) => {
      if (event.key === 'Escape') onClose();
    };
    window.addEventListener('keydown', handler, true);
    return () => window.removeEventListener('keydown', handler, true);
  }, [onClose]);
  return (
    <div className="modal-backdrop" onPointerDown={onClose}>
      <div className={`modal ${wide ? 'modal-wide' : ''}`} onPointerDown={(event) => event.stopPropagation()}>
        {children}
      </div>
    </div>
  );
}

const PRESETS = [
  { id: 'shell', label: 'Shell', command: '', desc: '交互式 shell，直接操作服务器', icon: <Terminal size={16} /> },
  { id: 'claude', label: 'Claude Code', command: 'claude', desc: 'Anthropic 的终端 Agent', icon: <Sparkles size={16} /> },
  { id: 'codex', label: 'Codex', command: 'codex', desc: 'OpenAI Codex CLI', icon: <Boxes size={16} /> },
  { id: 'aider', label: 'Aider', command: 'aider', desc: '结对编程 Agent', icon: <SquareTerminal size={16} /> },
  { id: 'custom', label: '自定义', command: '', desc: '任意命令 / 脚本', icon: <Terminal size={16} /> },
];

function NewAgentDialog() {
  const context = useApp((s) => s.newAgentContext);
  const workspace = useApp((s) => activeWorkspace(s));
  const createSession = useApp((s) => s.createSession);
  const closeDialog = useApp((s) => s.closeDialog);
  const toast = useApp((s) => s.toast);
  const [preset, setPreset] = useState('shell');
  const [command, setCommand] = useState('');
  const [name, setName] = useState('');
  const [cwdRel, setCwdRel] = useState('');
  const [mode, setMode] = useState<'split' | 'tab'>(context.mode);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    inputRef.current?.focus();
  }, []);

  const choosePreset = (id: string) => {
    setPreset(id);
    const found = PRESETS.find((p) => p.id === id);
    if (found && id !== 'custom') setCommand(found.command);
    if (id === 'custom') setCommand('');
  };

  const submit = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!workspace || busy) return;
    setBusy(true);
    setError(null);
    try {
      await createSession({
        name: name.trim() || undefined,
        command: command.trim(),
        cwdRel,
        context: { ...context, mode },
      });
      toast('success', `已启动 ${name.trim() || command.trim() || 'shell'}`);
    } catch (err) {
      setError(err instanceof Error ? err.message : '启动失败');
      setBusy(false);
    }
  };

  return (
    <Modal onClose={closeDialog} wide>
      <form className="dialog new-agent-dialog" onSubmit={submit}>
        <div className="dialog-head">
          <div>
            <div className="dialog-eyebrow">NEW SESSION</div>
            <h2>启动一个 Agent</h2>
          </div>
          <button type="button" className="icon-btn" onClick={closeDialog}>
            <X size={16} />
          </button>
        </div>

        <div className="preset-grid">
          {PRESETS.map((item) => (
            <button
              key={item.id}
              type="button"
              className={`preset-card ${preset === item.id ? 'active' : ''}`}
              onClick={() => choosePreset(item.id)}
            >
              <span className="preset-icon">{item.icon}</span>
              <span className="preset-label">{item.label}</span>
              <span className="preset-desc">{item.desc}</span>
            </button>
          ))}
        </div>

        <label className="field">
          <span>命令</span>
          <input
            ref={inputRef}
            className="mono"
            value={command}
            onChange={(event) => {
              setCommand(event.target.value);
              if (!name) setPreset('custom');
            }}
            placeholder={preset === 'shell' ? '（留空 = 只开 shell）' : '例如 claude --dangerously-skip-permissions'}
            spellCheck={false}
          />
          <small>命令会在交互式 shell 中执行；Agent 退出后 shell 仍然保留。</small>
        </label>

        <div className="field-row">
          <label className="field">
            <span>名称（可选）</span>
            <input value={name} onChange={(event) => setName(event.target.value)} placeholder="自动命名" spellCheck={false} />
          </label>
          <label className="field">
            <span>工作目录</span>
            <div className="input-prefix">
              <span className="mono prefix">{workspace ? workspace.root.replace(/[\\/]$/, '') : ''}/</span>
              <input
                className="mono"
                value={cwdRel}
                onChange={(event) => setCwdRel(event.target.value.replace(/^[./\\]+/, ''))}
                placeholder="（工作区根目录）"
                spellCheck={false}
              />
            </div>
          </label>
        </div>

        <div className="mode-row">
          <span className="field-label">打开方式</span>
          <div className="segmented">
            <button type="button" className={mode === 'split' ? 'active' : ''} onClick={() => setMode('split')}>
              分屏到当前标签
            </button>
            <button type="button" className={mode === 'tab' ? 'active' : ''} onClick={() => setMode('tab')}>
              新建标签页
            </button>
          </div>
        </div>

        {error ? <div className="form-error">{error}</div> : null}

        <div className="dialog-actions">
          <span className="dialog-hint">
            <Kbd>Ctrl</Kbd>+<Kbd>B</Kbd> 前缀键 · <Kbd>Ctrl</Kbd>+<Kbd>K</Kbd> 命令面板
          </span>
          <button type="button" className="ghost-btn" onClick={closeDialog}>
            取消
          </button>
          <button type="submit" className="primary-btn" disabled={busy || !workspace}>
            <Plus size={14} />
            {busy ? '启动中…' : '启动'}
          </button>
        </div>
      </form>
    </Modal>
  );
}

function AddWorkspaceDialog() {
  const info = useApp((s) => s.info);
  const addWorkspace = useApp((s) => s.addWorkspace);
  const closeDialog = useApp((s) => s.closeDialog);
  const [path, setPath] = useState(info?.cwd || '');
  const [name, setName] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const submit = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!path.trim() || busy) return;
    setBusy(true);
    setError(null);
    try {
      await addWorkspace(path.trim(), name.trim() || undefined);
      closeDialog();
    } catch (err) {
      setError(err instanceof Error ? err.message : '添加失败');
      setBusy(false);
    }
  };

  return (
    <Modal onClose={closeDialog}>
      <form className="dialog" onSubmit={submit}>
        <div className="dialog-head">
          <div>
            <div className="dialog-eyebrow">WORKSPACE</div>
            <h2>添加工作区</h2>
          </div>
          <button type="button" className="icon-btn" onClick={closeDialog}>
            <X size={16} />
          </button>
        </div>
        <p className="dialog-desc">
          工作区是 <span className="mono">{info?.hostname || 'agent 服务器'}</span> 上的一个目录。文件、Git、终端都以它为根。
        </p>
        <label className="field">
          <span>服务器上的绝对路径</span>
          <input
            autoFocus
            className="mono"
            value={path}
            onChange={(event) => setPath(event.target.value)}
            placeholder={info?.cwd || '/home/you/project'}
            spellCheck={false}
          />
          <small>浏览器不访问本地磁盘；这里的路径由运行 hive 的机器解析。</small>
        </label>
        <label className="field">
          <span>显示名称（可选）</span>
          <input value={name} onChange={(event) => setName(event.target.value)} placeholder="默认使用目录名" />
        </label>
        {error ? <div className="form-error">{error}</div> : null}
        <div className="dialog-actions">
          <span className="dialog-hint mono">{info?.platform}/{info?.arch}</span>
          <button type="button" className="ghost-btn" onClick={closeDialog}>
            取消
          </button>
          <button type="submit" className="primary-btn" disabled={busy || !path.trim()}>
            <FolderPlus size={14} /> {busy ? '添加中…' : '添加'}
          </button>
        </div>
      </form>
    </Modal>
  );
}

function ShortcutsDialog() {
  const closeDialog = useApp((s) => s.closeDialog);
  return (
    <Modal onClose={closeDialog} wide>
      <div className="dialog shortcuts-dialog">
        <div className="dialog-head">
          <div>
            <div className="dialog-eyebrow">KEYBOARD</div>
            <h2>快捷键</h2>
          </div>
          <button type="button" className="icon-btn" onClick={closeDialog}>
            <X size={16} />
          </button>
        </div>
        <div className="shortcut-grid">
          <ShortcutGroup title="终端 / 窗格" icon={<SquareTerminal size={14} />}>
            <Shortcut keys={['Ctrl', 'B']} label="进入前缀模式" />
            <Shortcut keys={['Ctrl', 'B', '%']} label="向右分屏" />
            <Shortcut keys={['Ctrl', 'B', '"']} label="向下分屏" />
            <Shortcut keys={['Ctrl', 'B', 'X']} label="关闭窗格（保留会话）" />
            <Shortcut keys={['Ctrl', 'B', '方向键']} label="切换窗格" />
            <Shortcut keys={['Ctrl', 'B', 'Z']} label="编辑器全屏" />
            <Shortcut keys={['Ctrl', 'F']} label="终端内查找" />
            <Shortcut keys={['Ctrl', 'Shift', 'C/V']} label="复制 / 粘贴" />
          </ShortcutGroup>
          <ShortcutGroup title="标签页" icon={<Boxes size={14} />}>
            <Shortcut keys={['Ctrl', 'B', 'C']} label="新建 Agent 标签页" />
            <Shortcut keys={['Ctrl', 'B', 'N']} label="下一个标签" />
            <Shortcut keys={['Ctrl', 'B', 'P']} label="上一个标签" />
            <Shortcut keys={['Ctrl', 'B', '1-9']} label="跳转到标签" />
            <Shortcut keys={['双击']} label="重命名标签" />
          </ShortcutGroup>
          <ShortcutGroup title="文件 / Git" icon={<GitBranch size={14} />}>
            <Shortcut keys={['Ctrl', 'P']} label="快速打开文件" />
            <Shortcut keys={['Ctrl', 'K']} label="命令面板" />
            <Shortcut keys={['拖拽']} label="文件路径插入终端" />
            <Shortcut keys={['Ctrl', 'S']} label="保存编辑中的文件" />
          </ShortcutGroup>
          <ShortcutGroup title="全局" icon={<Keyboard size={14} />}>
            <Shortcut keys={['?']} label="本帮助" />
            <Shortcut keys={['Esc']} label="关闭弹层 / 退出全屏" />
            <Shortcut keys={['Ctrl', 'B', '?']} label="快捷键帮助" />
          </ShortcutGroup>
        </div>
        <div className="dialog-actions">
          <span className="dialog-hint">终端里的组合键大多被 Agent 占用，因此窗格操作使用 Ctrl+B 前缀。</span>
          <button className="primary-btn" onClick={closeDialog}>
            知道了
          </button>
        </div>
      </div>
    </Modal>
  );
}

function ShortcutGroup({ title, icon, children }: { title: string; icon: React.ReactNode; children: React.ReactNode }) {
  return (
    <div className="shortcut-group">
      <h3>
        {icon} {title}
      </h3>
      <div className="shortcut-list">{children}</div>
    </div>
  );
}

function Shortcut({ keys, label }: { keys: string[]; label: string }) {
  return (
    <div className="shortcut-row">
      <span className="shortcut-keys">
        {keys.map((key, index) => (
          <span key={index}>
            <Kbd>{key}</Kbd>
            {index < keys.length - 1 ? <span className="plus">+</span> : null}
          </span>
        ))}
      </span>
      <span className="shortcut-label">{label}</span>
    </div>
  );
}

function ConfirmDialog() {
  const confirm = useApp((s) => s.confirm);
  const resolveConfirm = useApp((s) => s.resolveConfirm);
  const danger = confirm?.danger;
  useEffect(() => {
    const handler = (event: KeyboardEvent) => {
      if (event.key === 'Enter') {
        event.preventDefault();
        resolveConfirm(true);
      }
    };
    window.addEventListener('keydown', handler, true);
    return () => window.removeEventListener('keydown', handler, true);
  }, [resolveConfirm]);

  if (!confirm) return null;
  return (
    <Modal onClose={() => resolveConfirm(false)}>
      <div className="dialog confirm-dialog">
        <div className={`confirm-icon ${danger ? 'danger' : ''}`}>
          <Activity size={20} />
        </div>
        <h2>{confirm.title}</h2>
        <p>{confirm.message}</p>
        <div className="dialog-actions">
          <button className="ghost-btn" onClick={() => resolveConfirm(false)}>
            取消
          </button>
          <button className={danger ? 'danger-btn' : 'primary-btn'} onClick={() => resolveConfirm(true)}>
            {confirm.confirmLabel || '确认'}
          </button>
        </div>
      </div>
    </Modal>
  );
}
