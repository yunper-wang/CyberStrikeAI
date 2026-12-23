/**
 * Playwright API mock：route 拦截 /api/**，按 fixtures 形状提供登录态与样例数据。
 * 页面组扩展方式：installMock(page, { 'GET /assets': {...} }) 覆盖/新增端点；
 * 四组统一注册见 mock-all.mjs 的 installAllMocks（冒烟/交互测试用它）。
 * 未注册端点返回通用空列表形状（并记录到 page.__unmocked 供排查），不连真实后端。
 */

export const MOCK_PERMISSIONS = [
  'dashboard:read', 'chat:read', 'chat:write', 'chat:delete',
  'assessments:read', 'assessments:write', 'assessments:delete',
  'hitl:read', 'hitl:write', 'config:read', 'config:write',
  'project:read', 'project:write', 'project:delete',
  'asset:read', 'asset:write', 'asset:delete', 'fofa:execute',
  'vulnerability:read', 'vulnerability:write', 'vulnerability:delete',
  'tasks:read', 'tasks:write', 'tasks:delete',
  'workflow:read', 'workflow:write', 'workflow:execute', 'workflow:delete',
  'webshell:read', 'webshell:write', 'webshell:delete',
  'c2:read', 'c2:write', 'c2:delete', 'files:read', 'files:write', 'files:delete',
  'plugins:read', 'plugins:use', 'plugins:manage',
  'mcp:read', 'mcp:write', 'monitor:read', 'monitor:write', 'monitor:delete',
  'knowledge:read', 'knowledge:write', 'knowledge:delete',
  'skills:read', 'skills:write', 'skills:delete',
  'agents:read', 'agents:write', 'agents:delete', 'agent:execute',
  'roles:read', 'roles:write', 'roles:delete', 'rbac:read', 'rbac:write',
  'audit:read', 'auth:self', 'storage:read', 'storage:write',
  'attackchain:read', 'attackchain:write', 'notification:read',
  'openapi:read', 'update:read', 'update:apply'
];

export const MOCK_SESSION = {
  token: 'mock-token',
  expiresAt: new Date(Date.now() + 24 * 3600 * 1000).toISOString(),
  appVersion: 'mock',
  user: { id: 'u1', username: 'admin', display_name: '示例用户' },
  roles: ['admin'],
  permissions: MOCK_PERMISSIONS,
  scope: null
};

const authPayload = {
  token: MOCK_SESSION.token,
  expires_at: MOCK_SESSION.expiresAt,
  app_version: 'mock',
  user: MOCK_SESSION.user,
  roles: MOCK_SESSION.roles,
  permissions: MOCK_PERMISSIONS,
  scope: null
};

const now = new Date().toISOString();
const list = (items, key = 'items') => ({ [key]: items, total: items.length, page: 1, page_size: 20 });

