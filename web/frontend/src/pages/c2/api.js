import { api, assertUploadSize, consumeEventStream, downloadFile, uploadTimeoutMs } from '../../lib/http.js';

/**
 * C2 接口封装（按 API 契约盘点 §3 /c2 31 端点 + §5/§6.2 新写）。
 * 响应字段以驼峰为主（bindHost/sessionId/taskType/createdAt），请求体多为蛇形，逐端点照抄。
 */

const enc = encodeURIComponent;

export const LISTENER_TYPES = [
  { value: 'http_beacon', label: 'HTTP Beacon' },
  { value: 'https_beacon', label: 'HTTPS Beacon' },
  { value: 'tcp_reverse', label: 'TCP 反向' },
  { value: 'websocket', label: 'WebSocket' }
];
export const listenerTypeLabel = type =>
  LISTENER_TYPES.find(o => o.value === type)?.label || type || '—';

export const SESSION_STATUSES = [
  { value: 'active', label: '活跃', tone: 'success' },
  { value: 'sleeping', label: '休眠', tone: 'warning' },
  { value: 'dead', label: '离线', tone: 'neutral' },
  { value: 'killed', label: '已终止', tone: 'danger' }
];
export const sessionStatusMeta = status =>
  SESSION_STATUSES.find(o => o.value === status) || { label: status || '—', tone: 'neutral' };

export const TASK_TYPES = [
  'shell', 'exec', 'ls', 'pwd', 'cd', 'ps', 'kill_proc', 'download', 'upload',
  'screenshot', 'sleep', 'exit', 'self_delete', 'port_fwd', 'socks_start',
  'socks_stop', 'load_assembly', 'persist'
].map(value => ({ value, label: value }));

export const TASK_STATUSES = [
  { value: 'queued', label: '队列中', tone: 'warning' },
  { value: 'sent', label: '已发送', tone: 'info' },
  { value: 'running', label: '执行中', tone: 'info' },
  { value: 'success', label: '成功', tone: 'success' },
  { value: 'failed', label: '失败', tone: 'danger' },
  { value: 'cancelled', label: '已取消', tone: 'neutral' },
  { value: 'pending_approval', label: '待审批', tone: 'warning' }
];
export const taskStatusMeta = status =>
  TASK_STATUSES.find(o => o.value === status) || { label: status || '—', tone: 'neutral' };

export const EVENT_LEVELS = [
  { value: 'info', label: '信息', tone: 'info' },
  { value: 'warn', label: '警告', tone: 'warning' },
  { value: 'critical', label: '严重', tone: 'danger' }
];
export const eventLevelMeta = level =>
  EVENT_LEVELS.find(o => o.value === level) || { label: level || '—', tone: 'neutral' };

export const EVENT_CATEGORIES = [
  { value: 'listener', label: '监听器' },
  { value: 'session', label: '会话' },
  { value: 'task', label: '任务' },
  { value: 'payload', label: '载荷' },
  { value: 'opsec', label: 'OPSEC' }
];
export const eventCategoryLabel = category =>
  EVENT_CATEGORIES.find(o => o.value === category)?.label || category || '—';

export const TIME_PRESETS = [
  { value: '15m', label: '近 15 分钟', ms: 15 * 60 * 1000 },
  { value: '1h', label: '近 1 小时', ms: 60 * 60 * 1000 },
  { value: '24h', label: '近 24 小时', ms: 24 * 60 * 60 * 1000 },
  { value: '7d', label: '近 7 天', ms: 7 * 24 * 60 * 60 * 1000 },
  { value: 'all', label: '全部时间', ms: 0 }
];
export function presetToSince(preset) {
  const hit = TIME_PRESETS.find(p => p.value === preset);
  if (!hit || !hit.ms) return undefined;
  return new Date(Date.now() - hit.ms).toISOString();
}

/* 监听器 */
export const listListeners = query => api.get('/c2/listeners', query);
export const startListener = id => api.post(`/c2/listeners/${enc(id)}/start`, {});
export const stopListener = id => api.post(`/c2/listeners/${enc(id)}/stop`, {});

/* 会话 */
export const listSessions = query => api.get('/c2/sessions', query);
export const getSession = id => api.get(`/c2/sessions/${enc(id)}`);
export const deleteSession = id => api.del(`/c2/sessions/${enc(id)}`);
export const deleteSessions = ids => api.del('/c2/sessions', { body: { ids } });
export const setSessionSleep = (id, sleepSeconds, jitterPercent) =>
  api.put(`/c2/sessions/${enc(id)}/sleep`, {
    sleep_seconds: sleepSeconds, jitter_percent: jitterPercent
  });
