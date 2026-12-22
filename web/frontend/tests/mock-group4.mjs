/**
 * 页面组4（mcp / knowledge / skills / agents / roles-management /
 * platform-rbac / settings）Playwright mock。
 * 用法：import { installGroup4Mock } from './mock-group4.mjs';
 *       await installGroup4Mock(page);
 *       await installGroup4Mock(page, { 'GET /monitor/stats': {...} });
 * 静态键经基础 mock 注入，动态路径由模式路由处理（后注册优先），
 * 未命中回落 tests/mock.mjs。数据为内存态，CRUD 会反映到后续列表。不连真实后端。
 */
import { installMock } from './mock.mjs';

const minutesAgo = m => new Date(Date.now() - m * 60000).toISOString();
const clone = value => JSON.parse(JSON.stringify(value));

/* ---------------- 样例数据（成功率口径自洽） ---------------- */

const TOOLS = [
  { name: 'execute_command', description: '在目标环境执行命令', enabled: true, is_external: false },
  { name: 'http_request', description: '发送 HTTP 请求并记录证据', enabled: true, is_external: false },
  { name: 'web_fetch', description: '读取公开网页正文', enabled: true, is_external: false },
  { name: 'port_scan', description: '端口扫描', enabled: false, is_external: false },
  {
    name: 'search', description: '外部搜索工具', enabled: true, is_external: true,
    external_mcp: 'demo-search'
  }
];