/** 默认端点样例（形状与契约盘点 fixtures 一致）；键为 'METHOD /path'，path 相对 /api。 */
export const DEFAULT_ROUTES = {
  'POST /auth/login': authPayload,
  'GET /auth/validate': authPayload,
  'POST /auth/logout': {},
  'POST /auth/change-password': {},
  'GET /notifications/summary': {
    unread: 2,
    items: [
      {
        id: 'n1', type: 'vulnerability_created', title: '发现新漏洞',
        message: 'example.com 存在高危漏洞', refId: 'v1', read: false, createdAt: now
      },
      {
        id: 'n2', type: 'hitl_pending', title: '有操作等待审批',
        message: 'shell_exec 需要人工确认', read: false, createdAt: now
      },
      {
        id: 'n3', type: 'task_completed', title: '任务已完成',
        message: '资产探测任务执行完毕', conversationId: 'conv-1', read: true, createdAt: now
      }
    ]
  },
  'POST /notifications/read': {},
  // dashboard 聚合端点
  'GET /agent-loop/tasks': { tasks: [] },
  'GET /batch-tasks': list([], 'queues'),
  'GET /c2/listeners': { listeners: [] },
  'GET /c2/sessions': list([], 'sessions'),
  'GET /config/tools': list([], 'tools'),
  'GET /external-mcp/stats': { total: 0, enabled: 0, connected: 0, disabled: 0 },
  'GET /hitl/pending': list([]),
  'GET /knowledge/stats': { total: 0, indexed: 0 },
  'GET /monitor/stats': { summary: {}, topTools: [] },
  'GET /multi-agent/markdown-agents': { agents: [] },
  // 通用列表形状样例（供 ResourcePage 类页面冒烟）
  'GET /assets': list([{
    id: 'a1', target: 'example.com', type: 'domain', status: 'active',
    severity: 'high', created_at: now, updated_at: now
  }], 'assets'),
  'GET /projects': list([{
    id: 'p1', name: '示例项目', status: 'active', created_at: now, updated_at: now
  }], 'projects'),
  'GET /vulnerabilities': list([{
    id: 'v1', title: '示例漏洞', severity: 'high', status: 'open',
    source: 'mock', created_at: now, updated_at: now
  }], 'vulnerabilities'),
  'GET /deep-assessments': { tasks: [], has_more: false },
  'GET /conversations': list([]),
  'GET /chat-uploads': { files: [], folders: [], total: 0 },
  'GET /plugins/catalog': { items: [], hidden_builtins: [] },
  'GET /knowledge/items': list([]),
  'GET /knowledge/categories': { categories: [] },
  'GET /knowledge/index-status': { indexed: 0, total: 0, running: false },
  'GET /openapi/spec': { openapi: '3.0.0', info: { title: 'CyberStrikeAI API', version: 'mock' }, paths: {} },
  'GET /config': { ai: {}, openai: {} }
};

/**
 * 安装 mock 并（默认）注入登录态。
 * overrides: { 'GET /x': payload | (route, request) => payload }；
 * options.authenticated=false 时不注入会话（测登录页）。
 */
export async function installMock(page, overrides = {}, options = {}) {
  const routes = { ...DEFAULT_ROUTES, ...overrides };
  page.__unmocked = [];
  page.__mockRequests = [];
  if (options.authenticated !== false) {
    await page.addInitScript(session => {
      sessionStorage.setItem('cyberstrike-auth', JSON.stringify(session));
    }, MOCK_SESSION);
  }
  await page.route('**/api/**', async route => {
    const request = route.request();
    const url = new URL(request.url());
    const path = url.pathname.replace(/^\/api/, '');
    const key = `${request.method()} ${path}`;
    page.__mockRequests.push(key);
    let payload = routes[key];
    if (payload === undefined) {
      // 未注册：记录并回通用空形状，避免页面因 501 误报；页面组应在此补真实形状
      page.__unmocked.push(key);
      payload = request.method() === 'GET' ? list([]) : {};
    }
    // BUG-19 后标记已读会回读服务端，mock 需有状态：已读后 summary 未读归零
    if (key === 'POST /notifications/read' && routes['GET /notifications/summary']) {
      const summary = routes['GET /notifications/summary'];
      routes['GET /notifications/summary'] = {
        ...summary, unread: 0,
        items: (summary.items || []).map(item => ({ ...item, read: true }))
      };
    }
    if (typeof payload === 'function') payload = await payload(route, request);
    if (payload === undefined) return; // handler 已自行 fulfill
    await route.fulfill({
      status: 200,
      contentType: 'application/json; charset=utf-8',
      body: JSON.stringify(payload)
    });
  });
}

export const PAGE_IDS = [
  'dashboard', 'chat', 'deep-assessments', 'security', 'projects', 'assets',
  'vulnerabilities', 'tasks', 'workflows', 'webshell', 'c2', 'chat-files',
  'plugin-hub', 'mcp', 'knowledge', 'skills', 'agents', 'roles-management',
  'platform-rbac', 'settings', 'api-docs'
];
