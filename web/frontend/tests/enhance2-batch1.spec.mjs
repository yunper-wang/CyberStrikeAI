/**
 * 增强第二轮第一批：业务逻辑挖洞（项目详情「业务逻辑」页签）。
 * 链路建模（接口/角色/状态/关系 + 候选建议加入）、按场景生成假设用例、
 * 回填实际与结论、检查清单标记与覆盖、转任务/转深度测评意图。
 * 截图存 screenshots-v3/enhance2-batch1/ 供目检（含抽屉交互态）。
 */
import { mkdir } from 'node:fs/promises';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, test } from '@playwright/test';
import { installAllMocks } from './mock-all.mjs';

const DIR = fileURLToPath(
  new URL('../../../../screenshots-v3/enhance2-batch1/', import.meta.url));
test.beforeAll(async () => { await mkdir(DIR, { recursive: true }); });

const SCENARIOS = [
  ['privilege_escalation', '越权访问'],
  ['flow_bypass', '流程绕过'],
  ['amount_tampering', '金额数量篡改'],
  ['duplicate_submit', '重复提交与竞态'],
  ['state_tampering', '状态篡改'],
  ['tenant_isolation', '多租户隔离']
];

function sampleOverview() {
  const now = new Date().toISOString();
  return {
    project_id: 'p1',
    flows: [{
      id: 'flow1', project_id: 'p1', name: '下单支付',
      description: '下单到支付完成', created_by: 'admin',
      created_at: now, updated_at: now,
      nodes: [
        { id: 'n1', flow_id: 'flow1', kind: 'endpoint', name: '支付', method: 'POST', path: '/api/orders/{id}/pay', asset_id: 'a1', role_name: '', state_name: '', description: '', source: 'asset', source_ref: 'e1', sort_order: 0, created_at: now, updated_at: now },
        { id: 'n2', flow_id: 'flow1', kind: 'role', name: '普通用户', method: '', path: '', asset_id: '', role_name: '普通用户', state_name: '', description: '', source: 'manual', source_ref: '', sort_order: 0, created_at: now, updated_at: now },
        { id: 'n3', flow_id: 'flow1', kind: 'state', name: '待支付', method: '', path: '', asset_id: '', role_name: '', state_name: '待支付', description: '', source: 'manual', source_ref: '', sort_order: 0, created_at: now, updated_at: now },
        { id: 'n4', flow_id: 'flow1', kind: 'state', name: '已支付', method: '', path: '', asset_id: '', role_name: '', state_name: '已支付', description: '', source: 'manual', source_ref: '', sort_order: 0, created_at: now, updated_at: now }
      ],
      edges: [
        { id: 'edge1', flow_id: 'flow1', source_node_id: 'n2', target_node_id: 'n1', relation: 'allows', condition_text: '订单归属本人', created_at: now },
        { id: 'edge2', flow_id: 'flow1', source_node_id: 'n3', target_node_id: 'n4', relation: 'transitions', condition_text: '支付成功回调', created_at: now }
      ]
    }],
    cases: [{
      id: 'case1', project_id: 'p1', flow_id: 'flow1',
      scenario: 'privilege_escalation', scenario_name: '越权访问',
      title: '水平越权：替换他人对象标识访问 链路「下单支付」',
      hypothesis: '服务端只校验登录态、不校验对象归属',
      expected: '替换为他人对象 ID 时返回拒绝',
      actual: '', conclusion: 'pending', status: 'draft',
      target_ref: 'POST /api/orders/{id}/pay', role_context: '普通用户A',
      converted_ref: '', created_by: 'admin', created_at: now, updated_at: now
    }],
    scenarios: SCENARIOS.map(([key, name]) => ({
      key, name, description: `${name}场景`, template_count: 2
    })),
    checklist: SCENARIOS.map(([key, name]) => ({
      key, name, description: `${name}检查`, case_count: key === 'privilege_escalation' ? 1 : 0,
      confirmed_count: 0, pending_count: key === 'privilege_escalation' ? 1 : 0,
      items: [1, 2, 3].map(i => ({
        item_key: `${key}_item${i}`, label: `${name}检查条目${i}`,
        status: 'untested', note: '', marked_by: '', marked_at: ''
      }))
    })),
    coverage: {
      total_items: 18, applicable_items: 18, covered_items: 0,
      untested_items: 18, not_applicable_items: 0, issue_found_items: 0,
      coverage_percent: 0, flow_count: 1, node_count: 4, edge_count: 2,
      case_count: 1, confirmed_cases: 0, pending_cases: 1
    },
    derived: {
      asset_endpoints: [{
        id: 'e2', method: 'POST', path: '/api/orders', title: '下单',
        asset_id: 'a1', host: 'example.com', domain: 'example.com', port: 443,
        protocol: 'https', business_system: '订单系统'
      }],
      assets: [], fact_paths: [{ path: '/api/coupons', fact_id: 'f1', fact_key: 'business:coupon', category: 'business', summary: '优惠券' }],
      tool_paths: [], fact_count: 1, tool_execution_count: 1,
      note: '候选来自资产端点、项目事实与工具执行记录的启发式提取，仅供人工确认后加入链路；未确认不计入建模覆盖。'
    }
  };
}

