/**
 * 增强第二批：目标与范围纪律。
 * 任务创建越界拦截 + 授权确认、队列详情存量未确认补齐/验收达成/标记完成、
 * 深度测评创建字段 + 概览面板未确认禁启动。截图存
 * screenshots-v3/enhance-batch2/ 供目检。
 */
import { mkdir } from 'node:fs/promises';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, test } from '@playwright/test';
import { installAllMocks } from './mock-all.mjs';

const DIR = fileURLToPath(
  new URL('../../../../screenshots-v3/enhance-batch2/', import.meta.url));
test.beforeAll(async () => { await mkdir(DIR, { recursive: true }); });

async function goto(page, id) {
  await page.goto(`./#/${id}`);
  await expect(page.locator('.nav-item.active')).toBeVisible();
  await expect(page.locator('.skeleton-rows')).toHaveCount(0, { timeout: 15000 });
  await page.waitForTimeout(350);
}

test('任务创建：越界目标前端拦截，补齐授权确认后创建', async ({ page }) => {
  let createdBody = null;
  await installAllMocks(page, {
    'POST /batch-tasks': (route, request) => {
      createdBody = request.postDataJSON();
      return {
        queueId: 'q-new', started: false,
        queue: { id: 'q-new', title: createdBody.title, status: 'pending', tasks: [] }
      };
    },
    'GET /batch-tasks/q-new': () => ({
      queue: {
        id: 'q-new', title: '范围纪律队列', status: 'pending', tasks: [],
        authorizedTargets: ['example.com'], authorizer: '授权人甲',
        authorizationConfirmed: true, authorizationConfirmedBy: 'admin',
        authorizationConfirmedAt: new Date().toISOString(),
        scopeHash: 'hash1234567890', currentScopeHash: 'hash1234567890',
        acceptanceItems: [{ id: 'a1', text: '登录页检查完成', achieved: false }],
        timeBudgetMinutes: 60, costBudgetCents: 10000, costCurrency: 'CNY'
      }
    })
  });
  await goto(page, 'tasks');
  await page.getByRole('button', { name: '新建任务' }).first().click();
  const drawer = page.locator('.drawer').last();
  await expect(drawer.getByText('目标与范围纪律')).toBeVisible();
  await drawer.getByLabel(/子任务/).fill('检查 https://outside.example.org/ 登录页');
  await drawer.getByLabel(/授权范围/).fill('example.com');
  await drawer.getByLabel(/授权人/).fill('授权人甲');
  await drawer.getByLabel('验收条目 1', { exact: true }).fill('登录页检查完成');
  await drawer.getByLabel(/时间预算/).fill('60');
  await drawer.getByLabel(/花费预算/).fill('100');
  await expect(drawer.getByText(/无真实计费源/)).toBeVisible();
  await drawer.getByRole('button', { name: '创建队列' }).click();
  await expect(drawer.getByText(/授权范围外目标：https:\/\/outside\.example\.org/))
    .toBeVisible();
  expect(createdBody).toBeNull();
  await page.screenshot({ path: join(DIR, 'tasks-create-out-of-scope-light-1440.png') });

  await drawer.getByLabel(/子任务/).fill('检查 https://example.com/ 登录页');
  await drawer.getByLabel(/我确认上述目标已获得授权/).check();
  await drawer.getByRole('button', { name: '创建队列' }).click();
  await expect.poll(() => createdBody?.authorizedTargets).toEqual(['example.com']);
  expect(createdBody.authorizationConfirmed).toBe(true);
  expect(createdBody.authorizer).toBe('授权人甲');
  expect(createdBody.acceptanceItems[0].text).toBe('登录页检查完成');
  expect(createdBody.timeBudgetMinutes).toBe(60);
  expect(createdBody.costBudgetCents).toBe(10000);
  await expect(page.getByText('授权已确认').first()).toBeVisible();
  await page.screenshot({ path: join(DIR, 'tasks-detail-confirmed-light-1440.png') });
  expect(page.__unmocked).toEqual([]);
});

