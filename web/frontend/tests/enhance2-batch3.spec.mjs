/**
 * 增强第二轮第三批：源码正反方评审、PoC 对照、路由图谱、流量标记、
 * 花费预算（项目详情「评审与对照」页签）。待运行不冒充、对照判定
 * 门槛、路由导入未测、标记不含密钥、未定价如实标注。
 * 截图存 screenshots-v3/enhance2-batch3/ 供目检（含抽屉交互态）。
 */
import { mkdir } from 'node:fs/promises';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, test } from '@playwright/test';
import { installAllMocks } from './mock-all.mjs';

const DIR = fileURLToPath(
  new URL('../../../../screenshots-v3/enhance2-batch3/', import.meta.url));
test.beforeAll(async () => { await mkdir(DIR, { recursive: true }); });

function sampleOverview() {
  const now = new Date().toISOString();
  return {
    project_id: 'p1',
    candidates: [{
      id: 'cand1', project_id: 'p1', title: '订单接口未校验归属',
      location: 'src/orders.rs:42', category: 'idor', severity_hint: 'high',
      description: '按 id 查询未带 owner 条件', source_kind: 'manual',
      source_ref: '', status: 'reviewing', created_by: 'admin',
      created_at: now, updated_at: now,
      reviews: [
        {
          id: 'rev1', perspective: 'advocate', author_kind: 'human',
          author_ref: '', stance: 'supports',
          argument: '查询未带 owner 条件，改 id 可读他人订单',
          evidence_ref: 'src/orders.rs:42', run_status: 'manual',
          model_name: '', supports_verdict: true,
          created_by: 'admin', created_at: now
        },
        {
          id: 'rev2', perspective: 'skeptic', author_kind: 'agent',
          author_ref: 'reviewer-agent', stance: 'refutes', argument: '',
          evidence_ref: '', run_status: 'pending_run', model_name: '',
          supports_verdict: false, created_by: 'admin', created_at: now
        }
      ],
      verdict: null
    }],
    poc_comparisons: [{
      id: 'poc1', vulnerability_id: 'v1', title: '订单越权修复对照',
      mode: 'before_after', control_label: '修复前', experiment_label: '修复后',
      control_result: '他人订单返回 200', experiment_result: '他人订单返回 403',
      control_evidence_ref: 'ev-before', experiment_evidence_ref: 'ev-after',
      verdict: 'fixed', verdict_note: '同请求修复后被拒，修复成立',
      created_by: 'admin', created_at: now, updated_at: now
    }],
    routes: [{
      id: 'route1', method: 'GET', path: '/api/orders', kind: 'api',
      title: '订单列表', source: 'asset', source_ref: 'e1', asset_id: 'a1',
      tested_status: 'finding', tested_note: '越权发现', tested_by: 'admin',
      tested_at: now,
      findings: [{
        id: 'find1', vulnerability_id: 'v1',
        vulnerability_title: '订单越权', severity: 'high', note: '越权发现',
        created_by: 'admin', created_at: now
      }],
      created_at: now, updated_at: now
    }],
    route_candidates: {
      asset_endpoints: [{
        id: 'e2', method: 'GET', path: '/api/profile', title: '资料',
        asset_id: 'a1', host: 'example.com', domain: 'example.com'
      }],
      tool_paths: [{
        path: '/login', execution_id: 'exec1', tool_name: 'http_request',
        start_time: now
      }],
      note: '候选导入后才计覆盖'
    },
    marker: {
      enabled: true, header_name: 'X-CyberStrike-Engagement',
      marker_value: 'csai-engagement-p1-ab12cd34', note: '已与 SOC 约定过滤',
      updated_by: 'admin', updated_at: now
    },
    cost: {
      by_model: [
        {
          model: 'model-a', prompt_tokens: 1000000, completion_tokens: 500000,
          total_tokens: 1500000, model_calls: 2, priced: true,
          estimated_cents: 600, currency: 'CNY'
        },
        {
          model: 'model-unpriced', prompt_tokens: 1000, completion_tokens: 1000,
          total_tokens: 2000, model_calls: 1, priced: false,
          estimated_cents: null, currency: ''
        }
      ],
      prices: [{
        model: 'model-a', currency: 'CNY', input_cents_per_million: 200,
        output_cents_per_million: 800, note: '价目表', updated_by: 'admin',
        updated_at: now
      }],
      estimated_cents: 600, unpriced_models: ['model-unpriced'],
      unpriced_tokens: 2000,
      budget: {
        budget_cents: 500, currency: 'CNY', warn_percent: 80,
        enforcement: 'block', updated_by: 'admin', updated_at: now
      },
      status: 'over',
      existing_budgets: {
        queues: [{
          id: 'q1', title: '越权验证任务', status: 'pending',
          cost_budget_cents: 5000, cost_currency: 'CNY'
        }],
        assessments: []
      },
      note: '花费为真实 token 用量 × 配置价格表的估算，不是账单；无价格的模型标注未定价。'
    },
    vulnerabilities: [{
      id: 'v1', title: '订单越权', severity: 'high', status: 'open'
    }],
    counts: {
      candidate_count: 1, decided_count: 0, review_count: 2,
      pending_run_count: 1, poc_count: 1, route_count: 1,
      route_tested_count: 1, route_not_applicable_count: 0,
      route_finding_count: 1
    },
    note: '候选裁决须正反方双视角且记录已真实运行或人工完成，待运行不冒充已评审。'
  };
}

