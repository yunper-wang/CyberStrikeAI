import { api } from '../../lib/http.js';

/**
 * WebShell 接口封装（按 API 契约盘点 §3 /webshell 9 端点 + §5/§6.2 新写）。
 * 连接对象字段为驼峰（cmdParam），exec/file 请求体为蛇形（cmd_param），逐端点照抄不全局转换。
 */

const enc = encodeURIComponent;

export const TYPE_OPTIONS = [
  { value: 'php', label: 'PHP' },
  { value: 'asp', label: 'ASP' },
  { value: 'aspx', label: 'ASPX' },
  { value: 'jsp', label: 'JSP' },
  { value: 'custom', label: '自定义' }
];
// 密码只能走 POST 请求体：GET 会把密码拼进 URL/日志，后端已拒绝
// GET+密码，故前端不再提供 GET 选项，旧 GET 连接一律按 POST 执行/保存。
export const METHOD_OPTIONS = [
  { value: 'post', label: 'POST（密码走请求体）' }
];
export const ENCODING_OPTIONS = [
  { value: 'auto', label: '自动检测' },
  { value: 'utf-8', label: 'UTF-8' },
  { value: 'gbk', label: 'GBK（中文 Windows）' },
  { value: 'gb18030', label: 'GB18030' }
];
export const OS_OPTIONS = [
  { value: 'auto', label: '自动（按 Shell 类型推断）' },
  { value: 'linux', label: 'Linux / Unix' },
  { value: 'windows', label: 'Windows' }
];

export function typeLabel(type) {
  return TYPE_OPTIONS.find(o => o.value === type)?.label || type || '—';
}

/** 列表响应兼容：裸数组（旧前端消费）/ {connections,total}（fixtures）。 */
export async function listConnections() {
  const payload = await api.get('/webshell/connections');
  if (Array.isArray(payload)) return payload;
  if (Array.isArray(payload?.connections)) return payload.connections;
  if (Array.isArray(payload?.items)) return payload.items;
  return [];
}

export const createConnection = body => api.post('/webshell/connections', body);
export const updateConnection = (id, body) => api.put(`/webshell/connections/${enc(id)}`, body);
export const deleteConnection = id => api.del(`/webshell/connections/${enc(id)}`);

/** connection state 为不透明对象：读出后整体保留，写回时只覆盖已知键，未知键透传。 */
export const getConnectionState = id => api.get(`/webshell/connections/${enc(id)}/state`);
export const saveConnectionState = (id, state) =>
  api.put(`/webshell/connections/${enc(id)}/state`, { state });

export const listAiConversations = id =>
  api.get(`/webshell/connections/${enc(id)}/ai-conversations`);

/** exec/file 每次全量上送连接参数（后端无状态执行）。 */
function connectionParams(connection) {
  return {
    connection_id: connection.id,
    url: connection.url,
    type: connection.type || 'php',
    method: 'post',
    cmd_param: connection.cmdParam || connection.cmd_param || '',
    encoding: connection.encoding || 'auto',
    os: connection.os || 'auto'
  };
}

export function execCommand(connection, command) {
  return api.post('/webshell/exec', { ...connectionParams(connection), command });
}

/** action 枚举（盘点 §5）：list / read / write / delete / mkdir / rename。 */
export function fileOp(connection, { action, path, targetPath, content, chunkIndex }) {
  const body = { ...connectionParams(connection), action };
  if (path !== undefined) body.path = path;
  if (targetPath !== undefined) body.target_path = targetPath;
  if (content !== undefined) body.content = content;
  if (chunkIndex !== undefined) body.chunk_index = chunkIndex;
  return api.post('/webshell/file', body);
}

/** 探活：echo 随机令牌并在输出中核对，避免固定回显误判。 */
export async function probeConnection(connection) {
  const token = `__CSAI_PROBE_${Math.random().toString(36).slice(2, 10)}_${Date.now().toString(36)}__`;
  const result = await execCommand(connection, `echo ${token}`);
  const ok = Boolean(result?.ok) && String(result?.output || '').includes(token);
  return { ok, output: result?.output || '', error: result?.error || '' };
}

/** 所属项目下拉（容错：失败返回空，不阻断连接管理）。 */
export async function listProjects() {
  try {
    const payload = await api.get('/projects', { limit: 200 });
    return Array.isArray(payload?.projects) ? payload.projects : [];
  } catch {
    return [];
  }
}
