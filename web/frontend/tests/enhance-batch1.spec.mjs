/**
 * 增强第一批：证据与验证。
 * 列表验证/证据标注与计数筛选、详情验证流转 + 证据编辑 + Copy for agent
 * （含复制失败反馈）、仪表盘待验证计数直达筛选。截图存
 * screenshots-v3/enhance-batch1/ 供目检。
 */
import { mkdir } from 'node:fs/promises';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, test } from '@playwright/test';
import { installAllMocks } from './mock-all.mjs';

const DIR = fileURLToPath(
  new URL('../../../../screenshots-v3/enhance-batch1/', import.meta.url));
test.beforeAll(async () => { await mkdir(DIR, { recursive: true }); });

async function goto(page, id) {
  await page.goto(`./#/${id}`);
  await expect(page.locator('.nav-item.active')).toBeVisible();
  await expect(page.locator('.skeleton-rows')).toHaveCount(0, { timeout: 15000 });
  await page.waitForTimeout(350);
}

test('列表：验证/证据标注、证据不足与验证计数筛选', async ({ page }) => {
  await installAllMocks(page);
  await goto(page, 'vulnerabilities');
  await expect(page.getByText('示例漏洞').first()).toBeVisible();
  // 行内：待验证 + L2 + 高危未达 L3 的证据不足标注
  const table = page.locator('table').first();
  await expect(table.getByText('待验证', { exact: true })).toBeVisible();
  await expect(table.getByText('L2', { exact: true })).toBeVisible();
  await expect(table.getByText('证据不足', { exact: true })).toBeVisible();
  await expect(page.getByText(/证据不足（严重\/高危未达 L3）1 条/)).toBeVisible();
  await page.screenshot({ path: join(DIR, 'vulnerabilities-list-light-1440.png') });
  // 验证计数行可点筛选（进 URL）
  await page.getByRole('button', { name: /已复现确认 0/ }).click();
  await expect(page).toHaveURL(/verification_status=confirmed/);
  await page.getByRole('button', { name: /待验证 1/ }).click();
  await expect(page).toHaveURL(/verification_status=pending/);
  expect(page.__unmocked).toEqual([]);
});

test('详情：验证流转、PoC 编辑保存、复制给 Agent 与复制失败反馈', async ({ page, context }) => {
  await context.grantPermissions(['clipboard-read', 'clipboard-write']);
  const now = new Date().toISOString();
  const state = {
    id: 'v1', title: '示例漏洞', severity: 'high', status: 'open', type: 'xss',
    target: 'https://example.com/search', description: '示例描述',
    impact: '示例影响', recommendation: '示例修复建议', project_id: 'p1',
    verification_status: 'pending', evidence_level: 'L2',
    reproduction_steps: '1. 打开搜索页\n2. 输入示例载荷',
    evidence: '示例证据概述',
    poc_script: 'curl -s "https://example.com/search?q=example"',
    request_evidence: 'GET /search?q=example HTTP/1.1\nHost: example.com',
    response_evidence: 'HTTP/1.1 200 OK\n\n示例响应',
    created_at: now, updated_at: now
  };
  await installAllMocks(page, {
    'GET /vulnerabilities/v1/context': () => ({
      vulnerability: { ...state }, history: [], members: [], assets: []
    }),
    'POST /vulnerabilities/v1/verification': (route, request) => {
      const body = request.postDataJSON();
      state.verification_status = body.verification_status;
      state.evidence_level = body.evidence_level;
      state.verification_note = body.verification_note;
      state.verified_by = '示例用户';
      state.verified_at = new Date().toISOString();
      state.updated_at = state.verified_at;
      return { ...state };
    },
    'PUT /vulnerabilities/v1': (route, request) => {
      Object.assign(state, request.postDataJSON());
      state.updated_at = new Date().toISOString();
      return { ...state };
    }
  });
  await goto(page, 'vulnerabilities?id=v1');
  const drawer = page.locator('.drawer').last();
  await expect(drawer.getByText('验证与证据等级')).toBeVisible();
  await expect(drawer.getByText(/证据不足：严重\/高危/)).toBeVisible();
  await page.screenshot({ path: join(DIR, 'vulnerability-detail-pending-light-1440.png') });

  // 验证流转：待验证 -> 已复现确认 + L3 + 说明
  await drawer.locator('select[aria-label="验证状态"]').selectOption('confirmed');
  await drawer.locator('select[aria-label="证据等级"]').selectOption('L3');
  await drawer.getByPlaceholder(/已按复现步骤独立复现/).fill('已独立复现，证据见下方。');
  await drawer.getByRole('button', { name: '保存验证结论' }).click();
  await expect(page.getByText(/验证结论已保存：已复现确认/)).toBeVisible();
  await expect(drawer.getByText('已复现确认').first()).toBeVisible();
  await expect(drawer.getByText(/验证人 示例用户/)).toBeVisible();

  // PoC 编辑保存（第一个证据块的编辑按钮）
  await drawer.getByRole('button', { name: '编辑', exact: true }).first().click();
  await drawer.getByLabel('PoC 脚本').fill('curl -s "https://example.com/search?q=updated"');
  await drawer.getByRole('button', { name: '保存', exact: true }).first().click();
  await expect(page.getByText('PoC 脚本已保存')).toBeVisible();
  await expect(drawer.getByText(/q=updated/)).toBeVisible();

  // 复制给 Agent（BUG-R9/R11）：剪贴板含修复任务文本且按钮原地反馈
  await drawer.getByRole('button', { name: /复制给 Agent/ }).click();
  await expect(page.getByText(/修复任务已复制/)).toBeVisible();
  await expect(drawer.getByRole('button', { name: /已复制/ })).toBeVisible();
  const copied = await page.evaluate(() => navigator.clipboard.readText());
  expect(copied).toContain('修复任务：示例漏洞');
  expect(copied).toContain('严重度：高危');
  expect(copied).toContain('q=updated');
  expect(copied).toContain('示例修复建议');
  await page.screenshot({ path: join(DIR, 'vulnerability-detail-confirmed-light-1440.png') });

  // 复制失败必须有可见反馈，不静默
  await page.evaluate(() => {
    navigator.clipboard.writeText = () => Promise.reject(new Error('denied'));
    document.execCommand = () => false;
  });
  await drawer.getByRole('button', { name: '复制', exact: true }).first().click();
  await expect(page.getByText(/复制失败，请手动选择文本复制/)).toBeVisible();
  expect(page.__unmocked).toEqual([]);
});

test('仪表盘：待验证计数与直达筛选', async ({ page }) => {
  await installAllMocks(page);
  await goto(page, 'dashboard');
  await expect(page.getByText('待验证漏洞', { exact: true })).toBeVisible();
  await expect(page.getByText(/待验证 1 个 · 待处理高危/)).toBeVisible();
  await page.screenshot({ path: join(DIR, 'dashboard-pending-verification-light-1440.png') });
  await page.getByRole('button', { name: /待验证漏洞 1 个，去处理/ }).click();
  await expect(page).toHaveURL(/vulnerabilities\?verification_status=pending/);
  await expect(page.getByText('示例漏洞').first()).toBeVisible();
  expect(page.__unmocked).toEqual([]);
});
