import { translateError } from './i18n';
import { getLanguage, t } from './t';

const TOKEN_KEY = 'hive.token';

let token = '';

export class ApiError extends Error {
  status: number;
  code: string;
  params: Record<string, string | number> | null;
  body: Record<string, unknown>;

  constructor(status: number, message: string, body: Record<string, unknown> = {}) {
    super(message);
    this.status = status;
    this.code = typeof body.code === 'string' ? body.code : 'ERROR';
    this.params =
      body.params && typeof body.params === 'object'
        ? (body.params as Record<string, string | number>)
        : null;
    this.body = body;
  }
}

export function getToken(): string {
  if (token) return token;
  try {
    token = localStorage.getItem(TOKEN_KEY) || '';
  } catch {
    token = '';
  }
  return token;
}

export function setToken(value: string): void {
  token = value;
  try {
    localStorage.setItem(TOKEN_KEY, value);
  } catch {
    /* storage may be disabled */
  }
}

export function clearToken(): void {
  token = '';
  try {
    localStorage.removeItem(TOKEN_KEY);
  } catch {
    /* ignore */
  }
}

export function consumeTokenFromUrl(): string | null {
  try {
    const url = new URL(location.href);
    const value = url.searchParams.get('token');
    if (!value) return null;
    url.searchParams.delete('token');
    history.replaceState(null, '', url.pathname + url.search + url.hash);
    setToken(value);
    return value;
  } catch {
    return null;
  }
}

export async function api<T>(path: string, init: RequestInit & { json?: unknown } = {}): Promise<T> {
  const headers = new Headers(init.headers);
  const current = getToken();
  if (current) headers.set('x-hive-token', current);
  // Both headers carry the client language; x-hive-language wins server-side so
  // a proxy rewriting Accept-Language cannot flip the response language.
  const language = getLanguage();
  headers.set('x-hive-language', language);
  headers.set('accept-language', language);
  let body = init.body;
  if (init.json !== undefined) {
    headers.set('content-type', 'application/json');
    body = JSON.stringify(init.json);
  }
  let res: Response;
  try {
    res = await fetch(path, { ...init, headers, body });
  } catch (err) {
    if (err instanceof DOMException && err.name === 'AbortError') {
      throw new ApiError(0, t('请求已取消'), { code: 'ABORTED' });
    }
    throw new ApiError(0, err instanceof Error ? err.message : t('网络错误'), { code: 'NETWORK' });
  }
  const type = res.headers.get('content-type') || '';
  let payload: unknown = null;
  if (type.includes('application/json')) {
    payload = await res.json().catch(() => null);
  } else {
    payload = await res.text().catch(() => '');
  }
  if (!res.ok) {
    const bodyObj = (payload && typeof payload === 'object' ? payload : {}) as Record<string, unknown>;
    const code = typeof bodyObj.code === 'string' ? bodyObj.code : '';
    const params =
      bodyObj.params && typeof bodyObj.params === 'object'
        ? (bodyObj.params as Record<string, string | number>)
        : undefined;
    const translated = translateError(language, code, params);
    const serverMessage = typeof bodyObj.error === 'string' && bodyObj.error ? bodyObj.error : '';
    const message =
      translated ??
      (serverMessage ||
        (typeof payload === 'string' && payload.trim() ? payload.trim() : t('请求失败 ({status})', { status: res.status })));
    throw new ApiError(res.status, message, bodyObj);
  }
  return payload as T;
}

export function wsUrl(path: string, params: Record<string, string> = {}): string {
  const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
  const url = new URL(`${proto}//${location.host}${path}`);
  for (const [key, value] of Object.entries(params)) url.searchParams.set(key, value);
  url.searchParams.set('lang', getLanguage());
  url.searchParams.set('token', getToken());
  return url.toString();
}

export function rawFileUrl(workspaceId: string, rel: string): string {
  const url = new URL('/api/fs/raw', location.origin);
  url.searchParams.set('workspace', workspaceId);
  url.searchParams.set('path', rel);
  return url.toString();
}
