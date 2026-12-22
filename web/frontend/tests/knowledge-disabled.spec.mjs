import { expect, test } from '@playwright/test';
import { installAllMocks } from './mock-all.mjs';

/**
 * 知识库未启用场景（真实后端实测形状）：
 * /knowledge/stats 等端点返回错误「knowledge is disabled; enable
 * knowledge in settings」，条目列表返回 enabled:false。
 * 期望：仪表盘不报分区加载失败、知识条目显示「未启用」；
 * 知识页显示未启用空状态与启用入口，不显示加载失败。
 * 其他真实错误仍按失败处理（第三个用例守住不吞错）。
 */

const DISABLED_MESSAGE = 'knowledge is disabled; enable knowledge in settings';

function disabledError(route) {
  return route.fulfill({
    status: 400,
    contentType: 'application/json; charset=utf-8',
    body: JSON.stringify({ error: DISABLED_MESSAGE })
  });
}

async function installDisabledMocks(page) {
  await installAllMocks(page, {
    'GET /knowledge/stats': route => disabledError(route),
    'GET /knowledge/categories': route => disabledError(route),
    'GET /knowledge/index-status': route => disabledError(route)
  });
  // 条目/检索日志被组4模式路由先行拦截，静态 override 盖不住；
  // 后注册的 route 优先，用它模拟真实后端的 enabled:false / disabled 错误。
  await page.route('**/api/knowledge/items**', route => route.fulfill({
    status: 200,
    contentType: 'application/json; charset=utf-8',
    body: JSON.stringify({ items: [], total: 0, enabled: false })
  }));
  await page.route('**/api/knowledge/retrieval-logs**', route => disabledError(route));
}

async function gotoReady(page, hash) {
  await page.goto(`./#/${hash}`);
  await expect(page.locator('.nav-item.active')).toBeVisible();
  await expect(page.locator('.skeleton-rows')).toHaveCount(0, { timeout: 15000 });
}

test('仪表盘：知识库未启用不计入失败分区，显示未启用', async ({ page }) => {
  await installDisabledMocks(page);
  await gotoReady(page, 'dashboard');
  await expect(page.getByText('能力与运行态')).toBeVisible();
  await expect(page.getByText(/个数据分区加载失败/)).toHaveCount(0);
  await expect(page.getByText('全部数据分区加载失败')).toHaveCount(0);
  const row = page.getByRole('button', { name: /知识条目/ });
  await expect(row).toContainText('未启用');
  await row.click();
  await expect(page).toHaveURL(/#\/settings\?section=knowledge/);
});

test('知识页：未启用空状态与启用入口，不显示加载失败', async ({ page }) => {
  await installDisabledMocks(page);
  await gotoReady(page, 'knowledge?tab=management');
  await expect(page.getByText(/知识库未启用：开启并配置嵌入模型/)).toBeVisible();
  await expect(page.getByRole('heading', { name: '知识库未启用' })).toBeVisible();
  await expect(page.getByRole('button', { name: '前往启用知识库' })).toBeVisible();
  await expect(page.getByText('部分统计加载失败')).toHaveCount(0);
  await expect(page.getByText('加载失败')).toHaveCount(0);
  await expect(page.getByText(DISABLED_MESSAGE)).toHaveCount(0);
  await page.getByRole('button', { name: '前往启用知识库' }).click();
  await expect(page).toHaveURL(/#\/settings\?section=knowledge/);
});

test('知识页检索历史：未启用显示空状态提示', async ({ page }) => {
  await installDisabledMocks(page);
  await gotoReady(page, 'knowledge?tab=retrieval-logs');
  await expect(page.getByText(/知识库未启用，暂无检索历史/)).toBeVisible();
  await expect(page.getByText('加载失败')).toHaveCount(0);
});

test('仪表盘：知识统计真实错误仍报分区加载失败', async ({ page }) => {
  await installAllMocks(page, {
    'GET /knowledge/stats': route => route.fulfill({
      status: 500,
      contentType: 'application/json; charset=utf-8',
      body: JSON.stringify({ error: 'database unavailable' })
    })
  });
  await gotoReady(page, 'dashboard');
  await expect(page.getByText(/有 1 个数据分区加载失败/)).toBeVisible();
});
