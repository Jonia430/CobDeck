import { Logo } from './Logo';
import { t } from '../lib/t';

export function Splash() {
  return (
    <div className="splash">
      <div className="splash-grid" />
      <div className="splash-center">
        <Logo size={64} glow />
        <div className="splash-word">HIVE</div>
        <div className="splash-sub">AGENT WORKSPACE</div>
        <div className="splash-bar">
          <span />
        </div>
        <div className="splash-hint">{t('正在连接 agent 服务器…')}</div>
      </div>
      <div className="splash-foot">SESSION · PTY · FILES · GIT</div>
    </div>
  );
}
