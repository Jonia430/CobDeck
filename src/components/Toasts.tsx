import { AlertCircle, Check, Info, X } from 'lucide-react';
import { useApp } from '../store';

export function Toasts() {
  const toasts = useApp((s) => s.toasts);
  const dismiss = useApp((s) => s.dismissToast);
  return (
    <div className="toasts">
      {toasts.map((toast) => (
        <div key={toast.id} className={`toast toast-${toast.kind}`}>
          <span className="toast-icon">
            {toast.kind === 'error' ? <AlertCircle size={15} /> : toast.kind === 'success' ? <Check size={15} /> : <Info size={15} />}
          </span>
          <span className="toast-text">{toast.text}</span>
          <button className="toast-close" onClick={() => dismiss(toast.id)}>
            <X size={12} />
          </button>
        </div>
      ))}
    </div>
  );
}
