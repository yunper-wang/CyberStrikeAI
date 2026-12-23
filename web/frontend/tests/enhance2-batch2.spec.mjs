/**
 * 增强第二轮第二批：证据图与独立复核（项目详情「证据图」页签 +
 * 漏洞血缘全链）。能力登记/前提引用、事实版本/修订、矛盾校准、
 * 独立复核负对照与自证拦截、全链回溯明示。
 * 截图存 screenshots-v3/enhance2-batch2/ 供目检（含抽屉交互态）。
 */
import { mkdir } from 'node:fs/promises';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, test } from '@playwright/test';
import { installAllMocks } from './mock-all.mjs';

const DIR = fileURLToPath(
  new URL('../../../../screenshots-v3/enhance2-batch2/', import.meta.url));
test.beforeAll(async () => { await mkdir(DIR, { recursive: true }); });

function sampleOverview() {
  const now = new Date().toISOString();
  return {
    project_id: 'p1',
    facts: [
      {
        id: 'f-allowed', fact_key: 'auth/admin-allowed', category: 'auth',
        summary: '普通用户可访问管理接口，返回 200', body: 'GET /api/admin 200',
        confidence: 'confirmed', related_vulnerability_id: '',
        source_conversation_id: 'conv-1', execution_ids: ['exec1'], asset_ids: [],
        version_count: 2, latest_version: 2, updated_at: now
      },
      {
        id: 'f-denied', fact_key: 'auth/admin-denied', category: 'auth',
        summary: '普通用户无权限访问管理接口，返回 403', body: 'GET /api/admin 403',
        confidence: 'tentative', related_vulnerability_id: '',
        source_conversation_id: '', execution_ids: [], asset_ids: [],
        version_count: 1, latest_version: 1, updated_at: now
      },
      {
        id: 'f-base', fact_key: 'auth/baseline-user', category: 'auth',
        summary: '基线：普通用户访问自身订单正常', body: 'GET /api/orders/mine 200',
        confidence: 'confirmed', related_vulnerability_id: '',
        source_conversation_id: '', execution_ids: [], asset_ids: [],
        version_count: 1, latest_version: 1, updated_at: now
      },
      {
        id: 'f-neg', fact_key: 'auth/negative-guest', category: 'auth',
        summary: '负对照：未登录访问管理接口被拒绝', body: 'GET /api/admin 401',
        confidence: 'confirmed', related_vulnerability_id: '',
        source_conversation_id: '', execution_ids: [], asset_ids: [],
        version_count: 1, latest_version: 1, updated_at: now
      },
      {
        id: 'f-self', fact_key: 'finding/admin-idor', category: 'finding',
        summary: '管理接口越权发现', body: '原始发现记录',
        confidence: 'tentative', related_vulnerability_id: 'v1',
        source_conversation_id: '', execution_ids: [], asset_ids: [],
        version_count: 1, latest_version: 1, updated_at: now
      }
    ],
    capabilities: [{
      id: 'cap1', project_id: 'p1', kind: 'role', name: '普通用户会话',
      description: '已验证普通用户登录态，可调用管理接口', status: 'verified',
      version: 2, fact_id: 'f-allowed', fact_key: 'auth/admin-allowed',
      precondition: '会话未过期',
      evidence_refs: [
        { kind: 'fact', id: 'f-allowed', label: 'auth/admin-allowed' },
        { kind: 'execution', id: 'exec1', label: 'http_request' }
      ],
      references: [{
        id: 'ref1', capability_id: 'cap1', ref_kind: 'deep_assessment',
        ref_id: 'da-1', ref_label: '深度测评一', capability_version: 2,
        note: '前提：普通用户会话', created_by: 'admin', created_at: now
      }],
      created_by: 'admin', created_at: now, updated_at: now
    }],
    capability_references: [],
    calibrations: [{
      id: 'cal1', fact_a_id: 'f-allowed', fact_b_id: 'f-denied',
      fact_a_key: 'auth/admin-allowed', fact_b_key: 'auth/admin-denied',
      fact_a_summary: '普通用户可访问管理接口，返回 200',
      fact_b_summary: '普通用户无权限访问管理接口，返回 403',
      context_key: 'auth:auth/admin',
      reason: '同上下文断言极性相反：「auth/admin-allowed」与「auth/admin-denied」一正一反，需以基线/负对照复核校准',
      status: 'open', resolution: '', origin: 'auto',
      created_by: '', resolved_by: '', created_at: now, updated_at: now
    }],
    reviews: [],
    vulnerabilities: [{
      id: 'v1', title: '管理接口越权', severity: 'high',
      verification_status: 'pending', evidence_level: 'L2'
    }],
    available_refs: {
      task_queues: [{ id: 'q1', label: '越权验证任务', status: 'pending' }],
      deep_assessments: [{ id: 'da-1', label: '深度测评一', status: 'completed' }],
      logic_cases: [{ id: 'case1', label: '水平越权用例', status: 'draft', conclusion: 'pending' }]
    },
    counts: {
      fact_count: 5, version_count: 6, capability_count: 1,
      verified_capability_count: 1, reference_count: 1,
      open_calibrations: 1, calibration_count: 1, review_count: 0
    },
    note: '能力登记必须带可核验证据引用；矛盾检测为启发式，只生成校准待办不自动改事实；独立复核强制基线+负对照，原始发现不能自证。'
  };
}

