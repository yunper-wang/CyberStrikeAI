/** 源码评审/PoC 对照/路由图谱/流量标记/花费预算纯函数（可单元测试）。 */

export const PERSPECTIVES = [
  { value: 'advocate', label: '正方 advocate（支持成立）' },
  { value: 'skeptic', label: '反方 skeptic（质疑误报）' }
];
export const perspectiveLabel = value =>
  value === 'advocate' ? '正方' : value === 'skeptic' ? '反方' : value || '—';

export const AUTHOR_KINDS = [
  { value: 'human', label: '人工' },
  { value: 'agent', label: '智能体' },
  { value: 'skill', label: '技能' }
];
export const authorKindLabel = value =>
  AUTHOR_KINDS.find(k => k.value === value)?.label || value || '人工';

export const RUN_STATUSES = [
  { value: 'manual', label: '人工记录', tone: 'info' },
  { value: 'pending_run', label: '待运行（未跑模型）', tone: 'warning' },
  { value: 'completed', label: '已运行', tone: 'success' },
  { value: 'failed', label: '运行失败', tone: 'error' }
];
export const runStatusMeta = value =>
  RUN_STATUSES.find(s => s.value === value) || RUN_STATUSES[1];

/** 评审记录是否可支撑裁决（与后端同口径）：待运行/失败不可。 */
export function reviewSupportsVerdict(review) {
  if (!review) return false;
  if (review.author_kind === 'human') {
    return review.run_status === 'manual' || review.run_status === 'completed';
  }
  return review.run_status === 'completed';
}

/** 裁决门槛文案：双视角各至少一条可支撑记录。 */
export function verdictGateMessage(candidate) {
  const reviews = candidate?.reviews || [];
  for (const perspective of ['advocate', 'skeptic']) {
    const label = perspectiveLabel(perspective);
    const rows = reviews.filter(r => r.perspective === perspective);
    if (!rows.length) return `裁决前必须有${label}评审记录`;
    if (!rows.some(reviewSupportsVerdict)) {
      return `${label}只有待运行/失败记录，未真实运行不能支撑裁决`;
    }
  }
  return '';
}

export const VERDICT_DECISIONS = [
  { value: 'confirmed', label: '确认成立', tone: 'error' },
  { value: 'rejected', label: '驳回（误报）', tone: 'neutral' },
  { value: 'needs_more', label: '需补证', tone: 'warning' }
];
export const decisionMeta = value =>
  VERDICT_DECISIONS.find(d => d.value === value) || VERDICT_DECISIONS[2];

export const CANDIDATE_STATUSES = [
  { value: 'pending', label: '待评审', tone: 'warning' },
  { value: 'reviewing', label: '评审中', tone: 'info' },
  { value: 'decided', label: '已裁决', tone: 'success' }
];
export const candidateStatusMeta = value =>
  CANDIDATE_STATUSES.find(s => s.value === value) || CANDIDATE_STATUSES[0];

export function validateReviewForm(form) {
  if (!['advocate', 'skeptic'].includes(form?.perspective)) return '请选择评审视角';
  const kind = form?.author_kind || 'human';
  if (kind !== 'human' && !String(form?.author_ref || '').trim()) {
    return '智能体/技能评审必须从现有列表选择';
  }
  const runStatus = form?.run_status
    || (kind === 'human' ? 'manual' : 'pending_run');
  if (kind === 'human' && runStatus === 'pending_run') {
    return '人工评审请用「人工记录」，待运行只适用于智能体/技能';
  }
  if (kind !== 'human' && runStatus === 'manual') {
    return '智能体/技能不能标人工记录；未真实运行请标待运行';
  }
  if (runStatus === 'completed' && kind !== 'human') {
    if (!String(form?.model_name || '').trim()) {
      return '标「已运行」必须填写实际运行模型，未跑模型请标待运行';
    }
    if (!String(form?.argument || '').trim()) return '标「已运行」必须填写评审论据';
  }
  if (runStatus === 'manual' && !String(form?.argument || '').trim()) {
    return '人工评审必须填写论据';
  }
  return '';
}

