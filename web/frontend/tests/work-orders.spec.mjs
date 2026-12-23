/**
 * 工单化挖洞编排：看板状态列、筛选、批量批准、详情血缘与流转、
 * 授权分级、主动建议恒待批准。截图存 screenshots-v3/work-orders/。
 */
import { mkdir } from 'node:fs/promises';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, test } from '@playwright/test';
import { installAllMocks } from './mock-all.mjs';

const DIR = fileURLToPath(
  new URL('../../../../screenshots-v3/work-orders/', import.meta.url));
test.beforeAll(async () => { await mkdir(DIR, { recursive: true }); });

function order(overrides = {}) {
  const now = new Date().toISOString();
  return {
    id: 'wo1', project_id: 'p1', title: '验证订单越权用例',
    intent: '改 id 是否可读他人订单', source_kind: 'logic_case',
    source_ref: 'case1', source_label: '订单越权用例',
    status: 'pending_approval', priority: 'high', worker_role: 'auth',
    agent_ref: '', target_ref: 'https://example.com/api/orders',
    acceptance: '回填实际结果与负对照', estimated_minutes: 30,
    estimated_cost_cents: 0, proactive: false, dedupe_key: '',
    result_summary: '', created_by: 'admin', created_at: now, updated_at: now,
    sessions: [], events: [{
      id: 'ev1', action: 'create', from_status: '', to_status: 'pending_approval',
      note: '', actor: 'admin', created_at: now
    }],
    ...overrides
  };
}

function sampleOverview() {
  const orders = [
    order(),
    order({
      id: 'wo2', title: '补测方法论阶段：注入类漏洞', source_kind: 'methodology_stage',
      source_ref: 'injection', source_label: '注入类漏洞', proactive: true,
      worker_role: 'web', priority: 'normal'
    }),
    order({
      id: 'wo3', title: '登录会话固定验证', status: 'running',
      source_kind: 'manual', source_ref: '', source_label: '',
      sessions: [{
        id: 's1', session_id: 'wo-session-1', worker_role: 'auth', agent_ref: '',
        context_summary: '工单：登录会话固定验证\n范围纪律：仅在项目授权范围内测试',
        started_by: 'admin', started_at: new Date().toISOString(), ended_at: ''
      }]
    }),
    order({ id: 'wo4', title: '已完成工单示例', status: 'completed', result_summary: '负对照 403' })
  ];
  const counts = {
    pending_approval: 2, ready: 0, running: 1, pending_review: 0,
    completed: 1, rejected: 0
  };
  return {
    project_id: 'p1',
    policy: {
      accept_mode: 'approval_required', dispatchers: ['admin'],
      max_minutes: 120, max_cost_cents: 0, updated_by: 'admin',
      updated_at: new Date().toISOString(), note: ''
    },
    orders,
    counts,
    worker_roles: [
      { value: 'recon', label: '侦察' }, { value: 'web', label: 'Web 漏洞' },
      { value: 'api', label: '接口安全' }, { value: 'business_logic', label: '业务逻辑' },
      { value: 'auth', label: '认证授权' }, { value: 'reviewer', label: '独立复核' },
      { value: 'general', label: '通用' }
    ],
    source_candidates: {
      logic_cases: [{
        id: 'case1', title: '订单越权用例', scenario: 'idor',
        conclusion: 'pending', target_ref: 'https://example.com/api/orders'
      }],
      facts: [], vulnerabilities: [], task_queues: [], deep_assessments: []
    },
    note: '工单只做编排与血缘记录，不自动攻击真实目标；主动建议恒待批准。'
  };
}

async function gotoBoard(page) {
  await page.goto('./#/projects?id=p1&tab=work-orders');
  await expect(page.getByRole('tab', { name: '挖洞工单' })).toBeVisible();
  await expect(page.locator('.skeleton-rows')).toHaveCount(0, { timeout: 15000 });
  await page.waitForTimeout(350);
}

test('看板状态列、筛选与批量批准', async ({ page }) => {
  let overview = sampleOverview();
  let bulkBody = null;
  await installAllMocks(page, {
    'GET /projects/p1/work-orders': () => overview,
    'GET /multi-agent/markdown-agents': () => ({ agents: [], dir: '' }),
    'POST /projects/p1/work-orders/bulk': (route, request) => {
      bulkBody = request.postDataJSON();
      overview = {
        ...overview,
        orders: overview.orders.map(o => bulkBody.order_ids.includes(o.id)
          ? { ...o, status: 'ready' } : o),
        counts: { ...overview.counts, pending_approval: 0, ready: 2 }
      };
      return { bulk: { succeeded: bulkBody.order_ids, failed: [] }, ...overview };
    }
  });
  await gotoBoard(page);
  await expect(page.getByText('工单看板')).toBeVisible();
  for (const label of ['待批准', '待执行', '执行中', '待复核', '完成', '拒绝']) {
    await expect(page.getByLabel(`${label}列`)).toBeVisible();
  }
  await expect(page.getByText('验证订单越权用例')).toBeVisible();
  await expect(page.getByText('主动建议', { exact: true })).toBeVisible();
  await page.screenshot({ path: join(DIR, 'work-orders-board-1440.png') });

  // 筛选：仅主动建议
  await page.getByLabel('仅主动建议').check();
  await expect(page.getByText('补测方法论阶段：注入类漏洞')).toBeVisible();
  await expect(page.getByText('验证订单越权用例')).toHaveCount(0);
  await page.getByLabel('仅主动建议').uncheck();

  // 批量批准两张待批准
  await page.getByLabel('选择工单 验证订单越权用例').check();
  await page.getByLabel('选择工单 补测方法论阶段：注入类漏洞').check();
  await expect(page.getByText('已选 2 张待批准工单')).toBeVisible();
  await page.screenshot({ path: join(DIR, 'work-orders-bulk-1440.png') });
  await page.getByRole('button', { name: '批量批准' }).click();
  await expect(page.getByText('批量批准成功 2 张')).toBeVisible();
  expect(bulkBody).toMatchObject({ action: 'approve' });
  expect(bulkBody.order_ids).toHaveLength(2);
  expect(page.__unmocked).toEqual([]);
});

