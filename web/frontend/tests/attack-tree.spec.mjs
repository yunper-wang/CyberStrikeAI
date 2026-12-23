/**
 * 攻击任务树/实证门/执行纪律：树形层级、覆盖口径、阻断清单、
 * 八阶段清单、RoE 只读、回执与卡死检测。截图存 screenshots-v3/attack-tree/。
 */
import { mkdir } from 'node:fs/promises';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, test } from '@playwright/test';
import { installAllMocks } from './mock-all.mjs';

const DIR = fileURLToPath(
  new URL('../../../../screenshots-v3/attack-tree/', import.meta.url));
test.beforeAll(async () => { await mkdir(DIR, { recursive: true }); });

function sampleOverview() {
  const now = new Date().toISOString();
  return {
    project_id: 'p1',
    nodes: [
      {
        id: 'n1', parent_id: '', title: '订单接口攻击面',
        objective: '确认订单接口授权边界', acceptance: '子节点全部有结论',
        status: 'in_progress', source_kind: 'manual', source_ref: '',
        source_label: '', result_note: '', created_by: 'admin',
        created_at: now, updated_at: now
      },
      {
        id: 'n2', parent_id: 'n1', title: '越权读他人订单',
        objective: '改 id 是否可读他人订单', acceptance: '负对照 403',
        status: 'disproven', source_kind: 'vulnerability', source_ref: 'v2',
        source_label: '待验证越权', result_note: '负对照 403，证据 ev1',
        created_by: 'admin', created_at: now, updated_at: now
      },
      {
        id: 'n3', parent_id: 'n1', title: '订单导出接口',
        objective: '导出是否越权', acceptance: '负对照 403',
        status: 'unexplored', source_kind: 'manual', source_ref: '',
        source_label: '', result_note: '', created_by: 'admin',
        created_at: now, updated_at: now
      }
    ],
    coverage: {
      total: 3, unexplored: 1, in_progress: 1, completed: 0, disproven: 1,
      not_applicable: 0, concluded: 1, denominator: 3, coverage_percent: 33.3,
      note: '覆盖率诚实口径'
    },
    opplan: [{
      node_id: 'n1', title: '订单接口攻击面',
      objective: '确认订单接口授权边界', acceptance: '子节点全部有结论',
      status: 'in_progress',
      children: {
        total: 2, concluded: 1, denominator: 2, not_applicable: 0,
        coverage_percent: 50
      }
    }],
    verification_checks: [{
      id: 'chk1', subject_kind: 'vulnerability', subject_id: 'v1',
      stage: 'discovered', stage_label: '发现', status: 'passed',
      note: '证据 ev1', evidence_ref: 'ev1', checked_by: 'admin',
      checked_at: now
    }],
    gate: {
      total: 2, report_ready_count: 1, blocked_count: 1,
      blocked: [{
        id: 'v2', title: '待验证越权', severity: 'medium',
        verification_status: 'pending', evidence_level: 'L1',
        blockers: ['验证状态为「待验证」，未完成复现确认（no exploit no report）',
          '证据等级 L1 未达 L3（可复现 PoC）']
      }],
      checklist: ['已复现确认（verification_status=confirmed）',
        '证据等级 >= L3（可复现 PoC）'],
      note: 'no exploit no report：报告正文与 SARIF 仅收已复现确认且证据>=L3。',
      ci_gate: {
        result: 'fail', suggested_exit_code: 1,
        explanation: '存在已复现确认且证据>=L3 的报告级发现，门禁失败',
        report_ready_count: 1, pending_verification_count: 1,
        open_tree_node_count: 2
      }
    },
    vulnerabilities: [
      {
        id: 'v1', title: '已确认注入', severity: 'high',
        verification_status: 'confirmed', evidence_level: 'L3',
        report_ready: true
      },
      {
        id: 'v2', title: '待验证越权', severity: 'medium',
        verification_status: 'pending', evidence_level: 'L1',
        report_ready: false
      }
    ],
    source_candidates: {
      work_orders: [{ id: 'wo1', title: '验证订单越权', status: 'running' }],
      logic_cases: [], facts: []
    },
    receipts: [{
      id: 'r1', source: 'recorded', tool_name: 'http_request',
      summary: '负对照请求', status: 'completed',
      command_hash: 'a'.repeat(64), receipt_hash: 'b'.repeat(64),
      policy_version: 'pv-0123456789abcdef', operator: 'admin',
      created_at: now
    }],
    derived_receipts: [{
      id: 'te1', source: 'tool_execution', tool_name: 'http_request',
      status: 'completed', command_hash: 'c'.repeat(64),
      receipt_hash: 'd'.repeat(64), policy_version: 'pv-0123456789abcdef',
      policy_version_note: '存量执行无当时策略快照，此为当前策略指纹',
      operator: 'admin', created_at: now
    }],
    stuck_alerts: [{
      id: 's1', tool_name: 'http_request', repeat_count: 5, threshold: 5,
      arguments_hash: 'e'.repeat(64), mentor_order_id: 'wo-mentor',
      created_by: 'admin', created_at: now
    }],
    stuck_threshold_default: 5,
    roe: {
      read_only: true, targets: ['127.0.0.1'], exclude: ['10.0.0.9'],
      notes: '仅授权窗口', strict_targets: false, noise_profile: '',
      accept_mode: 'approval_required', dispatchers: ['admin'],
      budget_caps: {
        max_rounds: 10, max_tokens: 100000, max_minutes: 120,
        max_cost_cents: 0
      },
      separate_approver: false, policy_version: 'pv-0123456789abcdef',
      updated_by: 'admin', updated_at: now,
      note: 'RoE 只读：授权范围在项目设置修改。'
    },
    note: '任务树/实证门/执行纪律只做编排、门禁与记账，不自动攻击真实目标。'
  };
}

