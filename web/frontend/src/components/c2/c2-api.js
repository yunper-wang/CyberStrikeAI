/**
 * C2 六个页面共用的接口层：监听器、会话、任务、载荷、事件、流量伪装。
 */
import { api, consumeEventStream, downloadFile } from '../../lib/http';

const enc = encodeURIComponent;

/* ------------------------------- 监听器 ------------------------------- */
export const listListeners = query => api.get('/c2/listeners', query);
export const createListener = body => api.post('/c2/listeners', body);
export const updateListener = (id, body) => api.put(`/c2/listeners/${enc(id)}`, body);
export const deleteListener = id => api.del(`/c2/listeners/${enc(id)}`);
export const startListener = id => api.post(`/c2/listeners/${enc(id)}/start`, {});
export const stopListener = id => api.post(`/c2/listeners/${enc(id)}/stop`, {});

/* -------------------------------- 会话 -------------------------------- */
export const listSessions = query => api.get('/c2/sessions', query);
export const getSession = id => api.get(`/c2/sessions/${enc(id)}`);
export const deleteSession = id => api.del(`/c2/sessions/${enc(id)}`);
export const deleteSessions = ids => api.del('/c2/sessions', { body: { ids } });
export const setSessionSleep = (id, { sleepSeconds, jitterPercent }) =>
    api.put(`/c2/sessions/${enc(id)}/sleep`, { sleep_seconds: sleepSeconds, jitter_percent: jitterPercent });
export const setSessionNote = (id, note) => api.put(`/c2/sessions/${enc(id)}/note`, { note });

/* -------------------------------- 任务 -------------------------------- */
export const listTasks = query => api.get('/c2/tasks', query);
export const getTask = id => api.get(`/c2/tasks/${enc(id)}`);
export const createTask = body => api.post('/c2/tasks', body);
export const createSessionTask = (sessionId, body) => api.post(`/c2/sessions/${enc(sessionId)}/tasks`, body);
export const cancelTask = id => api.post(`/c2/tasks/${enc(id)}/cancel`, {});
export const waitTask = (id, timeout = 30) => api.get(`/c2/tasks/${enc(id)}/wait`, { timeout }, { timeout: (timeout + 10) * 1000 });
export const deleteTasks = ids => api.del('/c2/tasks', { body: { ids } });
export const downloadTaskResult = (id, filename) => downloadFile(`/c2/tasks/${enc(id)}/result-file`, { filename });
export const uploadFile = (sessionId, remotePath, file) => {
    const body = new FormData();
    body.append('session_id', sessionId);
    body.append('remote_path', remotePath);
    body.append('file', file, file.name);
    return api.post('/c2/files/upload', body);
};

/* -------------------------------- 载荷 -------------------------------- */
export const buildOneliner = body => api.post('/c2/payloads/oneliner', body);
export const buildPayload = body => api.post('/c2/payloads/build', body);
export const downloadPayload = (id, filename) => downloadFile(`/c2/payloads/${enc(id)}/download`, { filename });

/* -------------------------------- 事件 -------------------------------- */
export const listEvents = query => api.get('/c2/events', query);
export const deleteEvents = ids => api.del('/c2/events', { body: { ids } });
export function streamEvents({ onEvent, onError } = {}) {
    const controller = new AbortController();
    const headers = { Accept: 'text/event-stream' };

    (async () => {
        let retryDelay = 1000;
        while (!controller.signal.aborted) {
            try {
                const response = await api.raw('/c2/events/stream', {
                    headers,
                    signal: controller.signal,
                    timeout: 0
                });
                if (!response.ok || !response.body) {
                    throw new Error(`HTTP ${response.status}`);
                }
                retryDelay = 1000;
                await consumeEventStream(response, onEvent);
            } catch (error) {
                if (controller.signal.aborted || error?.name === 'AbortError') return;
                if (error?.status === 401) return;
                if (error?.status >= 400 && error.status < 500) return;
                onError?.(error);
            }
            if (controller.signal.aborted) return;
            await new Promise(resolve => setTimeout(resolve, retryDelay));
            retryDelay = Math.min(retryDelay * 2, 10000);
        }
    })();

    return () => controller.abort();
}

/* ------------------------------ 流量伪装 ------------------------------ */
export const listProfiles = () => api.get('/c2/profiles');
export const createProfile = body => api.post('/c2/profiles', body);
export const updateProfile = (id, body) => api.put(`/c2/profiles/${enc(id)}`, body);
export const deleteProfile = id => api.del(`/c2/profiles/${enc(id)}`);

/* -------------------------------- 项目 -------------------------------- */
export async function listProjects() {
    try {
        const payload = await api.get('/projects', { limit: 200 });
        return Array.isArray(payload?.projects) ? payload.projects : [];
    } catch (error) {
        return [];
    }
}
