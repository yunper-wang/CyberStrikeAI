/**
 * HTTP 层（按 API 契约盘点 §1/§2 新实现）。
 * - 路径相对 /api（自动补前缀）；http(s):// 开头视为绝对 URL 原样使用。
 * - 成功无信封：204→null，JSON→对象/数组，其余→text。
 * - 401 派发 window 事件 'csai:unauthorized'（AuthProvider 清会话），请求仍抛 ApiError。
 * - 默认超时 60s；timeout=0 表示不限（SSE 长连接）。
 */

export const AUTH_STORAGE_KEY = 'cyberstrike-auth';
export const UNAUTHORIZED_EVENT = 'csai:unauthorized';

let currentToken = null;
export function setAuthToken(token) { currentToken = token || null; }
export function getAuthToken() { return currentToken; }

/** 读本地会话；token 缺失或已过期视为未登录。 */
export function isValidExpiry(expiresAt) {
  if (!expiresAt) return false;
  const t = new Date(expiresAt).getTime();
  return Number.isFinite(t) && t > Date.now();
}

export function readStoredAuth() {
  try {
    // BUG-02: 令牌只存 sessionStorage（标签页级），并清除旧版 localStorage 残留。
    try { localStorage.removeItem(AUTH_STORAGE_KEY); } catch { /* ignore */ }
    const raw = sessionStorage.getItem(AUTH_STORAGE_KEY);
    if (!raw) return null;
    const session = JSON.parse(raw);
    if (!session?.token || !isValidExpiry(session.expiresAt)) {
      sessionStorage.removeItem(AUTH_STORAGE_KEY);
      return null;
    }
    return session;
  } catch {
    return null;
  }
}

export function writeStoredAuth(session) {
  try {
    try { localStorage.removeItem(AUTH_STORAGE_KEY); } catch { /* ignore */ }
    if (session) sessionStorage.setItem(AUTH_STORAGE_KEY, JSON.stringify(session));
    else sessionStorage.removeItem(AUTH_STORAGE_KEY);
  } catch { /* 存储不可用时静默，内存态仍可用 */ }
}

// BUG-22 统一上传上限与按大小放宽超时（默认 60s 对大文件不够）
export const MAX_UPLOAD_BYTES = 100 * 1024 * 1024;
export function assertUploadSize(file, maxBytes = MAX_UPLOAD_BYTES) {
  if (file && file.size > maxBytes) {
    throw new Error(`文件「${file.name || '未命名'}」超过上传上限 ${Math.round(maxBytes / 1024 / 1024)} MB，请拆分后重试`);
  }
}
export function uploadTimeoutMs(file) {
  const mb = (file?.size || 0) / 1024 / 1024;
  return Math.min(600000, Math.max(60000, Math.round(60000 + mb * 5000)));
}

export class ApiError extends Error {
  constructor(message, { status = 0, payload = null, path = '' } = {}) {
    super(message);
    this.name = 'ApiError';
    this.status = status;
    this.payload = payload;
    this.path = path;
  }
}

/**
 * 错误文案解析顺序（与旧契约一致）：
 * payload.error 字符串 → error.message（附 error.code）→ payload.message
 * → 非 JSON 文本前 300 字 → 「请求失败（HTTP status）」。
 */
function parseErrorMessage(payload, text, status) {
  if (payload && typeof payload === 'object') {
    const err = payload.error;
    if (typeof err === 'string' && err) return err;
    if (err && typeof err === 'object' && err.message) {
      return err.code ? `${err.message}（${err.code}）` : String(err.message);
    }
    if (typeof payload.message === 'string' && payload.message) return payload.message;
  }
  if (text) return text.slice(0, 300);
  return `请求失败（HTTP ${status}）`;
}

/** 从任意错误对象取可展示文案；formatCode 可把后端错误码映射成中文。 */
export function errorMessage(error, fallback = '操作失败，请稍后重试', formatCode) {
  if (!error) return fallback;
  if (formatCode && error instanceof ApiError) {
    const code = typeof error.payload?.error === 'string' ? error.payload.error : error.payload?.error?.code;
    const mapped = code ? formatCode(code) : null;
    if (mapped) return mapped;
  }
  const message = error.message || fallback;
  // BUG-R11: 框架层英文报错中文化，不把原始英文直接抛给用户。
  if (/failed to deserialize query string/i.test(message)) {
    return '请求参数格式不正确，请刷新页面后重试';
  }
  if (/api route not found/i.test(message)) return '接口不存在或后端版本较旧，请更新后重试';
  // 已删队列/子任务（如用例转任务后队列被删）不裸露英文。
  if (/batch queue not found/i.test(message)) {
    return '该任务队列已删除或不存在，请刷新页面后重试';
  }
  if (/batch task not found/i.test(message)) {
    return '该子任务已删除或不存在（或正在运行），请刷新页面后重试';
  }
  if (/batch queue is still running/i.test(message)) return '队列运行中，不能删除';
  if (/^failed to fetch$/i.test(message.trim())) return '网络请求失败，请检查连接后重试';
  return message;
}

