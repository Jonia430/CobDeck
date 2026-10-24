import zhCN from '../locales/zh-CN';
import type { LocaleFile } from '../locales/zh-CN';

const modules = import.meta.glob('../locales/*.ts', { eager: true, import: 'default' }) as Record<string, LocaleFile>;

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

export function translate(
  language: string | undefined,
  key: string,
  vars?: Record<string, string | number>,
): string {
  const locale = resolveLocale(language);
  let template = locale.messages[key];
  if (template === undefined) template = zhCN.messages[key];
  if (template === undefined) template = key;
  if (!vars) return template;
  return template.replace(/\{(\w+)\}/g, (match, name: string) =>
    Object.prototype.hasOwnProperty.call(vars, name) ? String(vars[name]) : match,
  );
}

export function localeLabel(code: string): string {
  return resolveLocale(code).meta.name;
}