export const setSessionNote = (id, note) => api.put(`/c2/sessions/${enc(id)}/note`, { note });

/* 任务 */
export const createTask = body => api.post('/c2/tasks', body);
export const createSessionTask = (sessionId, body) =>
  api.post(`/c2/sessions/${enc(sessionId)}/tasks`, body);
export const getTask = id => api.get(`/c2/tasks/${enc(id)}`);
export const cancelTask = id => api.post(`/c2/tasks/${enc(id)}/cancel`, {});
export const deleteTasks = ids => api.del('/c2/tasks', { body: { ids } });
export const waitTaskEndpoint = (id, timeout = 30) =>
  api.get(`/c2/tasks/${enc(id)}/wait`, { timeout }, { timeout: (timeout + 10) * 1000 });
export const downloadTaskResult = (id, filename) =>
  downloadFile(`/c2/tasks/${enc(id)}/result-file`, { filename });
export function uploadSessionFile(sessionId, remotePath, file) {
  assertUploadSize(file, 50 * 1024 * 1024); // BUG-22
  const body = new FormData();
  body.append('session_id', sessionId);
  body.append('remote_path', remotePath);
  body.append('file', file, file.name);
  return api.post('/c2/files/upload', body, { timeout: uploadTimeoutMs(file) });
}

/** 轮询任务至终态（终端/文件用）；超时返回最后一次任务或 null。 */
export async function pollTask(taskId, { attempts = 40 } = {}) {
  let delay = 600;
  let last = null;
  for (let i = 0; i < attempts; i += 1) {
    const payload = await getTask(taskId);
    last = payload?.task || payload || null;
    if (!last) return null;
    if (['success', 'failed', 'cancelled'].includes(last.status)) return last;
    await new Promise(resolve => setTimeout(resolve, delay));
    delay = Math.min(Math.round(delay * 1.4), 4000);
  }
  return last;
}

/* 载荷 */
export const buildOneliner = body => api.post('/c2/payloads/oneliner', body);
export const buildPayload = body => api.post('/c2/payloads/build', body);
export const downloadPayload = (fileName, filename) =>
  downloadFile(`/c2/payloads/${enc(fileName)}/download`, { filename });

/* 事件 */
export const listEvents = query => api.get('/c2/events', query);
export const deleteEvents = ids => api.del('/c2/events', { body: { ids } });

/**
 * 事件 SSE：GET /c2/events/stream（Bearer 头，故不用 EventSource）。
 * 断线指数退避重连 1s→10s；401/其它 4xx 停止重连（盘点 §2.3）。
 * onState('connecting'|'live'|'reconnecting'|'stopped') 汇报连接状态。
 */
export function streamEvents({ onEvent, onError, onState } = {}) {
  const controller = new AbortController();
  (async () => {
    let retryDelay = 1000;
    while (!controller.signal.aborted) {
      try {
        onState?.(retryDelay > 1000 ? 'reconnecting' : 'connecting');
        const response = await api.raw('/c2/events/stream', {
          headers: { Accept: 'text/event-stream' },
          signal: controller.signal,
          timeout: 0
        });
        if (!response.body) throw new Error('事件流响应无内容');
        onState?.('live');
        // BUG-12: 收到数据才重置退避，干净关流不形成 1 次/秒重连风暴。
        await consumeEventStream(response, evt => { retryDelay = 1000; onEvent?.(evt); });
      } catch (err) {
        if (controller.signal.aborted || err?.message === '请求已取消') return;
        if (err?.status === 401
          || (err?.status >= 400 && err?.status < 500 && ![408, 429].includes(err.status))) {
          onState?.('stopped');
          onError?.(err);
          return;
        }
        onError?.(err);
      }
      if (controller.signal.aborted) return;
      onState?.('reconnecting');
      await new Promise(resolve => setTimeout(resolve, retryDelay));
      retryDelay = Math.min(retryDelay * 2, 10000);
    }
  })();
  return () => controller.abort();
}

/* 流量伪装 / 项目 */
export const listProfiles = () => api.get('/c2/profiles');
export async function listProjects() {
  try {
    const payload = await api.get('/projects', { limit: 200 });
    return Array.isArray(payload?.projects) ? payload.projects : [];
  } catch {
    return [];
  }
}