test('队列详情：存量未确认标注，补齐确认与验收后标记完成', async ({ page }) => {
  const now = new Date().toISOString();
  const queue = {
    id: 'q-legacy', title: '存量队列', status: 'paused', agentMode: 'single',
    concurrency: 1, scheduleMode: 'manual', createdAt: now,
    tasks: [{ id: 't1', message: '检查 https://example.com/', status: 'completed' }],
    authorizedTargets: [], authorizer: '', authorizationConfirmed: false,
    acceptanceItems: [], timeBudgetMinutes: 0, costBudgetCents: 0,
    costCurrency: 'CNY', costTracking: 'not_connected', costSpentCents: null
  };
  await installAllMocks(page, {
    'GET /batch-tasks': () => ({ queues: [{ ...queue }], total: 1, page: 1 }),
    'GET /batch-tasks/q-legacy': () => ({ queue: { ...queue } }),
    'PUT /batch-tasks/q-legacy/scope-discipline': (route, request) => {
      const body = request.postDataJSON();
      Object.assign(queue, {
        authorizedTargets: body.authorizedTargets,
        authorizer: body.authorizer,
        authorizationConfirmed: body.authorizationConfirmed
          || queue.authorizationConfirmed,
        authorizationConfirmedBy: 'admin',
        authorizationConfirmedAt: now,
        scopeHash: 'hash1234567890', currentScopeHash: 'hash1234567890',
        acceptanceItems: body.acceptanceItems.map(item => ({
          ...item,
          achievedBy: item.achieved ? 'admin' : '',
          achievedAt: item.achieved ? now : ''
        })),
        timeBudgetMinutes: body.timeBudgetMinutes,
        costBudgetCents: body.costBudgetCents
      });
      return { queue: { ...queue } };
    },
    'POST /batch-tasks/q-legacy/complete': route => {
      const missing = queue.acceptanceItems.filter(item => !item.achieved);
      if (missing.length) {
        return route.fulfill({
          status: 409, contentType: 'application/json',
          body: JSON.stringify({
            error: { message: `目标验收未达成，不能标记完成（缺 ${missing.length} 条）` }
          })
        });
      }
      queue.status = 'completed';
      return { queue: { ...queue }, message: '队列已标记完成' };
    }
  });
  await goto(page, 'tasks?id=q-legacy');
  const drawer = page.locator('.drawer').last();
  await expect(drawer.getByText('授权未确认（存量）').first()).toBeVisible();
  await expect(drawer.getByText(/存量任务无授权信息，默认未确认/)).toBeVisible();
  await page.screenshot({ path: join(DIR, 'tasks-legacy-unconfirmed-light-1440.png') });

  await drawer.getByRole('button', { name: '编辑范围与验收' }).click();
  const edit = page.locator('.drawer').last();
  await edit.getByLabel(/授权范围/).fill('example.com');
  await edit.getByLabel(/授权人/).fill('授权人甲');
  await edit.getByLabel('验收条目 1', { exact: true }).fill('登录页检查完成');
  await edit.getByLabel(/我确认上述目标已获得授权/).check();
  await edit.getByRole('button', { name: '保存' }).click();
  await expect(drawer.getByText('授权已确认').first()).toBeVisible();
  await expect(drawer.getByText(/目标未达成不许标记完成/)).toBeVisible();

  await drawer.getByRole('button', { name: '标记完成' }).click();
  await expect(page.getByText(/目标验收未达成/).first()).toBeVisible();

  await drawer.getByRole('button', { name: '编辑范围与验收' }).click();
  const edit2 = page.locator('.drawer').last();
  await edit2.getByLabel('验收条目 1 已达成').check();
  await edit2.getByLabel('验收条目 1 证据说明').fill('子任务结果已确认');
  await edit2.getByRole('button', { name: '保存' }).click();
  await expect(drawer.getByText('验收 1/1 已达成')).toBeVisible();
  await drawer.getByRole('button', { name: '标记完成' }).click();
  await expect(drawer.getByText('已完成').first()).toBeVisible();
  await page.screenshot({ path: join(DIR, 'tasks-completed-after-acceptance-light-1440.png') });
  expect(page.__unmocked).toEqual([]);
});

test('深度测评：创建含授权确认，概览未确认禁启动', async ({ page }) => {
  const now = new Date().toISOString();
  const task = {
    id: 'da-legacy', name: '存量测评', objective: '检查 https://example.com/ 登录页',
    scope: 'example.com', criteria: '登录页检查完成', status: 'draft',
    revision: 1, concurrency: 2, language: 'zh-CN', created_at: now,
    updated_at: now, steps: [],
    authorization: {
      authorized_targets: [], authorizer: '', confirmed: false,
      legacy_unconfirmed: true, valid: false
    },
    acceptance_items: [{ id: 'a1', text: '登录页检查完成', achieved: false }],
    time_budget_minutes: 0, cost_budget_cents: 0
  };
  let createdBody = null;
  await installAllMocks(page, {
    'GET /deep-assessments': () => ({ tasks: [{ ...task }], has_more: false }),
    'GET /deep-assessments/da-legacy': () => ({ task: { ...task } }),
    'POST /deep-assessments': (route, request) => {
      createdBody = request.postDataJSON();
      return { task: { ...task, id: 'da-new', name: createdBody.name } };
    }
  });
  await page.route('**/api/deep-assessments/da-legacy', route => route.fulfill({
    contentType: 'application/json', body: JSON.stringify({ task })
  }));
  await goto(page, 'deep-assessments?id=da-legacy&tab=overview');
  await expect(page.getByText('授权未确认（存量）').first()).toBeVisible();
  await expect(page.getByText(/存量任务无授权信息，默认未确认/)).toBeVisible();
  await expect(page.getByRole('button', { name: '开始' })).toBeDisabled();
  await page.screenshot({ path: join(DIR, 'deep-overview-unconfirmed-light-1440.png') });

  await goto(page, 'deep-assessments');
  await page.getByRole('button', { name: '新建测评' }).first().click();
  const drawer = page.locator('.drawer').last();
  await expect(drawer.getByText('目标与范围纪律')).toBeVisible();
  await drawer.getByLabel('目标', { exact: false }).first()
    .fill('检查 https://example.com/ 登录页');
  await drawer.getByLabel(/授权范围/).fill('example.com');
  await drawer.getByLabel(/授权人/).fill('授权人甲');
  await drawer.getByLabel('验收条目 1', { exact: true }).fill('登录页检查完成');
  await drawer.getByRole('button', { name: '创建', exact: true }).click();
  await expect(drawer.getByText('请勾选授权确认后再创建')).toBeVisible();
  expect(createdBody).toBeNull();
  await drawer.getByLabel(/我确认上述目标已获得授权/).check();
  await page.screenshot({ path: join(DIR, 'deep-create-discipline-light-1440.png') });
  await drawer.getByRole('button', { name: '创建', exact: true }).click();
  await expect.poll(() => createdBody?.authorized_targets).toEqual(['example.com']);
  expect(createdBody.authorization_confirmed).toBe(true);
  expect(createdBody.acceptance_items[0].text).toBe('登录页检查完成');
  expect(page.__unmocked).toEqual([]);
});
