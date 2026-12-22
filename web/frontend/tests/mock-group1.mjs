/**
 * 页面组1（dashboard / chat / deep-assessments / security）mock 样例。
 *
 * 用法（在 installMock 之后注册，靠 Playwright 后注册优先 + fallback 叠加）：
 *   import { installMock } from './mock.mjs';
 *   import { registerGroup1Mock } from './mock-group1.mjs';
 *   await installMock(page);
 *   await registerGroup1Mock(page);
 * 或直接把 GROUP1_ROUTES 传给 installMock(page, GROUP1_ROUTES)，
 * 但动态路径（/conversations/{id} 等）与 SSE/ETag 需 registerGroup1Mock。
 * 形状按契约盘点 fixtures 与前端消费字段构造，不连真实后端。
 */

const now = new Date().toISOString();
const list = (items, key = 'items') => ({
  [key]: items, total: items.length, page: 1, page_size: 20
});

export const GROUP1_STREAM_EVENTS = [
  { type: 'conversation', data: { conversationId: 'conv-1' } },
  { type: 'response_start', data: {} },
  { type: 'thinking_stream_delta', data: { streamId: 't1', delta: '先确认目标范围…' } },
  { type: 'tool_call', data: { toolCallId: 'call-1', toolName: 'http_request', argumentsObj: { url: 'https://example.com' } } },
  { type: 'tool_result', data: { toolCallId: 'call-1', toolName: 'http_request', result: '200 OK', success: true } },
  { type: 'response_delta', data: { accumulated: '已完成初步探测，' } },
  { type: 'response_delta', data: { delta: '未发现高危问题。' } },
  { type: 'response', data: { conversationId: 'conv-1', messageId: 'msg-2', content: '已完成初步探测，未发现高危问题。' } },
  { type: 'done', data: { messageId: 'msg-2' } }
];

const conversation = {
  id: 'conv-1', title: '示例会话：资产探测', projectId: 'p1', pinned: true,
  createdAt: now, updatedAt: now,
  messages: [
    { id: 'msg-1', role: 'user', content: '探测 example.com 的开放服务', createdAt: now },
    {
      id: 'msg-2', role: 'assistant', content: '已完成初步探测，未发现高危问题。',
      createdAt: now,
      processDetails: [
        { eventType: 'tool_call', id: 'pd-1', data: { toolCallId: 'call-1', toolName: 'http_request', argumentsObj: { url: 'https://example.com' } } },
        { eventType: 'tool_result', id: 'pd-2', data: { toolCallId: 'call-1', toolName: 'http_request', result: '200 OK', success: true } }
      ]
    }
  ]
};

const assessmentTask = {
  id: 'da-1', name: '示例深度测评', objective: '探索 example.com 的攻击面',
  scope: 'example.com', criteria: '确认高危漏洞\n给出修复建议',
  project_id: 'p1', role: '', model: '', language: 'zh-CN', concurrency: 2,
  capability_policy: 'shadow', noise_profile: '', proxy_mode: 'inherit',
  status: 'running', revision: 3, tokens_used: 12345, review_count: 1,
  authorization: {
    authorized_targets: ['example.com'], authorizer: '示例授权人',
    confirmed: true, confirmed_by: 'admin', confirmed_at: now,
    scope_hash: 'abc123scopehash', current_scope_hash: 'abc123scopehash',
    valid: true
  },
  acceptance_items: [
    { id: 'a1', text: '确认高危漏洞', achieved: false, evidenceNote: '' },
    { id: 'a2', text: '给出修复建议', achieved: false, evidenceNote: '' }
  ],
  time_budget_minutes: 240, cost_budget_cents: 50000, cost_currency: 'CNY',
  cost_tracking: 'not_connected', cost_spent_cents: null,
  created_at: now, updated_at: now, steps: []
};