async function gotoPanel(page) {
  await page.goto('./#/projects?id=p1&tab=attack-tree');
  await expect(page.getByRole('tab', { name: '攻击任务树' })).toBeVisible();
  await expect(page.locator('.skeleton-rows')).toHaveCount(0, { timeout: 15000 });
  await page.waitForTimeout(350);
}

test('任务树层级、覆盖口径与节点流转', async ({ page }) => {
  let overview = sampleOverview();
  let transitionBody = null;
  await installAllMocks(page, {
    'GET /projects/p1/pentest-ops': () => overview,
    'POST /projects/p1/pentest-ops/attack-tree/nodes/n3/transition':
      (route, request) => {
        transitionBody = request.postDataJSON();
        overview = {
          ...overview,
          nodes: overview.nodes.map(n => n.id === 'n3'
            ? { ...n, status: 'in_progress' } : n)
        };
        return { node_id: 'n3', ...overview };
      }
  });
  await gotoPanel(page);
  await expect(page.getByText('攻击任务树（OPPLAN）')).toBeVisible();
  await expect(page.getByText('订单接口攻击面').first()).toBeVisible();
  await expect(page.getByText('越权读他人订单')).toBeVisible();
  await expect(page.getByText(/覆盖 33\.3%/).first()).toBeVisible();
  await expect(page.getByText('已证伪').first()).toBeVisible();
  await page.screenshot({ path: join(DIR, 'attack-tree-1440.png') });

  await page.getByLabel('节点 订单导出接口')
    .getByRole('button', { name: '详情/流转' }).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByRole('button', { name: '置进行中' })).toBeVisible();
  await expect(dialog.getByRole('button', { name: '置已完成' })).toHaveCount(0);
  await page.waitForTimeout(450);
  await page.screenshot({ path: join(DIR, 'attack-tree-node-1440.png') });
  await dialog.getByRole('button', { name: '置进行中' }).click();
  await expect(page.getByText('节点已置「进行中」')).toBeVisible();
  expect(transitionBody).toMatchObject({ status: 'in_progress' });
  expect(page.__unmocked).toEqual([]);
});