export function errorProp(error, fallback) {
  return { error: errorMessage(error, fallback) };
}

/**
 * 知识库未启用识别：后端运行时未启用时 /knowledge/* 返回错误
 * 「knowledge is disabled; enable knowledge in settings」（真实后端实测），
 * 或成功响应带 enabled:false。这属于配置状态而非加载失败，
 * 调用方应展示「未启用」空状态，不要计入失败。
 * 只匹配明确的 disabled 信号，其余错误照常按失败处理。
 */
export function isKnowledgeDisabledError(error) {
  if (!error) return false;
  const payload = error.payload;
  if (payload && typeof payload === 'object' && payload.enabled === false) return true;
  const texts = [
    error.message,
    typeof payload?.error === 'string' ? payload.error : payload?.error?.message,
    payload?.error?.code,
    payload?.message
  ];
  return texts.some(text => typeof text === 'string' && /knowledge is disabled/i.test(text));
}

function buildUrl(path, query) {
  const base = /^https?:\/\//i.test(path) ? path : `/api${path.startsWith('/') ? '' : '/'}${path}`;
  if (!query) return base;
  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(query)) {
    if (value === undefined || value === null || value === '') continue;
    if (Array.isArray(value)) value.forEach(v => { if (v !== undefined && v !== null && v !== '') params.append(key, v); });
    else params.append(key, value);
  }
  const qs = params.toString();
  return qs ? `${base}${base.includes('?') ? '&' : '?'}${qs}` : base;
}

function isPlainBody(body) {
  return body !== undefined && body !== null &&
    !(body instanceof FormData) && !(body instanceof Blob) &&
    typeof body !== 'string' && !(body instanceof URLSearchParams);
}

// 页面组件卸载时自动中止其 GET：useResource 等通过 runWithAbortSignal 绑定默认信号。
let ambientSignal = null;
export function runWithAbortSignal(signal, fn) {
  const prev = ambientSignal;
  ambientSignal = signal || null;
  try { return fn(); } finally { ambientSignal = prev; }
}

async function request(path, options = {}) {
  const { method = 'GET', body, query, headers = {}, signal, raw = false, timeout = 60000 } = options;
  const url = buildUrl(path, query);
  const finalHeaders = { Accept: raw ? '*/*' : 'application/json', ...headers };
  if (currentToken && !('Authorization' in finalHeaders)) {
    finalHeaders.Authorization = `Bearer ${currentToken}`;
  }
  let finalBody;
  if (body !== undefined && body !== null) {
    if (isPlainBody(body)) {
      finalBody = JSON.stringify(body);
      if (!('Content-Type' in finalHeaders)) finalHeaders['Content-Type'] = 'application/json';
    } else {
      finalBody = body;
    }
  }

  const controller = new AbortController();
  const signals = [signal, method === 'GET' ? ambientSignal : null].filter(Boolean);
  const onAbort = () => controller.abort();
  signals.forEach(s => { if (s.aborted) controller.abort(); else s.addEventListener('abort', onAbort, { once: true }); });
  let timedOut = false;
  const timer = timeout > 0 ? setTimeout(() => { timedOut = true; controller.abort(); }, timeout) : null;

  let response;
  try {
    response = await fetch(url, { method, headers: finalHeaders, body: finalBody, signal: controller.signal });
  } catch (err) {
    if (err?.name === 'AbortError') {
      throw new ApiError(timedOut ? '请求超时，请稍后重试' : '请求已取消', { status: 0, path });
    }
    throw new ApiError('网络连接失败，请检查网络或服务状态', { status: 0, path });
  } finally {
    if (timer) clearTimeout(timer);
    signals.forEach(s => s.removeEventListener('abort', onAbort));
  }

  if (response.status === 401) {
    window.dispatchEvent(new CustomEvent(UNAUTHORIZED_EVENT));
  }
  if (raw) {
    if (!response.ok) {
      const text = await response.text().catch(() => '');
      let payload = null;
      try { payload = JSON.parse(text); } catch { /* 非 JSON */ }
      throw new ApiError(parseErrorMessage(payload, text, response.status),
        { status: response.status, payload, path });
    }
    return response;
  }
  if (response.status === 204) return null;
  const text = await response.text().catch(() => '');
  const contentType = response.headers.get('content-type') || '';
  let payload = null;
  if (text && contentType.includes('application/json')) {
    try { payload = JSON.parse(text); } catch { payload = null; }
  }
  if (!response.ok) {
    throw new ApiError(parseErrorMessage(payload, payload ? '' : text, response.status),
      { status: response.status, payload, path });
  }
  return payload !== null ? payload : text;
}

