import { Fragment, useEffect, useLayoutEffect, useRef, useState } from 'react';
import type { CSSProperties, KeyboardEvent as ReactKeyboardEvent, ReactNode, RefObject } from 'react';
import { createPortal } from 'react-dom';
import { t } from '../lib/t';

export interface MenuItem {
  label: string;
  icon?: ReactNode;
  danger?: boolean;
  disabled?: boolean;
  separator?: boolean;
  hint?: string;
  onClick: () => void;
}

interface MenuSurfaceProps {
  items: MenuItem[];
  menuRef: RefObject<HTMLDivElement | null>;
  label: string;
  className?: string;
  style: CSSProperties;
  touch?: boolean;
  onClose: (restoreFocus: boolean) => void;
}

/**
 * Shared popup surface for right-click menus and menu buttons.
 *
 * WAI-ARIA menu semantics: role=menu / menuitem, roving focus with the arrow
 * keys plus Home/End, Enter/Space activates, Escape closes and restores focus.
 * Tab closes the menu instead of trapping focus inside it.
 */
function MenuSurface({ items, menuRef, label, className, style, touch, onClose }: MenuSurfaceProps) {
  const buttonsRef = useRef<Array<HTMLButtonElement | null>>([]);

  const enabledButtons = () =>
    buttonsRef.current.filter((button): button is HTMLButtonElement => !!button && !button.disabled);

  const focusAt = (index: number) => {
    const buttons = enabledButtons();
    if (!buttons.length) return;
    const next = ((index % buttons.length) + buttons.length) % buttons.length;
    buttons[next].focus({ preventScroll: true });
  };

  useEffect(() => {
    // Focus the first item so keyboard users are inside the menu immediately.
    // The page is not focus-trapped: Tab closes the menu again.
    const timer = requestAnimationFrame(() => focusAt(0));
    return () => cancelAnimationFrame(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const onKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    const buttons = enabledButtons();
    const current = buttons.indexOf(document.activeElement as HTMLButtonElement);
    if (event.key === 'ArrowDown') {
      event.preventDefault();
      event.stopPropagation();
      focusAt(current + 1);
      return;
    }
    if (event.key === 'ArrowUp') {
      event.preventDefault();
      event.stopPropagation();
      focusAt(current < 0 ? -1 : current - 1);
      return;
    }
    if (event.key === 'Home') {
      event.preventDefault();
      event.stopPropagation();
      focusAt(0);
      return;
    }
    if (event.key === 'End') {
      event.preventDefault();
      event.stopPropagation();
      focusAt(buttons.length - 1);
      return;
    }
    if (event.key === 'Enter' || event.key === ' ') {
      if (current < 0) return;
      event.preventDefault();
      event.stopPropagation();
      buttons[current].click();
      return;
    }
    if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      onClose(true);
      return;
    }
    if (event.key === 'Tab') {
      // Do not trap the whole page: Tab leaves the menu (focus returns to the trigger).
      event.preventDefault();
      event.stopPropagation();
      onClose(true);
    }
  };

  return (
    <div
      ref={menuRef}
      className={`popmenu ${className || ''} ${touch ? 'touch-menu' : ''}`}
      style={style}
      role="menu"
      aria-label={label}
      tabIndex={-1}
      onKeyDown={onKeyDown}
      onPointerDown={(event) => event.stopPropagation()}
      onContextMenu={(event) => event.preventDefault()}
    >
      {items.map((item, index) =>
        item.separator && !item.label ? (
          <div key={index} className="popmenu-sep" role="separator" />
        ) : (
          <Fragment key={index}>
            {item.separator ? <div className="popmenu-sep" role="separator" /> : null}
            <button
              ref={(element) => {
                buttonsRef.current[index] = element;
              }}
              type="button"
              role="menuitem"
              aria-disabled={item.disabled || undefined}
              className={`popmenu-item ${item.danger ? 'danger' : ''}`}
              disabled={item.disabled}
              onClick={() => {
                if (item.disabled) return;
                onClose(true);
                item.onClick();
              }}
            >
              <span className="popmenu-icon" aria-hidden="true">
                {item.icon}
              </span>
              <span className="popmenu-label">{item.label}</span>
              {item.hint ? <span className="popmenu-hint">{item.hint}</span> : null}
            </button>
          </Fragment>
        ),
      )}
    </div>
  );
}

function focusFallback(): void {
  const element = document.querySelector<HTMLElement>(
    '[role="tab"][aria-selected="true"], .tab.active, .tab-add, .pane.active .pane-name',
  );
  element?.focus({ preventScroll: true });
}

interface MenuButtonProps {
  items: MenuItem[];
  title?: string;
  className?: string;
  children: ReactNode;
  align?: 'left' | 'right';
}

export function MenuButton({ items, title, className, children, align = 'right' }: MenuButtonProps) {
  const [position, setPosition] = useState<{ left: number; top: number } | null>(null);
  const buttonRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const closeRef = useRef<(restoreFocus: boolean) => void>(() => {});
  const pos = position;

  const close = (restoreFocus: boolean) => {
    setPosition(null);
    if (!restoreFocus) return;
    const target = buttonRef.current;
    if (target?.isConnected) target.focus({ preventScroll: true });
    else focusFallback();
  };
  closeRef.current = close;

  useEffect(() => {
    if (!pos) return;
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target as Node | null;
      if (target && menuRef.current?.contains(target)) return;
      if (target && buttonRef.current?.contains(target)) return;
      closeRef.current(false);
    };
    const onResize = () => closeRef.current(false);
    const onScroll = () => closeRef.current(false);
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return;
      if (document.activeElement instanceof Node && menuRef.current?.contains(document.activeElement)) return;
      event.preventDefault();
      event.stopPropagation();
      closeRef.current(true);
    };
    window.addEventListener('pointerdown', onPointerDown, true);
    window.addEventListener('resize', onResize);
    window.addEventListener('scroll', onScroll, true);
    window.addEventListener('keydown', onKey, true);
    return () => {
      window.removeEventListener('pointerdown', onPointerDown, true);
      window.removeEventListener('resize', onResize);
      window.removeEventListener('scroll', onScroll, true);
      window.removeEventListener('keydown', onKey, true);
    };
  }, [pos]);

  const open = () => {
    const rect = buttonRef.current?.getBoundingClientRect();
    if (!rect) return;
    const width = 208;
    const coarse =
      typeof window !== 'undefined' &&
      typeof window.matchMedia === 'function' &&
      window.matchMedia('(pointer: coarse)').matches;
    const rowHeight = coarse ? 42 : 32;
    const estimatedHeight = Math.min(window.innerHeight - 16, items.length * rowHeight + 12);
    const left =
      align === 'right'
        ? Math.max(8, Math.min(window.innerWidth - width - 8, rect.right - width))
        : Math.max(8, Math.min(window.innerWidth - width - 8, rect.left));
    const top = Math.max(8, Math.min(window.innerHeight - estimatedHeight - 8, rect.bottom + 5));
    setPosition({ left, top });
  };

  return (
    <>
      <button
        ref={buttonRef}
        type="button"
        title={title}
        aria-label={title}
        aria-haspopup="menu"
        aria-expanded={position ? true : false}
        className={className}
        onClick={(event) => {
          event.stopPropagation();
          if (position) close(true);
          else open();
        }}
      >
        {children}
      </button>
      {position
        ? createPortal(
            <MenuSurface
              items={items}
              menuRef={menuRef}
              label={title || t('操作菜单')}
              className="menu-button-menu"
              style={{ left: position.left, top: position.top }}
              onClose={close}
            />,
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
  label,
  touch,
  returnFocus,
  onClose,
}: {
  items: MenuItem[];
  x: number;
  y: number;
  /** Accessible name of the menu, e.g. "main 标签页菜单". */
  label?: string;
  /** Larger touch targets for long-press / coarse-pointer menus. */
  touch?: boolean;
  returnFocus?: HTMLElement | null;
  onClose: () => void;
}) {
  const menuRef = useRef<HTMLDivElement>(null);
  const [position, setPosition] = useState({ left: x, top: y });
  const [returnTarget] = useState<HTMLElement | null>(() => {
    if (returnFocus) return returnFocus;
    if (typeof document === 'undefined') return null;
    return document.activeElement instanceof HTMLElement ? document.activeElement : null;
  });
  const closeRef = useRef<(restoreFocus: boolean) => void>(() => {});

  const close = (restoreFocus: boolean) => {
    onClose();
    if (!restoreFocus) return;
    if (returnTarget?.isConnected) returnTarget.focus({ preventScroll: true });
    else if (returnTarget === null || !returnTarget.isConnected) focusFallback();
  };
  closeRef.current = close;

  useLayoutEffect(() => {
    const rect = menuRef.current?.getBoundingClientRect();
    if (!rect) return;
    const left = Math.max(8, Math.min(x, window.innerWidth - rect.width - 8));
    const top = Math.max(8, Math.min(y, window.innerHeight - rect.height - 8));
    setPosition((current) => (current.left === left && current.top === top ? current : { left, top }));
  }, [x, y, items.length]);

  useEffect(() => {
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target as Node | null;
      if (target && menuRef.current?.contains(target)) return;
      closeRef.current(false);
    };
    const onResize = () => closeRef.current(false);
    const onScroll = () => closeRef.current(false);
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return;
      if (document.activeElement instanceof Node && menuRef.current?.contains(document.activeElement)) return;
      event.preventDefault();
      event.stopPropagation();
      closeRef.current(true);
    };
    window.addEventListener('pointerdown', onPointerDown, true);
    window.addEventListener('resize', onResize);
    window.addEventListener('scroll', onScroll, true);
    window.addEventListener('keydown', onKey, true);
    return () => {
      window.removeEventListener('pointerdown', onPointerDown, true);
      window.removeEventListener('resize', onResize);
      window.removeEventListener('scroll', onScroll, true);
      window.removeEventListener('keydown', onKey, true);
    };
  }, []);

  return createPortal(
    <MenuSurface
      items={items}
      menuRef={menuRef}
      label={label || t('操作菜单')}
      className="context-menu"
      style={{ left: position.left, top: position.top }}
      touch={touch}
      onClose={close}
    />,
    document.body,
  );
}
