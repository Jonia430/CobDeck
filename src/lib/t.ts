import { translate } from './i18n';

let currentLanguage = 'zh-CN';

/** Called by App before rendering; components then use the plain t() helper. */
export function setLanguage(language: string): void {
  currentLanguage = language || 'zh-CN';
}

export function getLanguage(): string {
  return currentLanguage;
}

export function t(key: string, vars?: Record<string, string | number>): string {
  return translate(currentLanguage, key, vars);
}
