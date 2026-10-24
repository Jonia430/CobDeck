import fs from 'node:fs';
import fsp from 'node:fs/promises';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import type { LocaleFile } from '../shared/locales/types.ts';
import zhCN from '../shared/locales/zh-CN.ts';
import enUS from '../shared/locales/en-US.ts';
import { DEFAULT_LANGUAGE } from '../shared/settings.ts';
import { config } from './config.ts';

/**
 * Server-side language negotiation and error formatting.
 *
 * The server never decides which UI language a browser uses; it only mirrors
 * the client's `x-hive-language` / `Accept-Language` header when it has to
 * produce a natural-language fallback message. Clients prefer translating the
 * `code` locally, so an untranslated server string is cosmetic, not fatal.
 */
const locales = new Map<string, LocaleFile>([
  [zhCN.meta.code, zhCN],
  [enUS.meta.code, enUS],
]);

let discovered = false;

function localeDir(): string {
  return path.join(config.projectRoot, 'shared', 'locales');
}

/**
 * Import every locale file in shared/locales so a newly added language also
 * powers server-side error fallbacks without touching this module.
 */
export async function discoverLocales(dir = localeDir()): Promise<void> {
  if (discovered) return;
  discovered = true;
  let files: string[] = [];
  try {
    files = await fsp.readdir(dir);
  } catch {
    return;
  }
  for (const file of files) {
    if (!file.endsWith('.ts') || file === 'types.ts' || file.endsWith('.test.ts')) continue;
    try {
      const mod = (await import(pathToFileURL(path.join(dir, file)).href)) as { default?: LocaleFile };
      const locale = mod.default;
      if (locale?.meta?.code) locales.set(locale.meta.code, locale);
    } catch (err) {
      console.warn('[hive] failed to load locale', file, err instanceof Error ? err.message : err);
    }
  }
}

/** Test/embedding hook: add a locale without touching the filesystem. */
export function registerLocale(locale: LocaleFile): void {
  locales.set(locale.meta.code, locale);
}

export function supportedLanguages(): string[] {
  return [...locales.keys()];
}

function matchSupported(tag: string): string | null {
  const value = tag.trim().toLowerCase();
  if (!value) return null;
  for (const code of locales.keys()) {
    if (code.toLowerCase() === value) return code;
  }
  const primary = value.split('-')[0];
  if (!primary) return null;
  for (const code of locales.keys()) {
    if (code.toLowerCase().split('-')[0] === primary) return code;
  }
  return null;
}

interface AcceptEntry {
  tag: string;
  q: number;
}

function parseAcceptLanguage(header: string): AcceptEntry[] {
  return header
    .split(',')
    .map((part): AcceptEntry | null => {
      const [rawTag, ...params] = part.trim().split(';');
      const tag = rawTag.trim();
      if (!tag) return null;
      let q = 1;
      for (const param of params) {
        const [key, value] = param.trim().split('=');
        if (key?.toLowerCase() === 'q') {
          const parsed = Number(value);
          if (Number.isFinite(parsed)) q = Math.max(0, Math.min(1, parsed));
        }
      }
      return q > 0 ? { tag, q } : null;
    })
    .filter((entry): entry is AcceptEntry => entry !== null)
    .sort((a, b) => b.q - a.q);
}

/**
 * Explicit `x-hive-language` wins and is not second-guessed by a proxy-rewritten
 * Accept-Language header. Unsupported languages fall back to the default.
 */
export function negotiateLanguage(explicit: string | undefined, acceptLanguage?: string): string {
  if (explicit && explicit.trim()) {
    return matchSupported(explicit) ?? DEFAULT_LANGUAGE;
  }
  if (acceptLanguage) {
    for (const entry of parseAcceptLanguage(acceptLanguage)) {
      const match = matchSupported(entry.tag);
      if (match) return match;
    }
  }
  return DEFAULT_LANGUAGE;
}

export function formatMessage(
  template: string,
  params?: Record<string, string | number>,
): string {
  if (!params) return template;
  return template.replace(/\{(\w+)\}/g, (match, name: string) =>
    Object.prototype.hasOwnProperty.call(params, name) ? String(params[name]) : match,
  );
}

function templateFor(language: string, code: string): string | undefined {
  const locale = locales.get(language);
  const direct = locale?.errors?.[code];
  if (direct !== undefined) return direct;
  return locales.get(DEFAULT_LANGUAGE)?.errors?.[code];
}

export function errorMessage(
  language: string,
  code: string,
  params?: Record<string, string | number>,
  fallback?: string,
): string {
  const template = templateFor(language, code);
  if (template !== undefined) return formatMessage(template, params);
  return fallback?.trim() || code;
}

export function translate(language: string, key: string, params?: Record<string, string | number>): string {
  const locale = locales.get(language) ?? locales.get(DEFAULT_LANGUAGE);
  const template = locale?.messages[key] ?? locales.get(DEFAULT_LANGUAGE)?.messages[key] ?? key;
  return formatMessage(template, params);
}