async function gotoLab(page) {
  await page.goto('./#/projects?id=p1&tab=engagement-lab');
  await expect(page.locator('.nav-item.active')).toBeVisible();
  await expect(page.getByRole('tab', { name: '评审与对照' })).toBeVisible();
  await expect(page.locator('.skeleton-rows')).toHaveCount(0, { timeout: 15000 });
  await page.waitForTimeout(350);
}

test('正反方评审：待运行不支撑裁决，补人工反方后可裁决', async ({ page }) => {
  let overview = sampleOverview();
  let reviewBody = null;
  let verdictBody = null;
  await installAllMocks(page, {
    'GET /projects/p1/engagement-lab': () => overview,
    'GET /multi-agent/markdown-agents': () => ({
      agents: [{ id: 'reviewer-agent', name: '评审智能体', filename: 'reviewer.md' }],
      dir: 'agents'
    }),
    'GET /skills': () => ({ skills: [{ id: 'code-review', name: '代码评审技能' }], total: 1 }),
    'POST /projects/p1/engagement-lab/candidates/cand1/reviews': (route, request) => {
      reviewBody = request.postDataJSON();
      overview = {
        ...overview,
        candidates: overview.candidates.map(c => ({
          ...c,
          reviews: [...c.reviews, {
            id: 'rev3', ...reviewBody, supports_verdict: true,
            created_by: 'admin', created_at: new Date().toISOString()
          }]
        })),
        counts: { ...overview.counts, review_count: 3 }
      };
      return { review_id: 'rev3', ...overview };
    },
    'POST /projects/p1/engagement-lab/candidates/cand1/verdict': (route, request) => {
      verdictBody = request.postDataJSON();
      overview = {
        ...overview,
        candidates: overview.candidates.map(c => ({
          ...c, status: 'decided',
          verdict: {
            id: 'verdict1', ...verdictBody, decided_by: 'admin',
            created_at: new Date().toISOString()
          }
        })),
        counts: { ...overview.counts, decided_count: 1 }
      };
      return { verdict_id: 'verdict1', ...overview };
    }
  });
  await gotoLab(page);
  await expect(page.getByText('源码扫描候选 · 正反方评审')).toBeVisible();
  await expect(page.getByText('订单接口未校验归属')).toBeVisible();
  await expect(page.getByText('待运行（未跑模型）')).toBeVisible();
  await expect(page.getByText(/反方只有待运行\/失败记录/)).toBeVisible();
  await expect(page.getByRole('button', { name: '裁决', exact: true })).toBeDisabled();
  await page.screenshot({ path: join(DIR, 'engagement-overview-1440.png') });

  await page.getByRole('button', { name: '反方评审' }).click();
  await expect(page.getByText(/未真实运行模型时请选择「待运行」/)).toBeVisible();
  await page.getByRole('dialog').getByLabel(/论据/).fill('上游网关未覆盖该路由，反驳不成立');
  await page.screenshot({ path: join(DIR, 'engagement-review-drawer-1440.png') });
  await page.getByRole('button', { name: '记录评审' }).click();
  await expect(page.getByText('评审已记录')).toBeVisible();
  expect(reviewBody).toMatchObject({
    perspective: 'skeptic', author_kind: 'human', run_status: 'manual'
  });

  await expect(page.getByRole('button', { name: '裁决', exact: true })).toBeEnabled();
  await page.getByRole('button', { name: '裁决', exact: true }).click();
  await page.getByRole('dialog').getByLabel(/裁决结论/).selectOption('confirmed');
  await page.getByRole('dialog').getByLabel(/裁决理由/)
    .fill('正方证据成立，反方网关假设已排除');
  await page.screenshot({ path: join(DIR, 'engagement-verdict-drawer-1440.png') });
  await page.getByRole('button', { name: '提交裁决' }).click();
  await expect(page.getByText('裁决已记录')).toBeVisible();
  expect(verdictBody).toMatchObject({ decision: 'confirmed' });
  await expect(page.getByText(/裁决：确认成立/)).toBeVisible();
  expect(page.__unmocked).toEqual([]);
});

