import type { AppSettings } from './types.ts';
import { DEFAULT_SHORTCUTS } from './shortcuts.ts';

export const DEFAULT_LANGUAGE = 'zh-CN';

export function defaultSettings(): AppSettings {
  return {
    disabledAgents: [],
    shortcuts: { ...DEFAULT_SHORTCUTS },
    language: DEFAULT_LANGUAGE,
    agents: [],
  };
}
