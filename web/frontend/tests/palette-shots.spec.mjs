import { mkdir } from 'node:fs/promises';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, test } from '@playwright/test';
import { installAllMocks } from './mock-all.mjs';

const DIR = fileURLToPath(new URL('../../../../screenshots-v3/palette-fix/', import.meta.url));

test.beforeAll(async () => { await mkdir(DIR, { recursive: true }); });

async function goto(page, id) {
  await installAllMocks(page);
  await page.goto(`./#/${id}`);
  await expect(page.locator('.nav-item.active')).toBeVisible();
  await expect(page.locator('.skeleton-rows')).toHaveCount(0, { timeout: 15000 });
  await page.waitForTimeout(400);
}

for (const id of ['chat', 'dashboard', 'vulnerabilities', 'assets', 'c2',
  'knowledge', 'plugin-hub', 'chat-files', 'security', 'settings']) {
  test(`palette shot ${id}`, async ({ page }) => {
    await goto(page, id);
    await page.screenshot({ path: join(DIR, `${id}-light-1440.png`) });
  });
}

test('chat session selected + menu open', async ({ page }) => {
  await goto(page, 'chat');
  await page.locator('.chat-sess-main').first().click();
  await page.waitForTimeout(500);
  const active = page.locator('.chat-sess.active');
  await expect(active).toBeVisible();
  const heights = await page.evaluate(() => [...document.querySelectorAll('.chat-sess')]
    .map(el => Math.round(el.getBoundingClientRect().height)));
  console.log('session row heights:', heights.join(','));
  await active.hover();
  await page.screenshot({ path: join(DIR, 'chat-session-selected.png') });
  await active.locator('.chat-sess-more').click();
  await expect(page.getByRole('menu')).toBeVisible();
  await page.screenshot({ path: join(DIR, 'chat-session-menu.png') });
});
