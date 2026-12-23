/** 业务逻辑挖洞纯函数（无 React 依赖，可单元测试）。 */

export const NODE_KINDS = [
  { value: 'endpoint', label: '接口' },
  { value: 'role', label: '角色' },
  { value: 'state', label: '状态' },
  { value: 'step', label: '步骤' }
];
export const nodeKindLabel = value =>
  NODE_KINDS.find(k => k.value === value)?.label || '未知类型';

export const EDGE_RELATIONS = [
  { value: 'depends', label: '依赖' },
  { value: 'allows', label: '允许访问' },
  { value: 'transitions', label: '流转到' },
  { value: 'precedes', label: '先于' }
];
export const relationLabel = value =>
  EDGE_RELATIONS.find(r => r.value === value)?.label || '关联';

export const CONCLUSIONS = [
  { value: 'pending', label: '待验证', tone: 'warning' },
  { value: 'confirmed', label: '已确认问题', tone: 'danger' },
  { value: 'excluded', label: '已排除', tone: 'success' },
  { value: 'inconclusive', label: '无法判定', tone: 'neutral' }
];
export const conclusionMeta = value =>
  CONCLUSIONS.find(c => c.value === value) || CONCLUSIONS[0];

export const CASE_STATUSES = [
  { value: 'draft', label: '草稿' },
  { value: 'ready', label: '待执行' },
  { value: 'converted_task', label: '已转任务' },
  { value: 'converted_deep', label: '已转深度测评' },
  { value: 'done', label: '已完成' }
];
export const caseStatusLabel = value =>
  CASE_STATUSES.find(s => s.value === value)?.label || '草稿';

export const CHECK_STATUSES = [
  { value: 'untested', label: '未测', tone: 'neutral' },
  { value: 'tested', label: '已测', tone: 'success' },
  { value: 'issue_found', label: '发现问题', tone: 'danger' },
  { value: 'not_applicable', label: '不适用', tone: 'warning' }
];
export const checkMeta = value =>
  CHECK_STATUSES.find(s => s.value === value) || CHECK_STATUSES[0];

export const SOURCE_LABELS = {
  manual: '人工', asset: '资产端点', fact: '项目事实', tool: '工具记录'
};

/** 节点按类型分组（接口依赖/角色权限/状态流转三视图的数据基础）。 */
export function groupNodes(flow) {
  const groups = { endpoint: [], role: [], state: [], step: [] };
  for (const node of flow?.nodes || []) {
    if (groups[node.kind]) groups[node.kind].push(node);
  }
  return groups;
}

/** 边的可读描述：源 —关系→ 目标（条件）。 */
export function describeEdge(edge, flow) {
  const byId = new Map((flow?.nodes || []).map(n => [n.id, n]));
  const source = byId.get(edge.source_node_id)?.name || '未知节点';
  const target = byId.get(edge.target_node_id)?.name || '未知节点';
  const condition = edge.condition_text ? `（条件：${edge.condition_text}）` : '';
  return `${source} —${relationLabel(edge.relation)}→ ${target}${condition}`;
}

/** 覆盖统计兜底计算（后端未返回 coverage 时按清单条目如实计数）。 */
export function coverageFromChecklist(checklist) {
  let total = 0; let covered = 0; let notApplicable = 0; let issueFound = 0;
  for (const scenario of checklist || []) {
    for (const item of scenario.items || []) {
      total += 1;
      if (item.status === 'tested') covered += 1;
      else if (item.status === 'issue_found') { covered += 1; issueFound += 1; }
      else if (item.status === 'not_applicable') notApplicable += 1;
    }
  }
  const applicable = total - notApplicable;
  return {
    total_items: total,
    applicable_items: applicable,
    covered_items: covered,
    untested_items: applicable - covered,
    not_applicable_items: notApplicable,
    issue_found_items: issueFound,
    coverage_percent: applicable > 0 ? Math.round(covered * 100 / applicable) : 100
  };
}

/** 用例转深度测评意图文本（假设驱动：假设/预期/回填要求齐全）。 */
export function caseToIntent(testCase) {
  const title = `业务逻辑验证：${testCase?.title || '未命名用例'}`.slice(0, 600);
  const instruction = [
    `场景：${testCase?.scenario_name || testCase?.scenario || '自定义'}`,
    testCase?.target_ref ? `目标：${testCase.target_ref}` : '',
    testCase?.role_context ? `角色上下文：${testCase.role_context}` : '',
    `假设：${testCase?.hypothesis || ''}`,
    `预期（安全行为）：${testCase?.expected || ''}`,
    '要求：仅在已授权范围内验证；记录实际请求/响应与实际结果；'
      + '完成后回填业务逻辑用例的实际结果与结论（确认/排除/无法判定），'
      + '无实际证据不得下确认结论。'
  ].filter(Boolean).join('\n').slice(0, 16000);
  return { intent_title: title, intent_instruction: instruction };
}

/** 结论校验：非待验证必须有实际结果（与后端同口径）。 */
export function validateConclusion(conclusion, actual) {
  if (conclusion && conclusion !== 'pending' && !String(actual || '').trim()) {
    return '给出结论前必须填写实际结果';
  }
  return '';
}
