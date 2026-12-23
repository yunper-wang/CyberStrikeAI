import { api, assertUploadSize, downloadFile, uploadTimeoutMs } from '../../lib/http.js';

/**
 * 对话附件（chat-uploads）接口封装（按 API 契约盘点 §3 /chat-uploads 10 端点新写）。
 * 列表 query：conversation/project/source/search + page/pageSize（驼峰，照契约）。
 */

export const SOURCE_OPTIONS = [
  { value: 'all', label: '全部来源' },
  { value: 'upload', label: '手动上传' },
  { value: 'reduction', label: '上下文压缩' },
  { value: 'workspace', label: '工作区' },
  { value: 'conversation_artifact', label: '对话产物' }
];
export const sourceLabel = source =>
  SOURCE_OPTIONS.find(o => o.value === (source || 'upload'))?.label || source || '—';

export const listFiles = query => api.get('/chat-uploads', query);

export function uploadFile(file, relativeDir) {
  assertUploadSize(file); // BUG-22 100MB 上限
  const form = new FormData();
  form.append('file', file, file.name);
  if (relativeDir) form.append('relativeDir', relativeDir);
  return api.post('/chat-uploads', form, { timeout: uploadTimeoutMs(file) });
}

export const makeDirectory = (parent, name) =>
  api.post('/chat-uploads/mkdir', { parent: parent || '', name });

/** 删除文件或文件夹；非空文件夹须 recursive=true，否则后端 409 明示项数。 */
export const deleteFile = (path, recursive = false) =>
  api.del('/chat-uploads', { body: recursive ? { path, recursive: true } : { path } });

export const getContent = path => api.get('/chat-uploads/content', { path });

export const saveContent = (path, content, revision) =>
  api.put('/chat-uploads/content', { path, content, revision });

export const renameFile = (path, newName) =>
  api.put('/chat-uploads/rename', { path, newName, noReplace: true });

export const resolvePath = (path, kind = 'file') =>
  api.get('/chat-uploads/path', { path, kind });

export const exportFiles = query =>
  downloadFile('/chat-uploads/export', { query, filename: 'chat-files-export.zip' });

export const downloadFileByPath = (path, filename) =>
  downloadFile('/chat-uploads/download', { query: { path }, filename });

/** 二进制内容（图片预览）：返回 objectURL，调用方负责 revoke。 */
export async function fetchBlobUrl(path) {
  const response = await api.raw('/chat-uploads/download', {
    query: { path }, timeout: 120000
  });
  const blob = await response.blob();
  return { url: URL.createObjectURL(blob), type: blob.type, size: blob.size };
}
