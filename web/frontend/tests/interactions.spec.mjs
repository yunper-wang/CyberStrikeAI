import { expect, test } from '@playwright/test';
import { installAllMocks } from './mock-all.mjs';

/**
 * 关键交互抽测（mock 下跑通，不连真实后端）：
 * 登录流程、chat 发送流式回复、漏洞筛选、webshell 终端执行、
 * settings 模型通道连接测试、通知铃已读。
 * 每条同时断言无未 mock 请求。
 */

async function gotoReady(page, hash) {
  await page.goto(`./#/${hash}`);
  await expect(page.locator('.nav-item.active')).toBeVisible();
  await expect(page.locator('.skeleton-rows')).toHaveCount(0, { timeout: 15000 });
}

test('登录流程：填表单进入仪表盘，空表单按钮可点并报字段错误', async ({ page }) => {
  await installAllMocks(page, {}, { authenticated: false });
  await page.goto('./');
  const loginButton = page.getByRole('button', { name: '登录', exact: true });
  // 自动填充兼容：state 为空不禁用按钮（填充值可能只在 DOM），空提交报字段错误
  await expect(loginButton).toBeEnabled();
  await loginButton.click();
  await expect(page.getByText('请输入用户名')).toBeVisible();
  await page.getByPlaceholder('请输入用户名').fill('admin');
  await page.getByPlaceholder('请输入密码').fill('mock-password');
  await expect(loginButton).toBeEnabled();
  await loginButton.click();
  await expect(page.locator('.sidebar')).toBeVisible();
  await expect(page.locator('.nav-item.active')).toContainText('仪表盘');
  await expect(page.locator('.page-head h1')).toHaveText('仪表盘');
  expect(page.__unmocked).toEqual([]);
});

test('chat 发送并收到流式回复（思考/工具/正文）', async ({ page }) => {
  await installAllMocks(page);
  await gotoReady(page, 'chat');
  const input = page.getByPlaceholder(/输入目标或问题/);
  await input.fill('探测 example.com 的开放服务');
  await page.getByRole('button', { name: '发送' }).click();
  // 用户消息上屏
  await expect(page.getByText('探测 example.com 的开放服务').first()).toBeVisible();
  // 流式正文与工具块（mock SSE 事件归约）
  await expect(page.getByText('已完成初步探测，未发现高危问题。').first())
    .toBeVisible({ timeout: 15000 });
  await expect(page.getByText('http_request').first()).toBeVisible();
  expect(page.__unmocked).toEqual([]);
});

test('漏洞筛选：点严重度卡与关键词搜索都带参请求', async ({ page }) => {
  await installAllMocks(page);
  await gotoReady(page, 'vulnerabilities');
  await expect(page.getByText('示例漏洞').first()).toBeVisible();

  const severityRequest = page.waitForRequest(req =>
    req.url().includes('/api/vulnerabilities')
    && req.url().includes('severity=high'));
  await page.getByRole('button', { name: /高危/ }).first().click();
  await severityRequest;
  await expect(page).toHaveURL(/severity=high/);
  await expect(page.getByText('示例漏洞').first()).toBeVisible();

  const keywordRequest = page.waitForRequest(req =>
    req.url().includes('/api/vulnerabilities')
    && decodeURIComponent(req.url()).includes('q=示例'));
  await page.getByPlaceholder(/搜索标题/).fill('示例');
  await page.getByRole('button', { name: '搜索', exact: true }).click();
  await keywordRequest;
  expect(page.__unmocked).toEqual([]);
});

test('webshell 终端执行命令并回显输出', async ({ page }) => {
  await installAllMocks(page);
  await gotoReady(page, 'webshell');
  await page.getByText('示例 PHP 连接').click();
  const commandInput = page.getByLabel('命令输入');
  await expect(commandInput).toBeVisible();
  await commandInput.fill('whoami');
  await commandInput.press('Enter');
  await expect(page.getByText('www-data')).toBeVisible({ timeout: 15000 });
  await commandInput.fill('echo hello-webshell');
  await commandInput.press('Enter');
  await expect(page.getByText('hello-webshell').first()).toBeVisible();
  expect(page.__unmocked).toEqual([]);
});

test('settings 模型通道连接测试成功', async ({ page }) => {
  await installAllMocks(page);
  await gotoReady(page, 'settings?section=models');
  await expect(page.getByText('模型通道与连接测试')).toBeVisible();
  await page.getByRole('button', { name: '连接测试' }).first().click();
  await expect(page.getByText(/连接成功/).first()).toBeVisible({ timeout: 15000 });
  await expect(page.getByText(/响应耗时 120 毫秒/).first()).toBeVisible();
  expect(page.__unmocked).toEqual([]);
});

test('通知铃：未读徽标、下拉列表、全部标记已读', async ({ page }) => {
  await installAllMocks(page);
  await gotoReady(page, 'dashboard');
  const bell = page.getByRole('button', { name: /^通知/ });
  await expect(bell).toContainText('2');
  await bell.click();
  await expect(page.getByText('发现新漏洞')).toBeVisible();
  await expect(page.getByText('有操作等待审批')).toBeVisible();
  await page.getByRole('button', { name: '全部标记已读' }).click();
  await expect(bell).not.toContainText('2');
  expect(page.__unmocked).toEqual([]);
});
