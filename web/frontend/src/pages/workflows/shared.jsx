import { useCallback, useEffect, useRef, useState } from 'react';
import { Tag } from '../../components/ui.jsx';

/** 工作流页私有工具：资源加载、节点/运行状态字典、graph 解析、包错误码。 */

export function useResource(loader, deps = [], { pollMs = 0, skip = false } = {}) {
  const [state, setState] = useState({ data: null, loading: !skip, error: null });
  const seq = useRef(0);
  const inFlight = useRef(false); // BUG-24 轮询不重叠
  const loaderRef = useRef(loader);
  loaderRef.current = loader;
  const reload = useCallback(async (silent = false) => {
    if (skip) { seq.current += 1; setState({ data: null, loading: false, error: null }); return null; } // BUG-24 skip 作废在途
    if (silent && inFlight.current) return null; // BUG-24 慢请求不叠加
    const mine = ++seq.current;
    inFlight.current = true;
    if (!silent) setState(s => ({ ...s, loading: true }));
    try {
      const data = await loaderRef.current();
      if (mine === seq.current) setState({ data, loading: false, error: null });
      return data;
    } catch (error) {
      if (mine === seq.current) setState(s => ({ ...s, loading: false, error }));
      return null;
    } finally {
      if (mine === seq.current) inFlight.current = false;
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [...deps, skip]);
  useEffect(() => { reload(); }, [reload]);
  useEffect(() => {
    if (!pollMs) return undefined;
    const timer = setInterval(() => { if (!document.hidden) reload(true); }, pollMs); // BUG-24 后台不轮询
    return () => clearInterval(timer);
  }, [pollMs, reload]);
  return { ...state, reload };
}

export function listOf(payload, key) {
  if (Array.isArray(payload)) return payload;
  if (!payload || typeof payload !== 'object') return [];
  if (key && Array.isArray(payload[key])) return payload[key];
  // BUG-25 不猜首个数组字段：契约变化显式空列表而非静默错数据
  return [];
}

export const NODE_TYPES = {
  start: '开始', tool: '工具', agent: 'Agent', condition: '条件',
  hitl: '审批', output: '输出', end: '结束'
};
export const nodeTypeLabel = type => NODE_TYPES[String(type || '')] || (type ? '未知类型' : '—');
export const NODE_TYPE_OPTIONS = Object.entries(NODE_TYPES)
  .map(([value, label]) => ({ value, label }));

export const RUN_STATUS = {
  running: ['运行中', 'info'], awaiting_hitl: ['等待审批', 'warning'],
  completed: ['已完成', 'success'], failed: ['失败', 'danger'],
  cancelled: ['已取消', 'neutral'], pending: ['待处理', 'warning'],
  paused: ['已暂停', 'warning'], enabled: ['已启用', 'success'],
  disabled: ['已禁用', 'neutral']
};
export function RunStatusTag({ status }) {
  const meta = RUN_STATUS[String(status || '').toLowerCase()]
    || [status ? '未知状态' : '—', 'neutral'];
  return <Tag tone={meta[1]} dot>{meta[0]}</Tag>;
}

/** 解析 graph（对象或 graph_json 字符串）→ {graph, error}。 */
export function parseGraph(raw) {
  if (!raw) return { graph: null, error: null };
  let graph = raw;
  if (typeof raw === 'string') {
    if (!raw.trim()) return { graph: null, error: null };
    try { graph = JSON.parse(raw); } catch (err) { return { graph: null, error: err }; }
  }
  if (!graph || typeof graph !== 'object') return { graph: null, error: new Error('流程图不是对象') };
  return {
    graph: {
      ...graph,
      nodes: Array.isArray(graph.nodes) ? graph.nodes : [],
      edges: Array.isArray(graph.edges) ? graph.edges : []
    },
    error: null
  };
}
export function graphSummary(raw) {
  const { graph, error } = parseGraph(raw);
  if (!graph) return { nodes: [], edges: [], error };
  return { nodes: graph.nodes, edges: graph.edges, error: null };
}

export function graphTemplate() {
  return {
    nodes: [
      { id: 'start', type: 'start', label: '开始', position: { x: 80, y: 140 }, config: {} },
      {
        id: 'out', type: 'output', label: '输出',
        position: { x: 380, y: 140 }, config: { output_key: 'result' }
      }
    ],
    edges: [{ id: 'e1', source: 'start', target: 'out', label: '' }],
    config: {}
  };
}

export const shortHash = (value, size = 12) => {
  const text = String(value || '');
  if (!text) return '—';
  const body = text.startsWith('sha256:') ? text.slice(7) : text;
  return body.length > size ? `${body.slice(0, size)}…` : body;
};

/** 工作流包错误码 → 中文（后端 {error:{code,message}}）。 */
export const PACKAGE_ERROR_TEXT = {
  WFPKG_FILE_REQUIRED: '请选择本地工作流包后再预检。',
  WFPKG_FILE_TOO_LARGE: '文件超过 10 MiB 限制，请选择更小的本地包。',
  WFPKG_UNSUPPORTED_FORMAT: '不支持的包格式，仅支持 .csapkg.zip。',
  WFPKG_INVALID_ARCHIVE: '包文件不是有效的压缩归档。',
  WFPKG_INVALID_MANIFEST: '包清单（manifest）无效。',
  WFPKG_CHECKSUM_MISMATCH: '包校验和不匹配，文件可能已损坏。',
  WFPKG_MULTIPLE_WORKFLOWS: '包内包含多个工作流，无法导入。',
  WFPKG_WORKFLOW_INVALID: '包内工作流定义无效。',
  WFPKG_INSPECTION_NOT_FOUND: '预检记录不存在，请重新预检。',
  WFPKG_INSPECTION_EXPIRED: '预检已过期，请重新预检。',
  WFPKG_INSPECTION_CONSUMED: '该预检已被使用，请重新预检。',
  WFPKG_CONFLICT_CHANGED: '冲突状态已变化，请重新预检。',
  WFPKG_ID_CONFLICT: '工作流 ID 与本地已有工作流冲突。',
  WFPKG_INVALID_ACTION: '处理方式无效。',
  WFPKG_INVALID_RENAME_ID: '另存为的新 ID 无效。',
  WFPKG_OVERWRITE_CONFIRMATION_REQUIRED: '覆盖本地版本需要再次确认。',
  WFPKG_IDEMPOTENCY_KEY_REQUIRED: '缺少导入请求标识，请刷新后重试。',
  WFPKG_IDEMPOTENCY_KEY_REUSED: '导入请求标识已被使用，请重新预检。',
  WFPKG_IMPORT_FAILED: '导入失败，请稍后重试。'
};
export function packageErrorText(error, fallback) {
  const code = error?.payload?.error?.code
    || (typeof error?.payload?.error === 'string' ? error.payload.error : '');
  if (code && PACKAGE_ERROR_TEXT[code]) return PACKAGE_ERROR_TEXT[code];
  return error?.message || fallback || '操作失败';
}
export const PACKAGE_ACTION_LABELS = {
  create: '创建导入', keep_existing: '保留本地版本',
  overwrite: '覆盖本地版本', rename: '另存为新 ID'
};
