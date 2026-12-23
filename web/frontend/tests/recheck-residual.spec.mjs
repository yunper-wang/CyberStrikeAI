/** 复验残留 R4/R6/R9/R11 回归。 */
import { expect, test } from '@playwright/test';
import { installAllMocks } from './mock-all.mjs';

async function goto(page, hash) {
  await page.goto(`./#/${hash}`);
  await expect(page.locator('.nav-item.active')).toBeVisible();
  await page.waitForTimeout(400);
}

test('R4 事实抽屉输入落字段，带冒号 fact_key 保存', async ({ page }) => {
  let body = null;
  await installAllMocks(page, {
    'POST /projects/p1/facts': (route, request) => {
      body = request.postDataJSON();
      return { fact: { id: 'f-new', ...body } };
    }
  });
  await goto(page, 'projects?id=p1&tab=facts');
  await page.getByRole('button', { name: '新建事实' }).click();
  const drawer = page.locator('.drawer').last();
  await drawer.locator('#fact-fact_key').fill('qa-20261222:fact');
  await drawer.locator('#fact-summary').fill('QA 摘要');
  await expect(drawer.locator('#fact-fact_key')).toHaveValue('qa-20261222:fact');
  await expect(drawer.locator('#fact-summary')).toHaveValue('QA 摘要');
  await drawer.getByRole('button', { name: '保存' }).click();
  await expect.poll(() => body?.fact_key).toBe('qa-20261222:fact');
  expect(body.summary).toBe('QA 摘要');
});

test('R6 深度测评详情静态文案含数字与条目', async ({ page }) => {
  await installAllMocks(page);
  await goto(page, 'deep-assessments');
  await page.locator('main').getByRole('button', { name: '打开', exact: true }).first().click();
  await page.waitForTimeout(600);
  await expect(page.getByText(/还缺 \d+ 条（.+）/)).toBeVisible();
  await expect(page.getByText('还缺 条（ ）')).toHaveCount(0);
});

test('R11 文件浏览报错中文映射', async ({ page }) => {
  await installAllMocks(page, {
    'GET /chat-uploads': route => route.fulfill({
      status: 400, contentType: 'application/json',
      body: JSON.stringify({ error: 'Failed to deserialize query string: pageSize: invalid digit found in string' })
    })
  });
  await goto(page, 'chat-files?mode=browse');
  await expect(page.getByText(/请求参数格式不正确/)).toBeVisible();
  await expect(page.getByText(/Failed to deserialize/)).toHaveCount(0);
});
