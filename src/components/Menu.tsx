import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';

export interface MenuItem {
  label: string;
  icon?: React.ReactNode;
  danger?: boolean;
  disabled?: boolean;
  separator?: boolean;
  hint?: string;
  onClick: () => void;
}

interface MenuButtonProps {
  items: MenuItem[];
  title?: string;
  className?: string;
  children: React.ReactNode;
  align?: 'left' | 'right';
}

export function MenuButton({ items, title, className, children, align = 'right' }: MenuButtonProps) {  const [position, setPosition] = useState<{ left: number; top: number } | null>(null);
  const buttonRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!position) return;
    const close = (event: PointerEvent) => {
      const target = event.target as Node;
      if (menuRef.current?.contains(target) || buttonRef.current?.contains(target)) return;
      setPosition(null);
    };
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') setPosition(null);
    };
    window.addEventListener('pointerdown', close, true);
    window.addEventListener('keydown', onKey, true);
    window.addEventListener('resize', () => setPosition(null));
    return () => {
      window.removeEventListener('pointerdown', close, true);
      window.removeEventListener('keydown', onKey, true);
      window.removeEventListener('resize', () => setPosition(null));
    };
  }, [position]);

  const open = () => {
    const rect = buttonRef.current?.getBoundingClientRect();
    if (!rect) return;
    const width = 208;
    const left = align === 'right' ? Math.max(8, rect.right - width) : Math.min(window.innerWidth - width - 8, rect.left);
    const top = Math.min(window.innerHeight - items.length * 30 - 24, rect.bottom + 5);
    setPosition({ left, top });
  };

  return (
    <>
      <button
        ref={buttonRef}
        type="button"
        title={title}
        className={className}
        onClick={(event) => {
          event.stopPropagation();
          if (position) setPosition(null);
          else open();
        }}
      >
        {children}
      </button>
      {position
        ? createPortal(
            <div ref={menuRef} className="popmenu" style={{ left: position.left, top: position.top }} onPointerDown={(e) => e.stopPropagation()}>
              {items.map((item, index) =>
                item.separator ? (
                  <div key={index} className="popmenu-sep" />
                ) : (
                  <button
                    key={index}
                    type="button"
                    className={`popmenu-item ${item.danger ? 'danger' : ''}`}
                    disabled={item.disabled}
                    onClick={() => {
                      setPosition(null);
                      if (!item.disabled) item.onClick();
                    }}
                  >
                    <span className="popmenu-icon">{item.icon}</span>
                    <span className="popmenu-label">{item.label}</span>
                    {item.hint ? <span className="popmenu-hint">{item.hint}</span> : null}
                  </button>
                ),
              )}
            </div>,
            document.body,
          )
        : null}
    </>
  );
}

export function ContextMenu({
  items,
  x,
  y,
  onClose,
}: {
  items: MenuItem[];
  x: number;
  y: number;
  onClose: () => void;
}) {
  const menuRef = useRef<HTMLDivElement>(null);
  const [position, setPosition] = useState({ left: x, top: y });

  useLayoutEffect(() => {
    const rect = menuRef.current?.getBoundingClientRect();
    if (!rect) return;
    const left = Math.max(8, Math.min(x, window.innerWidth - rect.width - 8));
    const top = Math.max(8, Math.min(y, window.innerHeight - rect.height - 8));
    if (left !== position.left || top !== position.top) setPosition({ left, top });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [x, y, items.length]);

  useEffect(() => {
    const close = (event: Event) => {
      const target = event.target as Node | null;
      if (target && menuRef.current?.contains(target)) return;
      onClose();
    };
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') onClose();
    };
    window.addEventListener('pointerdown', close, true);
    window.addEventListener('keydown', onKey, true);
    window.addEventListener('resize', onClose);
    window.addEventListener('scroll', onClose, true);
    return () => {
      window.removeEventListener('pointerdown', close, true);
      window.removeEventListener('keydown', onKey, true);
      window.removeEventListener('resize', onClose);
      window.removeEventListener('scroll', onClose, true);
    };
  }, [onClose]);

  return createPortal(
    <div
      ref={menuRef}
      className="popmenu context-menu"
      style={{ left: position.left, top: position.top }}
      onPointerDown={(event) => event.stopPropagation()}
      onContextMenu={(event) => event.preventDefault()}
    >
      {items.map((item, index) =>
        item.separator ? (
          <div key={index} className="popmenu-sep" />
        ) : (
          <button
            key={index}
            type="button"
            className={`popmenu-item ${item.danger ? 'danger' : ''}`}
            disabled={item.disabled}
            onClick={() => {
              onClose();
              if (!item.disabled) item.onClick();
            }}
          >
            <span className="popmenu-icon">{item.icon}</span>
            <span className="popmenu-label">{item.label}</span>
            {item.hint ? <span className="popmenu-hint">{item.hint}</span> : null}
          </button>
        ),
      )}
    </div>,
    document.body,
  );
}
