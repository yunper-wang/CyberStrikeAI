/**
 * 增强第三批：方法论覆盖与血缘。
 * 仪表盘 22 阶段清单（测过/未测/不适用 + 人工标记）、漏洞详情血缘回溯
 * 与证据绑定/解除/查看、攻击链节点跳转。截图存
 * screenshots-v3/enhance-batch3/ 供目检。
 */
import { mkdir } from 'node:fs/promises';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, test } from '@playwright/test';
import { installAllMocks } from './mock-all.mjs';
import { coverageSample } from './mock-group2.mjs';

const DIR = fileURLToPath(
  new URL('../../../../screenshots-v3/enhance-batch3/', import.meta.url));
test.beforeAll(async () => { await mkdir(DIR, { recursive: true }); });

async function goto(page, id) {
  await page.goto(`./#/${id}`);
  await expect(page.locator('.nav-item.active')).toBeVisible();
  await expect(page.locator('.skeleton-rows')).toHaveCount(0, { timeout: 15000 });
  await page.waitForTimeout(350);
}

test('仪表盘：22 阶段覆盖清单与不适用人工标记', async ({ page }) => {
  let coverage = coverageSample();
  let markBody = null;
  await installAllMocks(page, {
    'GET /methodology/coverage': () => coverage,
    'PUT /methodology/coverage/marks': (route, request) => {
      markBody = request.postDataJSON();
      coverage = {
        ...coverage,
        stages: coverage.stages.map(stage => (stage.key === markBody.stage_key
          ? {
            ...stage,
            status: markBody.not_applicable ? 'not_applicable' : 'untested',
            not_applicable_reason: markBody.reason || '',
            marked_by: markBody.not_applicable ? 'admin' : '',
            marked_at: markBody.not_applicable ? new Date().toISOString() : ''
          }
          : stage))
      };
      coverage.not_applicable = coverage.stages
        .filter(s => s.status === 'not_applicable').length;
      coverage.untested = coverage.stages.filter(s => s.status === 'untested').length;
      return coverage;
    }
  });
  await goto(page, 'dashboard');
  const card = page.locator('section[aria-label="方法论覆盖"]');
  await expect(card.getByText('方法论覆盖清单（22 阶段）')).toBeVisible();
  await expect(card.getByText(/测过 3 \/ 适用 21 阶段/)).toBeVisible();
  await expect(card.getByText('目标与资产侦察', { exact: true })).toBeVisible();
  await expect(card.getByText('报告与复测', { exact: true })).toBeVisible();
  await expect(card.getByText(/无记录即未测/)).toBeVisible();
  await expect(card.getByText(/仍有 18 个阶段未测/)).toBeVisible();
  await expect(card.getByText(/不适用说明：示例目标无文件上传功能/)).toBeVisible();
  await card.scrollIntoViewIfNeeded();
  await page.screenshot({ path: join(DIR, 'dashboard-coverage-light-1440.png') });

  // 未测阶段标记不适用：必须填说明
  const ssrfRow = card.locator('div').filter({ hasText: 'SSRF 与请求伪造' }).last();
  await ssrfRow.getByRole('button', { name: '标记不适用' }).click();
  const confirm = card.getByRole('button', { name: '确认不适用' });
  await expect(confirm).toBeDisabled();
  await card.getByLabel(/SSRF 与请求伪造.*不适用说明/)
    .fill('目标无服务端请求功能');
  await confirm.click();
  await expect(page.getByText(/已标记为不适用/)).toBeVisible();
  expect(markBody).toMatchObject({
    stage_key: 'ssrf', not_applicable: true, reason: '目标无服务端请求功能'
  });
  await expect(card.getByText(/不适用说明：目标无服务端请求功能/)).toBeVisible();
  expect(page.__unmocked).toEqual([]);
});

