/**
 * 方法论覆盖与血缘纯函数（增强第三批，无 React 依赖，可单元测试）。
 * 判定口径与后端 methodology.rs 一致：有工具执行/漏洞/已绑定证据记录
 * 才算测过；无记录即未测；不适用须人工标记并说明。
 */

export const STAGE_STATUS_META = {
  tested: { label: '测过', tone: 'success' },
  untested: { label: '未测', tone: 'warning' },
  not_applicable: { label: '不适用', tone: 'neutral' }
};

export function stageStatusMeta(status) {
  return STAGE_STATUS_META[status] || STAGE_STATUS_META.untested;
}

/** 覆盖汇总：以 stages 数组实际状态计数，不信任外部汇总字段。 */
export function summarizeCoverage(payload) {
  const stages = Array.isArray(payload?.stages) ? payload.stages : [];
  const summary = { total: stages.length, tested: 0, untested: 0, notApplicable: 0 };
  for (const stage of stages) {
    if (stage?.status === 'tested') summary.tested += 1;
    else if (stage?.status === 'not_applicable') summary.notApplicable += 1;
    else summary.untested += 1;
  }
  const applicable = summary.total - summary.notApplicable;
  summary.applicable = applicable;
  summary.percent = applicable > 0 ? Math.round((summary.tested / applicable) * 100) : null;
  return summary;
}

/** 阶段证据计数文案：三类计数全为 0 时明示无记录。 */
export function stageCountsText(stage) {
  const tools = Number(stage?.tool_execution_count) || 0;
  const vulns = Number(stage?.vulnerability_count) || 0;
  const evidence = Number(stage?.bound_evidence_count) || 0;
  if (!tools && !vulns && !evidence) return '无工具执行/漏洞/证据记录';
  const parts = [];
  if (tools) parts.push(`工具执行 ${tools}`);
  if (vulns) parts.push(`漏洞 ${vulns}`);
  if (evidence) parts.push(`绑定证据 ${evidence}`);
  return parts.join(' · ');
}

export const EVIDENCE_ROLE_LABELS = {
  baseline: '基线', proof: '证明', verification: '复测', supporting: '辅助'
};

export function evidenceRoleLabel(role) {
  return EVIDENCE_ROLE_LABELS[role] || role || '—';
}

export const EXECUTION_BASIS_LABELS = {
  evidence_execution: '证据直连执行',
  same_conversation: '同会话执行'
};

export function executionBasisLabel(basis) {
  return EXECUTION_BASIS_LABELS[basis] || '关联执行';
}

/**
 * 血缘完整性自述：哪些类别有真实记录、哪些无记录。
 * 用于详情页明示缺口，不把无记录包装成已留痕。
 */
export function lineageGaps(lineage) {
  if (!lineage) return [];
  const gaps = [];
  if (!lineage.conversation) gaps.push('来源会话无记录');
  if (!lineage.project) gaps.push('所属项目无记录');
  if (!lineage.assessment_source) gaps.push('深度测评来源无记录');
  if (!Array.isArray(lineage.bound_evidence) || !lineage.bound_evidence.length) {
    gaps.push('未绑定流量/工具执行证据');
  }
  if (!Array.isArray(lineage.tool_executions) || !lineage.tool_executions.length) {
    gaps.push('工具执行无记录');
  }
  if (!Array.isArray(lineage.attack_chain_nodes) || !lineage.attack_chain_nodes.length) {
    gaps.push('攻击链节点无记录');
  }
  return gaps;
}
