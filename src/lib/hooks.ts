import { useCallback, useEffect, useRef, useState } from 'react';
import type { MouseEvent as ReactMouseEvent, PointerEvent as ReactPointerEvent } from 'react';

/**
 * T05: small pointer/keyboard helpers for touch and responsive behaviour.
 *
 * Both hooks are intentionally UI-only: they never touch the terminal input
 * model, and long press only fires for touch/pen pointers so a mouse can never
 * trigger the mobile context-menu path by accident.
 */

export function useMediaQuery(query: string): boolean {
  const [matches, setMatches] = useState(() => {
    if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return false;
    return window.matchMedia(query).matches;
  });

  useEffect(() => {
    if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return;
    const list = window.matchMedia(query);
    const onChange = (event: MediaQueryListEvent) => setMatches(event.matches);
    setMatches(list.matches);
    if (typeof list.addEventListener === 'function') {
      list.addEventListener('change', onChange);
      return () => list.removeEventListener('change', onChange);
    }
    // Safari < 14 fallback.
    list.addListener(onChange);
    return () => list.removeListener(onChange);
  }, [query]);

  return matches;
}

export interface LongPressPoint {
  x: number;
  y: number;
  /** Element that received pointerdown; long-press callers can read data-* attributes. */
  target: HTMLElement;
}

interface PendingPress {
  timer: ReturnType<typeof setTimeout>;
  pointerId: number;
  x: number;
  y: number;
  target: HTMLElement;
}

export interface LongPressOptions {
  /** Hold time before the menu opens. */
  delay?: number;
  /** Movement (px) that cancels the press, so scrolling never opens a menu. */
  tolerance?: number;
  onLongPress: (point: LongPressPoint) => void;
}

export interface LongPressApi {
  handlers: {
    onPointerDown: (event: ReactPointerEvent<HTMLElement>) => void;
    onPointerMove: (event: ReactPointerEvent<HTMLElement>) => void;
    onPointerUp: (event: ReactPointerEvent<HTMLElement>) => void;
    onPointerCancel: (event: ReactPointerEvent<HTMLElement>) => void;
    onPointerLeave: (event: ReactPointerEvent<HTMLElement>) => void;
    onLostPointerCapture: (event: ReactPointerEvent<HTMLElement>) => void;
  };
  /** True once if a long press just fired; use it to swallow the trailing click. */
  consumeClick: () => boolean;
  /** Swallow the browser context menu / duplicate custom menu right after a press. */
  suppressContextMenu: (event: ReactMouseEvent) => boolean;
}

export function useLongPress({ delay = 500, tolerance = 10, onLongPress }: LongPressOptions): LongPressApi {
  const pending = useRef<PendingPress | null>(null);
  const firedAt = useRef(0);
  const callback = useRef(onLongPress);
  callback.current = onLongPress;

  const cancel = useCallback(() => {
    if (!pending.current) return;
    clearTimeout(pending.current.timer);
    pending.current = null;
  }, []);

  // Scrolling (tabs, pane body, menus) always cancels a pending hold.
  useEffect(() => {
    const onScroll = () => cancel();
    window.addEventListener('scroll', onScroll, true);
    return () => {
      window.removeEventListener('scroll', onScroll, true);
      cancel();
    };
  }, [cancel]);

  const onPointerDown = useCallback(
    (event: ReactPointerEvent<HTMLElement>) => {
      if (event.pointerType !== 'touch' && event.pointerType !== 'pen') return;
      if (event.button !== 0) return;
      // Never start a hold from a form control / button (e.g. an inline rename
      // input or the touch "more" affordance).
      const origin = event.target as HTMLElement | null;
      if (origin?.closest('input, textarea, select, button, [contenteditable="true"]')) return;
      cancel();
      const target = event.currentTarget;
      const pointerId = event.pointerId;
      const x = event.clientX;
      const y = event.clientY;
      const timer = setTimeout(() => {
        if (!pending.current || pending.current.pointerId !== pointerId) return;
        pending.current = null;
        firedAt.current = performance.now();
        callback.current({ x, y, target });
      }, delay);
      pending.current = { timer, pointerId, x, y, target };
    },
    [cancel, delay],
  );

  const onPointerMove = useCallback(
    (event: ReactPointerEvent<HTMLElement>) => {
      const press = pending.current;
      if (!press || press.pointerId !== event.pointerId) return;
      if (Math.hypot(event.clientX - press.x, event.clientY - press.y) > tolerance) cancel();
    },
    [cancel, tolerance],
  );

  const onPointerUp = useCallback(
    (event: ReactPointerEvent<HTMLElement>) => {
      if (pending.current?.pointerId === event.pointerId) cancel();
    },
    [cancel],
  );

  const consumeClick = useCallback(() => {
    if (!firedAt.current || performance.now() - firedAt.current > 700) return false;
    firedAt.current = 0;
    return true;
  }, []);

  const suppressContextMenu = useCallback((event: ReactMouseEvent) => {
    if (!firedAt.current || performance.now() - firedAt.current > 900) return false;
    event.preventDefault();
    event.stopPropagation();
    return true;
  }, []);

  return {
    handlers: {
      onPointerDown,
      onPointerMove,
      onPointerUp,
      onPointerCancel: onPointerUp,
      onPointerLeave: onPointerUp,
      onLostPointerCapture: onPointerUp,
    },
    consumeClick,
    suppressContextMenu,
  };
}
