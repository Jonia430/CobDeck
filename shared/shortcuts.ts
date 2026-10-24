/**
 * Default keyboard map. The user can override every value from Settings.
 *
 * `prefix` actions are pressed after the prefix chord (Ctrl+B by default).
 * `global` actions are standalone chords handled before the terminal sees them.
 */
export type ShortcutId =
  | 'prefix'
  | 'splitRight'
  | 'splitDown'
  | 'closePane'
  | 'newShell'
  | 'nextTab'
  | 'prevTab'
  | 'focusNext'
  | 'focusPrev'
  | 'fullscreen'
  | 'palette'
  | 'quickOpen'
  | 'search'
  | 'settings'
  | 'toggleSidebar';

export type ShortcutScope = 'prefix' | 'global';

export interface ShortcutDef {
  id: ShortcutId;
  label: string;
  description: string;
  scope: ShortcutScope;
  defaultKey: string;
  group: '前缀键' | '窗格' | '标签' | '全局';
}

export const SHORTCUT_DEFS: ShortcutDef[] = [
  {
    id: 'prefix',
    label: '前缀键',
    description: '按下后进入前缀模式，再按下面的窗格/标签快捷键',
    scope: 'global',
    defaultKey: 'Ctrl+B',
    group: '前缀键',
  },
  {
    id: 'splitRight',
    label: '向右分屏',
    description: '在右侧打开一个新的 shell',
    scope: 'prefix',
    defaultKey: '%',
    group: '窗格',
  },
  {
    id: 'splitDown',
    label: '向下分屏',
    description: '在下方打开一个新的 shell',
    scope: 'prefix',
    defaultKey: '"',
    group: '窗格',
  },
  {
    id: 'closePane',
    label: '关闭当前窗格',
    description: '保留后台会话，只关闭画面',
    scope: 'prefix',
    defaultKey: 'x',
    group: '窗格',
  },
  {
    id: 'focusNext',
    label: '下一个窗格',
    description: '在同一标签内循环切换窗格',
    scope: 'prefix',
    defaultKey: 'ArrowDown',
    group: '窗格',
  },
  {
    id: 'focusPrev',
    label: '上一个窗格',
    description: '在同一标签内反向切换窗格',
    scope: 'prefix',
    defaultKey: 'ArrowUp',
    group: '窗格',
  },
  {
    id: 'fullscreen',
    label: '编辑器全屏',
    description: '切换当前文件/ diff 的全屏阅读',
    scope: 'prefix',
    defaultKey: 'z',
    group: '窗格',
  },
  {
    id: 'newShell',
    label: '新建 Shell 标签',
    description: '在新标签页里打开一个 shell',
    scope: 'prefix',
    defaultKey: 'c',
    group: '标签',
  },
  {
    id: 'nextTab',
    label: '下一个标签',
    description: '切换到右侧标签',
    scope: 'prefix',
    defaultKey: 'n',
    group: '标签',
  },
  {
    id: 'prevTab',
    label: '上一个标签',
    description: '切换到左侧标签',
    scope: 'prefix',
    defaultKey: 'p',
    group: '标签',
  },
  {
    id: 'palette',
    label: '命令面板',
    description: '搜索文件、Agent 或执行命令',
    scope: 'global',
    defaultKey: 'Ctrl+K',
    group: '全局',
  },
  {
    id: 'quickOpen',
    label: '快速打开文件',
    description: '聚焦到文件搜索',
    scope: 'global',
    defaultKey: 'Ctrl+P',
    group: '全局',
  },
  {
    id: 'search',
    label: '终端内查找',
    description: '在当前终端里搜索文本',
    scope: 'global',
    defaultKey: 'Ctrl+F',
    group: '全局',
  },
  {
    id: 'settings',
    label: '打开设置',
    description: 'Agent 发现、快捷键和服务器信息',
    scope: 'global',
    defaultKey: 'Ctrl+,',
    group: '全局',
  },
  {
    id: 'toggleSidebar',
    label: '收起 / 展开侧栏',
    description: '在完整侧栏和图标栏之间切换',
    scope: 'global',
    defaultKey: 'Ctrl+Shift+B',
    group: '全局',
  },
];

export const SHORTCUT_BY_ID: Record<ShortcutId, ShortcutDef> = SHORTCUT_DEFS.reduce(
  (map, def) => {
    map[def.id] = def;
    return map;
  },
  {} as Record<ShortcutId, ShortcutDef>,
);

export const DEFAULT_SHORTCUTS: Record<string, string> = SHORTCUT_DEFS.reduce(
  (map, def) => {
    map[def.id] = def.defaultKey;
    return map;
  },
  {} as Record<string, string>,
);

export function normalizeShortcuts(input: unknown): Record<string, string> {
  const result = { ...DEFAULT_SHORTCUTS };
  if (!input || typeof input !== 'object') return result;
  for (const def of SHORTCUT_DEFS) {
    const value = (input as Record<string, unknown>)[def.id];
    if (typeof value === 'string' && value.trim() && value.length <= 40) {
      result[def.id] = value.trim();
    }
  }
  return result;
}