async function gotoGraph(page) {
  await page.goto('./#/projects?id=p1&tab=evidence-graph');
  await expect(page.locator('.nav-item.active')).toBeVisible();
  await expect(page.getByRole('tab', { name: '证据图' })).toBeVisible();
  await expect(page.locator('.skeleton-rows')).toHaveCount(0, { timeout: 15000 });
  await page.waitForTimeout(350);
}

test('证据图：能力登记、前提引用与矛盾待办展示', async ({ page }) => {
  let overview = sampleOverview();
  let capabilityBody = null;
  let referenceBody = null;
  await installAllMocks(page, {
    'GET /projects/p1/evidence-graph': () => overview,
    'POST /projects/p1/evidence-graph/capabilities': (route, request) => {
      capabilityBody = request.postDataJSON();
      overview = {
        ...overview,
        capabilities: [...overview.capabilities, {
          id: 'cap2', project_id: 'p1', ...capabilityBody, version: 1,
          fact_key: 'auth/baseline-user', references: [],
          created_by: 'admin',
          created_at: new Date().toISOString(),
          updated_at: new Date().toISOString()
        }],
        counts: {
          ...overview.counts, capability_count: 2, verified_capability_count: 2
        }
      };
      return { capability_id: 'cap2', ...overview };
    },
    'POST /projects/p1/evidence-graph/capabilities/cap1/references': (route, request) => {
      referenceBody = request.postDataJSON();
      overview = {
        ...overview,
        capabilities: overview.capabilities.map(cap => (cap.id === 'cap1' ? {
          ...cap,
          references: [...cap.references, {
            id: 'ref2', capability_id: 'cap1', ...referenceBody,
            ref_label: '越权验证任务', capability_version: 2,
            created_by: 'admin', created_at: new Date().toISOString()
          }]
        } : cap)),
        counts: { ...overview.counts, reference_count: 2 }
      };
      return { reference_id: 'ref2', ...overview };
    }
  });
  await gotoGraph(page);
  await expect(page.getByText('能力登记（已验证身份 / 角色 / 接口 / 解密链）')).toBeVisible();
  await expect(page.getByText('普通用户会话', { exact: true })).toBeVisible();
  await expect(page.getByText(/深度测评「深度测评一」引用前提 v2/)).toBeVisible();
  await expect(page.getByText(/同上下文断言极性相反/)).toBeVisible();
  await expect(page.getByText('待校准', { exact: true })).toBeVisible();
  await page.screenshot({ path: join(DIR, 'evidence-graph-overview-1440.png') });

  // 登记新能力：必须选证据事实
  await page.getByRole('button', { name: '登记能力' }).first().click();
  await expect(page.getByText(/证据引用逐个核验/)).toBeVisible();
  await page.getByLabel(/能力名称/).fill('基线用户身份');
  await page.getByRole('dialog').getByLabel('证据事实')
    .selectOption('f-base');
  await page.screenshot({ path: join(DIR, 'evidence-graph-capability-drawer-1440.png') });
  await page.getByRole('button', { name: '登记', exact: true }).click();
  await expect(page.getByText('能力已登记')).toBeVisible();
  expect(capabilityBody.evidence_refs).toEqual([{ kind: 'fact', id: 'f-base', label: '' }]);
  await expect(page.getByText('基线用户身份')).toBeVisible();

  // 引用为前提：任务队列
  await page.getByRole('button', { name: '引用为前提' }).first().click();
  await expect(page.getByText(/引用记录能力当前版本 v2/)).toBeVisible();
  await page.getByRole('dialog').getByLabel('引用目标').selectOption('q1');
  await page.screenshot({ path: join(DIR, 'evidence-graph-reference-drawer-1440.png') });
  await page.getByRole('button', { name: '确认引用' }).click();
  await expect(page.getByText(/已引用为前提/)).toBeVisible();
  expect(referenceBody).toMatchObject({ ref_kind: 'task_queue', ref_id: 'q1' });
  await expect(page.getByText(/任务队列「越权验证任务」引用前提 v2/)).toBeVisible();
  expect(page.__unmocked).toEqual([]);
});