async function gotoBiz(page) {
  await page.goto('./#/projects?id=p1&tab=business-logic');
  await expect(page.locator('.nav-item.active')).toBeVisible();
  await expect(page.getByRole('tab', { name: '业务逻辑' })).toBeVisible();
  await expect(page.locator('.skeleton-rows')).toHaveCount(0, { timeout: 15000 });
  await page.waitForTimeout(350);
}

test('业务逻辑页签：链路建模、候选加入与关系展示', async ({ page }) => {
  let overview = sampleOverview();
  let nodeBody = null;
  await installAllMocks(page, {
    'GET /projects/p1/business-logic': () => overview,
    'POST /projects/p1/business-logic/flows/flow1/nodes': (route, request) => {
      nodeBody = request.postDataJSON();
      overview = {
        ...overview,
        flows: overview.flows.map(f => ({
          ...f,
          nodes: [...f.nodes, {
            id: 'n5', flow_id: 'flow1', ...nodeBody,
            created_at: new Date().toISOString(), updated_at: new Date().toISOString()
          }]
        }))
      };
      return { id: 'n5', overview };
    }
  });
  await gotoBiz(page);
  await expect(page.getByText('业务链路建模')).toBeVisible();
  await expect(page.getByText('下单支付（4 节点）')).toBeVisible();
  await expect(page.getByText('普通用户 —允许访问→ 支付（条件：订单归属本人）')).toBeVisible();
  await expect(page.getByText('待支付 —流转到→ 已支付（条件：支付成功回调）')).toBeVisible();
  await expect(page.getByText(/未测不计覆盖/)).toBeVisible();
  await page.screenshot({ path: join(DIR, 'business-logic-overview-1440.png') });

  // 候选建议展开并加入链路（人工确认）
  await page.getByText(/候选接口建议/).click();
  await expect(page.getByText(/POST \/api\/orders/)).toBeVisible();
  await page.getByRole('button', { name: '加入链路' }).first().click();
  await expect(page.getByText(/候选来自资产端点，确认内容无误/)).toBeVisible();
  await page.screenshot({ path: join(DIR, 'business-logic-node-drawer-1440.png') });
  await page.getByRole('button', { name: '添加', exact: true }).click();
  await expect(page.getByText('节点已加入链路')).toBeVisible();
  expect(nodeBody).toMatchObject({
    kind: 'endpoint', path: '/api/orders', source: 'asset'
  });
  expect(page.__unmocked).toEqual([]);
});