test('漏洞详情：血缘回溯、证据查看/绑定/解除与未绑定明示', async ({ page }) => {
  const now = new Date().toISOString();
  let bound = [{
    id: 'ev-1', kind: 'http', source: 'http_request', method: 'GET',
    url: 'https://example.com/search?q=example', status: 200, duration_ms: 120,
    truncated: false, sha256: 'abc123', created_at: now,
    conversation_id: 'conv-1', project_id: 'p1', execution_id: 'exec1',
    role: 'proof', note: '示例证明证据'
  }];
  let candidates = [{
    id: 'ev2', kind: 'http', source: 'http_request', method: 'GET',
    url: 'https://example.com/search?q=baseline', status: 200, created_at: now,
    conversation_id: 'conv-1', project_id: 'p1', execution_id: '',
    bindable: true, supporting_only: false
  }];
  const lineage = () => ({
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
    bound_evidence: bound,
    candidate_evidence: candidates,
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
      bound_count: bound.length, has_inline_request_response: true,
      boundary: '流量留痕仅覆盖经平台 HTTP 工具/证据导入且已记录的请求响应；未绑定即显示未绑定，不代表已全量留痕。'
    }
  });
  await installAllMocks(page, {
    'GET /vulnerabilities/v1/lineage': () => lineage(),
  });
  // bind/unbind 被 group4 模式路由遮蔽，场景内拦截维护绑定状态
  await page.route('**/api/evidence/*/bind*', async route => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
    if (request.method() === 'POST' && path.endsWith('/evidence/ev2/bind')) {
      const body = request.postDataJSON();
      const record = candidates.find(c => c.id === 'ev2');
      bound = [...bound, { ...record, role: body.role, note: body.note || '' }];
      candidates = [];
      return route.fulfill({ status: 200, contentType: 'application/json',
        body: JSON.stringify({ success: true }) });
    }
    if (request.method() === 'DELETE') {
      const id = path.split('/').at(-2);
      bound = bound.filter(r => r.id !== id);
      return route.fulfill({ status: 200, contentType: 'application/json',
        body: JSON.stringify({ success: true, removed: 1 }) });
    }
    return route.fallback();
  });
  await goto(page, 'vulnerabilities?id=v1');
  const drawer = page.locator('.drawer').last();
  const panel = drawer.locator('section[aria-label="血缘与证据绑定"]');
  await panel.scrollIntoViewIfNeeded();
  await expect(panel.getByText('血缘与证据绑定')).toBeVisible();
  await expect(panel.getByText(/血缘缺口：深度测评来源无记录/)).toBeVisible();
  await expect(panel.getByRole('button', { name: '示例会话' })).toBeVisible();
  await expect(panel.getByText('深度测评来源：无记录')).toBeVisible();
  await expect(panel.getByText('证据直连执行')).toBeVisible();
  await expect(panel.getByText(/流量\/工具执行证据绑定（已绑定 1）/)).toBeVisible();
  await expect(panel.getByText(/不代表已全量留痕/)).toBeVisible();
  await page.screenshot({ path: join(DIR, 'vulnerability-lineage-light-1440.png') });

  // 查看绑定证据请求/响应
  await panel.getByRole('button', { name: '查看请求/响应' }).first().click();
  await expect(panel.getByText(/"user":"demo"/)).toBeVisible();
  await expect(panel.getByText(/<html>ok<\/html>/)).toBeVisible();

  // 新增绑定候选证据
  await panel.getByRole('button', { name: '绑定到本漏洞' }).click();
  await expect(page.getByText('证据已绑定到本漏洞')).toBeVisible();
  await expect(panel.getByText(/流量\/工具执行证据绑定（已绑定 2）/)).toBeVisible();

  // 逐个解除绑定后明示未绑定
  await panel.getByRole('button', { name: '解除绑定' }).first().click();
  await expect(page.getByText(/已解除绑定/)).toBeVisible();
  await panel.getByRole('button', { name: '解除绑定' }).first().click();
  await expect(panel.getByText(/未绑定：本漏洞尚未绑定/)).toBeVisible();
  await page.screenshot({ path: join(DIR, 'vulnerability-unbound-light-1440.png') });
  expect(page.__unmocked).toEqual([]);
});

test('攻击链节点：跳转漏洞详情与工具执行', async ({ page }) => {
  const chain = {
    nodes: [
      {
        id: 'tool:1', type: 'tool', label: 'sqlmap_scan', tool_execution_id: 'exec1',
        metadata: {
          tool_name: 'sqlmap_scan', status: 'completed',
          arguments: { target: 'https://example.com/search' },
          result_preview: 'q 参数可注入。', error: ''
        },
        risk_score: 20
      },
      {
        id: 'vuln:v1', type: 'vulnerability', label: '示例漏洞',
        metadata: {
          vulnerability_id: 'v1', severity: 'high', status: 'open',
          target: 'https://example.com/search'
        },
        risk_score: 75
      }
    ],
    edges: [{ id: 'e1', source: 'tool:1', target: 'vuln:v1', type: 'exploits', weight: 2 }],
    context_summaries: []
  };
  await installAllMocks(page);
  await page.route('**/api/**', async route => {
    const path = new URL(route.request().url()).pathname.replace(/^\/api/, '');
    if (path.startsWith('/attack-chain/')) {
      return route.fulfill({
        status: 200, contentType: 'application/json; charset=utf-8',
        body: JSON.stringify(chain)
      });
    }
    return route.fallback();
  });
  await page.goto('./#/chat?conversation=conv-1');
  await expect(page.locator('.nav-item.active')).toBeVisible();
  await page.getByRole('button', { name: '攻击链' }).first().click();
  const drawer = page.locator('.drawer').last();
  await drawer.getByRole('button', { name: '列表' }).click();
  // 漏洞节点 -> 漏洞详情
  await drawer.getByRole('button', { name: /示例漏洞/ }).first().click();
  await expect(drawer.getByRole('button', { name: '打开漏洞详情（血缘）' }))
    .toBeVisible();
  await page.screenshot({ path: join(DIR, 'attack-chain-node-jump-light-1440.png') });
  await drawer.getByRole('button', { name: '打开漏洞详情（血缘）' }).click();
  await expect(page).toHaveURL(/vulnerabilities\?id=v1/);
});
