import type { LocaleFile } from './types';

/**
 * Chinese is the source language: UI components pass the Chinese text to
 * `t()`, so `messages` stays empty and acts as the fallback dictionary.
 * `errors` maps stable server error codes to localized templates.
 */
export default {
  meta: { code: 'zh-CN', name: '简体中文', englishName: 'Chinese (Simplified)', dir: 'ltr' },
  messages: {} as Record<string, string>,
  errors: {
    UNAUTHORIZED: '未授权',
    RATE_LIMIT: '尝试次数过多，请稍后再试',
    NETWORK: '网络错误，请检查连接',
    ABORTED: '请求已取消',
    BAD_JSON: 'JSON 格式错误',
    PAYLOAD_TOO_LARGE: '请求内容过大',
    BAD_PATH: '路径无效或越界',
    WORKSPACE_MISSING: '工作区不存在',
    NOT_FOUND: '内容不存在',
    NOT_DIR: '不是目录',
    NOT_FILE: '不是文件',
    IS_DIR: '这是一个目录',
    READ_FAILED: '无法读取：{detail}',
    TOO_LARGE: '文件过大（上限 {limit}）',
    CONFLICT: '文件已被其他进程修改',
    TIMEOUT: '命令执行超时',
    NO_GIT: '未找到 git 可执行文件',
    GIT_FAILED: 'Git 命令失败：{detail}',
    BAD_PATHS: '缺少或非法的文件列表',
    BAD_MESSAGE: '提交信息不能为空或过长',
    NO_SHELL: '找不到可用的 shell',
    SPAWN_FAILED: '无法启动终端：{detail}',
    DISPOSED: '会话已关闭',
    SESSION_EXITED: '会话已退出',
    BAD_COMMAND: '命令过长',
    BAD_CWD: '工作目录无效或越界',
    BAD_NAME: '名称不能为空',
    BAD_WORKSPACE: '缺少工作区',
    BAD_LAYOUT: '布局格式错误',
    BAD_BODY: '请求内容不完整',
    BAD_REGEX: '正则表达式无效',
    BAD_AGENT: 'Agent 定义有误：{field}',
    AGENT_DISABLED: '该 Agent 已禁用',
    NO_BUILD: '前端尚未构建',
    INTERNAL: '服务器内部错误',
    BAD_WS_MESSAGE: '无法识别的终端消息',
    WRITE_FAILED: '写入终端失败',
  } as Record<string, string>,
} satisfies LocaleFile;
