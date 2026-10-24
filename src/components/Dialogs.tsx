import { useEffect, useState } from 'react';
import { Activity, FolderPlus, X } from 'lucide-react';
import { useApp } from '../store';

export function Dialogs() {
  const dialog = useApp((s) => s.dialog);
  const confirm = useApp((s) => s.confirm);
  return (
    <>
      {dialog === 'add-workspace' ? <AddWorkspaceDialog /> : null}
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