test('事实版本历史、修订校验与校准关闭', async ({ page }) => {
  let overview = sampleOverview();
  let reviseBody = null;
  let calibrationBody = null;
  const now = new Date().toISOString();
  await installAllMocks(page, {
    'GET /projects/p1/evidence-graph': () => overview,
    'GET /projects/p1/evidence-graph/facts/f-allowed/versions': () => ({
      fact_id: 'f-allowed', fact_key: 'auth/admin-allowed',
      versions: [
        {
          id: 'fv2', version: 2, fact_key: 'auth/admin-allowed', category: 'auth',
          summary: '普通用户可访问管理接口（已复核，返回 200）',
          body: 'GET /api/admin 200，响应含用户列表', confidence: 'confirmed',
          change_reason: '独立复核后补充响应细节',
          impact_scope: '影响管理接口越权结论与能力登记',
          changed_by: 'admin', created_at: now
        },
        {
          id: 'fv1', version: 1, fact_key: 'auth/admin-allowed', category: 'auth',
          summary: '普通用户可访问管理接口，返回 200', body: 'GET /api/admin 200',
          confidence: 'confirmed', change_reason: '实测确认', impact_scope: '',
          changed_by: '', created_at: now
        }
      ]
    }),
    'POST /projects/p1/evidence-graph/facts/f-allowed/revise': (route, request) => {
      reviseBody = request.postDataJSON();
      overview = {
        ...overview,
        facts: overview.facts.map(f => (f.id === 'f-allowed'
          ? { ...f, summary: reviseBody.summary, version_count: 3, latest_version: 3 }
          : f)),
        counts: { ...overview.counts, version_count: 7 }
      };
      return { revised_fact_id: 'f-allowed', new_calibrations: 0, ...overview };
    },
    'PUT /projects/p1/evidence-graph/calibrations/cal1': (route, request) => {
      calibrationBody = request.postDataJSON();
      overview = {
        ...overview,
        calibrations: overview.calibrations.map(c => ({
          ...c, status: calibrationBody.status,
          resolution: calibrationBody.resolution, resolved_by: 'admin'
        })),
        counts: { ...overview.counts, open_calibrations: 0 }
      };
      return overview;
    }
  });
  await gotoGraph(page);

  // 版本历史
  await page.getByRole('button', { name: '版本历史' }).first().click();
  await expect(page.getByText('修订原因：独立复核后补充响应细节')).toBeVisible();
  await expect(page.getByText(/影响范围：影响管理接口越权结论/)).toBeVisible();
  await page.screenshot({ path: join(DIR, 'evidence-graph-versions-drawer-1440.png') });
  await page.locator('footer').getByRole('button', { name: '关闭' }).click();

  // 修订：缺原因/影响范围前端拦截，补齐后保存
  await page.getByRole('button', { name: '修订' }).first().click();
  await page.getByRole('button', { name: '保存修订' }).click();
  await expect(page.getByText('修订事实必须填写修订原因')).toBeVisible();
  await page.getByRole('dialog').getByLabel(/修订原因/).fill('补充响应字段');
  await page.getByRole('dialog').getByLabel(/影响范围/)
    .fill('影响越权结论');
  await page.screenshot({ path: join(DIR, 'evidence-graph-revise-drawer-1440.png') });
  await page.getByRole('button', { name: '保存修订' }).click();
  await expect(page.getByText(/事实已修订/)).toBeVisible();
  expect(reviseBody).toMatchObject({
    change_reason: '补充响应字段', impact_scope: '影响越权结论'
  });

  // 校准关闭须结论
  await page.getByText('矛盾断言校准').scrollIntoViewIfNeeded();
  await page.getByRole('button', { name: '校准处理' }).click();
  await page.getByRole('button', { name: '保存校准结论' }).click();
  await expect(page.getByText('关闭校准待办必须填写校准结论')).toBeVisible();
  await page.getByRole('dialog').getByLabel(/校准结论/)
    .fill('以独立复核为准：普通用户可访问成立，403 为未登录负对照');
  await page.screenshot({ path: join(DIR, 'evidence-graph-calibration-drawer-1440.png') });
  await page.getByRole('button', { name: '保存校准结论' }).click();
  await expect(page.getByText('校准待办已处理')).toBeVisible();
  expect(calibrationBody.status).toBe('resolved');
  await expect(page.getByText('已校准', { exact: true })).toBeVisible();
  expect(page.__unmocked).toEqual([]);
});

