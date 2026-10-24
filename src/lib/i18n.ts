import zhCN from '@shared/locales/zh-CN';
import type { LocaleFile, TextDirection } from '@shared/locales/types';

// Locale files live in shared/locales so the server can format the same error
// catalog. Any *.ts file dropped there is picked up by the eager glob; the
// shared type module and tests are excluded (no default export / node:test).
const modules = import.meta.glob(
  [
    '../../shared/locales/*.ts',
    '!../../shared/locales/*.test.ts',
    '!../../shared/locales/types.ts',
  ],
  { eager: true, import: 'default' },
) as Record<string, LocaleFile | undefined>;

const byCode = new Map<string, LocaleFile>();
byCode.set(zhCN.meta.code, zhCN);
for (const locale of Object.values(modules)) {
  if (locale?.meta?.code) byCode.set(locale.meta.code, locale);
}

export const LOCALES: LocaleFile[] = [...byCode.values()].sort((a, b) => {
  if (a.meta.code === 'zh-CN') return -1;
  if (b.meta.code === 'zh-CN') return 1;
  return a.meta.englishName.localeCompare(b.meta.englishName);
});

export function resolveLocale(language: string | undefined): LocaleFile {
  if (!language) return zhCN;
  const exact = byCode.get(language);
  if (exact) return exact;
  const prefix = language.toLowerCase().slice(0, 2);
  for (const locale of byCode.values()) {
    if (locale.meta.code.toLowerCase().startsWith(prefix)) return locale;
  }
  return zhCN;
}

function interpolate(template: string, vars?: Record<string, string | number>): string {
  if (!vars) return template;
  return template.replace(/\{(\w+)\}/g, (match, name: string) =>
    Object.prototype.hasOwnProperty.call(vars, name) ? String(vars[name]) : match,
  );
}

export function translate(
  language: string | undefined,
  key: string,
  vars?: Record<string, string | number>,
): string {
  const locale = resolveLocale(language);
  let template = locale.messages[key];
  if (template === undefined) template = zhCN.messages[key];
  if (template === undefined) template = key;
  return interpolate(template, vars);
}

/**
 * Translate a stable server error code. Returns null when neither the active
 * locale nor the Chinese fallback knows the code, so callers can keep the
 * server-provided message instead of showing the raw code.
 */
export function translateError(
  language: string | undefined,
  code: string | undefined,
  vars?: Record<string, string | number>,
): string | null {
  if (!code) return null;
  const locale = resolveLocale(language);
  const template = locale.errors?.[code] ?? zhCN.errors?.[code];
  if (template === undefined) return null;
  const text = interpolate(template, vars);
  // If a placeholder was not supplied, keep the server-provided message (which
  // may contain the detail) instead of showing a literal `{detail}`.
  return /\{\w+\}/.test(text) ? null : text;
}

export function localeLabel(code: string): string {
  return resolveLocale(code).meta.name;
}

export function directionFor(language: string | undefined): TextDirection {
  return resolveLocale(language).meta.dir || 'ltr';
}