test('PoC 对照判定门槛与路由导入未测', async ({ page }) => {
  let overview = sampleOverview();
  let pocBody = null;
  let importBody = null;
  await installAllMocks(page, {
    'GET /projects/p1/engagement-lab': () => overview,
    'GET /multi-agent/markdown-agents': () => ({ agents: [], dir: '' }),
    'GET /skills': () => ({ skills: [], total: 0 }),
    'POST /projects/p1/engagement-lab/poc-comparisons': (route, request) => {
      pocBody = request.postDataJSON();
      overview = {
        ...overview,
        poc_comparisons: [...overview.poc_comparisons, {
          id: 'poc2', ...pocBody, control_label: '无漏洞对照',
          experiment_label: '有漏洞实验', created_by: 'admin',
          created_at: new Date().toISOString(), updated_at: new Date().toISOString()
        }],
        counts: { ...overview.counts, poc_count: 2 }
      };
      return { poc_id: 'poc2', ...overview };
    },
    'POST /projects/p1/engagement-lab/routes/import': (route, request) => {
      importBody = request.postDataJSON();
      const now = new Date().toISOString();
      overview = {
        ...overview,
        routes: [...overview.routes, ...importBody.routes.map((r, i) => ({
          id: `route-import-${i}`, kind: r.path.startsWith('/api') ? 'api' : 'page',
          title: r.title || '', asset_id: r.asset_id || '',
          tested_status: 'untested', tested_note: '', tested_by: '',
          tested_at: '', findings: [], created_at: now, updated_at: now, ...r
        }))],
        counts: { ...overview.counts, route_count: 3 }
      };
      return { imported: importBody.routes.length, skipped: 0, ...overview };
    }
  });
  await gotoLab(page);
  await expect(page.getByText('PoC 对照运行')).toBeVisible();
  await expect(page.getByText(/对照组（修复前）：他人订单返回 200/)).toBeVisible();
  await expect(page.getByText(/实验组（修复后）：他人订单返回 403/)).toBeVisible();
  await expect(page.getByText('应用路由图谱')).toBeVisible();
  await expect(page.getByText('GET /api/orders')).toBeVisible();

  await page.getByRole('button', { name: '新建对照' }).first().click();
  await page.getByRole('dialog').getByLabel(/标题/).fill('有无漏洞对照');
  await page.getByRole('dialog').getByLabel(/对照模式/).selectOption('with_without');
  await page.getByRole('dialog').getByLabel('判定*（必填）', { exact: true }).selectOption('fixed');
  await page.getByRole('button', { name: '保存', exact: true }).click();
  await expect(page.getByText(/「已修复」判定只适用于修复前后对照/)).toBeVisible();
  await page.getByRole('dialog').getByLabel('判定*（必填）', { exact: true }).selectOption('reproduced');
  await page.getByRole('dialog').getByLabel(/对照组结果/).fill('正常账号仅见自身订单');
  await page.getByRole('dialog').getByLabel(/实验组结果/).fill('改 id 可见他人订单');
  await page.getByRole('dialog').getByLabel(/判定说明/).fill('差异仅在归属校验');
  await page.screenshot({ path: join(DIR, 'engagement-poc-drawer-1440.png') });
  await page.getByRole('button', { name: '保存', exact: true }).click();
  await expect(page.getByText('对照记录已保存')).toBeVisible();
  expect(pocBody).toMatchObject({ mode: 'with_without', verdict: 'reproduced' });

  await page.getByText('应用路由图谱').scrollIntoViewIfNeeded();
  await page.getByRole('button', { name: /导入候选/ }).click();
  await expect(page.getByText(/已导入 2 条候选路由（未测）/)).toBeVisible();
  expect(importBody.routes).toHaveLength(2);
  await expect(page.getByText('GET /api/profile')).toBeVisible();
  await expect(page.getByText('GET /login')).toBeVisible();
  await page.screenshot({ path: join(DIR, 'engagement-routes-1440.png') });
  expect(page.__unmocked).toEqual([]);
});