function initialState() {
  return {
    servers: {
      'demo-search': {
        command: 'npx', args: ['-y', 'demo-search-mcp'], env: {},
        enabled: true, status: 'connected', tool_count: 3
      },
      'local-files': {
        command: 'python3', args: ['files_mcp.py'], enabled: false,
        status: 'disabled', tool_count: 5
      },
      'remote-api': {
        type: 'http', url: 'https://mcp.example.com/rpc', enabled: true,
        status: 'disconnected', tool_count: 0
      }
    },
    executions: [
      {
        id: 'exec-1', toolName: 'execute_command', status: 'completed',
        startTime: minutesAgo(12), endTime: minutesAgo(11), duration: 42000000000,
        conversationId: 'conv-1', arguments: { command: 'whoami' },
        result: 'www-data', error: ''
      },
      {
        id: 'exec-2', toolName: 'demo-search::search', status: 'failed',
        startTime: minutesAgo(30), endTime: minutesAgo(29), duration: 3000000000,
        conversationId: 'conv-1', arguments: { query: 'example' },
        result: '', error: 'upstream timeout'
      },
      {
        id: 'exec-3', toolName: 'http_request', status: 'blocked',
        startTime: minutesAgo(45), endTime: minutesAgo(45), duration: 100000000,
        conversationId: 'conv-2', arguments: { url: 'http://169.254.169.254/' },
        result: '', error: 'blocked by safety policy'
      },
      {
        id: 'exec-4', toolName: 'port_scan', status: 'running',
        startTime: minutesAgo(2), endTime: null, duration: 0,
        conversationId: 'conv-2', arguments: { host: 'example.com' },
        result: '', error: '', partialOutput: 'scanning 80...', partialOutputBytes: 14
      }
    ],
    evidence: [
      {
        id: 'ev-1', kind: 'http', capture_source: 'http_request',
        url: 'https://example.com/login', method: 'POST', status: 200,
        conversation_id: 'conv-1', created_at: minutesAgo(20),
        sha256: 'a'.repeat(64), truncated: false,
        request_headers: { 'Content-Type': 'application/json' },
        request_body: '{"user":"demo"}',
        response_headers: { 'Content-Type': 'text/html' },
        response_body: '<html>ok</html>'
      },
      {
        id: 'ev-2', kind: 'llm', capture_source: 'llm_diagnostic',
        conversation_id: 'conv-1', created_at: minutesAgo(18),
        sha256: 'b'.repeat(64), truncated: false,
        request_text: 'system: demo', response_text: 'assistant: demo'
      }
    ],
    knowledgeItems: [
      {
        id: 'k1', category: 'web', title: 'SQL 注入备忘',
        content: '# SQL 注入\n\n参数化查询优先。', indexed: true,
        created_at: minutesAgo(2880), updated_at: minutesAgo(1440)
      },
      {
        id: 'k2', category: 'cloud', title: '对象存储排查',
        content: '检查桶策略与 ACL。', indexed: false,
        created_at: minutesAgo(1440), updated_at: minutesAgo(720)
      }
    ],
    retrievalLogs: [
      {
        id: 'rl1', query: 'SQL 注入如何修复', riskType: 'sqli',
        retrievedItems: [{ id: 'k1', title: 'SQL 注入备忘', score: 0.91 }],
        conversationId: 'conv-1', messageId: 'msg-1', createdAt: minutesAgo(60)
      }
    ],
    skills: [
      {
        id: 'web-recon', name: 'web-recon', description: 'Web 侦察流程',
        version: '1.0.0', file_count: 2, file_size: 2048,
        mod_time: minutesAgo(1440), dir_name: 'web-recon',
        triggers: ['recon'], tags: ['web'], enabled: true
      },
      {
        id: 'report-writer', name: 'report-writer', description: '报告撰写',
        version: '0.3.0', file_count: 1, file_size: 1024,
        mod_time: minutesAgo(720), dir_name: 'report-writer',
        triggers: [], tags: ['report'], enabled: false
      }
    ],
    skillStats: [
      {
        skill_name: 'web-recon', total_calls: 40, success_calls: 36,
        failed_calls: 4, last_call_time: minutesAgo(15)
      },
      {
        skill_name: 'report-writer', total_calls: 10, success_calls: 9,
        failed_calls: 1, last_call_time: minutesAgo(90)
      }
    ],
    skillFiles: {
      'web-recon': [
        { path: 'SKILL.md', size: 1200 }, { path: 'notes.md', size: 848 }
      ],
      'report-writer': [{ path: 'SKILL.md', size: 1024 }]
    },
    agents: [
      {
        id: 'recon.md', filename: 'recon.md', name: '侦察智能体',
        description: '负责资产与服务侦察', kind: 'sub', bind_role: '默认',
        max_iterations: 12, tools: ['execute_command', 'http_request'],
        instruction: '先被动收集，再主动验证。'
      },
      {
        id: 'lead.md', filename: 'lead.md', name: '编排智能体',
        description: '拆解任务并汇总', kind: 'orchestrator', bind_role: '',
        max_iterations: 20, tools: [], instruction: '按阶段派发子智能体。'
      }
    ],
    missions: [
      {
        id: 'mission-1', objective: '验证示例站点登录面',
        criteria: '给出证据与结论', status: 'verified', verdict: 'met',
        created_at: minutesAgo(180), updated_at: minutesAgo(120)
      },
      {
        id: 'mission-2', objective: '复核高危漏洞',
        criteria: '复测通过', status: 'running', verdict: 'unknown',
        created_at: minutesAgo(30), updated_at: minutesAgo(5)
      }
    ],
    roles: [
      {
        name: '默认', description: '默认角色，工具不受限', user_prompt: '',
        icon: '🤖', tools: [], enabled: true
      },
      {
        name: '只读侦察', description: '仅侦察工具', user_prompt: '只做只读侦察。',
        icon: '🔎', tools: ['http_request', 'web_fetch'], enabled: true,
        workflow_id: 'wf-1', workflow_policy: 'auto'
      }
    ],
    rbacRoles: [
      {
        id: 'r-admin', name: '管理员', description: '全部权限', scope: 'all',
        is_system: true, permissions: ['dashboard:read', 'config:write', 'rbac:write']
      },
      {
        id: 'r-analyst', name: '分析员', description: '只读分析', scope: 'assigned',
        is_system: false,
        permissions: ['dashboard:read', 'vulnerability:read', 'knowledge:read']
      }
    ],
    rbacUsers: [
      {
        id: 'u1', username: 'admin', display_name: '示例用户', enabled: true,
        roles: ['r-admin']
      },
      {
        id: 'u2', username: 'analyst', display_name: '分析员甲', enabled: true,
        roles: ['r-analyst']
      },
      {
        id: 'u3', username: 'disabled-user', display_name: '停用账号', enabled: false,
        roles: []
      }
    ],
    assignments: [
      {
        id: 'as1', resourceType: 'project', resourceId: 'p1',
        resourceLabel: '示例项目', userId: 'u2', createdAt: minutesAgo(1440)
      }
    ],
    config: {
      ai: {
        default_channel: 'main',
        channels: {
          main: {
            name: '主通道', provider: 'openai_compatible',
            base_url: 'https://api.example.com/v1', api_key: '********',
            model: 'demo-model', context_window: 128000
          },
          backup: {
            name: '备用通道', provider: 'claude',
            base_url: 'https://api.anthropic.example.com', api_key: '********',
            model: 'demo-claude'
          }
        }
      },
      openai: {
        provider: 'openai_compatible', base_url: 'https://api.example.com/v1',
        api_key: '********', model: 'demo-model'
      },
      vision: {
        enabled: true, channel_id: 'main', provider: 'openai_compatible',
        base_url: '', api_key: '', model: 'demo-vision', detail: 'high',
        timeout_seconds: 60
      },
      knowledge: {
        enabled: true, base_path: 'knowledge_base',
        embedding: {
          provider: 'openai', model: 'text-embedding-3-small',
          base_url: '', api_key: ''
        },
        retrieval: { top_k: 5, similarity_threshold: 0.4 },
        indexing: { chunk_size: 800, chunk_overlap: 100, sub_indexes: [] }
      },
      tools: clone(TOOLS),
      multi_agent: { model_failover_channels: ['backup'], model_failover_max_retries: 2 },
      hitl: { audit_backend: 'openai', audit_model: { model: 'demo-audit' } },
      c2: { enabled: false },
      storage: { auto_clean: true, interval_minutes: 1440 },
      context_window_defaults: { note: 'mock' }
    },
    webSearch: {
      enabled: true, provider: 'duckduckgo', max_results: 5,
      timeout_seconds: 30, proxy_url: '', brave_key_set: true
    },
    operations: {
      fetch_enabled: true, http_enabled: true, record_http: true,
      record_llm: false, script_review: true, allow_private_http: false,
      retention_days: 30, max_body_bytes: 262144,
      sandbox: {
        enabled: false, image: 'cyberstrike/tools:latest', network: 'none',
        memory_mib: 2048, cpus: 2, pids: 256
      }
    },
    bindings: [
      {
        id: 'bind-1', platform: 'telegram', external_user_hint: '@demo',
        alerts_only: false
      }
    ],
    subscription: { enabled: true, min_severity: 'high' }
  };
}

let state = initialState();
let seq = 100;
const nextId = prefix => `${prefix}-${++seq}`;

