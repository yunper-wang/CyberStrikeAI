/**
 * 页面组 2（projects/assets/vulnerabilities/tasks/workflows）mock 样例。
 * 用法：import { installGroup2Mock } from './mock-group2.mjs';
 *       await installGroup2Mock(page);            // 或传 overrides 覆盖
 * 键为 'METHOD /path'（相对 /api），形状与各页面消费字段一致；
 * 动态 ID 仅样例 p1/a1/v1/q1/wf1/run1，其余走 mock.mjs 通用空形状。
 */
import { installMock } from './mock.mjs';

const now = new Date().toISOString();
const graph = {
  nodes: [
    { id: 'start', type: 'start', label: '开始', position: { x: 80, y: 140 }, config: {} },
    { id: 'scan', type: 'tool', label: '端口扫描', position: { x: 300, y: 140 }, config: { tool: 'nmap' } },
    { id: 'approve', type: 'hitl', label: '人工审批', position: { x: 520, y: 140 }, config: {} },
    { id: 'out', type: 'output', label: '输出', position: { x: 740, y: 140 }, config: { output_key: 'result' } }
  ],
  edges: [
    { id: 'e1', source: 'start', target: 'scan', label: '' },
    { id: 'e2', source: 'scan', target: 'approve', label: '发现高危' },
    { id: 'e3', source: 'approve', target: 'out', label: '' }
  ],
  config: {}
};
const workflow = {
  id: 'wf1', name: '示例巡检工作流', description: '扫描后审批再输出',
  version: 2, enabled: true, graph_json: JSON.stringify(graph),
  validation_error: '', created_at: now, updated_at: now
};
const queue = {
  id: 'q1', title: '示例批量巡检', status: 'paused', role: '渗透测试',
  projectId: 'p1', agentMode: 'single', hitlPolicy: '', concurrency: 2,
  scheduleMode: 'cron', cronExpr: '0 2 * * *', scheduleEnabled: true,
  nextRunAt: now, createdAt: now,
  authorizedTargets: ['*.example.com'], authorizer: '示例授权人',
  authorizationConfirmed: true, authorizationConfirmedBy: 'admin',
  authorizationConfirmedAt: now, scopeHash: 'abc123scopehash',
  currentScopeHash: 'abc123scopehash',
  acceptanceItems: [
    { id: 'a1', text: '登录页检查完成', achieved: true, evidenceNote: '子任务结果', achievedBy: 'admin', achievedAt: now },
    { id: 'a2', text: '巡检报告已交付', achieved: false, evidenceNote: '' }
  ],
  timeBudgetMinutes: 120, costBudgetCents: 20000, costCurrency: 'CNY',
  costTracking: 'not_connected', costSpentCents: null,
  tasks: [
    { id: 't1', message: '检查 https://a.example.com 登录页', status: 'completed', conversationId: 'c1', result: '未发现问题' },
    { id: 't2', message: '检查 https://b.example.com 登录页', status: 'failed', error: '连接超时' },
    { id: 't3', message: '检查 https://c.example.com 登录页', status: 'pending' }
  ]
};

