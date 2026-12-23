/** 攻击任务树/实证门/执行纪律纯函数（与后端 pentest_ops 同口径，可单测）。 */

export const NODE_STATUSES = [
  { value: 'unexplored', label: '待探索', tone: 'neutral' },
  { value: 'in_progress', label: '进行中', tone: 'info' },
  { value: 'completed', label: '已完成', tone: 'success' },
  { value: 'disproven', label: '已证伪', tone: 'warning' },
  { value: 'not_applicable', label: '不适用', tone: 'neutral' }
];
export const nodeStatusMeta = value =>
  NODE_STATUSES.find(s => s.value === value) || NODE_STATUSES[0];

/** 合法流转（与后端 node_transition_allowed 同口径，非法动作不展示）。 */
export function allowedNodeTransitions(status) {
  switch (status) {
    case 'unexplored': return ['in_progress', 'disproven', 'not_applicable'];
    case 'in_progress':
      return ['completed', 'disproven', 'unexplored', 'not_applicable'];
    case 'completed': return ['in_progress'];
    case 'disproven': return ['unexplored', 'in_progress'];
    case 'not_applicable': return ['unexplored'];
    default: return [];
  }
}

export const NODE_SOURCE_KINDS = [
  { value: 'manual', label: '手工' },
  { value: 'work_order', label: '工单' },
  { value: 'logic_case', label: '逻辑用例' },
  { value: 'vulnerability', label: '漏洞' },
  { value: 'fact', label: '事实' }
];
export const nodeSourceLabel = value =>
  NODE_SOURCE_KINDS.find(s => s.value === value)?.label || value || '手工';

/** 平铺节点 -> 树（孤儿节点挂根并标记，不静默丢弃）。 */
export function buildTree(nodes) {
  const byId = new Map((nodes || []).map(n => [n.id, { ...n, children: [] }]));
  const roots = [];
  for (const node of byId.values()) {
    const parent = node.parent_id ? byId.get(node.parent_id) : null;
    if (parent && parent.id !== node.id) parent.children.push(node);
    else roots.push({ ...node, orphan: Boolean(node.parent_id) });
  }
  return roots;
}

/** 覆盖文案：无可计节点不编造百分比。 */
export function coverageText(coverage) {
  if (!coverage || !coverage.denominator) {
    return '无可计节点（总节点扣除不适用后为 0），不显示覆盖率';
  }
  return `覆盖 ${coverage.coverage_percent}%（已完成+已证伪 ${coverage.concluded}`
    + ` / 可计 ${coverage.denominator}，不适用 ${coverage.not_applicable} 已剔除分母）`;
}

export const VERIFY_STAGES = [
  { value: 'discovered', label: '发现' },
  { value: 'reachable', label: '可达' },
  { value: 'triggerable', label: '可触发' },
  { value: 'exploitable', label: '可利用' },
  { value: 'impact', label: '影响' },
  { value: 'negative_control', label: '负对照' },
  { value: 'fix_verified', label: '修复验证' },
  { value: 'regression', label: '回归' }
];
export const VERIFY_STATUSES = [
  { value: 'pending', label: '待验证', tone: 'neutral' },
  { value: 'passed', label: '已通过', tone: 'success' },
  { value: 'failed', label: '未通过', tone: 'error' },
  { value: 'not_applicable', label: '不适用', tone: 'neutral' }
];
export const verifyStatusMeta = value =>
  VERIFY_STATUSES.find(s => s.value === value) || VERIFY_STATUSES[0];

/** 某主体的八阶段清单（缺失阶段补待验证，不假装已查）。 */
export function checklistFor(checks, subjectKind, subjectId) {
  return VERIFY_STAGES.map(stage => {
    const hit = (checks || []).find(c => c.subject_kind === subjectKind
      && c.subject_id === subjectId && c.stage === stage.value);
    return { ...stage, status: hit?.status || 'pending', check: hit || null };
  });
}

export function validateNodeForm(form) {
  if (!String(form?.title || '').trim()) return '请填写节点标题';
  if (!String(form?.objective || '').trim()) {
    return '请填写 objective 目标（每个节点须有明确目标）';
  }
  return '';
}

export function validateCheckForm(form) {
  if (!form?.subject_id) return '请选择验证主体（漏洞或工单）';
  if (['passed', 'failed', 'not_applicable'].includes(form?.status)
    && !String(form?.note || '').trim()
    && !String(form?.evidence_ref || '').trim()) {
    return '下结论必须填写说明或证据引用（模型自述不算验证）';
  }
  return '';
}

/** CI 门禁文案：未完成与无发现严格区分。 */
export function ciGateText(gate) {
  if (!gate) return '门禁摘要未加载';
  const labels = { fail: '门禁失败', incomplete: '评估未完成', pass: '门禁通过' };
  return `${labels[gate.result] || gate.result}（建议退出码 ${gate.suggested_exit_code}）：${gate.explanation}`;
}

export function shortHash(hash) {
  const value = String(hash || '');
  return value.length > 16 ? `${value.slice(0, 16)}…` : value || '—';
}
