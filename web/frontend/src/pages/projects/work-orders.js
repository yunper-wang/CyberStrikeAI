/** 工单化挖洞编排纯函数（可单元测试，与后端状态机同口径）。 */

export const ORDER_STATUSES = [
  { value: 'pending_approval', label: '待批准', tone: 'warning' },
  { value: 'ready', label: '待执行', tone: 'info' },
  { value: 'running', label: '执行中', tone: 'info' },
  { value: 'pending_review', label: '待复核', tone: 'warning' },
  { value: 'completed', label: '完成', tone: 'success' },
  { value: 'rejected', label: '拒绝', tone: 'neutral' }
];
export const statusMeta = value =>
  ORDER_STATUSES.find(s => s.value === value) || ORDER_STATUSES[0];

/** 合法流转动作（与后端 transition_target 同口径，非法动作不展示）。 */
export function allowedActions(status) {
  switch (status) {
    case 'pending_approval': return ['approve', 'reject', 'route'];
    case 'ready': return ['start', 'reject', 'route'];
    case 'running': return ['submit_review'];
    case 'pending_review': return ['complete', 'return'];
    default: return [];
  }
}
export const ACTION_LABELS = {
  approve: '批准',
  reject: '拒绝',
  start: '开始执行（登记 worker 会话）',
  submit_review: '提交复核',
  complete: '复核完成',
  return: '退回执行',
  route: 'Router 分派'
};

export const ACCEPT_MODES = [
  { value: 'record_only', label: '仅记录（待批准）' },
  { value: 'approval_required', label: '需批准' },
  { value: 'auto_execute', label: '自动执行（名单内自动批准）' }
];
export const acceptModeLabel = value =>
  ACCEPT_MODES.find(m => m.value === value)?.label || value || '需批准';

export const SOURCE_KINDS = [
  { value: 'manual', label: '手工意图' },
  { value: 'intent', label: '深度测评意图' },
  { value: 'logic_case', label: '逻辑用例' },
  { value: 'fact', label: '项目事实' },
  { value: 'vulnerability', label: '漏洞' },
  { value: 'task_queue', label: '任务队列' },
  { value: 'deep_assessment', label: '深度测评' },
  { value: 'methodology_stage', label: '覆盖阶段' },
  { value: 'calibration', label: '矛盾校准' },
  { value: 'proactive', label: '主动发现' }
];
export const sourceKindLabel = value =>
  SOURCE_KINDS.find(s => s.value === value)?.label || value || '手工意图';

export const PRIORITIES = [
  { value: 'low', label: '低', tone: 'neutral' },
  { value: 'normal', label: '普通', tone: 'info' },
  { value: 'high', label: '高', tone: 'warning' },
  { value: 'urgent', label: '紧急', tone: 'error' }
];
export const priorityMeta = value =>
  PRIORITIES.find(p => p.value === value) || PRIORITIES[1];

/** 看板分组：按状态列，列内保持后端顺序（创建时间倒序）。 */
export function groupByStatus(orders) {
  const groups = Object.fromEntries(ORDER_STATUSES.map(s => [s.value, []]));
  for (const order of orders || []) {
    if (groups[order.status]) groups[order.status].push(order);
    else groups.pending_approval.push(order);
  }
  return groups;
}

/** 筛选：状态/角色/来源/关键词，空条件不过滤。 */
export function filterOrders(orders, filters = {}) {
  const keyword = String(filters.keyword || '').trim().toLowerCase();
  return (orders || []).filter(order => {
    if (filters.status && order.status !== filters.status) return false;
    if (filters.worker_role && order.worker_role !== filters.worker_role) return false;
    if (filters.source_kind && order.source_kind !== filters.source_kind) return false;
    if (filters.proactive_only && !order.proactive) return false;
    if (keyword) {
      const text = `${order.title} ${order.intent} ${order.source_label} ${order.target_ref}`
        .toLowerCase();
      if (!text.includes(keyword)) return false;
    }
    return true;
  });
}

export function validateOrderForm(form) {
  if (!String(form?.title || '').trim()) return '请填写工单标题';
  const minutes = Number(form?.estimated_minutes || 0);
  const cents = Number(form?.estimated_cost_cents || 0);
  const rounds = Number(form?.estimated_rounds || 0);
  const tokens = Number(form?.estimated_tokens || 0);
  if (!Number.isFinite(minutes) || minutes < 0) return '预估时间不能为负数';
  if (!Number.isFinite(cents) || cents < 0) return '预估花费不能为负数';
  if (!Number.isFinite(rounds) || rounds < 0) return '预估轮次不能为负数';
  if (!Number.isFinite(tokens) || tokens < 0) return '预估 token 不能为负数';
  return '';
}

export function validatePolicyForm(form) {
  const dispatchers = parseDispatchers(form?.dispatchers_text);
  if (form?.accept_mode === 'auto_execute' && !dispatchers.length) {
    return '自动执行模式必须先配置派任务授权名单（名单外不自动批准）';
  }
  if (Number(form?.max_minutes || 0) < 0 || Number(form?.max_cost_cents || 0) < 0
    || Number(form?.max_rounds || 0) < 0 || Number(form?.max_tokens || 0) < 0) {
    return '预算上限不能为负数（0 表示未设置）';
  }
  if (form?.separate_approver && dispatchers.length < 2) {
    return '开启禁止自批强制分离须先配置至少 2 名派单授权人（批准人≠派单人）';
  }
  return '';
}

export function parseDispatchers(text) {
  const seen = new Set();
  const out = [];
  for (const part of String(text || '').split(/[\n,，;；]/)) {
    const name = part.trim();
    if (name && !seen.has(name.toLowerCase())) {
      seen.add(name.toLowerCase());
      out.push(name);
    }
  }
  return out;
}

/** 血缘链文案：来源 → 工单 → worker 会话 → 结果，缺失明示。 */
export function lineageSteps(order) {
  const sessions = order?.sessions || [];
  return [
    {
      label: '来源',
      value: order?.source_label
        ? `${sourceKindLabel(order.source_kind)}：${order.source_label}`
        : `${sourceKindLabel(order?.source_kind)}（无实体引用）`
    },
    { label: '工单', value: `${order?.title || '—'}（${statusMeta(order?.status).label}）` },
    {
      label: 'worker 会话',
      value: sessions.length
        ? sessions.map(s => s.session_id).join('、')
        : '无记录（尚未开始执行）'
    },
    {
      label: '结果',
      value: order?.result_summary || '无记录（尚未提交复核结果）'
    }
  ];
}

/** 四维预算文案：轮次/token/分钟/花费，0=未设置。 */
export function budgetText(values = {}) {
  const part = (label, value) => `${label} ${Number(value || 0) || '未设置'}`;
  return [
    part('轮次', values.rounds), part('token', values.tokens),
    part('分钟', values.minutes), part('花费(分)', values.cost_cents)
  ].join(' · ');
}
