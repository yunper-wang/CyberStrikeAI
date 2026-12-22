import { expect, test } from '@playwright/test';
import { installAllMocks } from './mock-all.mjs';

/** 菜单排版回归：会话 ⋯ 菜单字号/行高/左对齐/宽度规范，长归属项目不撑高；
 *  并逐个打开主要菜单截图目检（存 screenshots-v3/menu-fix/）。 */
const SHOT = '../../../screenshots-v3/menu-fix';

test('会话菜单排版规范与长文案不撑高', async ({ page }) => {
  await installAllMocks(page);
  await page.route('**/api/projects**', route => route.fulfill({
    status: 200,
    contentType: 'application/json; charset=utf-8',
    body: JSON.stringify({
      projects: [{
        id: 'p1',
        name: '这是一个非常非常长的项目名称用于验证菜单截断不换行撑高',
        status: 'active'
      }]
    })
  }));
  await page.goto('./#/chat');
  await expect(page.locator('.nav-item.active')).toBeVisible();
  await expect(page.getByRole('button', { name: /计划任务/ })).toHaveCount(0);
  await page.getByRole('button', { name: /会话操作/ }).first().click();
  const menu = page.locator('.ui-menu');
  await expect(menu).toBeVisible();
  const metrics = await menu.evaluate(el => {
    const items = [...el.querySelectorAll('.ui-menu-item')];
    return {
      menuWidth: el.getBoundingClientRect().width,
      items: items.map(it => {
        const cs = getComputedStyle(it);
        const r = it.getBoundingClientRect();
        return {
          text: it.textContent.trim(),
          fontSize: parseFloat(cs.fontSize),
          textAlign: cs.textAlign,
          background: cs.backgroundColor,
          height: r.height,
          labelScrollW: it.querySelector('.ui-menu-label')?.scrollWidth || 0,
          labelClientW: it.querySelector('.ui-menu-label')?.clientWidth || 0
        };
      })
    };
  });
  expect(metrics.menuWidth).toBeGreaterThanOrEqual(200);
  expect(metrics.menuWidth).toBeLessThanOrEqual(300);
  for (const item of metrics.items) {
    expect(item.fontSize, item.text).toBeLessThanOrEqual(14);
    expect(item.textAlign, item.text).toBe('left');
    expect(item.height, item.text).toBeLessThanOrEqual(38);
    expect(item.background, item.text).toMatch(/rgba\(0, 0, 0, 0\)|transparent/);
  }
  const longItem = metrics.items.find(i => i.text.includes('非常非常长'));
  expect(longItem).toBeTruthy();
  expect(longItem.labelScrollW).toBeGreaterThan(longItem.labelClientW);
  await page.waitForTimeout(350);
    await page.waitForTimeout(350);
  await page.screenshot({ path: `${SHOT}/chat-session-menu.png` });
  await page.keyboard.press('ArrowDown');
  await expect(page.locator('.ui-menu-item:focus')).toHaveCount(1);
  await page.keyboard.press('Escape');
  await expect(menu).toBeHidden();
});

test('主要菜单逐个打开截图', async ({ page }) => {
  await installAllMocks(page);
  // 漏洞行操作更多菜单
  await page.goto('./#/vulnerabilities');
  await expect(page.locator('.nav-item.active')).toBeVisible();
  const more = page.getByRole('button', { name: /更多操作/ }).first();
  await more.waitFor({ timeout: 10000 }).catch(() => {});
  if (await more.count()) {
    await more.click();
    await expect(page.locator('.ui-menu')).toBeVisible();
    await page.waitForTimeout(350);
    await page.screenshot({ path: `${SHOT}/vuln-row-menu.png` });
    await page.keyboard.press('Escape');
  }
  // 列设置菜单
  const colBtn = page.getByRole('button', { name: /列设置/ }).first();
  if (await colBtn.count()) {
    await colBtn.click();
    await expect(page.locator('.dt-menu')).toBeVisible();
    await page.waitForTimeout(350);
    await page.screenshot({ path: `${SHOT}/table-columns-menu.png` });
    await page.keyboard.press('Escape');
  }
  // 资产导出菜单
  await page.goto('./#/assets');
  await expect(page.locator('.nav-item.active')).toBeVisible();
  const exp = page.getByRole('button', { name: /导出/ }).first();
  await exp.waitFor({ timeout: 10000 }).catch(() => {});
  if (await exp.count()) {
    await exp.click();
    await expect(page.locator('.ui-menu')).toBeVisible();
    await page.waitForTimeout(350);
    await page.screenshot({ path: `${SHOT}/assets-export-menu.png` });
    await page.keyboard.press('Escape');
  }
  // 用户菜单 / 主题菜单 / 通知
  await page.goto('./#/dashboard');
  await expect(page.locator('.nav-item.active')).toBeVisible();
  await page.getByRole('button', { name: /用户菜单/ }).click();
  await expect(page.locator('.user-menu')).toBeVisible();
  await page.waitForTimeout(350);
    await page.screenshot({ path: `${SHOT}/user-menu.png` });
  await page.keyboard.press('Escape');
  await page.getByRole('button', { name: /主题/ }).first().click();
  await expect(page.locator('.user-menu')).toBeVisible();
  await page.waitForTimeout(350);
    await page.screenshot({ path: `${SHOT}/theme-menu.png` });
  await page.keyboard.press('Escape');
  await page.getByRole('button', { name: /通知/ }).first().click();
  await expect(page.locator('.notification-menu')).toBeVisible();
  await page.waitForTimeout(350);
    await page.screenshot({ path: `${SHOT}/notification-menu.png` });
  await page.keyboard.press('Escape');
  // 命令面板
  await page.keyboard.press('Control+k');
  await expect(page.locator('.palette-item').first()).toBeVisible();
  await page.waitForTimeout(350);
    await page.screenshot({ path: `${SHOT}/command-palette.png` });
  await page.keyboard.press('Escape');
});
