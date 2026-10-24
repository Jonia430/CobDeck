export interface LocaleFile {
  meta: {
    code: string;
    /** Name in the language itself. */
    name: string;
    /** Name in English, useful for settings sorting. */
    englishName: string;
  };
  /**
   * Keys are the Chinese source strings used by the UI. A new language only
   * needs to copy en-US.ts and translate the values. Missing keys fall back to
   * the Chinese source, so partial translations are safe.
   */
  messages: Record<string, string>;
}

export default {
  meta: { code: 'zh-CN', name: '简体中文', englishName: 'Chinese (Simplified)' },
  messages: {} as Record<string, string>,
} satisfies LocaleFile;