/* ---------------- 静态键路由 ---------------- */

const usagePayload = {
  summary: {
    totalTokens: 123456, promptTokens: 90000, completionTokens: 33456,
    cachedTokens: 12000, cacheWriteTokens: 3000, reasoningTokens: 8000,
    modelCalls: 42
  },
  today: { totalTokens: 12000, modelCalls: 5 },
  byDay: [
    { date: '2026-12-21', totalTokens: 60000, promptTokens: 44000, completionTokens: 16000, modelCalls: 20 },
    { date: '2026-12-22', totalTokens: 63456, promptTokens: 46000, completionTokens: 17456, modelCalls: 22 }
  ],
  byModel: [
    { model: 'demo-model', totalTokens: 100000, promptTokens: 73000, completionTokens: 27000, modelCalls: 35 },
    { model: 'demo-vision', totalTokens: 23456, promptTokens: 17000, completionTokens: 6456, modelCalls: 7 }
  ],
  recent: [
    {
      id: 'usage-1', createdAt: minutesAgo(10), model: 'demo-model',
      source: 'chat', orchestration: 'single', promptTokens: 2000,
      completionTokens: 500, totalTokens: 2500, conversationId: 'conv-1'
    }
  ]
};

const auditLogs = [
  {
    id: 'audit-1', createdAt: minutesAgo(30), category: 'auth', action: 'login',
    result: 'success', message: '管理员登录成功', level: 'info',
    actor: 'admin', clientIp: '127.0.0.1', resourceType: 'user',
    resourceId: 'u1', resourceAvailable: true, sessionHint: 'sess…01',
    userAgent: 'Mozilla/5.0'
  },
  {
    id: 'audit-2', createdAt: minutesAgo(20), category: 'config', action: 'update',
    result: 'failure', message: '配置校验失败', level: 'warn',
    actor: 'admin', clientIp: '127.0.0.1', resourceType: 'config',
    resourceId: '', resourceAvailable: false, sessionHint: 'sess…01',
    userAgent: 'Mozilla/5.0'
  }
];