// 增强第三批：22 阶段覆盖样例（测过 3 / 不适用 1 / 未测 18，与后端形状一致）
const COVERAGE_STAGES = [
  ['recon', '目标与资产侦察', 'tested', 2, 0, 0],
  ['subdomain', '域名与子域发现', 'tested', 1, 0, 0],
  ['port_service', '端口与服务扫描', 'untested', 0, 0, 0],
  ['fingerprint', 'Web 指纹与技术栈', 'untested', 0, 0, 0],
  ['content_discovery', '目录与接口发现', 'untested', 0, 0, 0],
  ['auth_session', '认证与会话', 'untested', 0, 0, 0],
  ['access_control', '授权与越权', 'untested', 0, 0, 0],
  ['injection', '注入类漏洞', 'untested', 0, 0, 0],
  ['xss_client', 'XSS 与客户端安全', 'tested', 1, 1, 1],
  ['ssrf', 'SSRF 与请求伪造', 'untested', 0, 0, 0],
  ['file_upload', '文件上传与下载', 'not_applicable', 0, 0, 0],
  ['path_traversal', '路径穿越与文件读取', 'untested', 0, 0, 0],
  ['rce', '命令与代码执行', 'untested', 0, 0, 0],
  ['deserialization_ssti', '反序列化/模板/XXE', 'untested', 0, 0, 0],
  ['api_security', 'API 与接口安全', 'untested', 0, 0, 0],
  ['business_logic', '业务逻辑', 'untested', 0, 0, 0],
  ['info_disclosure', '敏感信息泄露', 'untested', 0, 0, 0],
  ['credential', '凭据与密钥', 'untested', 0, 0, 0],
  ['config_hardening', '配置与加固', 'untested', 0, 0, 0],
  ['supply_chain', '供应链与组件漏洞', 'untested', 0, 0, 0],
  ['privilege_lateral', '提权、横向与持久化', 'untested', 0, 0, 0],
  ['report_retest', '报告与复测', 'untested', 0, 0, 0]
].map(([key, name, status, tools, vulns, evidence]) => ({
  key, name, status, description: `${name}检查`,
  tool_execution_count: tools, vulnerability_count: vulns,
  bound_evidence_count: evidence,
  not_applicable_reason: status === 'not_applicable' ? '示例目标无文件上传功能' : '',
  marked_by: status === 'not_applicable' ? 'admin' : '',
  marked_at: status === 'not_applicable' ? now : ''
}));
export const coverageSample = () => ({
  scope: 'global', scope_key: 'global', project_id: '', conversation_id: '',
  total_stages: 22, tested: 3, untested: 18, not_applicable: 1,
  criterion: '测过 = 该阶段在当前范围内有工具执行、漏洞或已绑定证据记录命中阶段关键词；无记录即未测，不以计划或口头说明冒充覆盖；不适用须人工标记并说明，已有证据的阶段不能标记不适用。',
  stages: COVERAGE_STAGES.map(stage => ({ ...stage }))
});