test('假设用例：按场景生成、回填结论与清单覆盖', async ({ page }) => {
  let overview = sampleOverview();
  let generateBody = null;
  let checkBody = null;
  await installAllMocks(page, {
    'GET /projects/p1/business-logic': () => overview,
    'POST /projects/p1/business-logic/cases/generate': (route, request) => {
      generateBody = request.postDataJSON();
      const now = new Date().toISOString();
      overview = {
        ...overview,
        cases: [...overview.cases, {
          id: 'case2', project_id: 'p1', flow_id: 'flow1',
          scenario: 'flow_bypass', scenario_name: '流程绕过',
          title: '流程跳步：跳过前置步骤直达 链路「下单支付」',
          hypothesis: '服务端不校验流程所处阶段', expected: '未满足前置条件时拒绝',
          actual: '', conclusion: 'pending', status: 'draft',
          target_ref: '', role_context: '', converted_ref: '',
          created_by: 'admin', created_at: now, updated_at: now
        }],
        coverage: { ...overview.coverage, case_count: 2, pending_cases: 2 }
      };
      return { created: 1, skipped: 11, overview };
    },
    'PUT /projects/p1/business-logic/cases/case1': (route, request) => {
      const body = request.postDataJSON();
      overview = {
        ...overview,
        cases: overview.cases.map(c => (c.id === 'case1' ? { ...c, ...body } : c)),
        coverage: { ...overview.coverage, confirmed_cases: 1, pending_cases: 1 }
      };
      return overview;
    },
    'PUT /projects/p1/business-logic/checklist': (route, request) => {
      checkBody = request.postDataJSON();
      overview = {
        ...overview,
        checklist: overview.checklist.map(s => (s.key === checkBody.scenario
          ? {
            ...s,
            items: s.items.map(i => (i.item_key === checkBody.item_key
              ? { ...i, status: checkBody.status, note: checkBody.note, marked_by: 'admin' }
              : i))
          }
          : s)),
        coverage: {
          ...overview.coverage, covered_items: 1, untested_items: 17,
          issue_found_items: 1, coverage_percent: 6
        }
      };
      return overview;
    }
  });
  await gotoBiz(page);

  // 按场景生成
  await page.getByRole('button', { name: '按场景生成' }).first().click();
  await expect(page.getByText(/生成不算测过/)).toBeVisible();
  await page.screenshot({ path: join(DIR, 'business-logic-generate-drawer-1440.png') });
  await page.getByRole('button', { name: '生成用例' }).click();
  await expect(page.getByText(/流程跳步/)).toBeVisible();
  expect(generateBody.scenarios).toHaveLength(6);

  // 回填：无实际结果给确认结论时前端提示
  await page.getByRole('button', { name: '编辑/回填' }).first().click();
  await page.getByRole('dialog').getByLabel(/结论/).selectOption('confirmed');
  await expect(page.getByText('给出结论前必须填写实际结果')).toBeVisible();
  await page.getByRole('dialog').getByLabel(/实际结果/).fill('替换他人订单 ID 返回 200 与他人订单详情');
  await page.screenshot({ path: join(DIR, 'business-logic-case-drawer-1440.png') });
  await page.getByRole('button', { name: '保存', exact: true }).click();
  await expect(page.getByText('用例已保存')).toBeVisible();
  await expect(page.locator('.tag', { hasText: '已确认问题' }).first()).toBeVisible();

  // 清单标记发现问题后覆盖更新
  await page.getByText('逻辑漏洞检查清单与覆盖').scrollIntoViewIfNeeded();
  await page.getByRole('button', { name: '标记' }).first().click();
  await page.getByRole('dialog').getByLabel(/状态/).selectOption('issue_found');
  await page.getByRole('dialog').getByLabel(/说明/).fill('见已确认越权用例');
  await page.getByRole('button', { name: '保存标记' }).click();
  await expect(page.getByText('清单标记已保存')).toBeVisible();
  await expect(page.getByText(/覆盖 1 \/ 适用 18 项/).first()).toBeVisible();
  expect(checkBody).toMatchObject({ status: 'issue_found' });
  await page.screenshot({ path: join(DIR, 'business-logic-checklist-1440.png') });
  expect(page.__unmocked).toEqual([]);
});

test('用例转深度测评意图：选测评并携带假设文本', async ({ page }) => {
  let overview = sampleOverview();
  let intentBody = null;
  await installAllMocks(page, {
    'GET /projects/p1/business-logic': () => overview,
    'PUT /projects/p1/business-logic/cases/case1': (route, request) => {
      const body = request.postDataJSON();
      overview = {
        ...overview,
        cases: overview.cases.map(c => (c.id === 'case1' ? { ...c, ...body } : c))
      };
      return overview;
    }
  });
  await page.route('**/api/deep-assessments/*/control/add_intent', async route => {
    intentBody = route.request().postDataJSON();
    await route.fulfill({
      status: 200, contentType: 'application/json',
      body: JSON.stringify({ task: { id: 'da-1', revision: 4 } })
    });
  });
  await gotoBiz(page);
  await page.getByRole('button', { name: '转深度测评' }).first().click();
  await expect(page.getByText(/授权范围校验照常生效/)).toBeVisible();
  await page.getByLabel(/深度测评.*必填/).selectOption('da-1');
  await page.screenshot({ path: join(DIR, 'business-logic-convert-deep-1440.png') });
  await page.getByRole('button', { name: '加入意图' }).click();
  await expect(page.getByText('已转深度测评意图')).toBeVisible();
  expect(intentBody.intent_title).toContain('业务逻辑验证');
  expect(intentBody.intent_instruction).toContain('假设：');
  expect(intentBody.intent_instruction).toContain('无实际证据不得下确认结论');
  await expect(page.getByRole('button', { name: '查看测评' })).toBeVisible();
});

test('已删队列：查看任务显示中文提示，不裸露英文', async ({ page }) => {
  const overview = sampleOverview();
  overview.cases[0] = {
    ...overview.cases[0], status: 'converted_task', converted_ref: 'deleted-queue'
  };
  await installAllMocks(page, {
    'GET /projects/p1/business-logic': () => overview
  });
  await page.route('**/api/batch-tasks/deleted-queue', async route => {
    await route.fulfill({
      status: 404, contentType: 'application/json',
      body: JSON.stringify({ error: 'batch queue not found' })
    });
  });
  await gotoBiz(page);
  await expect(page.getByText('已转任务').first()).toBeVisible();
  await page.getByRole('button', { name: '查看任务' }).click();
  await expect(page.getByText(/该任务队列已删除或不存在/)).toBeVisible();
  await expect(page.getByText(/batch queue not found/)).toHaveCount(0);
  await page.screenshot({
    path: join(DIR, 'business-logic-deleted-queue-1440.png')
  });
});
