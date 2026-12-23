/** 证据图与独立复核纯函数（无 React 依赖，可单元测试）。 */

export const CAPABILITY_KINDS = [
  { value: 'identity', label: '已验证身份' },
  { value: 'role', label: '角色' },
  { value: 'endpoint', label: '接口' },
  { value: 'decryption_chain', label: '解密链' }
];
export const capabilityKindLabel = value =>
  CAPABILITY_KINDS.find(k => k.value === value)?.label || '未知能力';

export const CAPABILITY_STATUSES = [
  { value: 'verified', label: '已验证', tone: 'success' },
  { value: 'stale', label: '待复核', tone: 'warning' },
  { value: 'revoked', label: '已撤销', tone: 'neutral' }
];
export const capabilityStatusMeta = value =>
  CAPABILITY_STATUSES.find(s => s.value === value) || CAPABILITY_STATUSES[1];

export const REFERENCE_KINDS = [
  { value: 'task_queue', label: '任务队列' },
  { value: 'deep_assessment', label: '深度测评' },
  { value: 'logic_case', label: '逻辑用例' }
];
export const referenceKindLabel = value =>
  REFERENCE_KINDS.find(k => k.value === value)?.label || '引用';

export const EVIDENCE_REF_KINDS = [
  { value: 'fact', label: '项目事实' },
  { value: 'evidence', label: '证据记录' },
  { value: 'execution', label: '工具执行' },
  { value: 'vulnerability', label: '漏洞' }
];
export const evidenceRefKindLabel = value =>
  EVIDENCE_REF_KINDS.find(k => k.value === value)?.label || value || '引用';

export const CALIBRATION_STATUSES = [
  { value: 'open', label: '待校准', tone: 'warning' },
  { value: 'resolved', label: '已校准', tone: 'success' },
  { value: 'dismissed', label: '已忽略', tone: 'neutral' }
];
export const calibrationMeta = value =>
  CALIBRATION_STATUSES.find(s => s.value === value) || CALIBRATION_STATUSES[0];

export const REVIEW_VERDICTS = [
  { value: 'verified', label: '已验证', tone: 'success', mapsTo: '已复现确认（confirmed · L4）' },
  { value: 'not_reproduced', label: '未复现', tone: 'neutral', mapsTo: '已排除（excluded）' },
  { value: 'needs_evidence', label: '待补证', tone: 'warning', mapsTo: '人工复核（manual_review）' }
];
export const verdictMeta = value =>
  REVIEW_VERDICTS.find(v => v.value === value) || REVIEW_VERDICTS[2];

/**
 * 独立复核前端校验（与后端同口径）：基线+负对照必填、互不相同、
 * 不得引用原始发现自身（关联事实或漏洞 id）。
 */
export function validateReview(form, facts = []) {
  const vulnId = String(form?.vulnerability_id || '').trim();
  const baseline = String(form?.baseline_fact_id || '').trim();
  const negative = String(form?.negative_control_fact_id || '').trim();
  if (!vulnId) return '请选择要复核的漏洞';
  if (!baseline || !negative) return '独立复核强制负对照：基线事实与负对照事实都必须选择';
  if (baseline === negative) return '基线与负对照不能是同一条事实';
  if (baseline === vulnId || negative === vulnId) {
    return '原始发现不能自证：基线/负对照不得为漏洞自身';
  }
  for (const [label, id] of [['基线', baseline], ['负对照', negative]]) {
    const fact = (facts || []).find(f => f.id === id);
    if (fact && fact.related_vulnerability_id === vulnId) {
      return `原始发现不能自证：${label}事实关联的正是被复核漏洞，请改用独立事实`;
    }
  }
  if (!String(form?.note || '').trim()) return '请填写复核说明';
  return '';
}

/** 能力登记校验：名称 + 至少一条证据引用（后端逐个核验存在性）。 */
export function validateCapability(form) {
  if (!String(form?.name || '').trim()) return '请填写能力名称';
  const refs = (form?.evidence_refs || []).filter(r => String(r?.id || '').trim());
  if (!refs.length) return '登记能力必须带至少一条证据引用';
  return '';
}

/** 事实修订校验：摘要、修订原因、影响范围必填。 */
export function validateRevise(form) {
  if (!String(form?.summary || '').trim()) return '事实摘要不能为空';
  if (!String(form?.change_reason || '').trim()) return '修订事实必须填写修订原因';
  if (!String(form?.impact_scope || '').trim()) {
    return '修订事实必须填写影响范围（受影响的能力/用例/结论）';
  }
  return '';
}

/** 证据引用一行文案：类型 · 标签。 */
export function describeEvidenceRef(ref) {
  return `${evidenceRefKindLabel(ref?.kind)} · ${ref?.label || ref?.id || '—'}`;
}

/** 能力前提引用文案：目标类型「标签」引用能力 vN。 */
export function describeReference(reference) {
  const label = reference?.ref_label || reference?.ref_id || '未命名目标';
  return `${referenceKindLabel(reference?.ref_kind)}「${label}」引用前提 v${reference?.capability_version ?? '?'}`;
}
