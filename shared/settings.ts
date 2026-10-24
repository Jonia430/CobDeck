import type { AppSettings } from '@shared/types';
import { DEFAULT_SHORTCUTS } from '@shared/shortcuts';

export const DEFAULT_LANGUAGE = 'zh-CN';

export function defaultSettings(): AppSettings {
  return {
    disabledAgents: [],
    shortcuts: { ...DEFAULT_SHORTCUTS },
    language: DEFAULT_LANGUAGE,
    agents: [],
  };
}