export const GROUP2_ROUTES = {
  /* projects */
  'GET /projects': {
    projects: [{
      id: 'p1', name: '示例项目', description: '示例描述', status: 'active',
      pinned: true, lessons_mode: 'shadow', created_at: now, updated_at: now
    }],
    total: 1
  },
  'GET /projects/dashboard-summary': {
    active_projects: 1, total_facts: 3,
    recent_facts: [{ id: 'f1', fact_key: 'target:web', summary: '主站', created_at: now }]
  },
  'GET /projects/p1': {
    id: 'p1', name: '示例项目', description: '示例描述', status: 'active',
    pinned: true, lessons_mode: 'shadow',
    scope_json: JSON.stringify({
      constraints: [{ kind: 'allow', text: '*.example.com', origin: 'manual' }],
      noise_profile: 'balanced', strict_targets: false
    }),
    created_at: now, updated_at: now
  },
  'GET /projects/p1/stats': {
    fact_count: 3, vuln_count: 1, conversation_count: 1, sparse_fact_count: 0
  },
  'GET /projects/p1/facts': {
    facts: [{
      id: 'f1', fact_key: 'target:web', category: 'target', summary: '主站入口',
      body: 'https://example.com', confidence: 'confirmed', pinned: true,
      link_count: 1, created_at: now, updated_at: now
    }],
    total: 1
  },
  'GET /projects/p1/facts/f1': {
    fact: {
      id: 'f1', fact_key: 'target:web', category: 'target', summary: '主站入口',
      body: 'https://example.com', confidence: 'confirmed', pinned: true,
      links: [{ fact_key: 'auth:login', edge_type: 'related' }]
    }
  },
  'GET /projects/p1/fact-graph': {
    nodes: [
      { id: 'f1', fact_key: 'target:web', label: '主站', category: 'target', confidence: 'confirmed' },
      { id: 'f2', fact_key: 'auth:login', label: '登录页', category: 'auth', confidence: 'tentative' }
    ],
    edges: [{ id: 'fe1', source: 'f1', target: 'f2', edge_type: 'related', confidence: 'tentative' }]
  },
  'GET /projects/p1/fact-edges': {
    edges: [{ id: 'fe1', source: 'f1', target: 'f2', edge_type: 'related', confidence: 'tentative' }],
    total: 1
  },
  'GET /projects/p1/conversations': {
    conversations: [{ id: 'c1', title: '示例对话', created_at: now, updated_at: now }],
    total: 1
  },
  'GET /projects/p1/credentials': {
    credentials: [{
      id: 'cred1', label: '测试账号', auth_kind: 'password', username: 'tester',
      target_scope: 'example.com', status: 'active', created_at: now
    }],
    total: 1
  },

  /* assets */
  'GET /assets': {
    assets: [{
      id: 'a1', host: 'example.com', domain: 'example.com', ip: '203.0.113.10',
      port: 443, protocol: 'https', title: '示例站', status: 'active',
      source: 'manual', risk_level: 'high', environment: 'production',
      criticality: 'high', project_id: 'p1', tags: ['web'],
      first_seen_at: now, last_seen_at: now, vulnerability_count: 1
    }],
    total: 1, page: 1, page_size: 20
  },
  'GET /assets/stats': {
    total: 1, ips: 1, domains: 1, ports: 1, recent: 1,
    protocols: [{ name: 'https', count: 1 }],
    coverage: { scanned: 1, scanned_30d: 1, never_scanned: 0, stale: 0, rate: 1 },
    observation: { observed: 1, total: 1, rate: 1 }
  },
  'GET /assets/selection': { asset_ids: ['a1'], total: 1 },
  'GET /assets/collections': { collections: [{ id: 'col1', name: '示例集合' }] },
  'GET /assets/a1': {
    id: 'a1', host: 'example.com', domain: 'example.com', ip: '203.0.113.10',
    port: 443, protocol: 'https', title: '示例站', status: 'active',
    source: 'manual', risk_level: 'high', project_id: 'p1', tags: ['web']
  },
  'GET /assets/a1/facts': {
    facts: [{ id: 'f1', fact_key: 'target:web', summary: '主站入口', confidence: 'confirmed' }],
    total: 1
  },
  'POST /assets/import': { created: 1, updated: 0, skipped: 0, project_conflicts: 0 },
  'POST /fofa/search': {
    results: [{
      host: 'example.com', ip: '203.0.113.10', port: 443, domain: 'example.com',
      title: '示例站', protocol: 'https', server: 'nginx', country: 'CN', city: 'Beijing'
    }],
    total: 1,
    fields: ['host', 'ip', 'port', 'domain', 'title', 'protocol', 'server', 'country', 'city']
  },
  'POST /fofa/parse': { query: 'domain="example.com"' },

  /* ASM */
  'GET /asm/resources': {
    resources: [{
      id: 'r1', name: '示例灯塔', provider: 'arl', base_url: 'https://arl.example.com',
      auth_type: 'password', username: 'admin', verify_tls: true, enabled: true,
      agent_continuation: { behavior: 'notify_only', delivery_mode: 'after_turn' }
    }],
    providers: ['arl', 'xingrin', 'scopesentry']
  },
  'GET /asm/resources/r1/task-options': {
    kind: 'policies', items: [{ id: 'pol1', name: '默认策略' }]
  },
  'GET /asm/tasks': {
    tasks: [{
      id: 'asmtask_1', name: '示例扫描', provider: 'arl', resource_id: 'r1',
      project_id: 'p1', status: 'completed', target: 'example.com',
      created_at: now, updated_at: now
    }],
    total: 1, page: 1, page_size: 20
  },
  'GET /asm/tasks/asmtask_1': {
    id: 'asmtask_1', name: '示例扫描', provider: 'arl', status: 'completed',
    target: 'example.com', created_at: now, updated_at: now
  },
  'GET /asm/tasks/asmtask_1/results': {
    items: [{ key: 'site:example.com', asset_type: 'site', host: 'example.com', title: '示例站' }],
    total: 1, result_types: ['site'], sync: { types: ['site'] }
  },
  'GET /asm/tasks/asmtask_1/results/detail': {
    item: { key: 'site:example.com', host: 'example.com', title: '示例站' }
  },
  'GET /asm/agent-continuations': {
    items: [{
      id: 'ac1', status: 'pending', task_id: 'asmtask_1',
      project_id: 'p1', created_at: now
    }],
    total: 1, page: 1, page_size: 20
  },

  /* vulnerabilities */
  'GET /vulnerabilities': {
    vulnerabilities: [{
      id: 'v1', title: '示例漏洞', severity: 'high', status: 'open',
      type: 'xss', target: 'https://example.com/search', project_id: 'p1',
      verification_status: 'pending', evidence_level: 'L2',
      created_at: now, updated_at: now
    }],
    total: 1,
    navigation: [{
      key: 'host:example.com', label: 'example.com', count: 1, pending: 1, children: []
    }]
  },
  'GET /vulnerabilities/stats': {
    total: 1, distinct: 1,
    by_severity: { critical: 0, high: 1, medium: 0, low: 0, info: 0 },
    by_verification_status: {
      pending: 1, confirmed: 0, excluded: 0, manual_review: 0
    },
    by_evidence_level: { L1: 0, L2: 1, L3: 0, L4: 0 },
    pending_verification: 1, evidence_insufficient: 1
  },
  'GET /vulnerabilities/filter-options': {
    project_ids: ['p1'], conversation_tags: [], task_tags: [], assessment_ids: []
  },
  'GET /vulnerabilities/v1': {
    id: 'v1', title: '示例漏洞', severity: 'high', status: 'open', type: 'xss',
    target: 'https://example.com/search', description: '示例描述',
    project_id: 'p1', verification_status: 'pending', evidence_level: 'L2',
    reproduction_steps: '1. 打开搜索页\n2. 输入示例载荷',
    evidence: '示例证据概述', poc_script: 'curl -s "https://example.com/search?q=example"',
    request_evidence: 'GET /search?q=example HTTP/1.1\nHost: example.com',
    response_evidence: 'HTTP/1.1 200 OK\n\n示例响应',
    recommendation: '示例修复建议',
    created_at: now, updated_at: now
  },
  'POST /vulnerabilities/v1/verification': {
    id: 'v1', title: '示例漏洞', severity: 'high', status: 'open',
    verification_status: 'confirmed', evidence_level: 'L3',
    verified_by: 'admin', verified_at: now, verification_note: '示例验证说明'
  },
  'GET /vulnerabilities/v1/context': {
    vulnerability: {
      id: 'v1', title: '示例漏洞', severity: 'high', status: 'open', type: 'xss',
      target: 'https://example.com/search', description: '示例描述',
      impact: '示例影响', recommendation: '示例修复建议', project_id: 'p1',
      verification_status: 'pending', evidence_level: 'L2',
      reproduction_steps: '1. 打开搜索页\n2. 输入示例载荷',
      evidence: '示例证据概述',
      poc_script: 'curl -s "https://example.com/search?q=example"',
      request_evidence: 'GET /search?q=example HTTP/1.1\nHost: example.com',
      response_evidence: 'HTTP/1.1 200 OK\n\n示例响应',
      created_at: now, updated_at: now
    },
    history: [{ kind: 'created', created_at: now, actor: 'admin', status: 'open' }],
    members: [{ id: 'v1', title: '示例漏洞', status: 'open' }],
    assets: [{ id: 'a1', host: 'example.com', port: 443 }]
  },
  'GET /methodology/coverage': () => coverageSample(),
  'PUT /methodology/coverage/marks': () => coverageSample(),
  'GET /vulnerabilities/v1/lineage': {
    vulnerability: {
      id: 'v1', title: '示例漏洞', severity: 'high', status: 'open', type: 'xss',
      target: 'https://example.com/search', conversation_id: 'conv-1',
      project_id: 'p1', archived: false, verification_status: 'pending',
      evidence_level: 'L2', has_request_evidence: true,
      has_response_evidence: true, created_at: now
    },
    conversation: { id: 'conv-1', title: '示例会话', created_at: now },
    project: { id: 'p1', name: '示例项目' },
    assessment_source: null,
    bound_evidence: [{
      id: 'ev1', kind: 'http', source: 'http_request', method: 'GET',
      url: 'https://example.com/search?q=example', status: 200,
      duration_ms: 120, truncated: false, sha256: 'abc123', created_at: now,
      conversation_id: 'conv-1', project_id: 'p1', execution_id: 'exec1',
      role: 'proof', note: '示例证明证据'
    }],
    candidate_evidence: [{
      id: 'ev2', kind: 'http', source: 'http_request', method: 'GET',
      url: 'https://example.com/search?q=baseline', status: 200,
      created_at: now, conversation_id: 'conv-1', project_id: 'p1',
      execution_id: '', bindable: true, supporting_only: false
    }],
    tool_executions: [{
      id: 'exec1', tool_name: 'http_request', status: 'completed',
      start_time: now, end_time: now, conversation_id: 'conv-1',
      basis: 'evidence_execution'
    }],
    attack_chain_nodes: [{
      id: 'vuln:v1', conversation_id: 'conv-1', node_type: 'vulnerability',
      label: '示例漏洞', tool_execution_id: ''
    }],
    related_facts: [],
    assets: [{ id: 'a1', host: 'example.com', port: 443 }],
    evidence_binding: {
      bound_count: 1, has_inline_request_response: true,
      boundary: '流量留痕仅覆盖经平台 HTTP 工具/证据导入且已记录的请求响应（operation_evidence），以及漏洞上手工填写的请求/响应证据；浏览器、外部工具或未开启记录的流量不会自动留痕。未绑定即显示未绑定，不代表已全量留痕。'
    }
  },
  'GET /vulnerability-alerts/subscription': { enabled: false, min_severity: 'high' },

  /* tasks */
  'GET /batch-tasks': { queues: [queue], total: 1, page: 1 },
  'GET /batch-tasks/q1': { queue },
  'PUT /batch-tasks/q1/scope-discipline': { queue },
  'POST /batch-tasks/q1/complete': { queue, message: '队列已标记完成' },
  'GET /roles': { roles: [{ name: '渗透测试' }, { name: '代码审计' }] },
  'GET /agent-loop/tasks': {
    tasks: [{
      runId: 'run-live-1', title: '示例实时任务', message: '检查登录页',
      status: 'running', conversationId: 'c1', startedAt: now
    }]
  },

  /* workflows */
  'GET /workflows': { workflows: [workflow], total: 1 },
  'GET /workflows/wf1': { workflow },
  'POST /workflows/validate': { valid: true, errors: [] },
  'POST /workflows/dry-run': {
    result: {
      steps: [
        { nodeId: 'start', status: 'completed' },
        { nodeId: 'out', status: 'completed' }
      ]
    }
  },
  'POST /workflows/generate-draft': {
    result: {
      graph, meta: { name: 'AI 草稿示例', description: '示例', enabled: true },
      stats: { nodes: graph.nodes.length, edges: graph.edges.length },
      audit: { validation: [], savable: true }, fallback_reason: ''
    }
  },
  'GET /config/tools': {
    tools: [{ name: 'nmap' }, { name: 'httpx' }], total: 2, page: 1, page_size: 100
  },
  'GET /workflows/runs/pending': {
    runs: [{
      id: 'run1', workflow_id: 'wf1', workflow_version: 2,
      conversation_id: 'c1', project_id: 'p1', status: 'awaiting_hitl',
      pending_hitl_node_id: 'approve', started_at: now
    }]
  },
  'GET /workflows/runs/run1': {
    run: {
      id: 'run1', workflow_id: 'wf1', workflow_version: 2,
      conversation_id: 'c1', project_id: 'p1', status: 'awaiting_hitl',
      pending_hitl_node_id: 'approve', started_at: now, finished_at: null, error: ''
    },
    nodeRuns: [
      { id: 'nr1', node_id: 'start', status: 'completed', started_at: now },
      { id: 'nr2', node_id: 'scan', status: 'completed', started_at: now },
      { id: 'nr3', node_id: 'approve', status: 'awaiting_hitl', started_at: now }
    ]
  },
  'GET /workflows/runs/run1/replay': {
    steps: [
      {
        step: 1, nodeId: 'start', nodeRunId: 'nr1', status: 'completed',
        startedAt: now, input: { message: 'ping' }, output: { ok: true }
      },
      {
        step: 2, nodeId: 'scan', nodeRunId: 'nr2', status: 'completed',
        startedAt: now, input: { target: 'example.com' }, output: { ports: [443] }
      }
    ]
  }
};

export async function installGroup2Mock(page, overrides = {}, options = {}) {
  return installMock(page, { ...GROUP2_ROUTES, ...overrides }, options);
}
