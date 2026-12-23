import { useCallback, useEffect, useRef, useState } from 'react';
import { Tag } from '../../components/ui.jsx';
import { formatNumber } from '../../lib/format.js';

/** 任务页私有工具：资源加载、状态/模式字典、队列进度真实计算。 */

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

export const QUEUE_STATUS = {
  pending: ['待处理', 'warning'], running: ['运行中', 'info'],
  paused: ['已暂停', 'warning'], completed: ['已完成', 'success'],
  cancelled: ['已取消', 'neutral'], enabled: ['已启用', 'success'],
  disabled: ['已禁用', 'neutral']
};
export const TASK_STATUS = {
  pending: ['待处理', 'warning'], running: ['运行中', 'info'],
  completed: ['已完成', 'success'], failed: ['失败', 'danger'],
  cancelled: ['已取消', 'neutral'], blocked: ['受阻', 'warning'],
  paused: ['已暂停', 'warning']
};
export function QueueStatusTag({ queue }) {
  const meta = QUEUE_STATUS[String(queue?.status || '').toLowerCase()]
    || [queue?.status ? '未知状态' : '—', 'neutral'];
  const cronOn = queue?.scheduleMode === 'cron' && queue?.scheduleEnabled !== false;
  return (
    <Tag tone={meta[1]} dot>
      {meta[0]}{cronOn && queue?.status === 'completed' ? ' · 等待下轮调度' : ''}
    </Tag>
  );
}
export function TaskStatusTag({ status }) {
  const meta = TASK_STATUS[String(status || '').toLowerCase()]
    || [status ? '未知状态' : '—', 'neutral'];
  return <Tag tone={meta[1]} dot>{meta[0]}</Tag>;
}

export const AGENT_MODE_OPTIONS = [
  { value: 'single', label: '单代理' },
  { value: 'deep', label: 'Deep（DeepAgent）' },
  { value: 'plan_execute', label: 'Plan-Execute' },
  { value: 'supervisor', label: 'Supervisor（专家路由）' }
];
export const HITL_POLICY_OPTIONS = [
  { value: '', label: '沿用全局设置' },
  { value: 'off', label: '关闭审批' },
  { value: 'human', label: '人工审批' },
  { value: 'audit_agent', label: 'Agent 审批' },
  { value: 'review_edit', label: 'Agent 审查编辑' }
];
export const SCHEDULE_MODE_OPTIONS = [
  { value: 'manual', label: '手工执行' },
  { value: 'cron', label: 'Cron 调度' }
];
const labelOf = (options, value, fallback) =>
  options.find(o => o.value === String(value ?? ''))?.label
  || (value ? '未知模式' : fallback);
export const agentModeLabel = mode => labelOf(AGENT_MODE_OPTIONS, mode || 'single', '单代理');
export const hitlPolicyLabel = policy => labelOf(HITL_POLICY_OPTIONS, policy || '', '沿用全局设置');
export const scheduleModeLabel = mode => labelOf(SCHEDULE_MODE_OPTIONS, mode || 'manual', '手工执行');

/**
 * 队列进度按子任务真实状态计算：
 * done = completed + failed + cancelled + blocked；无子任务时进度为 0，
 * 不用队列 status 推测百分比（避免假绿）。
 */
export function queueStats(queue) {
  const tasks = Array.isArray(queue?.tasks) ? queue.tasks : [];
  const count = status => tasks.filter(t => t.status === status).length;
  const total = tasks.length;
  const completed = count('completed');
  const failed = count('failed');
  const cancelled = count('cancelled');
  const blocked = count('blocked');
  const running = count('running');
  const pending = count('pending');
  const done = completed + failed + cancelled + blocked;
  const percent = total ? Math.round((done / total) * 1000) / 10 : 0;
  return { total, completed, failed, cancelled, blocked, running, pending, done, percent };
}

export function ProgressBar({ queue }) {
  const stats = queueStats(queue);
  if (!stats.total) return <span className="muted small">无子任务</span>;
  const pct = n => (n / stats.total) * 100;
  const segments = [
    ['completed', stats.completed, 'var(--success)'],
    ['failed', stats.failed, 'var(--danger)'],
    ['blocked', stats.blocked, 'var(--warning)'],
    ['cancelled', stats.cancelled, 'var(--text-3)']
  ].filter(([, n]) => n > 0);
  return (
    <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8, minWidth: 150 }}>
      <span className="progress" style={{ flex: 1, display: 'flex', overflow: 'hidden' }}
        role="progressbar" aria-label="队列进度"
        aria-valuemin={0} aria-valuemax={100} aria-valuenow={stats.percent}
        aria-valuetext={`已完成 ${stats.completed}、失败 ${stats.failed}、受阻 ${stats.blocked}、取消 ${stats.cancelled}，共 ${stats.total} 个子任务`}>
        {segments.map(([key, n, color]) => (
          <div key={key} style={{ width: `${pct(n)}%`, background: color, height: '100%' }} />
        ))}
      </span>
      <span className="small muted" style={{ whiteSpace: 'nowrap' }}>
        {formatNumber(stats.done)}/{formatNumber(stats.total)} · {stats.percent.toFixed(1)}%
        {stats.failed ? (
          <span style={{ color: 'var(--danger)', fontWeight: 600 }}>
            {' '}· 失败 {formatNumber(stats.failed)}
          </span>
        ) : null}
      </span>
    </span>
  );
}

export const CRON_PATTERN = /^\S+\s+\S+\s+\S+\s+\S+\s+\S+$/;