export const api = {
  get: (path, query, options) => request(path, { ...options, method: 'GET', query }),
  post: (path, body, options) => request(path, { ...options, method: 'POST', body }),
  put: (path, body, options) => request(path, { ...options, method: 'PUT', body }),
  patch: (path, body, options) => request(path, { ...options, method: 'PATCH', body }),
  del: (path, options) => request(path, { ...options, method: 'DELETE' }),
  raw: (path, options) => request(path, { ...options, raw: true }),
  request
};

function filenameFromDisposition(header) {
  if (!header) return null;
  const star = /filename\*=UTF-8''([^;]+)/i.exec(header);
  if (star) { try { return decodeURIComponent(star[1]); } catch { return star[1]; } }
  const plain = /filename="?([^";]+)"?/i.exec(header);
  return plain ? plain[1] : null;
}

/** 下载文件：优先调用方 filename，其次 Content-Disposition；返回实际文件名。 */
export async function downloadFile(path, { query, filename, method = 'GET', body, timeout = 120000 } = {}) {
  const response = await request(path, { method, query, body, raw: true, timeout });
  const name = filename || filenameFromDisposition(response.headers.get('content-disposition')) || 'download';
  const blob = await response.blob();
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = name;
  document.body.appendChild(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
  return name;
}

/**
 * 消费 SSE 响应体：逐行 `data: <JSON>`，`data: [DONE]` 结束；
 * 空行/非 data 行/坏 JSON 静默忽略（与旧协议一致）。
 */
export const SSE_IDLE_TIMEOUT_MS = 90000;
export async function consumeEventStream(response, onEvent, idleTimeoutMs = SSE_IDLE_TIMEOUT_MS) {
  if (!response.body) return;
  const reader = response.body.getReader();
  const decoder = new TextDecoder();
  let buffer = '';
  const handleLine = line => {
    const trimmed = line.trim();
    if (!trimmed.startsWith('data:')) return false;
    const data = trimmed.slice(5).trim();
    if (data === '[DONE]') return true;
    if (!data) return false;
    try { onEvent(JSON.parse(data)); } catch { /* 坏 JSON 忽略 */ }
    return false;
  };
  for (;;) {
    let idleTimer = null;
    const readPromise = reader.read();
    const { done, value } = idleTimeoutMs > 0
      ? await Promise.race([
        readPromise,
        new Promise((_, reject) => {
          idleTimer = setTimeout(() => {
            reject(new ApiError('流式连接长时间无数据，已断开，请重试', { status: 0 }));
            reader.cancel().catch(() => {});
          }, idleTimeoutMs);
        })
      ]).finally(() => clearTimeout(idleTimer))
      : await readPromise;
    if (done) break;
    buffer += decoder.decode(value, { stream: true });
    let idx;
    while ((idx = buffer.indexOf('\n')) >= 0) {
      const line = buffer.slice(0, idx);
      buffer = buffer.slice(idx + 1);
      if (handleLine(line)) { try { await reader.cancel(); } catch { /* 已关闭 */ } return; }
    }
  }
  if (buffer) handleLine(buffer);
}

/**
 * POST 流式请求（chat 等）：返回 abort 函数。
 * onEvent(事件对象) / onError(ApiError) / onClose()。
 */
export function postStream(path, body, { onEvent, onError, onClose, signal } = {}) {
  const controller = new AbortController();
  if (signal) {
    if (signal.aborted) controller.abort();
    else signal.addEventListener('abort', () => controller.abort(), { once: true });
  }
  (async () => {
    try {
      const response = await request(path, {
        method: 'POST', body, raw: true, timeout: 0, signal: controller.signal,
        headers: { Accept: 'text/event-stream' }
      });
      await consumeEventStream(response, evt => onEvent?.(evt));
      onClose?.();
    } catch (err) {
      if (controller.signal.aborted && err?.message === '请求已取消') { onClose?.(); return; }
      onError?.(err instanceof ApiError ? err : new ApiError(errorMessage(err)));
    }
  })();
  return () => controller.abort();
}