test('实证门阻断清单、八阶段清单与 SARIF 导出', async ({ page }) => {
  const overview = sampleOverview();
  let checkBody = null;
  await installAllMocks(page, {
    'GET /projects/p1/pentest-ops': () => overview,
    'GET /projects/p1/pentest-ops/sarif': () => ({
      filename: 'cyberstrikeai-p1.sarif', result_count: 1,
      sarif: { version: '2.1.0', runs: [{ results: [{ ruleId: 'sqli' }] }] },
      summary: overview.gate
    }),
    'POST /projects/p1/pentest-ops/verification-checks': (route, request) => {
      checkBody = request.postDataJSON();
      return overview;
    }
  });
  await gotoPanel(page);
  await expect(page.getByText('实证门（no exploit no report）')).toBeVisible();
  await expect(page.getByText(/未达 L3/).first()).toBeVisible();
  await expect(page.getByText(/门禁失败/).first()).toBeVisible();

  await page.getByLabel('验证主体', { exact: true }).selectOption('v1');
  await expect(page.getByText('负对照', { exact: true })).toBeVisible();
  await expect(page.getByText('已通过').first()).toBeVisible();
  await page.getByText('八阶段可利用性验证清单').scrollIntoViewIfNeeded();
  await page.waitForTimeout(300);
  await page.screenshot({ path: join(DIR, 'attack-tree-gate-1440.png') });

  const downloadPromise = page.waitForEvent('download');
  await page.getByRole('button', { name: '导出 SARIF 2.1.0' }).click();
  const download = await downloadPromise;
  expect(download.suggestedFilename()).toBe('cyberstrikeai-p1.sarif');
  await expect(page.getByText(/SARIF 已导出：1 条/)).toBeVisible();

  await page.getByRole('button', { name: '登记阶段结论' }).click();
  const dialog = page.getByRole('dialog');
  await dialog.getByLabel(/阶段/).selectOption('reachable');
  await dialog.getByLabel(/说明/).fill('授权目标可达，响应 200');
  await page.waitForTimeout(450);
  await page.screenshot({ path: join(DIR, 'attack-tree-check-1440.png') });
  await dialog.getByRole('button', { name: '登记', exact: true }).click();
  await expect(page.getByText('阶段结论已登记')).toBeVisible();
  expect(checkBody).toMatchObject({
    subject_kind: 'vulnerability', subject_id: 'v1', stage: 'reachable'
  });
  expect(page.__unmocked).toEqual([]);
});

test('RoE 只读、回执与卡死检测', async ({ page }) => {
  const overview = sampleOverview();
  await installAllMocks(page, {
    'GET /projects/p1/pentest-ops': () => overview,
    'POST /projects/p1/pentest-ops/stuck-scan': () => ({
      stuck_scan: {
        threshold: 5, groups_over_threshold: 1, alerts_created: 0,
        mentor_orders_created: 0, skipped_existing: 1
      },
      ...overview
    })
  });
  await gotoPanel(page);
  await expect(page.getByText('RoE 只读视图')).toBeVisible();
  await expect(page.getByText(/127\.0\.0\.1/).first()).toBeVisible();
  await expect(page.getByText(/同参数重复 5 次/)).toBeVisible();
  await expect(page.getByText(/pv-0123456789abcdef/).first()).toBeVisible();
  await expect(page.getByText(/负对照请求/)).toBeVisible();
  await page.getByText('执行纪律（RoE 只读 / 回执 / 卡死检测）').scrollIntoViewIfNeeded();
  await page.waitForTimeout(300);
  await page.screenshot({ path: join(DIR, 'attack-tree-discipline-1440.png') });
  await page.getByRole('button', { name: '运行卡死检测' }).click();
  await expect(page.getByText(/卡死检测：超阈值组 1/)).toBeVisible();
  expect(page.__unmocked).toEqual([]);
});
