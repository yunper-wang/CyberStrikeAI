import { mkdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, test } from '@playwright/test';
import { PAGE_IDS } from './mock.mjs';
import { installAllMocks } from './mock-all.mjs';

/**
 * 全量冒烟：登录页 + 21 页（1440×1000 截图存 screenshots-after/<page>.png），
 * 关键页加 1024/390 窄屏截图（screenshots-after/narrow/）。
 * 每页断言：无 console/page error、无未 mock 请求、文档级横向溢出为 0；
 * 量测表格超出视口像素与操作列（末列）可见性，汇总写 metrics.json。
 * 联系表 contact.png 由 tests/contact-sheet.py 生成。
 */
const SHOTS_DIR = fileURLToPath(new URL('../../../../screenshots-after/', import.meta.url));
const NARROW_PAGES = [
  'dashboard', 'chat', 'projects', 'vulnerabilities', 'webshell', 'c2', 'settings'
];
const metrics = {};

function watchErrors(page) {
  const errors = [];
  page.on('console', msg => {
    if (msg.type() === 'error') errors.push(`console: ${msg.text()}`);
  });
  page.on('pageerror', err => errors.push(`pageerror: ${err.message}`));
  return errors;
}

async function measure(page) {
  return page.evaluate(() => {
    const docOverflow = Math.max(
      0, document.documentElement.scrollWidth - window.innerWidth);
    const tables = [...document.querySelectorAll('table')].map(table => {
      const rect = table.getBoundingClientRect();
      const wrap = table.closest('.table-wrap');
      const lastHeader = table.querySelector('thead th:last-child');
      const lastRect = lastHeader?.getBoundingClientRect();
      return {
        beyondViewportPx: Math.max(0, Math.round(rect.right - window.innerWidth)),
        wrapScrollable: wrap ? wrap.scrollWidth > wrap.clientWidth + 1 : false,
        lastColumnLabel: lastHeader?.textContent?.trim() || '',
        lastColumnVisible: lastRect
          ? lastRect.left < window.innerWidth && lastRect.right <= window.innerWidth + 1
          : null
      };
    });
    const activeNav = document.querySelector('.nav-item.active');
    const navRect = activeNav?.getBoundingClientRect();
    return {
      docOverflowPx: docOverflow,
      tableCount: tables.length,
      maxTableBeyondViewportPx: tables.reduce(
        (max, t) => Math.max(max, t.beyondViewportPx), 0),
      scrollableTables: tables.filter(t => t.wrapScrollable).length,
      actionColumns: tables
        .filter(t => t.lastColumnLabel.includes('操作'))
        .map(t => ({ label: t.lastColumnLabel, visible: t.lastColumnVisible })),
      activeNavVisible: navRect
        ? navRect.top >= 0 && navRect.bottom <= window.innerHeight
        : false,
      h1: document.querySelector('.page-head h1, .chat-sess-head h1')?.textContent?.trim() || ''
    };
  });
}

async function gotoPage(page, pageId) {
  await page.goto(`./#/${pageId}`);
  await expect(page.locator('.nav-item.active')).toBeVisible();
  await expect(page.locator('.page-head h1, .chat-sess-head h1')).toBeVisible();
  // 等骨架屏消失（数据已落地），再给图表/布局一帧稳定时间
  await expect(page.locator('.skeleton-rows')).toHaveCount(0, { timeout: 15000 });
  await page.waitForTimeout(350);
}

function assertClean(page, errors, label) {
  expect(errors, `${label} 不应有 console/page error`).toEqual([]);
  expect(page.__unmocked, `${label} 不应有未 mock 请求`).toEqual([]);
}

test.beforeAll(async () => {
  await mkdir(join(SHOTS_DIR, 'narrow'), { recursive: true });
});

test.afterAll(async () => {
  await writeFile(join(SHOTS_DIR, 'metrics.json'),
    `${JSON.stringify(metrics, null, 2)}\n`);
});

test('登录页渲染、无溢出、无报错', async ({ page }) => {
  const errors = watchErrors(page);
  await installAllMocks(page, {}, { authenticated: false });
  await page.goto('./');
  await expect(page.getByRole('heading', { name: '登录' })).toBeVisible();
  await expect(page.getByPlaceholder('请输入用户名')).toBeVisible();
  await page.waitForTimeout(300);
  metrics.login = await measure(page);
  expect(metrics.login.docOverflowPx).toBe(0);
  assertClean(page, errors, 'login');
  await page.screenshot({ path: join(SHOTS_DIR, 'login.png') });
});

for (const pageId of PAGE_IDS) {
  test(`页面 ${pageId} 渲染、截图、无溢出/未mock/报错`, async ({ page }) => {
    const errors = watchErrors(page);
    await installAllMocks(page);
    await gotoPage(page, pageId);
    metrics[pageId] = await measure(page);
    expect(metrics[pageId].docOverflowPx, `${pageId} 文档级横向溢出`).toBe(0);
    expect(metrics[pageId].activeNavVisible, `${pageId} 侧栏高亮项应在视野内`).toBe(true);
    for (const col of metrics[pageId].actionColumns) {
      expect(col.visible, `${pageId} 操作列首屏可见`).toBe(true);
    }
    assertClean(page, errors, pageId);
    await page.screenshot({ path: join(SHOTS_DIR, `${pageId}.png`) });
  });
}

for (const pageId of NARROW_PAGES) {
  for (const width of [1024, 390]) {
    test(`窄屏 ${pageId} @${width} 无文档级溢出`, async ({ page }) => {
      const errors = watchErrors(page);
      await page.setViewportSize({ width, height: width === 390 ? 844 : 900 });
      await installAllMocks(page);
      await gotoPage(page, pageId);
      const m = await measure(page);
      metrics[`narrow/${pageId}-${width}`] = m;
      expect(m.docOverflowPx, `${pageId}@${width} 文档级横向溢出`).toBe(0);
      assertClean(page, errors, `${pageId}@${width}`);
      await page.screenshot({
        path: join(SHOTS_DIR, 'narrow', `${pageId}-${width}.png`)
      });
    });
  }
}
