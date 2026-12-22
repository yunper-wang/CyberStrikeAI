/**
 * 漏洞验证与证据等级纯函数（增强第一批）：无 React 依赖，可单元测试。
 * 验证状态：待验证/已复现确认/已排除/人工复核；
 * 证据等级：L1 线索、L2 请求/响应证据、L3 可复现 PoC、L4 独立复现确认。
 * 存量漏洞后端默认 pending/L1，前端对缺失字段同样兜底。
 */
const SEVERITY_LABELS = {
  critical: '严重', high: '高危', medium: '中危', low: '低危', info: '信息'
};

export const VERIFICATION_CODES = ['pending', 'confirmed', 'excluded', 'manual_review'];
export const VERIFICATION_LABELS = {
  pending: '待验证', confirmed: '已复现确认',
  excluded: '已排除', manual_review: '人工复核'
};
export const VERIFICATION_TONES = {
  pending: 'warning', confirmed: 'success',
  excluded: 'neutral', manual_review: 'info'
};
export const verificationOptions = VERIFICATION_CODES.map(value => ({
  value, label: VERIFICATION_LABELS[value]
}));
export const verificationOf = vuln => {
  const value = String(vuln?.verification_status || '').toLowerCase();
  return VERIFICATION_CODES.includes(value) ? value : 'pending';
};

/* 证据等级：L1 线索、L2 请求/响应证据、L3 可复现 PoC、L4 独立复现确认。 */
export const EVIDENCE_LEVEL_CODES = ['L1', 'L2', 'L3', 'L4'];
export const EVIDENCE_LEVEL_LABELS = {
  L1: 'L1 线索', L2: 'L2 请求/响应证据',
  L3: 'L3 可复现 PoC', L4: 'L4 独立复现确认'
};
export const evidenceLevelOptions = EVIDENCE_LEVEL_CODES.map(value => ({
  value, label: EVIDENCE_LEVEL_LABELS[value]
}));
export const evidenceLevelOf = vuln => {
  const value = String(vuln?.evidence_level || '').toUpperCase();
  return EVIDENCE_LEVEL_CODES.includes(value) ? value : 'L1';
};
/** 严重/高危且未达 L3：证据不足（列表与详情明确标注）。 */
export const evidenceInsufficient = vuln =>
  ['critical', 'high'].includes(String(vuln?.severity || '').toLowerCase())
  && !['L3', 'L4'].includes(evidenceLevelOf(vuln));

/** Copy for agent：把漏洞整理成可直接交给修复 Agent 的任务文本。 */
export function buildFixTaskText(vuln) {
  const v = vuln || {};
  const section = (title, value) => {
    const text = String(value || '').trim();
    return `## ${title}\n${text || '（未填写）'}\n`;
  };
  const lines = [
    `# 修复任务：${v.title || v.id || '未命名漏洞'}`,
    '',
    `- 严重度：${SEVERITY_LABELS[String(v.severity || '').toLowerCase()] || v.severity || '未知'}`,
    `- 验证状态：${VERIFICATION_LABELS[verificationOf(v)]}`,
    `- 证据等级：${EVIDENCE_LEVEL_LABELS[evidenceLevelOf(v)]}`
      + (evidenceInsufficient(v) ? '（证据不足：严重/高危未达 L3，修复前请先补齐可复现证据）' : ''),
    v.target ? `- 目标：${v.target}` : null,
    v.type ? `- 类型：${v.type}` : null,
    v.id ? `- 漏洞 ID：${v.id}` : null,
    v.verified_by ? `- 验证人：${v.verified_by}${v.verified_at ? `（${v.verified_at}）` : ''}` : null,
    ''
  ].filter(line => line !== null);
  lines.push(section('描述', v.description));
  lines.push(section('前置条件', v.preconditions));
  lines.push(section('复现步骤', v.reproduction_steps));
  lines.push(section('证据概述', v.evidence));
  lines.push(section('PoC 脚本', v.poc_script));
  lines.push(section('请求证据', v.request_evidence));
  lines.push(section('响应证据', v.response_evidence));
  lines.push(section('影响', v.impact));
  lines.push(section('修复建议', v.recommendation));
  lines.push(section('复测方式', v.retest_notes));
  if (String(v.verification_note || '').trim()) {
    lines.push(section('验证说明', v.verification_note));
  }
  lines.push('请定位根因并修复，修复后按复测方式验证，给出请求/响应证据与明确结论。');
  return lines.join('\n');
}

