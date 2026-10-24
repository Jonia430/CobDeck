import { t } from './t';

const MODIFIER_KEYS = new Set(['Control', 'Shift', 'Alt', 'Meta', 'OS', 'AltGraph']);

export function isModifierOnly(event: KeyboardEvent): boolean {
  return MODIFIER_KEYS.has(event.key);
}

export function eventToChord(event: KeyboardEvent): string {
  const parts: string[] = [];
  if (event.ctrlKey || event.metaKey) parts.push('Ctrl');
  if (event.altKey) parts.push('Alt');
  if (event.shiftKey) parts.push('Shift');
  let key = event.key;
  if (key === ' ') key = 'Space';
  if (key.length === 1) key = key.toUpperCase();
  parts.push(key);
  return parts.join('+');
}

/** Exact chord match; Meta is treated as Ctrl so the same map works on macOS. */
export function matchesChord(event: KeyboardEvent, chord: string | undefined): boolean {
  if (!chord) return false;
  const expected = chord
    .replace(/cmd|meta/gi, 'Ctrl')
    .replace(/\s+/g, '')
    .toLowerCase();
  return eventToChord(event).toLowerCase() === expected;
}

/** Prefix actions are single keys after the prefix: e.key already carries Shift. */
export function matchesPrefixKey(event: KeyboardEvent, key: string | undefined): boolean {
  if (!key) return false;
  const expected = key.trim().toLowerCase();
  const actual = (event.key === ' ' ? 'space' : event.key).toLowerCase();
  if (actual === expected) return true;
  if (expected.length === 1) return actual === expected;
  return false;
}

export function keyLabel(chord: string): string {
  if (!chord) return t('未设置');
  if (chord === 'ArrowDown') return '↓';
  if (chord === 'ArrowUp') return '↑';
  if (chord === 'ArrowLeft') return '←';
  if (chord === 'ArrowRight') return '→';
  if (chord === 'Escape') return 'Esc';
  return chord;
}