test('流量标记与花费预算：未定价、超预算阻断口径', async ({ page }) => {
  let overview = sampleOverview();
  let markerBody = null;
  let priceBody = null;
  await installAllMocks(page, {
    'GET /projects/p1/engagement-lab': () => overview,
    'GET /multi-agent/markdown-agents': () => ({ agents: [], dir: '' }),
    'GET /skills': () => ({ skills: [], total: 0 }),
    'PUT /projects/p1/engagement-lab/marker': (route, request) => {
      markerBody = request.postDataJSON();
      overview = {
        ...overview,
        marker: {
          ...overview.marker, enabled: markerBody.enabled,
          header_name: markerBody.header_name,
          marker_value: markerBody.marker_value, note: markerBody.note
        }
      };
      return overview;
    },
    'PUT /projects/p1/engagement-lab/model-prices': (route, request) => {
      priceBody = request.postDataJSON();
      overview = {
        ...overview,
        cost: {
          ...overview.cost, unpriced_models: [], unpriced_tokens: 0,
          by_model: overview.cost.by_model.map(row => (row.model === priceBody.model
            ? { ...row, priced: true, estimated_cents: 1, currency: 'CNY' } : row))
        }
      };
      return overview;
    }
  });
  await gotoLab(page);
  await page.getByText('流量标记头（engagement）').scrollIntoViewIfNeeded();
  await expect(page.getByText(/csai-engagement-p1-ab12cd34/)).toBeVisible();
  await expect(page.getByText('花费预估与预算')).toBeVisible();
  await expect(page.getByText(/未定价模型（不计入估算/)).toBeVisible();
  await expect(page.getByText(/当前口径为阻断/)).toBeVisible();
  await expect(page.getByText(/既有预算/)).toBeVisible();
  await page.screenshot({ path: join(DIR, 'engagement-marker-cost-1440.png') });

  await page.getByRole('button', { name: '配置标记' }).click();
  await page.getByRole('dialog').getByLabel(/标记值/).fill('my-secret-token');
  await page.getByRole('button', { name: '保存', exact: true }).click();
  await expect(page.getByText(/疑似包含凭据词汇/)).toBeVisible();
  await page.getByRole('dialog').getByLabel(/标记值/)
    .fill('csai-engagement-p1-xy99zz88');
  await page.screenshot({ path: join(DIR, 'engagement-marker-drawer-1440.png') });
  await page.getByRole('button', { name: '保存', exact: true }).click();
  await expect(page.getByText('标记配置已保存')).toBeVisible();
  expect(markerBody.marker_value).toBe('csai-engagement-p1-xy99zz88');

  await page.getByRole('button', { name: '定价', exact: true }).click();
  await page.getByRole('dialog').getByLabel(/输入价/).fill('100');
  await page.getByRole('dialog').getByLabel(/输出价/).fill('200');
  await page.screenshot({ path: join(DIR, 'engagement-price-drawer-1440.png') });
  await page.getByRole('button', { name: '保存价格' }).click();
  await expect(page.getByText(/价格已保存/)).toBeVisible();
  expect(priceBody).toMatchObject({
    model: 'model-unpriced', input_cents_per_million: 100,
    output_cents_per_million: 200
  });
  expect(page.__unmocked).toEqual([]);
});
