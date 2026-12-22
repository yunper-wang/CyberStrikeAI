/**
 * 四个页面组 mock 的统一注册（集成验证用）。
 *
 * 为什么不能简单依次调用各组 install：
 * - installGroup2/3/4 内部都会再调 installMock 注册一层 `**\/api/**`，
 *   而基础层对未注册端点直接 fulfill 通用空形状、从不 fallback，
 *   后装的基础层会吞掉先装各组的全部请求；
 * - registerGroup1Mock 的静态键也会遮蔽其他组同名端点的属主形状
 *   （如 GET /projects、/vulnerabilities、/config）。
 *
 * 合并语义：
 * 1. 静态键合并为单层 installMock，优先级（低→高）：
 *    基础 DEFAULT_ROUTES < 组1 < 组3 < 组4 < 组2 < 冲突键并集 < 调用方 overrides。
 *    组2 最高是因为 projects/assets/vulnerabilities/tasks/workflows 的列表形状
 *    是属主形状，组1/组3 同名键只是 dashboard/下拉用的精简样例；
 *    组4 高于组1/组3 是因为 config/knowledge/skills/monitor/agents 等
 *    状态化 handler 是属主形状。
 * 2. 冲突键（同一端点被两页以不同字段形状消费）做字段并集，见 CONFLICT_ROUTES，
 *    不让任一消费方拿到缺字段的样例。
 * 3. 动态层在基础层之后注册（Playwright 后注册先执行 + fallback 叠加）：
 *    执行顺序 组4模式 > 组3模式 > 组1动态(SSE/ETag/动态路径) > 静态合并层。
 *    组3/组4 用 patternsOnly 跳过各自的基础层，组1 用 dynamicOnly 跳过静态键；
 *    组2 无模式路由，静态键已并入。
 * 4. 未 mock 端点：落到静态合并层时记录到 page.__unmocked（并回通用空形状，
 *    避免页面因 501 误报）；全部请求记录在 page.__mockRequests。
 *    冒烟测试断言 __unmocked 为空，有新增端点未补 mock 时直接红。
 */
import { installMock } from './mock.mjs';
import { GROUP1_ROUTES, registerGroup1Mock } from './mock-group1.mjs';
import { GROUP2_ROUTES } from './mock-group2.mjs';
import { GROUP3_ROUTES, installGroup3Mock } from './mock-group3.mjs';
import { GROUP4_ROUTES, installGroup4Mock } from './mock-group4.mjs';

const call = value => (typeof value === 'function' ? value() : value);

/** 同名端点、双消费方、字段形状不一致的键：并集两组样例。 */
const CONFLICT_ROUTES = {
  // roles-management 属主是组4（状态化 CRUD 的列表源），组2 只是任务页下拉样例
  'GET /roles': GROUP4_ROUTES['GET /roles'],
  // chat 消费 items（组1），knowledge 检索日志筛选消费 conversations（组4）
  'GET /conversations': () => ({
    ...call(GROUP4_ROUTES['GET /conversations']),
    ...GROUP1_ROUTES['GET /conversations']
  }),
  // vulnerabilities 页读 payload.subscription||payload，settings 读 subscription+delivery_ready
  'GET /vulnerability-alerts/subscription': () => {
    const g4 = call(GROUP4_ROUTES['GET /vulnerability-alerts/subscription']);
    return { ...g4.subscription, ...g4 };
  },
  // dashboard 读 totals/projects/recent_facts.title，projects 页读 totals/recent_facts.summary
  'GET /projects/dashboard-summary': () => {
    const g1 = GROUP1_ROUTES['GET /projects/dashboard-summary'];
    const g2 = GROUP2_ROUTES['GET /projects/dashboard-summary'];
    return {
      ...g2,
      ...g1,
      // 与组2项目列表（1 个进行中）保持自洽，组1样例的 2 会与列表矛盾
      totals: { ...g1.totals, active_projects: 1 },
      active_projects: 1,
      total_facts: g1.totals.total_facts,
      recent_facts: g1.recent_facts.map((fact, i) => ({
        ...(g2.recent_facts[i] || {}),
        ...fact
      }))
    };
  },
  // vulnerabilities 页读 total/distinct/by_severity（组2，与列表条数一致），
  // dashboard 还读 by_status（组1 有、组2 无）——按组2 的 1 条 open 补齐保持自洽
  'GET /vulnerabilities/stats': () => ({
    ...GROUP2_ROUTES['GET /vulnerabilities/stats'],
    by_status: { open: 1, confirmed: 0, fixed: 0 }
  }),
  // dashboard/chat 按 conversationId 标记运行中，tasks 实时页读 runId/startedAt
  'GET /agent-loop/tasks': () => ({
    tasks: [{
      ...GROUP1_ROUTES['GET /agent-loop/tasks'].tasks[0],
      ...GROUP2_ROUTES['GET /agent-loop/tasks'].tasks[0],
      conversationId: 'conv-1'
    }]
  })
};

export const MERGED_ROUTES = {
  ...GROUP1_ROUTES,
  ...GROUP3_ROUTES,
  ...GROUP4_ROUTES,
  ...GROUP2_ROUTES,
  ...CONFLICT_ROUTES
};

/**
 * 安装全部 mock 并（默认）注入登录态。
 * overrides / options 语义与 installMock 一致（options.authenticated=false 测登录页）。
 */
export async function installAllMocks(page, overrides = {}, options = {}) {
  await installMock(page, { ...MERGED_ROUTES, ...overrides }, options);
  await registerGroup1Mock(page, { dynamicOnly: true });
  await installGroup3Mock(page, {}, { patternsOnly: true });
  await installGroup4Mock(page, {}, { patternsOnly: true });
}
