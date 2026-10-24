import { useState } from 'react';
import { ArrowRight, Eye, EyeOff, KeyRound } from 'lucide-react';
import { t } from '../lib/t';
import { useApp } from '../store';
import { Logo } from './Logo';

export function Login() {
  const login = useApp((s) => s.login);
  const booting = useApp((s) => s.booting);
  const authError = useApp((s) => s.authError);
  const [value, setValue] = useState('');
  const [reveal, setReveal] = useState(false);

  const submit = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!value.trim() || booting) return;
    await login(value.trim());
  };

  return (
    <div className="login">
      <div className="login-bg" />
      <div className="login-brand">
        <Logo size={30} />
        <span>HIVE</span>
        <em>AGENT WORKSPACE</em>
      </div>
      <form className="login-card" onSubmit={submit}>
        <div className="login-badge">
          <KeyRound size={15} /> {t('访问令牌')}
        </div>
        <h1>{t('连接你的 Agent 服务器')}</h1>
        <p className="login-lead">
          {t('输入服务端启动时打印的 token。它保存在状态目录的')} <code>token</code>{' '}
          {t('文件里，不会发往第三方。')}
        </p>
        <label className="field">
          <span>Token</span>
          <div className="input-with-action">
            <input
              autoFocus
              type={reveal ? 'text' : 'password'}
              value={value}
              onChange={(event) => setValue(event.target.value)}
              placeholder={t('粘贴 token…')}
              spellCheck={false}
              autoComplete="off"
            />
            <button
              type="button"
              className="icon-btn"
              onClick={() => setReveal((v) => !v)}
              title={reveal ? t('隐藏') : t('显示')}
              aria-label={reveal ? t('隐藏') : t('显示')}
              aria-pressed={reveal}
            >
              {reveal ? <EyeOff size={15} /> : <Eye size={15} />}
            </button>
          </div>
        </label>
        {authError ? <div className="login-error">{authError}</div> : null}
        <button className="primary-btn login-submit" type="submit" disabled={booting || !value.trim()}>
          {booting ? t('连接中…') : t('进入工作台')}
          <ArrowRight size={15} />
        </button>
        <div className="login-foot">
          <span className="mono">ssh -L 7420:127.0.0.1:7420 user@host</span>
          <span>{t('远程机器请先建 SSH 隧道')}</span>
        </div>
      </form>
      <div className="login-corner">MULTI-AGENT · SPLIT PANES · PERSISTENT SESSIONS</div>
    </div>
  );
}
