import { expect, test } from '@playwright/test';
import { DEFAULT_ROUTES } from './mock.mjs';
import { installAllMocks } from './mock-all.mjs';

/**
 * 登录自动填充回归（2026-12-23）：Chrome 自动填充可能只改 DOM value、
 * 不触发 React onChange。直接设 DOM value（不派发任何事件）后提交，
 * 请求体必须是 DOM 值且登录成功；按钮不得因 state 为空禁用。
 */
async function gotoLogin(page, captured) {
  await installAllMocks(page, {
    'POST /auth/login': (route, request) => {
      captured.push(JSON.parse(request.postData() || '{}'));
      return DEFAULT_ROUTES['POST /auth/login'];
    }
  }, { authenticated: false });
  await page.goto('./');
  await expect(page.getByRole('heading', { name: '登录' })).toBeVisible();
}

test('登录输入带 id/name/autocomplete，空 state 时按钮不禁用', async ({ page }) => {
  const captured = [];
  await gotoLogin(page, captured);
  const username = page.locator('#login-username');
  const password = page.locator('#login-password');
  await expect(username).toHaveAttribute('name', 'username');
  await expect(username).toHaveAttribute('autocomplete', 'username');
  await expect(password).toHaveAttribute('name', 'password');
  await expect(password).toHaveAttribute('autocomplete', 'current-password');
  await expect(password).toHaveAttribute('type', 'password');
  // label 关联到真实 input（密码框被 div 包裹，id 不得落到 div 上）
  await expect(page.locator('label[for="login-username"]')).toHaveCount(1);
  await expect(page.locator('label[for="login-password"]')).toHaveCount(1);
  await expect(page.locator('div#login-password')).toHaveCount(0);
  // state 为空时按钮可点（自动填充值可能只在 DOM），空提交给字段错误
  const submit = page.getByRole('button', { name: '登录', exact: true });
  await expect(submit).toBeEnabled();
  await submit.click();
  await expect(page.getByText('请输入用户名')).toBeVisible();
  expect(captured).toEqual([]);
});

test('自动填充只改 DOM 不触发 change：提交 DOM 值并登录成功', async ({ page }) => {
  const captured = [];
  await gotoLogin(page, captured);
  // 模拟 Chrome 自动填充：直接写 DOM value，不派发 input/change 事件
  await page.evaluate(() => {
    document.querySelector('#login-username').value = 'admin';
    document.querySelector('#login-password').value = 'dom-filled-secret';
  });
  await page.getByRole('button', { name: '登录', exact: true }).click();
  await expect(page.locator('.nav-item.active')).toBeVisible();
  expect(captured).toEqual([{ username: 'admin', password: 'dom-filled-secret' }]);
});

test('state 为旧值、DOM 被自动填充覆盖：提交以 DOM 新值为准', async ({ page }) => {
  const captured = [];
  await gotoLogin(page, captured);
  await page.locator('#login-username').fill('admin');
  await page.locator('#login-password').fill('old-stale-secret');
  // 密码管理器改填新密码：只改 DOM，随即回车提交（不等同步轮询）
  await page.evaluate(() => {
    document.querySelector('#login-password').value = 'new-filled-secret';
    document.querySelector('form.login-card').requestSubmit();
  });
  await expect(page.locator('.nav-item.active')).toBeVisible();
  expect(captured).toEqual([{ username: 'admin', password: 'new-filled-secret' }]);
});