/** 静态端点样例（键 'METHOD /path'，与 mock.mjs DEFAULT_ROUTES 同形状）。 */
export const GROUP1_ROUTES = {
  // dashboard 聚合
  'GET /agent-loop/tasks': {
    tasks: [{ id: 'task-1', conversationId: 'conv-1', title: '资产探测', status: 'running' }]
  },
  'GET /vulnerabilities/stats': {
    total: 12,
    by_severity: { critical: 1, high: 3, medium: 5, low: 2, info: 1 },
    by_status: { open: 7, confirmed: 2, fixed: 3 }
  },
  'GET /vulnerabilities': list([{
    id: 'v1', title: '示例漏洞：未授权访问', severity: 'high', status: 'open',
    host: 'example.com', created_at: now
  }], 'vulnerabilities'),
  'GET /batch-tasks': { queues: [], total: 1, page: 1 },
  'GET /monitor/stats': {
    summary: { totalCalls: 120, successCalls: 110, failedCalls: 10, toolCount: 18 },
    topTools: [
      { name: 'http_request', count: 48 },
      { name: 'port_scan', count: 30 }
    ]
  },
  'GET /usage/tokens': { summary: { totalTokens: 987654, modelCalls: 321 } },
  'GET /hitl/pending': list([{
    id: 'hitl-1', interruptId: 'hitl-1', toolName: 'shell_exec',
    conversationId: 'conv-1', createdAt: now,
    payload: { toolName: 'shell_exec', argumentsObj: { command: 'id' } }
  }]),
  'GET /projects/dashboard-summary': {
    totals: { active_projects: 2, total_facts: 42 },
    projects: [{ id: 'p1', name: '示例项目', status: 'active', updated_at: now }],
    recent_facts: [{
      id: 'f1', title: 'example.com 开放 443', project_id: 'p1',
      project_name: '示例项目', status: 'confirmed'
    }]
  },
  'GET /knowledge/stats': { total_items: 88, total: 88, indexed: 80 },
  'GET /skills/stats': { total_skills: 9, total_calls: 50, total_success: 47, stats: [] },
  'GET /roles': { roles: [{ name: '渗透测试' }, { name: '代码审计' }] },
  'GET /multi-agent/markdown-agents': { agents: [{ id: 'a1', name: '侦察智能体' }] },
  'GET /external-mcp/stats': { total: 3, enabled: 3, connected: 2, disabled: 0 },
  'GET /webshell/connections': list([{ id: 'w1', name: '示例连接' }], 'connections'),
  'GET /c2/listeners': { listeners: [{ id: 'l1', name: '示例监听器' }] },
  'GET /c2/sessions': list([{ id: 's1', status: 'online' }], 'sessions'),
  'GET /config/tools': list([{ name: 'http_request' }], 'tools'),
  // chat
  'GET /conversations': list([conversation]),
  'POST /conversations': { id: 'conv-2', title: '未命名对话' },
  'GET /projects': list([{ id: 'p1', name: '示例项目', status: 'active' }], 'projects'),
  'GET /config': {
    ai: {
      default_channel: 'main',
      channels: { main: { name: '主通道', model: 'example-model' } }
    },
    openai: {}
  },
  'POST /agent-loop/cancel': {},
  'POST /chat-uploads': { absolutePath: '/tmp/uploads/example.txt' },
  'GET /hitl/default-config': {
    mode: 'approval', reviewer: 'human', timeoutSeconds: 300,
    defaultReviewer: 'human', auditBackend: 'example', auditModel: 'audit-model'
  },
  'PUT /hitl/config': {},
  'POST /hitl/decision': {},
  'POST /hitl/dismiss': {},
  // deep-assessments
  'GET /deep-assessments': { tasks: [assessmentTask], has_more: false },
  'POST /deep-assessments': { task: assessmentTask },
  'GET /deep-assessments/options': {
    models: [{ id: 'main', name: '主通道' }],
    roles: [{ name: '渗透测试' }],
    projects: [{ id: 'p1', name: '示例项目' }]
  },
  'GET /assets': list([{
    id: 'asset-1', target: 'example.com', type: 'domain', status: 'active'
  }], 'assets'),
  // security / hitl
  'GET /hitl/audit-strategy': {
    auditAgentPrompt: '审查工具调用是否超出授权范围。',
    auditAgentPromptReviewEdit: '可收窄参数后放行。',
    auditBackend: 'example', auditModel: 'audit-model', defaultReviewer: 'human'
  },
  'PUT /hitl/default-config': { defaultReviewer: 'human' },
  'PUT /hitl/default-reviewer': { defaultReviewer: 'human' },
  'PUT /hitl/audit-strategy': {},
  'GET /hitl/tool-whitelist': {
    toolWhitelist: ['web_search', 'read_file'],
    hitlGlobalToolWhitelist: ['web_search', 'read_file'],
    hitlGlobalWhitelistMerged: ['web_search', 'read_file'],
    defaultReviewer: 'human'
  },
  'PUT /hitl/tool-whitelist': { toolWhitelist: ['web_search', 'read_file'] },
  'POST /hitl/tool-whitelist': { toolWhitelist: ['web_search', 'read_file'] },
  'GET /hitl/logs': {
    items: [{
      id: 'log-1', toolName: 'shell_exec', decision: 'approve', reviewer: 'human',
      mode: 'approval', comment: '范围内操作', conversationId: 'conv-1',
      createdAt: now
    }],
    total: 1, retentionDays: 90
  },
  'DELETE /hitl/logs': {},
  'GET /rbac/me': { permission_scopes: { 'config:write': 'all' }, scope: 'all' },
  'POST /tool-guard/test': { blocked: true, message: '命中示例规则' }
};