export const GROUP4_ROUTES = {
  'GET /monitor/stats': () => ({
    // total = success + failed + blocked；成功率分母排除 blocked
    summary: {
      totalCalls: 120, successCalls: 100, failedCalls: 12, blockedCalls: 8,
      lastCallTime: minutesAgo(2)
    },
    topTools: [
      { toolName: 'execute_command', totalCalls: 50, successCalls: 44, failedCalls: 4, blockedCalls: 2 },
      { toolName: 'http_request', totalCalls: 40, successCalls: 32, failedCalls: 3, blockedCalls: 5 },
      { toolName: 'demo-search::search', totalCalls: 30, successCalls: 24, failedCalls: 5, blockedCalls: 1 }
    ],
    retentionDays: 30
  }),
  'GET /monitor/calls-timeline': () => ({
    points: Array.from({ length: 12 }, (_, i) => ({
      t: minutesAgo((11 - i) * 60), total: 6 + i, failed: i % 3, blocked: i % 2
    })),
    summary: { totalCalls: 120, peak: 17 }
  }),
  'GET /external-mcp/stats': () => ({
    total: Object.keys(state.servers).length,
    enabled: Object.values(state.servers).filter(s => s.enabled).length,
    connected: Object.values(state.servers).filter(s => s.status === 'connected').length,
    disabled: Object.values(state.servers).filter(s => !s.enabled).length
  }),
  'GET /external-mcp': () => ({ servers: clone(state.servers) }),
  'GET /knowledge/stats': () => ({
    total: state.knowledgeItems.length, indexed: 1, categories: 2, enabled: true
  }),
  'GET /knowledge/index-status': () => ({
    indexed: 1, pending_items: 1, total: state.knowledgeItems.length, running: false, enabled: true
  }),
  'GET /knowledge/categories': () => ({
    categories: [
      { name: 'web', count: 1 }, { name: 'cloud', count: 1 }
    ]
  }),
  'GET /skills/stats': () => ({
    total_skills: state.skills.length,
    total_calls: state.skillStats.reduce((n, s) => n + s.total_calls, 0),
    total_success: state.skillStats.reduce((n, s) => n + s.success_calls, 0),
    skills_dir: 'skills',
    stats: clone(state.skillStats)
  }),
  'GET /multi-agent/markdown-agents': () => ({ agents: clone(state.agents) }),
  'GET /runtime/missions': () => ({ missions: clone(state.missions), total: state.missions.length }),
  'GET /roles': () => ({ roles: clone(state.roles) }),
  'GET /workflows': () => ({
    workflows: [{ id: 'wf-1', name: '标准侦察流程', enabled: true }],
    total: 1
  }),
  'GET /rbac/metadata': () => ({
    scopes: ['all', 'assigned', 'own'],
    permissions: ['dashboard:read', 'config:read', 'config:write', 'rbac:read', 'rbac:write']
  }),
  'GET /rbac/roles': () => ({ roles: clone(state.rbacRoles) }),
  'GET /rbac/users': () => ({ users: clone(state.rbacUsers) }),
  'GET /rbac/resource-assignments': () => ({ assignments: clone(state.assignments) }),
  'GET /config': () => clone(state.config),
  'GET /config/web-search': () => clone(state.webSearch),
  'GET /config/operations': () => clone(state.operations),
  'GET /config/operations/sandbox': () => ({ available: false, instances: [] }),
  'GET /config/operations/health': () => ({
    backup_posture: { external_secret_key: false },
    sandbox: { available: false, network_mode: 'none' },
    noise_governor: { active_hosts: 1, active_backoffs: 0, total_throttled: 3 },
    external_mcp_trust: { trusted: 1, drifted: 0, unreviewed: 1, drifted_servers: [] },
    entry_matrix: [
      { entry: 'chat', evidence: true, sandbox: false },
      { entry: 'batch', evidence: true, sandbox: false }
    ]
  }),
  'GET /usage/tokens': () => clone(usagePayload),
  'GET /conversations': () => ({
    conversations: [
      { id: 'conv-1', title: '示例会话', updatedAt: minutesAgo(10) },
      { id: 'conv-2', title: '复核会话', updatedAt: minutesAgo(40) }
    ],
    total: 2
  }),
  'GET /storage/meta': () => ({
    auto_clean: true, interval_minutes: 1440, orphan_grace_days: 7,
    active_grace_hours: 24,
    categories: [
      { key: 'evidence', label: '证据', enabled: true, retention_days: 30 },
      { key: 'uploads', label: '上传文件', enabled: true, retention_days: 14 },
      { key: 'logs', label: '日志', enabled: false, retention_days: 7 }
    ]
  }),
  'GET /storage/status': () => ({
    totals: {
      bytes: 1073741824, units: 3200, reclaimable_bytes: 134217728,
      reclaimable_units: 240
    },
    filesystem: {
      available: 53687091200, used_bytes: 21474836480,
      inodes_total: 1000000, inodes_free: 900000
    },
    categories: [
      {
        key: 'evidence', label: '证据', root: 'data/evidence',
        bytes: 536870912, units: 1200, reclaimable_bytes: 67108864, missing: false
      },
      {
        key: 'uploads', label: '上传文件', root: 'data/uploads',
        bytes: 268435456, units: 800, reclaimable_bytes: 33554432, missing: false
      },
      {
        key: 'logs', label: '日志', root: 'data/logs', bytes: 0, units: 0,
        reclaimable_bytes: 0, missing: true
      }
    ],
    scanned_at: minutesAgo(5)
  }),
  'GET /system/update': () => ({
    status: {
      root: '/opt/cyberstrikeai', installed: true, channel: 'stable',
      branch: 'main', targetTag: 'v1.2.3', commit: 'abcdef1234567890',
      subject: '示例提交', committedAt: minutesAgo(2880), canBuild: true,
      hasBinary: true, buildPending: false, localChanges: false,
      blockingChanges: false, updateAvailable: false, ahead: 0, behind: 0,
      diverged: false, rollbackPending: false, hasRollback: true,
      rollbackTo: '123456abcdef7890', rollbackVersion: 'v1.2.2',
      channelDowngrade: false, checkError: '', goToolchain: 'go1.22'
    },
    source: {
      repo: 'https://example.com/cyberstrikeai.git',
      defaultRepo: 'https://example.com/cyberstrikeai.git',
      channel: 'stable', branch: 'main', proxy: ''
    },
    job: null, bootID: 'boot-1', buildRevision: 'abcdef1234567890',
    binaryBuiltAt: minutesAgo(2880), needsRestart: false,
    containerMode: false, autoRestart: true, canRestart: true
  }),
  'GET /system/update/branches': () => ({ branches: ['main', 'develop'] }),
  'GET /system/update/job': () => ({}),
  'GET /audit/meta': () => ({ enabled: true, retention_days: 90 }),
  'GET /audit/summary': () => ({ total: 2, failures: 1, recent_7d: 2 }),
  'GET /auth/robot-bindings': () => ({ bindings: clone(state.bindings) }),
  'GET /vulnerability-alerts/subscription': () => ({
    subscription: clone(state.subscription), delivery_ready: true
  })
};

/* ---------------- 模式路由（动态路径 / 写操作） ---------------- */

const pageSlice = (items, url, sizeKey = 'limit', offsetKey = 'offset') => {
  const limit = Number(url.searchParams.get(sizeKey) || items.length || 20);
  const offset = Number(url.searchParams.get(offsetKey) || 0);
  return items.slice(offset, offset + limit);
};

