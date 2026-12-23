import { useCallback, useEffect, useRef, useState } from 'react';
import { Tag } from '../../components/ui.jsx';

/** 项目页私有工具：资源加载 hook、事实分类/置信度字典。 */

export function useResource(loader, deps = [], { pollMs = 0 } = {}) {
  const [state, setState] = useState({ data: null, loading: true, error: null });
  const seq = useRef(0);
  const inFlight = useRef(false); // BUG-24 轮询不重叠
  const loaderRef = useRef(loader);
  loaderRef.current = loader;
  const reload = useCallback(async (silent = false) => {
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
  }, deps);
  useEffect(() => { reload(); }, [reload]);
  useEffect(() => {
    if (!pollMs) return undefined;
    const timer = setInterval(() => { if (!document.hidden) reload(true); }, pollMs); // BUG-24 后台不轮询
    return () => clearInterval(timer);
  }, [pollMs, reload]);
  return { ...state, reload };
}

/** 从 {key:[...]} / 裸数组 / 首个数组字段中取列表。 */
export function listOf(payload, key) {
  if (Array.isArray(payload)) return payload;
  if (!payload || typeof payload !== 'object') return [];
  if (key && Array.isArray(payload[key])) return payload[key];
  // BUG-25 不猜首个数组字段：契约变化显式空列表而非静默错数据
  return [];
}

export const FACT_CATEGORIES = [
  ['target', '目标'], ['auth', '认证'], ['infra', '基础设施'], ['business', '业务'],
  ['finding', '发现'], ['chain', '攻击链'], ['exploit', '利用'], ['poc', 'POC'],
  ['note', '备注'], ['vuln', '漏洞'], ['missing', '缺失']
];
export const categoryLabel = value =>
  FACT_CATEGORIES.find(([v]) => v === String(value || '').toLowerCase())?.[1]
  || (value ? '未知分类' : '—');

export const CONFIDENCE_OPTIONS = [
  { value: 'tentative', label: '待确认' },
  { value: 'confirmed', label: '已确认' },
  { value: 'deprecated', label: '已废弃' }
];
export function ConfidenceTag({ value }) {
  const key = String(value || '').toLowerCase();
  const tone = key === 'confirmed' ? 'success' : key === 'deprecated' ? 'neutral' : 'warning';
  const label = CONFIDENCE_OPTIONS.find(o => o.value === key)?.label
    || (value ? '未知置信度' : '—');
  return <Tag tone={tone} dot>{label}</Tag>;
}

export const EDGE_TYPE_HINTS = ['discovered_on', 'depends_on', 'leads_to', 'enables', 'exploits'];

/** 图谱节点配色（按节点 type / 事实 category）。 */
export const NODE_COLORS = {
  target: '#2563eb', auth: '#0891b2', infra: '#0d9488', business: '#65a30d',
  finding: '#d97706', chain: '#db2777', exploit: '#7c3aed', poc: '#7c3aed',
  vulnerability: '#dc2626', vuln: '#dc2626', note: '#64748b', missing: '#94a3b8'
};
export const nodeColor = node =>
  NODE_COLORS[String(node?.type || node?.category || '').toLowerCase()] || '#475569';
export const nodeTypeLabel = node =>
  categoryLabel(node?.type === 'vulnerability' ? 'vuln' : node?.type || node?.category);