test('详情血缘、流转与授权分级', async ({ page }) => {
  let overview = sampleOverview();
  let transitionBody = null;
  let policyBody = null;
  await installAllMocks(page, {
    'GET /projects/p1/work-orders': () => overview,
    'GET /multi-agent/markdown-agents': () => ({
      agents: [{ id: 'auth-agent', name: '认证智能体', filename: 'auth.md' }], dir: ''
    }),
    'POST /projects/p1/work-orders/wo1/transition': (route, request) => {
      transitionBody = request.postDataJSON();
      overview = {
        ...overview,
        orders: overview.orders.map(o => o.id === 'wo1'
          ? { ...o, status: 'ready' } : o)
      };
      return { order_id: 'wo1', ...overview };
    },
    'PUT /projects/p1/work-orders/policy': (route, request) => {
      policyBody = request.postDataJSON();
      overview = { ...overview, policy: { ...overview.policy, ...policyBody } };
      return overview;
    }
  });
  await gotoBoard(page);
  await page.getByText('验证订单越权用例').click();
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByText('血缘')).toBeVisible();
  await expect(dialog.getByText(/逻辑用例：订单越权用例/)).toBeVisible();
  await expect(dialog.getByText(/无记录（尚未开始执行）/).first()).toBeVisible();
  await expect(dialog.getByRole('button', { name: '批准', exact: true })).toBeVisible();
  await expect(dialog.getByRole('button', { name: /开始执行/ })).toHaveCount(0);
  await page.screenshot({ path: join(DIR, 'work-orders-detail-1440.png') });
  await dialog.getByRole('button', { name: '批准', exact: true }).click();
  await expect(page.getByText('批准成功')).toBeVisible();
  expect(transitionBody).toMatchObject({ action: 'approve' });
  await dialog.getByRole('button', { name: '关闭' }).last().click();

  // 执行中工单详情：独立会话可见
  await page.getByText('登录会话固定验证').click();
  await expect(page.getByRole('dialog').getByText('wo-session-1').first()).toBeVisible();
  await expect(page.getByRole('dialog').getByText(/仅本工单，不串话/)).toBeVisible();
  await page.getByRole('dialog').getByRole('button', { name: '关闭' }).last().click();

  // 授权分级：自动执行无名单被前端拦截，补名单后保存
  await page.getByRole('button', { name: '授权分级' }).click();
  const policyDialog = page.getByRole('dialog');
  await policyDialog.getByLabel(/accept 模式/).selectOption('auto_execute');
  await policyDialog.getByLabel(/派任务授权名单/).fill('');
  await policyDialog.getByRole('button', { name: '保存' }).click();
  await expect(page.getByText(/自动执行模式必须先配置派任务授权名单/)).toBeVisible();
  await policyDialog.getByLabel(/派任务授权名单/).fill('admin\noperator-a');
  await page.screenshot({ path: join(DIR, 'work-orders-policy-1440.png') });
  await policyDialog.getByRole('button', { name: '保存' }).click();
  await expect(page.getByText('授权分级已保存')).toBeVisible();
  expect(policyBody).toMatchObject({
    accept_mode: 'auto_execute', dispatchers: ['admin', 'operator-a']
  });
  expect(page.__unmocked).toEqual([]);
});

test('新建工单转来源与主动建议', async ({ page }) => {
  let overview = sampleOverview();
  let createBody = null;
  await installAllMocks(page, {
    'GET /projects/p1/work-orders': () => overview,
    'GET /multi-agent/markdown-agents': () => ({ agents: [], dir: '' }),
    'POST /projects/p1/work-orders': (route, request) => {
      createBody = request.postDataJSON();
      overview = {
        ...overview,
        orders: [order({ id: 'wo-new', ...createBody }), ...overview.orders]
      };
      return { order_id: 'wo-new', ...overview };
    },
    'POST /projects/p1/work-orders/suggestions': () => ({
      suggestions: { created: 3, skipped_existing: 1 }, ...overview
    })
  });
  await gotoBoard(page);
  await page.getByRole('button', { name: '生成主动建议' }).click();
  await expect(page.getByText(/主动建议生成 3 张待批准工单/)).toBeVisible();

  await page.getByRole('button', { name: '新建工单' }).click();
  const dialog = page.getByRole('dialog');
  await dialog.getByLabel(/来源/).first().selectOption('logic_case');
  await dialog.getByLabel(/来源记录/).selectOption('case1');
  await expect(dialog.getByLabel(/工单标题/)).toHaveValue(/订单越权用例/);
  await dialog.getByLabel(/挖洞意图/).fill('改 id 验证归属校验，预期 403');
  await page.screenshot({ path: join(DIR, 'work-orders-create-1440.png') });
  await dialog.getByRole('button', { name: '创建工单' }).click();
  await expect(page.getByText('工单已创建')).toBeVisible();
  expect(createBody).toMatchObject({
    source_kind: 'logic_case', source_ref: 'case1'
  });
  expect(page.__unmocked).toEqual([]);
});