export const POC_MODES = [
  { value: 'before_after', label: '修复前后对照' },
  { value: 'with_without', label: '有无漏洞对照' }
];
export const POC_VERDICTS = [
  { value: 'pending', label: '待判定', tone: 'warning' },
  { value: 'reproduced', label: '已复现', tone: 'error' },
  { value: 'fixed', label: '已修复', tone: 'success' },
  { value: 'not_reproduced', label: '未复现', tone: 'neutral' },
  { value: 'inconclusive', label: '无法判定', tone: 'warning' }
];
export const pocVerdictMeta = value =>
  POC_VERDICTS.find(v => v.value === value) || POC_VERDICTS[0];

export function validatePocForm(form) {
  if (!String(form?.title || '').trim()) return '请填写对照标题';
  const mode = form?.mode || 'before_after';
  const verdict = form?.verdict || 'pending';
  if (verdict === 'fixed' && mode !== 'before_after') {
    return '「已修复」判定只适用于修复前后对照';
  }
  if (verdict !== 'pending') {
    if (!String(form?.control_result || '').trim()
      || !String(form?.experiment_result || '').trim()) {
      return '下判定前对照组与实验组结果都必须记录';
    }
    if (!String(form?.verdict_note || '').trim()) {
      return '下判定必须填写判定说明';
    }
  }
  return '';
}

export const ROUTE_TESTED = [
  { value: 'untested', label: '未测', tone: 'neutral' },
  { value: 'tested', label: '已测', tone: 'success' },
  { value: 'finding', label: '发现问题', tone: 'error' },
  { value: 'not_applicable', label: '不适用', tone: 'warning' }
];
export const routeTestedMeta = value =>
  ROUTE_TESTED.find(s => s.value === value) || ROUTE_TESTED[0];

/** 路由覆盖：已测+发现问题计覆盖，不适用剔除分母，未测不冒充。 */
export function routeCoverage(routes = []) {
  const total = routes.length;
  const notApplicable = routes.filter(r => r.tested_status === 'not_applicable').length;
  const covered = routes.filter(
    r => r.tested_status === 'tested' || r.tested_status === 'finding').length;
  const denominator = total - notApplicable;
  return {
    total,
    covered,
    notApplicable,
    untested: routes.filter(r => r.tested_status === 'untested').length,
    percent: denominator > 0 ? Math.round((covered / denominator) * 100) : null
  };
}

export function validateMarkerForm(form) {
  const value = String(form?.marker_value || '').trim();
  if (value) {
    if (value.length < 4 || value.length > 64) return '标记值长度需在 4–64 字符之间';
    if (!/^[A-Za-z0-9._-]+$/.test(value)) {
      return '标记值只允许字母、数字与 - _ .，不得包含密钥';
    }
    if (/(password|passwd|secret|token|apikey|api-key|bearer|credential|private|session)/i
      .test(value)) {
      return '标记值疑似包含凭据词汇，已拒绝';
    }
  }
  const header = String(form?.header_name || '').trim();
  if (header && !/^[A-Za-z][A-Za-z0-9-]*$/.test(header)) {
    return '标记头名只允许字母、数字与连字符，且以字母开头';
  }
  if (['authorization', 'cookie', 'host', 'content-length', 'x-api-key']
    .includes(header.toLowerCase())) {
    return '标记头名不得覆盖敏感头';
  }
  return '';
}

export const BUDGET_STATUSES = {
  no_budget: { label: '未设预算', tone: 'neutral' },
  ok: { label: '预算内', tone: 'success' },
  warn: { label: '接近预算', tone: 'warning' },
  over: { label: '已超预算', tone: 'error' },
  unpriced: { label: '含未定价模型', tone: 'warning' }
};
export const budgetStatusMeta = value =>
  BUDGET_STATUSES[value] || BUDGET_STATUSES.no_budget;

/** 分 → 元文案（估算口径由调用处标注）。 */
export function formatCents(cents, currency = 'CNY') {
  if (cents === null || cents === undefined || Number.isNaN(Number(cents))) return '未定价';
  const yuan = Number(cents) / 100;
  return `${currency} ${yuan.toFixed(2)}`;
}
