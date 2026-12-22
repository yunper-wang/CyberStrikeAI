import { expect, test } from '@playwright/test';
import { mkdir } from 'node:fs/promises';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { installAllMocks } from './mock-all.mjs';

/** v2 深色主题关键页截图（screenshots-polished/dark/），并断言无溢出/报错。 */
const SHOTS_DIR = fileURLToPath(new URL('../../../../screenshots-polished/dark/', import.meta.url));
const KEY_PAGES = ['dashboard', 'chat', 'vulnerabilities', 'assets', 'projects', 'webshell', 'settings'];

test.beforeAll(async () => { await mkdir(SHOTS_DIR, { recursive: true }); });

async function gotoDark(page, hash) {
  await page.addInitScript(() => localStorage.setItem('cyberstrike-theme', 'dark'));
  await page.goto(`./#/${hash}`);
  await expect(page.locator('.nav-item.active')).toBeVisible();
  await expect(page.locator('.skeleton-rows')).toHaveCount(0, { timeout: 15000 });
  await expect.poll(() => page.evaluate(() => document.documentElement.dataset.theme)).toBe('dark');
  const overflow = await page.evaluate(() =>
    Math.max(0, document.documentElement.scrollWidth - window.innerWidth));
  expect(overflow, `${hash} 深色横向溢出`).toBe(0);
  await page.waitForTimeout(250);
}

test('深色登录页', async ({ page }) => {
  await installAllMocks(page, {}, { authenticated: false });
  await page.addInitScript(() => localStorage.setItem('cyberstrike-theme', 'dark'));
  await page.goto('./');
  await expect(page.getByRole('heading', { name: '登录' })).toBeVisible();
  await page.waitForTimeout(300);
  await page.screenshot({ path: join(SHOTS_DIR, 'login.png') });
});

for (const pageId of KEY_PAGES) {
  test(`深色 ${pageId}`, async ({ page }) => {
    const errors = [];
    page.on('console', m => { if (m.type() === 'error') errors.push(m.text()); });
    page.on('pageerror', e => errors.push(e.message));
    await installAllMocks(page);
    await gotoDark(page, pageId);
    expect(errors).toEqual([]);
    expect(page.__unmocked).toEqual([]);
    await page.screenshot({ path: join(SHOTS_DIR, `${pageId}.png`) });
  });
}

test('命令面板（浅色）', async ({ page }) => {
  await installAllMocks(page);
  await page.goto('./#/dashboard');
  await expect(page.locator('.nav-item.active')).toBeVisible();
  await page.keyboard.press('Control+k');
  await expect(page.getByRole('dialog', { name: '命令面板' })).toBeVisible();
  await page.waitForTimeout(250);
  const dir = fileURLToPath(new URL('../../../../screenshots-polished/', import.meta.url));
  await page.screenshot({ path: join(dir, 'command-palette.png') });
});