export const GROUP4_PATTERNS = [
  /* MCP 监控 */
  ['GET', /^\/monitor$/, ({ url }) => {
    const status = url.searchParams.get('status');
    const tool = url.searchParams.get('tool');
    let rows = state.executions;
    if (status) rows = rows.filter(r => r.status === status);
    if (tool) rows = rows.filter(r => r.toolName.includes(tool));
    const page = Number(url.searchParams.get('page') || 1);
    const size = Number(url.searchParams.get('page_size') || 20);
    return {
      executions: clone(rows.slice((page - 1) * size, page * size)),
      total: rows.length, page, page_size: size, retentionDays: 30
    };
  }],
  ['GET', /^\/monitor\/execution\/([^/]+)$/, ({ match }) =>
    clone(state.executions.find(r => r.id === decodeURIComponent(match[1]))
      || state.executions[0])],
  ['POST', /^\/monitor\/execution\/([^/]+)\/cancel$/, ({ match }) => {
    const row = state.executions.find(r => r.id === decodeURIComponent(match[1]));
    if (row) row.status = 'cancelled';
    return { ok: true };
  }],
  ['DELETE', /^\/monitor\/execution\/([^/]+)$/, ({ match }) => {
    state.executions = state.executions.filter(
      r => r.id !== decodeURIComponent(match[1]));
    return { ok: true };
  }],
  ['POST', /^\/monitor\/executions\/names$/, ({ body }) => ({
    names: (body?.ids || []).map(id =>
      state.executions.find(r => r.id === id)?.toolName || id)
  })],
  ['DELETE', /^\/monitor\/executions$/, ({ body }) => {
    const ids = new Set(body?.ids || []);
    state.executions = state.executions.filter(r => !ids.has(r.id));
    return { ok: true, deleted: ids.size };
  }],

  /* 外部 MCP */
  ['GET', /^\/external-mcp\/([^/]+)$/, ({ match }) => {
    const name = decodeURIComponent(match[1]);
    const config = { ...(state.servers[name] || {}) };
    return { config };
  }],
  ['PUT', /^\/external-mcp\/([^/]+)$/, ({ match, body }) => {
    const name = decodeURIComponent(match[1]);
    state.servers[name] = {
      ...(body?.config || {}),
      status: body?.config?.enabled === false ? 'disabled' : 'disconnected',
      tool_count: state.servers[name]?.tool_count || 0
    };
    return { ok: true };
  }],
  ['POST', /^\/external-mcp\/([^/]+)\/(start|stop)$/, ({ match }) => {
    const server = state.servers[decodeURIComponent(match[1])];
    if (server) server.status = match[2] === 'start' ? 'connected' : 'disconnected';
    return { ok: true };
  }],
  ['DELETE', /^\/external-mcp\/([^/]+)$/, ({ match }) => {
    delete state.servers[decodeURIComponent(match[1])];
    return { ok: true };
  }],

  /* 工具清单 */
  ['GET', /^\/config\/tools$/, ({ url }) => {
    const search = (url.searchParams.get('search') || '').toLowerCase();
    const filter = url.searchParams.get('tool_filter');
    let rows = state.config.tools;
    if (search) rows = rows.filter(t => t.name.toLowerCase().includes(search));
    if (filter === 'on') rows = rows.filter(t => t.enabled);
    if (filter === 'off') rows = rows.filter(t => !t.enabled);
    const page = Number(url.searchParams.get('page') || 1);
    const size = Number(url.searchParams.get('page_size') || 20);
    return {
      tools: clone(rows.slice((page - 1) * size, page * size)),
      total: rows.length, page, page_size: size
    };
  }],
  ['GET', /^\/config\/tools\/([^/]+)\/schema$/, ({ match }) => ({
    name: decodeURIComponent(match[1]),
    input_schema: {
      type: 'object',
      properties: {
        target: { type: 'string', description: '目标' },
        timeout: { type: 'integer', description: '超时秒数' }
      },
      required: ['target']
    }
  })],

  /* 证据 */
  ['GET', /^\/evidence$/, ({ url }) => {
    const kind = url.searchParams.get('kind');
    const rows = kind ? state.evidence.filter(e => e.kind === kind) : state.evidence;
    return {
      items: clone(pageSlice(rows, url)), total: rows.length,
      has_more: false, next_offset: rows.length
    };
  }],
  ['GET', /^\/evidence\/review$/, () => ({
    items: clone(state.evidence), total: state.evidence.length, has_more: false
  })],
  ['GET', /^\/evidence\/([^/]+)\/export$/, ({ match }) => ({
    __raw: true, contentType: 'application/json; charset=utf-8',
    headers: {
      'Content-Disposition': `attachment; filename="evidence-${match[1]}.json"`
    },
    body: JSON.stringify(state.evidence.find(e => e.id === match[1]) || {})
  })],
  // 详情形状与真实接口一致：{ record: {..., payload}, request_text, response_text }
  ['GET', /^\/evidence\/([^/]+)$/, ({ match }) => {
    const found = state.evidence.find(e => e.id === decodeURIComponent(match[1]))
      || state.evidence[0];
    return clone({
      record: {
        ...found,
        source: found.capture_source || found.source || '',
        payload: {
          request_headers: found.request_headers || {},
          request_body: found.request_body || found.request_text || '',
          response_headers: found.response_headers || {},
          response_body: found.response_body || found.response_text || ''
        }
      },
      request_text: found.request_body || found.request_text || '',
      response_text: found.response_body || found.response_text || ''
    });
  }],
  ['POST', /^\/evidence\/request$/, ({ body }) => {
    const record = {
      id: nextId('ev'), kind: 'http', capture_source: 'manual_request',
      url: body?.url || '', method: body?.method || 'GET', status: 200,
      conversation_id: body?.conversation_id || '',
      created_at: new Date().toISOString(), sha256: 'c'.repeat(64),
      request_headers: body?.headers || {}, request_body: body?.body || '',
      response_headers: {}, response_body: 'mock response'
    };
    state.evidence.unshift(record);
    return clone(record);
  }],
  ['POST', /^\/evidence\/([^/]+)\/bind$/, () => ({ ok: true })],
  ['DELETE', /^\/evidence\/([^/]+)\/bind$/, () => ({ success: true, removed: 1 })],

  /* 知识库 */
  ['GET', /^\/knowledge\/items$/, ({ url }) => {
    const category = url.searchParams.get('category');
    const search = (url.searchParams.get('search') || '').toLowerCase();
    let rows = state.knowledgeItems;
    if (category) rows = rows.filter(r => r.category === category);
    if (search) {
      rows = rows.filter(r => `${r.title} ${r.content}`.toLowerCase().includes(search));
    }
    return {
      items: clone(pageSlice(rows, url)), total: rows.length, enabled: true
    };
  }],
  ['POST', /^\/knowledge\/items$/, ({ body }) => {
    const item = {
      id: nextId('k'), indexed: false,
      created_at: new Date().toISOString(), updated_at: new Date().toISOString(),
      ...body
    };
    state.knowledgeItems.unshift(item);
    return clone(item);
  }],
  ['PUT', /^\/knowledge\/items\/([^/]+)$/, ({ match, body }) => {
    const item = state.knowledgeItems.find(r => r.id === decodeURIComponent(match[1]));
    if (item) Object.assign(item, body, { updated_at: new Date().toISOString() });
    return clone(item || {});
  }],
  ['DELETE', /^\/knowledge\/items\/([^/]+)$/, ({ match }) => {
    state.knowledgeItems = state.knowledgeItems.filter(
      r => r.id !== decodeURIComponent(match[1]));
    return { ok: true };
  }],
  ['POST', /^\/knowledge\/scan$/, () => ({ ok: true, scanned: 2 })],
  ['POST', /^\/knowledge\/index$/, () => ({ ok: true, indexed: 2 })],
  ['POST', /^\/knowledge\/search$/, ({ body }) => ({
    results: [{
      id: 'k1', title: 'SQL 注入备忘', category: 'web', score: 0.91,
      content: `与“${body?.query || ''}”相关的示例片段。`
    }]
  })],
  ['GET', /^\/knowledge\/retrieval-logs$/, () => ({
    logs: clone(state.retrievalLogs), total: state.retrievalLogs.length
  })],
  ['DELETE', /^\/knowledge\/retrieval-logs\/([^/]+)$/, ({ match }) => {
    state.retrievalLogs = state.retrievalLogs.filter(
      r => r.id !== decodeURIComponent(match[1]));
    return { ok: true };
  }],

  /* 技能 */
  ['GET', /^\/skills$/, ({ url }) => {
    const search = (url.searchParams.get('search') || '').toLowerCase();
    const rows = search
      ? state.skills.filter(s => `${s.name} ${s.description}`.toLowerCase().includes(search))
      : state.skills;
    return { skills: clone(pageSlice(rows, url)), total: rows.length };
  }],
  ['POST', /^\/skills$/, ({ body }) => {
    const skill = {
      id: body?.name, version: '0.1.0', file_count: 1,
      file_size: (body?.content || '').length, mod_time: new Date().toISOString(),
      dir_name: body?.name, triggers: [], tags: [], ...body
    };
    state.skills.unshift(skill);
    state.skillFiles[skill.name] = [{ path: 'SKILL.md', size: skill.file_size }];
    return clone(skill);
  }],
  ['DELETE', /^\/skills\/stats$/, () => { state.skillStats = []; return { ok: true }; }],
  ['DELETE', /^\/skills\/([^/]+)\/stats$/, ({ match }) => {
    state.skillStats = state.skillStats.filter(
      s => s.skill_name !== decodeURIComponent(match[1]));
    return { ok: true };
  }],
  ['GET', /^\/skills\/([^/]+)\/files$/, ({ match }) => ({
    files: clone(state.skillFiles[decodeURIComponent(match[1])] || [])
  })],
  ['GET', /^\/skills\/([^/]+)\/file$/, ({ url }) => ({
    path: url.searchParams.get('path') || 'SKILL.md',
    content: '# 示例技能\n\n按流程执行并记录证据。\n'
  })],
  ['PUT', /^\/skills\/([^/]+)\/file$/, () => ({ ok: true })],
  ['DELETE', /^\/skills\/([^/]+)$/, ({ match }) => {
    const key = decodeURIComponent(match[1]);
    state.skills = state.skills.filter(s => s.id !== key && s.name !== key);
    return { ok: true };
  }],

  /* 智能体与任务 */
  ['GET', /^\/multi-agent\/markdown-agents\/([^/]+)$/, ({ match }) =>
    clone(state.agents.find(a => a.filename === decodeURIComponent(match[1]))
      || state.agents[0])],
  ['POST', /^\/multi-agent\/markdown-agents$/, ({ body }) => {
    const agent = { id: body?.filename || `${body?.name}.md`, ...body };
    state.agents.unshift(agent);
    return clone(agent);
  }],
  ['PUT', /^\/multi-agent\/markdown-agents\/([^/]+)$/, ({ match, body }) => {
    const agent = state.agents.find(a => a.filename === decodeURIComponent(match[1]));
    if (agent) Object.assign(agent, body);
    return clone(agent || {});
  }],
  ['DELETE', /^\/multi-agent\/markdown-agents\/([^/]+)$/, ({ match }) => {
    state.agents = state.agents.filter(
      a => a.filename !== decodeURIComponent(match[1]));
    return { ok: true };
  }],
  ['POST', /^\/runtime\/missions$/, ({ body }) => {
    const mission = {
      id: body?.missionId || nextId('mission'), status: 'running',
      verdict: 'unknown', created_at: new Date().toISOString(),
      updated_at: new Date().toISOString(), ...body
    };
    state.missions.unshift(mission);
    return clone(mission);
  }],
  ['GET', /^\/runtime\/missions\/([^/]+)$/, ({ match }) =>
    clone(state.missions.find(m => m.id === decodeURIComponent(match[1]))
      || state.missions[0])],
  ['GET', /^\/runtime\/evidence$/, () => ({
    evidence: [{
      id: 'rev-1', tool_name: 'http_request', content: 'GET /login 200',
      is_error: false, truncated: false, execution_id: 'exec-1',
      created_at_ms: Date.now() - 600000
    }],
    total: 1
  })],

  /* Agent 角色 */
  ['POST', /^\/roles$/, ({ body }) => {
    state.roles.push(clone(body));
    return clone(body);
  }],
  ['PUT', /^\/roles\/([^/]+)$/, ({ match, body }) => {
    const role = state.roles.find(r => r.name === decodeURIComponent(match[1]));
    if (role) Object.assign(role, body);
    return clone(role || body);
  }],
  ['DELETE', /^\/roles\/([^/]+)$/, ({ match }) => {
    state.roles = state.roles.filter(r => r.name !== decodeURIComponent(match[1]));
    return { ok: true };
  }],

  /* 平台 RBAC */
  ['POST', /^\/rbac\/roles$/, ({ body }) => {
    const role = { id: nextId('r'), is_system: false, ...body };
    state.rbacRoles.push(role);
    return clone(role);
  }],
  ['PUT', /^\/rbac\/roles\/([^/]+)$/, ({ match, body }) => {
    const role = state.rbacRoles.find(r => r.id === decodeURIComponent(match[1]));
    if (role) Object.assign(role, body);
    return clone(role || {});
  }],
  ['DELETE', /^\/rbac\/roles\/([^/]+)$/, ({ match }) => {
    state.rbacRoles = state.rbacRoles.filter(r => r.id !== decodeURIComponent(match[1]));
    return { ok: true };
  }],
  ['POST', /^\/rbac\/users$/, ({ body }) => {
    const user = { id: nextId('u'), ...body };
    delete user.password;
    state.rbacUsers.push(user);
    return clone(user);
  }],
  ['PUT', /^\/rbac\/users\/([^/]+)$/, ({ match, body }) => {
    const user = state.rbacUsers.find(u => u.id === decodeURIComponent(match[1]));
    if (user) {
      const { password, ...rest } = body || {};
      Object.assign(user, rest);
    }
    return clone(user || {});
  }],
  ['DELETE', /^\/rbac\/users\/([^/]+)$/, ({ match }) => {
    state.rbacUsers = state.rbacUsers.filter(u => u.id !== decodeURIComponent(match[1]));
    return { ok: true };
  }],
  ['GET', /^\/rbac\/resources$/, ({ url }) => {
    const type = url.searchParams.get('type') || 'project';
    const q = (url.searchParams.get('q') || '').toLowerCase();
    const all = [
      { id: 'p1', label: '示例项目', type },
      { id: 'p2', label: '复核项目', type }
    ].filter(r => !q || r.label.toLowerCase().includes(q));
    return { resources: pageSlice(all, url), total: all.length, has_more: false };
  }],
  ['POST', /^\/rbac\/resource-assignments$/, ({ body }) => {
    const created = (body?.resource_ids || []).map(id => ({
      id: nextId('as'), resourceType: body.resource_type, resourceId: id,
      resourceLabel: id, userId: body.user_id, createdAt: new Date().toISOString()
    }));
    state.assignments.push(...created);
    return { assignments: clone(created) };
  }],
  ['DELETE', /^\/rbac\/resource-assignments\/([^/]+)$/, ({ match }) => {
    state.assignments = state.assignments.filter(
      a => a.id !== decodeURIComponent(match[1]));
    return { ok: true };
  }],

  /* 设置：配置与探针 */
  ['PUT', /^\/config$/, ({ body }) => {
    if (body?.ai_channel) {
      const channel = body.ai_channel;
      const channels = state.config.ai.channels;
      if (channel.delete) delete channels[channel.channel_id];
      else if (channel.channel_id) {
        const { channel_id, make_default, create, ...rest } = channel;
        channels[channel_id] = { ...(channels[channel_id] || {}), ...rest };
        if (make_default) state.config.ai.default_channel = channel_id;
      }
    }
    if (Array.isArray(body?.tools)) state.config.tools = clone(body.tools);
    for (const key of ['vision', 'knowledge', 'multi_agent', 'storage']) {
      if (body?.[key]) state.config[key] = clone(body[key]);
    }
    if (body?.hitl_audit_model) {
      state.config.hitl.audit_model = {
        ...state.config.hitl.audit_model, ...body.hitl_audit_model
      };
    }
    return clone(state.config);
  }],
  ['POST', /^\/config\/apply$/, () => ({ ok: true, applied: true })],
  ['POST', /^\/config\/(test-openai|test-vision|test-audit-model|test-embedding)$/,
    () => ({ success: true, latency_ms: 120, message: '连接成功' })],
  ['POST', /^\/config\/detect-context$/, () => ({
    success: true, latency_ms: 90, context_window: 128000
  })],
  ['POST', /^\/config\/list-models$/, () => ({
    success: true, models: ['demo-model', 'demo-model-mini', 'demo-vision']
  })],
  ['PUT', /^\/config\/web-search$/, ({ body }) => {
    state.webSearch = { ...state.webSearch, ...body };
    return clone(state.webSearch);
  }],
  ['POST', /^\/config\/web-search\/test$/, ({ body }) => ({
    success: true, latency_ms: 200,
    response: {
      results: [{
        title: '示例搜索结果', url: 'https://example.com/',
        snippet: `与“${body?.query || ''}”相关的示例摘要。`
      }]
    }
  })],
  ['PUT', /^\/config\/operations$/, ({ body }) => {
    state.operations = clone(body);
    return clone(state.operations);
  }],
  ['POST', /^\/config\/backup\/export$/, () => ({
    __raw: true, contentType: 'application/octet-stream',
    headers: {
      'Content-Disposition': 'attachment; filename="cyberstrikeai-backup.csai-backup"'
    },
    body: 'mock-encrypted-backup'
  })],
  ['POST', /^\/config\/backup\/inspect$/, () => ({
    manifest: {
      entries: [{ path: 'data/app.db' }, { path: 'config.yaml' }],
      external_secret_key: false, secret_key_excluded: true
    },
    instructions: '恢复前请停服并按迁移手册操作。'
  })],
  ['GET', /^\/conversations\/([^/]+)\/token-usage$/, () => clone(usagePayload)],
  ['POST', /^\/storage\/cleanup$/, ({ body }) => ({
    dry_run: Boolean(body?.dry_run),
    reclaimable_bytes: 134217728, reclaimable_units: 240,
    deleted_bytes: body?.dry_run ? 0 : 134217728,
    deleted_units: body?.dry_run ? 0 : 240
  })],

  /* 设置：更新 */
  ['POST', /^\/system\/update\/check$/, () => GROUP4_ROUTES['GET /system/update']()],
  ['POST', /^\/system\/update\/source$/, () => GROUP4_ROUTES['GET /system/update']()],
  ['POST', /^\/system\/update\/apply$/, () => ({
    job_id: 'job-1', state: 'running', bootID: 'boot-1'
  })],
  ['POST', /^\/system\/update\/rollback\/job$/, () => ({
    job_id: 'job-2', state: 'running', bootID: 'boot-1'
  })],

  /* 设置：审计与机器人 */
  ['GET', /^\/audit\/logs$/, ({ url }) => {
    const category = url.searchParams.get('category');
    const result = url.searchParams.get('result');
    let rows = auditLogs;
    if (category) rows = rows.filter(r => r.category === category);
    if (result) rows = rows.filter(r => r.result === result);
    const page = Number(url.searchParams.get('page') || 1);
    const size = Number(url.searchParams.get('page_size') || 20);
    return {
      logs: clone(rows.slice((page - 1) * size, page * size)),
      total: rows.length, page, page_size: size
    };
  }],
  ['GET', /^\/audit\/logs\/export$/, ({ url }) => {
    const csv = url.searchParams.get('format') === 'csv';
    return {
      __raw: true,
      contentType: csv ? 'text/csv; charset=utf-8' : 'application/json; charset=utf-8',
      headers: {
        'Content-Disposition': `attachment; filename="audit-logs.${csv ? 'csv' : 'json'}"`
      },
      body: csv ? 'id,action\naudit-1,login\n' : JSON.stringify(auditLogs)
    };
  }],
  ['GET', /^\/audit\/logs\/([^/]+)$/, ({ match }) => ({
    log: clone(auditLogs.find(r => r.id === decodeURIComponent(match[1]))
      || auditLogs[0])
  })],
  ['POST', /^\/auth\/robot-binding-code$/, ({ url }) => ({
    code: url.searchParams.get('purpose') === 'alerts' ? 'ALERT-1234' : 'BIND-5678',
    expires_at: new Date(Date.now() + 10 * 60000).toISOString()
  })],
  ['DELETE', /^\/auth\/robot-bindings\/([^/]+)$/, ({ match }) => {
    state.bindings = state.bindings.filter(b => b.id !== decodeURIComponent(match[1]));
    return { ok: true };
  }],
  ['PUT', /^\/vulnerability-alerts\/subscription$/, ({ body }) => {
    state.subscription = { ...state.subscription, ...body };
    return clone(state.subscription);
  }]
];

