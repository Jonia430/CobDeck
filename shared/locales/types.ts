/**
 * Locale shape shared by the browser bundle and the Node server.
 *
 * `messages` uses the Chinese source string as the key, so a missing English
 * entry safely falls back to the Chinese text. `errors` is keyed by the stable
 * machine-readable error code returned by the server; both sides can translate
 * `{code, params}` without relying on a natural-language server message.
 */
export type TextDirection = 'ltr' | 'rtl';

export interface LocaleMeta {
  code: string;
  /** Name in the language itself. */
  name: string;
  /** Name in English, useful for settings sorting. */
  englishName: string;
  /** Writing direction; defaults to ltr. Reserved for future RTL locales. */
  dir?: TextDirection;
}

export interface LocaleFile {
  meta: LocaleMeta;
  messages: Record<string, string>;
  errors?: Record<string, string>;
}
