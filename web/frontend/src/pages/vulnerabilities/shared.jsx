import { useCallback, useEffect, useRef, useState } from 'react';
import { Tag } from '../../components/ui.jsx';
import {
  EVIDENCE_LEVEL_LABELS, VERIFICATION_LABELS, VERIFICATION_TONES,
  evidenceInsufficient,
  evidenceLevelOf, verificationOf
} from './verification.js';

/** 漏洞页私有工具：资源加载、严重度/状态字典、筛选查询构造。 */

export function useResource(loader, deps = [], { skip = false } = {}) {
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
  return { ...state, reload };
}

export function listOf(payload, key) {
  if (Array.isArray(payload)) return payload;
  if (!payload || typeof payload !== 'object') return [];
  if (key && Array.isArray(payload[key])) return payload[key];
  // BUG-25 不猜首个数组字段：契约变化显式空列表而非静默错数据
  return [];
}

export const SEVERITY_CODES = ['critical', 'high', 'medium', 'low', 'info'];
export const SEVERITY_LABELS = {
  critical: '严重', high: '高危', medium: '中危', low: '低危', info: '信息'
};
export const STATUS_CODES = ['open', 'confirmed', 'fixed', 'ignored', 'false_positive'];
export const STATUS_LABELS = {
  open: '待处理', confirmed: '已确认', fixed: '已修复',
  ignored: '已忽略', false_positive: '误报'
};
const STATUS_TONES = {
  open: 'warning', confirmed: 'info', fixed: 'success',
  ignored: 'neutral', false_positive: 'neutral'
};
export const severityOptions = SEVERITY_CODES.map(value => ({
  value, label: SEVERITY_LABELS[value]
}));
export const statusOptions = STATUS_CODES.map(value => ({
  value, label: STATUS_LABELS[value]
}));
export {
  EVIDENCE_LEVEL_CODES, EVIDENCE_LEVEL_LABELS, VERIFICATION_CODES,
  VERIFICATION_LABELS, buildFixTaskText, evidenceInsufficient, evidenceLevelOf,
  evidenceLevelOptions, verificationOf, verificationOptions
} from './verification.js';
export function VerificationTag({ vuln, status }) {
  const key = status ? verificationOf({ verification_status: status }) : verificationOf(vuln);
  return (
    <Tag tone={VERIFICATION_TONES[key]} dot>{VERIFICATION_LABELS[key]}</Tag>
  );
}

export function EvidenceLevelTag({ vuln, compact = false }) {
  const level = evidenceLevelOf(vuln);
  return (
    <>
      <Tag tone={level === 'L4' ? 'success' : level === 'L3' ? 'info' : 'neutral'}>
        {compact ? level : EVIDENCE_LEVEL_LABELS[level]}
      </Tag>
      {evidenceInsufficient(vuln) ? <Tag tone="danger">证据不足</Tag> : null}
    </>
  );
}

export const SORT_OPTIONS = [
  { value: 'severity', label: '高危优先' },
  { value: 'latest', label: '创建时间：最新优先' },
  { value: 'oldest', label: '创建时间：最早优先' }
];

export function VulnStatusTag({ status }) {
  const key = String(status || '').toLowerCase();
  return (
    <Tag tone={STATUS_TONES[key] || 'neutral'} dot>
      {STATUS_LABELS[key] || (status ? '未知状态' : '—')}
    </Tag>
  );
}

export const HISTORY_LABELS = {
  retest: '复测结果', retest_started: '复测分支已创建', merge: '归并上报',
  split: '拆分归并组', detach: '解除关联'
};

export const FILTER_KEYS = [
  'q', 'severity', 'status', 'verification_status', 'evidence_level',
  'archived', 'project_id', 'conversation_id',
  'task_id', 'conversation_tag', 'task_tag', 'assessment_id'
];

/** 列表/统计/导出共用的筛选查询；空值不发送。 */
export function filterQuery(filters) {
  const query = {};
  for (const key of FILTER_KEYS) {
    const value = String(filters?.[key] ?? '').trim();
    if (value) query[key] = value;
  }
  return query;
}
/** 统计保留项目/标签等筛选，但不带严重度/验证状态
    （由严重度卡与验证计数行本身切换，计数不被自身筛选压扁）。 */
export function statsQuery(filters) {
  const query = filterQuery(filters);
  delete query.severity;
  delete query.verification_status;
  return query;
}
export const hasActiveFilters = filters =>
  FILTER_KEYS.some(key => String(filters?.[key] ?? '').trim() !== '');

export const shortId = (value, size = 8) => {
  const text = String(value || '');
  return text.length > size ? `${text.slice(0, size)}…` : text;
};
export const hostText = vuln => {
  const targets = Array.isArray(vuln?.targets) ? vuln.targets : [];
  return targets.map(item => item?.host).find(Boolean)
    || vuln?.target_host || vuln?.target_domain || '';
};
