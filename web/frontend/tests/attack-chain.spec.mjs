import { expect, test } from '@playwright/test';
import { installAllMocks } from './mock-all.mjs';

/**
 * 攻击链抽屉回归：图谱可读呈现、空链空态、英文缓存报错中文映射。
 * 截图存 screenshots-v3/attack-chain/ 供目检。
 */

const SHOT_DIR = '../../../screenshots-v3/attack-chain';

const CHAIN = {
  nodes: [
    {
      id: 'target:abc', type: 'target', label: 'https://dvwa.example.com/login.php',
      metadata: { target: 'https://dvwa.example.com/login.php' }, risk_score: 35
    },
    {
      id: 'tool:1', type: 'tool', label: 'http_request', tool_execution_id: 'exec-1',
      metadata: {
        tool_name: 'http_request', status: 'completed',
        arguments: { url: 'https://dvwa.example.com/login.php', method: 'GET' },
        result_preview: '200 OK，登录表单存在 username/password 参数。', error: ''
      },
      risk_score: 20
    },
    {
      id: 'tool:2', type: 'tool', label: 'sqlmap_scan', tool_execution_id: 'exec-2',
      metadata: {
        tool_name: 'sqlmap_scan', status: 'completed',
        arguments: { target: 'https://dvwa.example.com/login.php', level: 3 },
        result_preview: 'username 参数可注入（boolean-based blind）。', error: ''
      },
      risk_score: 20
    },
    {
      id: 'vuln:1', type: 'vulnerability', label: '登录页 SQL 注入，可直接拖库',
      metadata: {
        vulnerability_id: 'vuln-1', severity: 'critical', status: '待处理',
        target: 'https://dvwa.example.com/login.php'
      },
      risk_score: 90
    }
  ],
  edges: [
    { id: 'e1', source: 'tool:1', target: 'target:abc', type: 'depends_on', weight: 1 },
    { id: 'e2', source: 'tool:1', target: 'tool:2', type: 'leads_to', weight: 1 },
    { id: 'e3', source: 'tool:2', target: 'target:abc', type: 'depends_on', weight: 1 },
    { id: 'e4', source: 'tool:2', target: 'vuln:1', type: 'exploits', weight: 2 },
    { id: 'e5', source: 'vuln:1', target: 'target:abc', type: 'leads_to', weight: 1 }
  ],
  context_summaries: []
};

async function setup(page, handler) {
  await installAllMocks(page);
  await page.route('**/api/**', async route => {
    const path = new URL(route.request().url()).pathname.replace(/^\/api/, '');
    if (path.startsWith('/attack-chain/')) return handler(route);
    return route.fallback();
  });
  await page.goto('./#/chat?conversation=conv-1');
  await expect(page.locator('.nav-item.active')).toBeVisible();
  await page.getByRole('button', { name: '攻击链' }).first().click();
}

test('攻击链图谱：节点/图例/详情可读，关系不露原始 ID', async ({ page }) => {
  await setup(page, route => route.fulfill({
    status: 200,
    contentType: 'application/json; charset=utf-8',
    body: JSON.stringify(CHAIN)
  }));
  const drawer = page.locator('.drawer, [role="dialog"]').last();
  await expect(drawer.getByText('目标', { exact: false }).first()).toBeVisible({ timeout: 15000 });
  await expect(drawer.getByText('漏洞', { exact: false }).first()).toBeVisible();
  await page.waitForTimeout(1200); // cytoscape 布局稳定
  await page.screenshot({ path: `${SHOT_DIR}/graph.png` });
  // 切列表视图：关系以标签名呈现
  await drawer.getByRole('button', { name: '列表' }).click();
  await expect(drawer.getByText(/推进到|利用/).first()).toBeVisible();
  await expect(drawer.getByText('tool:1').filter({ visible: true })).toHaveCount(0);
  await page.screenshot({ path: `${SHOT_DIR}/list.png` });
  expect(page.__unmocked).toEqual([]);
});

test('空攻击链：空态说明，不报错', async ({ page }) => {
  await setup(page, route => route.fulfill({
    status: 200,
    contentType: 'application/json; charset=utf-8',
    body: JSON.stringify({ nodes: [], edges: [], context_summaries: [] })
  }));
  await expect(page.getByText(/暂无攻击链|尚无.*攻击链|还没有/).first())
    .toBeVisible({ timeout: 15000 });
  await expect(page.getByText(/could not be reloaded/)).toHaveCount(0);
  await page.screenshot({ path: `${SHOT_DIR}/empty.png` });
  expect(page.__unmocked).toEqual([]);
});

test('缓存报错：中文可读提示带重试，不裸露英文', async ({ page }) => {
  await setup(page, route => route.fulfill({
    status: 500,
    contentType: 'application/json; charset=utf-8',
    body: JSON.stringify({ error: 'attack chain cache could not be reloaded' })
  }));
  await expect(page.getByText(/缓存的攻击链未能重新加载|攻击链.*失败/).first())
    .toBeVisible({ timeout: 15000 });
  await expect(page.getByRole('button', { name: /重试|重新生成/ }).first()).toBeVisible();
  await page.screenshot({ path: `${SHOT_DIR}/error.png` });
  expect(page.__unmocked).toEqual([]);
});