/** 动态路径样例：[method, 正则, payload 或 (match, request) => payload]。 */
const DYNAMIC_ROUTES = [
  ['GET', /^\/conversations\/[^/]+$/, conversation],
  ['PUT', /^\/conversations\/[^/]+$/, {}],
  ['DELETE', /^\/conversations\/[^/]+$/, {}],
  ['PUT', /^\/conversations\/[^/]+\/pinned$/, {}],
  ['PUT', /^\/conversations\/[^/]+\/project$/, {}],
  ['POST', /^\/conversations\/[^/]+\/delete-turn$/, {}],
  ['GET', /^\/conversations\/[^/]+\/plan-tasks$/, {
    tasks: [{ id: 'pt-1', title: '确认资产范围', status: 'completed' }]
  }],
  ['GET', /^\/attack-chain\/[^/]+$/, {
    summary: '示例攻击链摘要',
    nodes: [{ id: 'n1', title: '入口服务', kind: 'service' }],
    edges: []
  }],
  ['POST', /^\/attack-chain\/[^/]+\/regenerate$/, {
    summary: '重新生成的攻击链', nodes: [], edges: []
  }],
  ['GET', /^\/process-details\/[^/]+$/, {
    processDetail: { id: 'pd-1', data: { toolName: 'http_request', result: '200 OK' } }
  }],
  ['GET', /^\/hitl\/config\/[^/]+$/, {
    mode: 'approval', reviewer: 'human', timeoutSeconds: 300,
    sensitiveTools: ['shell_exec'], defaultMode: 'approval', defaultReviewer: 'human'
  }],
  ['GET', /^\/hitl\/logs\/[^/]+$/, {
    id: 'log-1', toolName: 'shell_exec', decision: 'approve',
    reviewer: 'human', mode: 'approval', comment: '范围内操作', createdAt: now
  }],
  ['GET', /^\/deep-assessments\/[^/]+$/, {
    task: assessmentTask, intent_counts: { running: 1, completed: 2 }, step_total: 3
  }],
  ['DELETE', /^\/deep-assessments\/[^/]+$/, {}],
  ['GET', /^\/deep-assessments\/[^/]+\/intents$/, {
    intents: [{ id: 'step-1', title: '探索 Web 入口', status: 'running', updated_at: now }],
    total: 1, has_more: false
  }],
  ['GET', /^\/deep-assessments\/[^/]+\/steps\/[^/]+$/, {
    id: 'step-1', title: '探索 Web 入口', status: 'running'
  }],
  ['GET', /^\/deep-assessments\/[^/]+\/facts$/, {
    facts: [{ id: 'fact-1', title: '开放 443 端口', confidence: 'observed', updated_at: now }],
    total: 1, has_more: false
  }],
  ['GET', /^\/deep-assessments\/[^/]+\/assets$/, {
    assets: [{ id: 'asset-1', target: 'example.com', type: 'domain', status: 'active' }],
    endpoints: [{ id: 'ep-1', url: 'https://example.com/login', method: 'GET', status: 'observed' }],
    total: 1, has_more: false
  }],
  ['POST', /^\/deep-assessments\/[^/]+\/assets$/, {}],
  ['GET', /^\/deep-assessments\/[^/]+\/surface-items$/, {
    items: [{ id: 'si-1', title: '登录入口', target: 'https://example.com/login', status: 'observed', revision: 1 }]
  }],
  ['POST', /^\/deep-assessments\/[^/]+\/surface-items$/, {}],
  ['PUT', /^\/deep-assessments\/[^/]+\/surface-items\/[^/]+$/, {}],
  ['GET', /^\/deep-assessments\/[^/]+\/graph$/, {
    nodes: [{ id: 'fact-1', title: '开放 443 端口', kind: 'fact', state: 'observed' }],
    edges: [], total: 1, has_more: false
  }],
  ['GET', /^\/deep-assessments\/[^/]+\/graph\/node$/, {
    node: { id: 'fact-1', title: '开放 443 端口' }, relations: [], has_more: false
  }],
  ['GET', /^\/deep-assessments\/[^/]+\/vulnerabilities$/, {
    vulnerabilities: [{
      id: 'v1', title: '示例漏洞', severity: 'high', status: 'open', created_at: now
    }],
    total: 1, has_more: false
  }],
  ['GET', /^\/deep-assessments\/[^/]+\/vulnerabilities\/[^/]+$/, {
    id: 'v1', title: '示例漏洞', severity: 'high', description: '示例描述'
  }],
  ['POST', /^\/deep-assessments\/[^/]+\/vulnerabilities\/consolidate$/, {
    distinct_total: 1, summary: '已去重'
  }],
  ['GET', /^\/deep-assessments\/[^/]+\/acceptance$/, {
    rows: [{
      id: 'acc-1', number: 1, criterion: '确认高危漏洞', state: 'has_evidence',
      facts: [{ id: 'fact-1' }], receipts: [{ id: 'rc-1' }], revision: 1
    }]
  }],
  ['POST', /^\/deep-assessments\/[^/]+\/acceptance\/auto-link$/, { linked: 1, skipped: 0 }],
  ['GET', /^\/deep-assessments\/[^/]+\/acceptance\/sources$/, {
    sources: [{ id: 'fact-1', title: '开放 443 端口' }]
  }],
  ['PUT', /^\/deep-assessments\/[^/]+\/acceptance\/[^/]+$/, {}],
  ['GET', /^\/deep-assessments\/[^/]+\/receipts$/, {
    receipts: [{ id: 'rc-1', title: 'http_request 回执', tool_name: 'http_request', status: 'completed', created_at: now }],
    total: 1, has_more: false
  }],
  ['GET', /^\/deep-assessments\/[^/]+\/endpoint-evidence$/, { receipts: [] }],
  ['GET', /^\/deep-assessments\/[^/]+\/evidence-history$/, { receipts: [] }],
  ['GET', /^\/deep-assessments\/[^/]+\/evidence-path$/, {
    nodes: [{ id: 'fact-1', title: '开放 443 端口' }], receipts: [{ id: 'rc-1' }]
  }],
  ['GET', /^\/deep-assessments\/[^/]+\/ledger$/, { summary: '规划账本示例' }],
  ['GET', /^\/deep-assessments\/[^/]+\/coverage$/, { covered: 3, total: 5 }],
  ['GET', /^\/deep-assessments\/[^/]+\/events$/, {
    events: [{ id: 'ev-1', type: 'started', message: '开始测评', created_at: now }]
  }],
  ['POST', /^\/deep-assessments\/[^/]+\/question$/, { answer: '目前确认 1 个高危问题。' }],
  ['GET', /^\/deep-assessments\/[^/]+\/credentials$/, {
    credentials: [{
      id: 'cred-1', label: '测试账号', auth_kind: 'password',
      username: 'tester', target_scope: 'https://example.com', secret_hint: '***'
    }]
  }],
  ['POST', /^\/deep-assessments\/[^/]+\/credentials$/, {}],
  ['PUT', /^\/deep-assessments\/[^/]+\/credentials\/[^/]+$/, {}],
  ['DELETE', /^\/deep-assessments\/[^/]+\/credentials\/[^/]+$/, {}],
  ['POST', /^\/deep-assessments\/[^/]+\/control\/.+$/, { task: assessmentTask }]
];