/**
 * 安装组4 mock：重置内存态，装基础 mock（含登录态与静态键覆盖），
 * 再注册模式路由；未命中回落基础 mock。
 */
export async function installGroup4Mock(page, overrides = {}, options = {}) {
  state = initialState();
  seq = 100;
  // patternsOnly：静态键已由 mock-all 合并进基础层，只注册模式路由（仍重置内存态）。
  if (!options.patternsOnly) {
    await installMock(page, { ...GROUP4_ROUTES, ...overrides }, options);
  }
  page.__group4Requests = [];
  await page.route('**/api/**', async route => {
    const request = route.request();
    const url = new URL(request.url());
    const path = url.pathname.replace(/^\/api/, '');
    let hit = null;
    let match = null;
    for (const pattern of GROUP4_PATTERNS) {
      if (pattern[0] !== request.method()) continue;
      match = path.match(pattern[1]);
      if (match) { hit = pattern; break; }
    }
    if (!hit) {
      await route.fallback();
      return;
    }
    page.__group4Requests.push(`${request.method()} ${path}`);
    let body = null;
    try { body = request.postDataJSON(); } catch { body = null; }
    const result = await hit[2]({ route, request, url, path, body, match });
    if (result === undefined) {
      await route.fallback();
      return;
    }
    if (result && typeof result === 'object' && result.__raw) {
      await route.fulfill({
        status: result.status || 200,
        contentType: result.contentType || 'application/json; charset=utf-8',
        headers: result.headers || {},
        body: typeof result.body === 'string' ? result.body : JSON.stringify(result.body ?? {})
      });
      return;
    }
    await route.fulfill({
      status: 200,
      contentType: 'application/json; charset=utf-8',
      body: JSON.stringify(result)
    });
  });
}