test('独立复核负对照/自证拦截与漏洞全链血缘', async ({ page }) => {
  let overview = sampleOverview();
  let reviewBody = null;
  const now = new Date().toISOString();
  await installAllMocks(page, {
    'GET /projects/p1/evidence-graph': () => overview,
    'POST /projects/p1/evidence-graph/reviews': (route, request) => {
      reviewBody = request.postDataJSON();
      overview = {
        ...overview,
        reviews: [{
          id: 'rev1', project_id: 'p1', vulnerability_id: 'v1',
          vulnerability_title: '管理接口越权', verdict: reviewBody.verdict,
          baseline_fact_id: 'f-base', negative_control_fact_id: 'f-neg',
          baseline_fact_key: 'auth/baseline-user',
          negative_control_fact_key: 'auth/negative-guest',
          method: reviewBody.method, note: reviewBody.note, reviewer: 'admin',
          verification_status_after: 'confirmed', evidence_level_after: 'L4',
          created_at: now
        }],
        counts: { ...overview.counts, review_count: 1 }
      };
      return { review_id: 'rev1', verification_status: 'confirmed', ...overview };
    },
    'GET /vulnerabilities/v1/lineage': () => ({
      vulnerability: {
        id: 'v1', title: '管理接口越权', severity: 'high', status: 'open',
        type: 'access_control', target: 'https://example.com/api/admin',
        conversation_id: 'conv-1', project_id: 'p1', archived: false,
        verification_status: 'confirmed', evidence_level: 'L4',
        has_request_evidence: true, has_response_evidence: true, created_at: now
      },
      conversation: { id: 'conv-1', title: '示例会话', created_at: now },
      project: { id: 'p1', name: '示例项目' },
      assessment_source: {
        assessment_id: 'da-1', assessment_name: '深度测评一',
        step_id: 'step1', step_title: '验证管理接口越权', conversation_id: 'conv-1'
      },
      bound_evidence: [],
      candidate_evidence: [],
      tool_executions: [{
        id: 'exec1', tool_name: 'http_request', status: 'completed',
        start_time: now, end_time: now, conversation_id: 'conv-1',
        basis: 'same_conversation'
      }],
      attack_chain_nodes: [],
      related_facts: [{
        id: 'f-self', project_id: 'p1', fact_key: 'finding/admin-idor',
        summary: '管理接口越权发现', source_conversation_id: '', created_at: now
      }],
      assets: [],
      intents: [{
        assessment_id: 'da-1', assessment_name: '深度测评一', step_id: 'step1',
        title: '验证管理接口越权', status: 'completed',
        basis: 'assessment_source_step'
      }],
      logic_cases: [],
      capabilities: [{
        id: 'cap1', kind: 'role', name: '普通用户会话', status: 'verified',
        version: 2, fact_key: 'auth/admin-allowed',
        basis: 'referenced_by_assessment'
      }],
      independent_reviews: [{
        id: 'rev1', verdict: 'verified', method: '普通用户重放，未登录负对照',
        note: '普通用户 200，未登录 401，基线正常', reviewer: 'admin',
        baseline_fact_key: 'auth/baseline-user',
        negative_control_fact_key: 'auth/negative-guest',
        verification_status_after: 'confirmed', evidence_level_after: 'L4',
        created_at: now
      }],
      reports: [],
      report_export_available: true,
      chain: [
        { key: 'vulnerability', label: '漏洞', found: true, count: 1 },
        { key: 'intent_case', label: '意图/用例', found: true, count: 1 },
        { key: 'fact_capability', label: '事实/能力', found: true, count: 2 },
        { key: 'tool_execution', label: '工具执行', found: true, count: 1 },
        { key: 'conversation', label: '会话', found: true, count: 1 },
        { key: 'report', label: '报告', found: false, count: 0 }
      ],
      evidence_binding: {
        bound_count: 0, has_inline_request_response: true,
        boundary: '流量留痕仅覆盖经平台记录的请求响应；未绑定即显示未绑定。'
      }
    })
  });
  await gotoGraph(page);
  await page.getByText('独立复核（负对照强制）').scrollIntoViewIfNeeded();
  await page.getByRole('button', { name: '发起复核' }).first().click();
  await expect(page.getByText(/原始发现不能自证/).first()).toBeVisible();
  await page.getByRole('dialog').getByLabel('复核漏洞').selectOption('v1');
  // 用原始发现事实作基线 → 前端拦截
  await page.getByRole('dialog').getByLabel('基线事实').selectOption('f-self');
  await page.getByRole('dialog').getByLabel('负对照事实').selectOption('f-neg');
  await page.getByRole('dialog').getByLabel(/复核说明/).fill('尝试自证');
  await page.getByRole('button', { name: '提交复核结论' }).click();
  await expect(page.getByText(/原始发现不能自证：基线事实/)).toBeVisible();
  // 改用独立基线后提交成功
  await page.getByRole('dialog').getByLabel('基线事实').selectOption('f-base');
  await page.getByRole('dialog').getByLabel(/复核说明/)
    .fill('普通用户 200 用户列表，未登录 401，基线自身订单正常');
  await page.screenshot({ path: join(DIR, 'evidence-graph-review-drawer-1440.png') });
  await page.getByRole('button', { name: '提交复核结论' }).click();
  await expect(page.getByText(/独立复核已记录：已验证/)).toBeVisible();
  expect(reviewBody).toMatchObject({
    vulnerability_id: 'v1', verdict: 'verified',
    baseline_fact_id: 'f-base', negative_control_fact_id: 'f-neg'
  });
  await expect(page.getByText(/验证状态 → confirmed · L4/)).toBeVisible();

  // 漏洞详情全链血缘：报告无记录明示
  await page.goto('./#/vulnerabilities?id=v1');
  await expect(page.locator('.nav-item.active')).toBeVisible();
  await page.waitForTimeout(600);
  const panel = page.locator('section[aria-label="血缘与证据绑定"]');
  await panel.scrollIntoViewIfNeeded();
  await expect(panel.getByText('意图/用例 1')).toBeVisible();
  await expect(panel.getByText('报告 无记录')).toBeVisible();
  await expect(panel.getByText(/测评步骤直连/)).toBeVisible();
  await expect(panel.getByText(/测评引用为前提/)).toBeVisible();
  await expect(panel.getByText(/报告：无记录/)).toBeVisible();
  await page.screenshot({ path: join(DIR, 'evidence-graph-lineage-chain-1440.png') });
  expect(page.__unmocked).toEqual([]);
});