const TOOL_GUARD_CONFIG = {
  enabled: true,
  rules: [{
    id: 'rule-1', name: '禁止访问云元数据地址', enabled: true,
    pattern: '(?i:169\\.254\\.169\\.254)', message: '该地址不在授权范围内'
  }]
};

/**
 * 注册页面组1 mock。须在 installMock(page) 之后调用：
 * 本 handler 后注册先执行，未命中的请求 fallback 到 installMock。
 */
export async function registerGroup1Mock(page, options = {}) {
  await page.route('**/api/**', async route => {
    const request = route.request();
    const url = new URL(request.url());
    const path = url.pathname.replace(/^\/api/, '');
    const method = request.method();
    const json = (payload, headers = {}) => route.fulfill({
      status: 200,
      contentType: 'application/json; charset=utf-8',
      headers,
      body: JSON.stringify(payload)
    });

    // SSE 流：chat 单/多智能体
    if (method === 'POST' && (path === '/agent/stream' || path === '/multi-agent/stream')) {
      const body = GROUP1_STREAM_EVENTS
        .map(event => `data: ${JSON.stringify(event)}\n\n`).join('')
        + 'data: [DONE]\n\n';
      return route.fulfill({
        status: 200,
        contentType: 'text/event-stream; charset=utf-8',
        body
      });
    }
    // 报告：markdown 文本
    if (method === 'GET' && /^\/deep-assessments\/[^/]+\/report$/.test(path)) {
      return route.fulfill({
        status: 200,
        contentType: 'text/markdown; charset=utf-8',
        headers: { 'Content-Disposition': 'attachment; filename="report.md"' },
        body: '# 示例测评报告\n\n已完成初步探索。\n'
      });
    }
    if (method === 'GET' && /\/vulnerabilities\/[^/]+\/export$/.test(path)) {
      return route.fulfill({
        status: 200, contentType: 'text/markdown; charset=utf-8',
        body: '# 示例漏洞\n'
      });
    }
    // tool-guard：ETag 乐观锁
    if (path === '/tool-guard' && (method === 'GET' || method === 'PUT')) {
      let payload = TOOL_GUARD_CONFIG;
      if (method === 'PUT') {
        try { payload = JSON.parse(request.postData() || '{}'); } catch { payload = TOOL_GUARD_CONFIG; }
      }
      return json(payload, { ETag: '"group1-etag-1"' });
    }

    // dynamicOnly：静态键已由 mock-all 合并进基础层，此处只处理动态/SSE/ETag，
    // 避免组1的静态样例遮蔽其他组同名端点的属主形状。
    if (!options.dynamicOnly) {
      const staticPayload = GROUP1_ROUTES[`${method} ${path}`];
      if (staticPayload !== undefined) return json(staticPayload);
    }
    for (const [routeMethod, pattern, payload] of DYNAMIC_ROUTES) {
      if (routeMethod === method && pattern.test(path)) return json(payload);
    }
    return route.fallback();
  });
}
