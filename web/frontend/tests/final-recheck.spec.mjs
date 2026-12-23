/** 最终复验残留两项回归：文件夹删除入口 / 项目删除后最近事实刷新。 */
import { expect, test } from '@playwright/test';
import { installAllMocks } from './mock-all.mjs';

async function goto(page, hash) {
  await page.goto(`./#/${hash}`);
  await expect(page.locator('.nav-item.active')).toBeVisible();
  await page.waitForTimeout(400);
}

test('文件页空文件夹可删除（遗留 QA 文件夹场景）', async ({ page }) => {
  let folders = ['QA-20261222', 'reports'];
  const bodies = [];
  await installAllMocks(page, {
    'GET /chat-uploads': () => ({ files: [], folders, total: 0 })
  });
  // DELETE /chat-uploads 有组3模式路由，后注册 page.route 才能覆盖
  await page.route('**/api/chat-uploads*', async route => {
    if (route.request().method() !== 'DELETE') return route.fallback();
    const body = route.request().postDataJSON();
    bodies.push(body);
    folders = folders.filter(f => f !== body.path);
    return route.fulfill({
      status: 200, contentType: 'application/json', body: JSON.stringify({ ok: true })
    });
  });
  await goto(page, 'chat-files?mode=browse');
  const row = page.locator('tr', { hasText: 'QA-20261222/' });
  await expect(row).toBeVisible();
  await row.getByRole('button', { name: /更多操作/ }).click();
  await page.locator('.ui-menu-item', { hasText: '删除文件夹' }).click();
  await expect(page.getByText(/确定删除空文件夹 QA-20261222/)).toBeVisible();
  await page.getByRole('button', { name: '删除', exact: true }).click();
  await expect(page.getByText('已删除文件夹')).toBeVisible();
  await expect(page.locator('tr', { hasText: 'QA-20261222/' })).toHaveCount(0);
  expect(bodies).toEqual([{ path: 'QA-20261222' }]);
});

test('非空文件夹后端 409 后二次确认带 recursive 删除', async ({ page }) => {
  let folders = ['QA-full'];
  const bodies = [];
  await installAllMocks(page, {
    // 列表看不到内容（筛选漏计场景）：前端先按空文件夹确认，后端 409 为准
    'GET /chat-uploads': () => ({ files: [], folders, total: 0 })
  });
  await page.route('**/api/chat-uploads*', async route => {
    if (route.request().method() !== 'DELETE') return route.fallback();
    const body = route.request().postDataJSON();
    bodies.push(body);
    if (!body.recursive) {
      return route.fulfill({
        status: 409, contentType: 'application/json',
        body: JSON.stringify({ error: '文件夹非空（包含 1 项），确认后将连同全部内容一起删除' })
      });
    }
    folders = [];
    return route.fulfill({
      status: 200, contentType: 'application/json', body: JSON.stringify({ ok: true })
    });
  });
  await goto(page, 'chat-files?mode=browse');
  const row = page.locator('tr', { hasText: 'QA-full/' });
  await row.getByRole('button', { name: /更多操作/ }).click();
  await page.locator('.ui-menu-item', { hasText: '删除文件夹' }).click();
  await page.getByRole('button', { name: '删除', exact: true }).click();
  await expect(page.getByText(/文件夹非空（包含 1 项）/)).toBeVisible();
  await page.getByRole('button', { name: '连同内容删除' }).click();
  await expect(page.getByText('已删除文件夹')).toBeVisible();
  await expect(page.locator('tr', { hasText: 'QA-full/' })).toHaveCount(0);
  expect(bodies).toEqual([
    { path: 'QA-full' },
    { path: 'QA-full', recursive: true }
  ]);
});

test('项目永久删除后最近事实同步刷新不残留', async ({ page }) => {
  let deleted = false;
  await installAllMocks(page, {
    'GET /projects': () => ({
      projects: deleted ? [] : [{
        id: 'p1', name: '示例项目', description: '', status: 'active',
        pinned: false, created_at: '2026-12-22T00:00:00Z', updated_at: '2026-12-22T00:00:00Z'
      }],
      total: deleted ? 0 : 1
    }),
    'GET /projects/dashboard-summary': () => ({
      totals: { active_projects: deleted ? 0 : 1, total_facts: deleted ? 0 : 1 },
      active_projects: deleted ? 0 : 1,
      total_facts: deleted ? 0 : 1,
      recent_facts: deleted ? [] : [{
        id: 'f1', fact_key: 'qa-20261222:fact', summary: 'QA 摘要',
        project_id: 'p1', project_name: '示例项目', confidence: 'tentative',
        updated_at: '2026-12-22T00:00:00Z'
      }]
    }),
    'DELETE /projects/p1': () => { deleted = true; return { success: true }; }
  });
  await goto(page, 'projects');
  await expect(page.getByText('qa-20261222:fact')).toBeVisible();
  const row = page.locator('tr', { hasText: '示例项目' });
  await row.getByRole('button', { name: '删除', exact: true }).click();
  await page.getByRole('button', { name: '永久删除' }).click();
  await expect(page.getByText('项目已永久删除')).toBeVisible();
  await expect(page.getByText('qa-20261222:fact')).toHaveCount(0);
  await expect(page.getByText('暂无项目')).toBeVisible();
});
