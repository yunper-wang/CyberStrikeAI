import { expect, test } from '@playwright/test';
import { installAllMocks } from './mock-all.mjs';

/**
 * v2 打磨专项测试：命令面板 / 快捷键帮助 / 主题 / 表格密度与列显隐 /
 * 筛选 chips / 批量选择条 / 键盘导航 / 1000 行表格性能。
 *
 * 复用现有 fixture：installAllMocks（mock-all.mjs 合并四组 mock，route 拦截
 * /api/** 并以 localStorage 'cyberstrike-auth' 注入登录态），baseURL 与
 * webServer（127.0.0.1:5199）来自 playwright.config.mjs，不新造后端。
 * 个别用例通过 installAllMocks 的 overrides 覆盖单个端点（如漏洞列表
 * 造 3 行 / 1000 行），其余端点仍走合并 mock。
 *
 * 选择器容错约定（功能由并行 agent 实现，命名可能略有差异）：
 * 优先 role / text / aria-label，其次语义化 class 片段（chip、palette、
 * batch 等）；每个多策略定位都在注释里标明假设，全部策略落空时抛错并
 * 列出已尝试的策略——不静默跳过，功能缺失必须红。
 */

const THEME_KEY = 'cyberstrike-theme';

/* ---------------- 通用小工具 ---------------- */

function watchErrors(page) {
  const errors = [];
  page.on('console', msg => {
    if (msg.type() === 'error') errors.push(`console: ${msg.text()}`);
  });
  page.on('pageerror', err => errors.push(`pageerror: ${err.message}`));
  return errors;
}

function expectClean(page, errors, label) {
  expect(errors, `${label} 不应有 console/page error`).toEqual([]);
  expect(page.__unmocked, `${label} 不应有未 mock 请求`).toEqual([]);
}

/** 与 smoke/interactions 一致的就绪判定：侧栏高亮 + 骨架屏消失。 */
async function gotoReady(page, hash) {
  await page.goto(`./#/${hash}`);
  await expect(page.locator('.nav-item.active')).toBeVisible();
  await expect(page.locator('.skeleton-rows')).toHaveCount(0, { timeout: 15000 });
}

/** 在候选 locator 中返回第一个可见的（逐个探活，不吃 expect 超时）。 */
async function firstVisible(candidates) {
  for (const [strategy, locator] of candidates) {
    const count = await locator.count().catch(() => 0);
    for (let i = 0; i < Math.min(count, 6); i += 1) {
      const item = locator.nth(i);
      if (await item.isVisible().catch(() => false)) return { strategy, locator: item };
    }
  }
  return null;
}

function strategyError(what, candidates, hint) {
  const tried = candidates.map(([name]) => name).join('；');
  return new Error(`${what} 未找到。已尝试策略：${tried}。${hint || ''}`);
}

/**
 * 通用「选一项」：覆盖 v2 可能的四种实现形态——
 * 1) <select aria-label=主题/密度>；2) role=radio 分段控件；
 * 3) 菜单项/选项/按钮直接可见；4) 先点触发按钮（主题/外观/密度…）再选，
 *    主题还可能藏在用户菜单里（extraTriggers）。
 * labels/triggers 均为正则数组，按顺序尝试；全落空抛错列明策略。
 */
async function chooseOption(page, { what, labels, triggers = [], selectSelector, extraTriggers = [] }) {
  const direct = async () => {
    if (selectSelector) {
      const selects = page.locator(selectSelector);
      const n = await selects.count().catch(() => 0);
      for (let i = 0; i < n; i += 1) {
        const sel = selects.nth(i);
        if (!(await sel.isVisible().catch(() => false))) continue;
        const value = await sel.evaluate((el, sources) => {
          const patterns = sources.map(s => new RegExp(s, 'i'));
          const opt = [...el.options].find(o =>
            patterns.some(p => p.test(o.textContent.trim()) || p.test(o.value)));
          return opt ? opt.value : null;
        }, labels.map(r => r.source)).catch(() => null);
        if (value !== null) {
          await sel.selectOption(value);
          return `select(${selectSelector})=${value}`;
        }
      }
    }
    for (const role of ['radio', 'menuitemradio', 'menuitem', 'option', 'button']) {
      for (const label of labels) {
        const hit = await firstVisible([
          [`role=${role} name=${label}`, page.getByRole(role, { name: label })]
        ]);
        if (hit) {
          await hit.locator.click();
          return hit.strategy;
        }
      }
    }
    return null;
  };

  let strategy = await direct();
  if (strategy) return strategy;

  for (const trigger of [...triggers, ...extraTriggers]) {
    const hit = await firstVisible([
      [`触发按钮 ${trigger}`, page.getByRole('button', { name: trigger })],
      [`触发元素 ${trigger}`, page.locator(
        `[aria-label*="主题"], [aria-label*="外观"], [aria-label*="密度"], [aria-label*="theme" i]`
      ).filter({ hasText: trigger })]
    ]);
    if (!hit) continue;
    await hit.locator.click();
    await page.waitForTimeout(300);
    strategy = await direct();
    if (strategy) return `${hit.strategy} → ${strategy}`;
    // 触发按钮本身可能就是浅/深两态切换（无菜单）：由调用方断言结果，
    // 这里先关掉可能打开的菜单，避免遮挡后续策略。
    await page.keyboard.press('Escape').catch(() => {});
    await page.waitForTimeout(150);
  }
  throw strategyError(what,
    labels.map(l => [`选项 ${l}`]).concat(triggers.map(t => [`触发 ${t}`])),
    '假设：选项文案为中文（深色/浅色/跟随系统、紧凑/舒适等）或英文 Dark/Light/System，'
    + '且入口在顶栏、用户菜单或表格工具栏。若实现用了别的文案，请同步更新本文件 labels。');
}

async function blurActive(page) {
  await page.evaluate(() => {
    if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
  });
}

async function activeElementInfo(page) {
  return page.evaluate(() => {
    const el = document.activeElement;
    if (!el || el === document.body) return { tag: 'body', label: '', text: '' };
    return {
      tag: el.tagName.toLowerCase(),
      label: el.getAttribute('aria-label') || '',
      text: (el.textContent || '').trim().slice(0, 60),
      placeholder: el.getAttribute('placeholder') || ''
    };
  });
}

/* ---------------- 命令面板 ---------------- */

/**
 * 面板状态快照（DOM 探查，多策略）：
 * 容器假设 role=dialog（aria-label 含命令/搜索/快速跳转）或 class 含
 * palette/cmdk；输入框假设 placeholder/aria-label 含搜索/命令/跳转，
 * 或 role=combobox；选项假设 role=option/menuitem 或 class 含
 * command-item/palette-item；选中态假设 aria-selected / aria-current /
 * data-active / class active|selected，或输入框 aria-activedescendant。
 */
async function paletteState(page) {
  return page.evaluate(() => {
    const visible = el => {
      if (!el) return false;
      const r = el.getBoundingClientRect();
      const s = getComputedStyle(el);
      return r.width > 0 && r.height > 0 && s.visibility !== 'hidden' && s.display !== 'none';
    };
    const containers = [...document.querySelectorAll(
      '[role="dialog"], [class*="palette"], [class*="cmdk"], [data-command-palette]')]
      .filter(visible);
    const inputs = [...document.querySelectorAll('input')].filter(el => visible(el)
      && (/搜索|命令|跳转|command|search/i.test(
        `${el.placeholder || ''} ${el.getAttribute('aria-label') || ''}`)
        || el.getAttribute('role') === 'combobox'));
    const input = inputs.find(el => containers.some(c => c.contains(el))) || inputs[0] || null;
    const root = (input && containers.find(c => c.contains(input)))
      || containers.find(c => c.querySelector('[role="option"], [role="menuitem"]'))
      || null;
    const optionEls = root
      ? [...root.querySelectorAll(
        '[role="option"], [role="menuitem"], [data-command-item], '
        + '[class*="command-item"], [class*="palette-item"], [class*="cmdk-item"]')]
        .filter(visible)
      : [];
    const activeId = input?.getAttribute('aria-activedescendant') || '';
    const options = optionEls.map(el => ({
      text: (el.textContent || '').trim().replace(/\s+/g, ' ').slice(0, 80),
      selected: el.getAttribute('aria-selected') === 'true'
        || el.getAttribute('aria-current') === 'true'
        || el.dataset.active === 'true' || el.dataset.selected === 'true'
        || /(^|\s)(active|selected|highlighted)(\s|$)/.test(el.className || '')
        || (activeId !== '' && el.id === activeId)
    }));
    return {
      open: Boolean(root && input && root.contains(input)),
      inputFocused: Boolean(input && document.activeElement === input),
      inputValue: input ? input.value : null,
      options,
      selectedIndex: options.findIndex(o => o.selected),
      rootText: root ? (root.textContent || '').trim().replace(/\s+/g, ' ').slice(0, 400) : ''
    };
  });
}

async function paletteInput(page) {
  const hit = await firstVisible([
    ['placeholder 含搜索/命令/跳转',
      page.getByPlaceholder(/搜索页面|输入命令|快速跳转|搜索.*命令|命令|搜索/)],
    ['role=combobox', page.getByRole('combobox')],
    ['dialog 内文本输入框',
      page.locator('[role="dialog"] input[type="text"], [role="dialog"] input:not([type])')],
    ['palette 容器内输入框', page.locator('[class*="palette"] input, [class*="cmdk"] input')]
  ]);
  if (!hit) {
    throw strategyError('命令面板输入框', [
      ['placeholder 含搜索/命令/跳转'], ['role=combobox'],
      ['dialog 内文本输入框'], ['palette 容器内输入框']
    ], '假设面板打开后有可输入的搜索框。');
  }
  return hit.locator;
}

async function openPalette(page, key = 'Control+k') {
  await blurActive(page);
  await page.keyboard.press(key);
  await expect.poll(async () => (await paletteState(page)).open,
    { message: `${key} 应打开命令面板`, timeout: 5000 }).toBe(true);
  await expect.poll(async () => (await paletteState(page)).inputFocused,
    { message: '命令面板打开后输入框应自动聚焦', timeout: 5000 }).toBe(true);
  return paletteInput(page);
}

async function expectPaletteClosed(page) {
  await expect.poll(async () => (await paletteState(page)).open,
    { message: '命令面板应已关闭', timeout: 5000 }).toBe(false);
}

test.describe('命令面板', () => {
  test('Ctrl+K 打开、输入框聚焦、列出页面选项', async ({ page }) => {
    const errors = watchErrors(page);
    await installAllMocks(page);
    await gotoReady(page, 'dashboard');
    await openPalette(page, 'Control+k');
    const state = await paletteState(page);
    expect(state.options.length, '面板应列出可跳转选项').toBeGreaterThanOrEqual(5);
    expect(state.options.some(o => o.text.includes('漏洞')),
      `选项应包含漏洞管理，实际：${state.options.map(o => o.text).join(' / ')}`).toBe(true);
    expectClean(page, errors, 'palette-open');
  });

  test('⌘K（Meta+K）同样打开命令面板', async ({ page }) => {
    const errors = watchErrors(page);
    await installAllMocks(page);
    await gotoReady(page, 'dashboard');
    await openPalette(page, 'Meta+k');
    expect((await paletteState(page)).options.length).toBeGreaterThan(0);
    expectClean(page, errors, 'palette-meta-k');
  });

  test('输入过滤：命中收窄、无结果有空态、清空恢复', async ({ page }) => {
    const errors = watchErrors(page);
    await installAllMocks(page);
    await gotoReady(page, 'dashboard');
    const input = await openPalette(page);
    const initial = (await paletteState(page)).options.length;

    await input.fill('漏洞');
    await expect.poll(async () => {
      const s = await paletteState(page);
      return s.options.length > 0
        && s.options.every(o => o.text.includes('漏洞'))
        && s.options.length < initial;
    }, { message: '输入「漏洞」后选项应只剩命中项', timeout: 5000 }).toBe(true);

    await input.fill('不存在的命令xyz');
    await expect.poll(async () => {
      const s = await paletteState(page);
      return s.options.length === 0 || /无结果|没有|未找到|无匹配/.test(s.rootText);
    }, { message: '无命中时应显示空态而非残留选项', timeout: 5000 }).toBe(true);

    await input.fill('');
    await expect.poll(async () => (await paletteState(page)).options.length,
      { message: '清空输入后应恢复全部选项', timeout: 5000 }).toBeGreaterThanOrEqual(initial);
    expectClean(page, errors, 'palette-filter');
  });

  test('上下键移动选中、回车跳转并关闭面板', async ({ page }) => {
    const errors = watchErrors(page);
    await installAllMocks(page);
    await gotoReady(page, 'dashboard');
    const input = await openPalette(page);
    await input.fill('管理');
    await expect.poll(async () => (await paletteState(page)).options.length,
      { message: '「管理」应命中多个页面', timeout: 5000 }).toBeGreaterThanOrEqual(3);

    const before = (await paletteState(page)).selectedIndex;
    await page.keyboard.press('ArrowDown');
    await expect.poll(async () => (await paletteState(page)).selectedIndex,
      { message: 'ArrowDown 应移动选中项', timeout: 5000 }).not.toBe(before);
    const afterDown = (await paletteState(page)).selectedIndex;
    await page.keyboard.press('ArrowDown');
    await expect.poll(async () => (await paletteState(page)).selectedIndex,
      { timeout: 5000 }).not.toBe(afterDown);
    const afterDown2 = (await paletteState(page)).selectedIndex;
    await page.keyboard.press('ArrowUp');
    await expect.poll(async () => (await paletteState(page)).selectedIndex,
      { message: 'ArrowUp 应回退选中项', timeout: 5000 }).toBe(afterDown);
    expect(afterDown2).toBeGreaterThan(afterDown);

    await page.keyboard.press('Enter');
    await expectPaletteClosed(page);
    await expect(page).toHaveURL(
      /#\/(projects|assets|vulnerabilities|tasks|roles-management|webshell)/);
    await expect(page.locator('.nav-item.active')).toBeVisible();
    expectClean(page, errors, 'palette-arrow-enter');
  });

  test('Esc 关闭并把焦点还给打开前的元素', async ({ page }) => {
    const errors = watchErrors(page);
    await installAllMocks(page);
    await gotoReady(page, 'dashboard');
    const bell = page.getByRole('button', { name: /^通知/ });
    await bell.focus();
    await page.keyboard.press('Control+k');
    await expect.poll(async () => (await paletteState(page)).open,
      { timeout: 5000 }).toBe(true);
    await page.keyboard.press('Escape');
    await expectPaletteClosed(page);
    await expect.poll(async () => (await activeElementInfo(page)).label,
      { message: 'Esc 后焦点应回到通知铃', timeout: 5000 }).toMatch(/^通知/);
    expectClean(page, errors, 'palette-esc-focus');
  });

  test('Tab 焦点被困在面板内（不逃逸到背景页）', async ({ page }) => {
    const errors = watchErrors(page);
    await installAllMocks(page);
    await gotoReady(page, 'dashboard');
    await openPalette(page);
    for (let i = 0; i < 8; i += 1) {
      await page.keyboard.press('Tab');
      const inside = await page.evaluate(() => {
        const el = document.activeElement;
        if (!el || el === document.body) return false;
        return Boolean(el.closest(
          '[role="dialog"], [class*="palette"], [class*="cmdk"], [data-command-palette]'));
      });
      expect(inside, `第 ${i + 1} 次 Tab 后焦点仍应在面板内`).toBe(true);
    }
    await page.keyboard.press('Escape');
    await expectPaletteClosed(page);
    expectClean(page, errors, 'palette-focus-trap');
  });
});

/* ---------------- 快捷键帮助 ---------------- */

async function shortcutHelpState(page) {
  return page.evaluate(() => {
    const visible = el => {
      const r = el.getBoundingClientRect();
      const s = getComputedStyle(el);
      return r.width > 0 && r.height > 0 && s.visibility !== 'hidden' && s.display !== 'none';
    };
    const dialog = [...document.querySelectorAll(
      '[role="dialog"], [class*="shortcut"], [class*="hotkey"]')]
      .filter(visible)
      .find(el => /快捷键|键盘|shortcut/i.test(el.textContent || ''));
    return {
      open: Boolean(dialog),
      text: dialog ? (dialog.textContent || '').replace(/\s+/g, ' ').slice(0, 800) : ''
    };
  });
}

test.describe('快捷键帮助', () => {
  test('? 打开帮助、列出主要快捷键、Esc 关闭', async ({ page }) => {
    const errors = watchErrors(page);
    await installAllMocks(page);
    await gotoReady(page, 'dashboard');
    await blurActive(page);
    await page.keyboard.press('?');
    await page.waitForTimeout(300);
    if (!(await shortcutHelpState(page)).open) {
      // 个别键盘布局下 '?' 需 Shift+/ 才产生同一 key 值
      await page.keyboard.press('Shift+/');
    }
    await expect.poll(async () => (await shortcutHelpState(page)).open,
      { message: '? 应打开快捷键帮助', timeout: 5000 }).toBe(true);
    const { text } = await shortcutHelpState(page);
    expect(text, '帮助应列出命令面板快捷键').toMatch(/⌘K|Ctrl\+K|Control\+K|⌘\s*K/);
    expect(text, '帮助应列出 Esc').toMatch(/Esc/);
    await page.keyboard.press('Escape');
    await expect.poll(async () => (await shortcutHelpState(page)).open,
      { message: 'Esc 应关闭快捷键帮助', timeout: 5000 }).toBe(false);
    expectClean(page, errors, 'shortcut-help');
  });

  test('在输入框里打 ? 不触发帮助（正常输入）', async ({ page }) => {
    const errors = watchErrors(page);
    await installAllMocks(page);
    await gotoReady(page, 'vulnerabilities');
    const search = page.getByPlaceholder(/搜索标题/);
    await search.click();
    await page.keyboard.press('?');
    await expect(search).toHaveValue(/\?/);
    await page.waitForTimeout(300);
    expect((await shortcutHelpState(page)).open,
      '输入框内 ? 不应打开快捷键帮助').toBe(false);
    expect((await paletteState(page)).open).toBe(false);
    expectClean(page, errors, 'shortcut-help-in-input');
  });
});

/* ---------------- 主题 ---------------- */

const THEME_LABELS = {
  dark: [/^深色/, /^暗色/, /深色模式/, /^dark$/i],
  light: [/^浅色/, /^亮色/, /浅色模式/, /^light$/i],
  system: [/跟随系统/, /跟随设备/, /^自动/, /^system$/i]
};

async function themeState(page) {
  return page.evaluate(key => ({
    dataTheme: document.documentElement.dataset.theme || '',
    stored: localStorage.getItem(key)
  }), THEME_KEY);
}

async function chooseTheme(page, pref) {
  const strategy = await chooseOption(page, {
    what: `主题选项「${pref}」`,
    labels: THEME_LABELS[pref],
    triggers: [/主题/, /外观/, /切换.*(深色|浅色)/, /深色模式|浅色模式/, /theme/i],
    selectSelector: 'select[aria-label*="主题"], select[aria-label*="外观"], '
      + 'select[aria-label*="theme" i]',
    // 主题入口可能收在用户菜单里（顶栏用户 chip，aria-haspopup=menu）
    extraTriggers: [/示例用户/, /用户菜单/, /账户|账号/]
  }).catch(async err => {
    // 两态切换按钮形态：点触发后已切到目标主题则视为成功
    const state = await themeState(page);
    if ((pref === 'dark' || pref === 'light') && state.dataTheme === pref) {
      return '两态切换按钮';
    }
    throw err;
  });
  return strategy;
}

function expectStoredPref(stored, pref) {
  expect(stored, `localStorage ${THEME_KEY} 应已写入`).toBeTruthy();
  const synonyms = pref === 'system' ? ['system', 'auto'] : [pref];
  expect(synonyms.some(s => stored.toLowerCase().includes(s)),
    `localStorage ${THEME_KEY}=${stored} 应表达偏好 ${pref}`).toBe(true);
}

test.describe('主题切换', () => {
  test('切深色：html[data-theme]=dark、持久化、刷新保持', async ({ page }) => {
    const errors = watchErrors(page);
    await page.emulateMedia({ colorScheme: 'light' });
    await installAllMocks(page);
    await gotoReady(page, 'dashboard');
    await chooseTheme(page, 'dark');
    await expect.poll(async () => (await themeState(page)).dataTheme,
      { message: '切深色后 html[data-theme] 应为 dark', timeout: 5000 }).toBe('dark');
    expectStoredPref((await themeState(page)).stored, 'dark');

    await page.reload();
    await expect(page.locator('.nav-item.active')).toBeVisible();
    await expect.poll(async () => (await themeState(page)).dataTheme,
      { message: '刷新后应保持深色（持久化）', timeout: 5000 }).toBe('dark');
    expectClean(page, errors, 'theme-dark-persist');
  });

  test('切浅色：预置深色后经 UI 切回浅色并持久化', async ({ page }) => {
    const errors = watchErrors(page);
    await page.emulateMedia({ colorScheme: 'dark' });
    await installAllMocks(page);
    // 预置偏好（在 installAllMocks 的登录态注入之后追加 init script）
    await page.addInitScript(key => localStorage.setItem(key, 'dark'), THEME_KEY);
    await gotoReady(page, 'dashboard');
    await expect.poll(async () => (await themeState(page)).dataTheme,
      { message: '预置 dark 应首屏即深色', timeout: 5000 }).toBe('dark');
    await chooseTheme(page, 'light');
    await expect.poll(async () => (await themeState(page)).dataTheme,
      { message: '切浅色后 html[data-theme] 应为 light', timeout: 5000 }).toBe('light');
    expectStoredPref((await themeState(page)).stored, 'light');
    expectClean(page, errors, 'theme-light');
  });

  test('跟随系统：按系统配色解析且系统变化时实时跟随', async ({ page }) => {
    const errors = watchErrors(page);
    await page.emulateMedia({ colorScheme: 'dark' });
    await installAllMocks(page);
    await gotoReady(page, 'dashboard');
    await chooseTheme(page, 'system');
    await expect.poll(async () => (await themeState(page)).dataTheme,
      { message: '系统深色时 data-theme 应解析为 dark', timeout: 5000 }).toBe('dark');
    expectStoredPref((await themeState(page)).stored, 'system');

    await page.emulateMedia({ colorScheme: 'light' });
    await expect.poll(async () => (await themeState(page)).dataTheme,
      { message: '系统切浅色后应实时跟随为 light（无需刷新）', timeout: 5000 }).toBe('light');
    expectClean(page, errors, 'theme-system');
  });

  test('存储值为非法字符串时回退到合法主题且页面可用', async ({ page }) => {
    const errors = watchErrors(page);
    await installAllMocks(page);
    await page.addInitScript(key => localStorage.setItem(key, 'bogus-xyz'), THEME_KEY);
    await gotoReady(page, 'dashboard');
    const { dataTheme } = await themeState(page);
    expect(['light', 'dark'],
      `非法偏好应回退为 light/dark，实际 data-theme=${dataTheme}`).toContain(dataTheme);
    await expect(page.locator('.page-head h1')).toBeVisible();
    expectClean(page, errors, 'theme-invalid-fallback');
  });
});

/* ---------------- 表格：密度 / 列显隐 / chips / 批量 ---------------- */

function vulnRow(i, prefix = '示例漏洞') {
  const now = new Date().toISOString();
  return {
    id: `v${i}`, title: `${prefix}-${String(i).padStart(4, '0')}`,
    severity: 'high', status: 'open', type: 'xss',
    target: `https://example.com/${i}`, project_id: 'p1',
    created_at: now, updated_at: now
  };
}

function vulnListOverride(rows) {
  return {
    'GET /vulnerabilities': { vulnerabilities: rows, total: rows.length, navigation: [] },
    'GET /vulnerabilities/stats': {
      total: rows.length,
      by_severity: { critical: 0, high: rows.length, medium: 0, low: 0, info: 0 },
      by_status: { open: rows.length, confirmed: 0, fixed: 0 }
    }
  };
}

/** 表格密度量测：首行高 + 单元格上下 padding + 密度标记（attr/class）。 */
async function tableDensity(page) {
  return page.evaluate(() => {
    const table = document.querySelector('table');
    const row = table?.querySelector('tbody tr');
    const cell = row?.querySelector('td');
    if (!table || !row || !cell) return null;
    const cs = getComputedStyle(cell);
    const marks = [document.documentElement, document.body, table,
      table.closest('.table-wrap')].filter(Boolean)
      .map(el => `${el.dataset.density || ''}|${el.className || ''}`).join(' ');
    return {
      rowHeight: Math.round(row.getBoundingClientRect().height),
      padTop: Number.parseFloat(cs.paddingTop) || 0,
      padBottom: Number.parseFloat(cs.paddingBottom) || 0,
      mark: marks
    };
  });
}

async function chooseDensity(page, kind) {
  const labels = kind === 'compact'
    ? [/^紧凑/, /小行高/, /^dense$/i, /^compact$/i]
    : [/^舒适/, /^标准/, /^默认/, /^宽松/, /^comfortable$/i, /^normal$/i];
  return chooseOption(page, {
    what: `表格密度「${kind}」`,
    labels,
    triggers: [/密度/, /行高/, /表格设置/, /density/i],
    selectSelector: 'select[aria-label*="密度"], select[aria-label*="行高"], '
      + 'select[aria-label*="density" i]'
  });
}

test.describe('表格密度与列显隐', () => {
  test('密度切换：紧凑比舒适更矮（行高/padding 真变化）', async ({ page }) => {
    const errors = watchErrors(page);
    await installAllMocks(page);
    await gotoReady(page, 'vulnerabilities');
    await expect(page.getByText('示例漏洞').first()).toBeVisible();
    expect(await tableDensity(page), '应能找到表格行').toBeTruthy();

    await chooseDensity(page, 'compact');
    await page.waitForTimeout(300);
    const compact = await tableDensity(page);
    await chooseDensity(page, 'comfortable');
    await page.waitForTimeout(300);
    const comfortable = await tableDensity(page);

    const heightDiff = comfortable.rowHeight - compact.rowHeight;
    const padDiff = (comfortable.padTop + comfortable.padBottom)
      - (compact.padTop + compact.padBottom);
    expect(heightDiff >= 4 || padDiff >= 4,
      `紧凑应明显更矮：compact=${JSON.stringify(compact)} `
      + `comfortable=${JSON.stringify(comfortable)}`).toBe(true);
    expectClean(page, errors, 'table-density');
  });

  test('列显隐：隐藏「来源」列后表头消失、恢复后回来', async ({ page }) => {
    const errors = watchErrors(page);
    await installAllMocks(page);
    await gotoReady(page, 'vulnerabilities');
    await expect(page.getByText('示例漏洞').first()).toBeVisible();

    const headerTexts = () => page.evaluate(() =>
      [...document.querySelectorAll('table thead th')]
        .map(th => th.textContent.trim()));
    expect(await headerTexts()).toContain('来源');

    const openColumnMenu = async () => {
      const hit = await firstVisible([
        ['列设置按钮', page.getByRole('button',
          { name: /列设置|显示列|列显隐|字段设置|表格设置|自定义列/ })],
        ['aria-label 含列', page.locator('button[aria-label*="列"]')],
        ['文案为「列」', page.getByRole('button', { name: /^列$/ })]
      ]);
      if (!hit) {
        throw strategyError('列显隐入口', [
          ['列设置/显示列/字段设置按钮'], ['button[aria-label*=列]'], ['文案「列」']
        ], '假设表格工具栏有列设置入口。');
      }
      await hit.locator.click();
      await page.waitForTimeout(300);
    };
    const sourceToggle = async () => {
      const hit = await firstVisible([
        ['checkbox「来源」', page.getByRole('checkbox', { name: /来源/ })],
        ['switch「来源」', page.getByRole('switch', { name: /来源/ })],
        ['label 含来源的勾选框',
          page.locator('label').filter({ hasText: '来源' }).locator('input[type="checkbox"]')],
        ['menuitemcheckbox「来源」',
          page.getByRole('menuitemcheckbox', { name: /来源/ })]
      ]);
      if (!hit) {
        throw strategyError('「来源」列开关', [
          ['checkbox/switch/menuitemcheckbox 名称含来源'], ['label 含来源']
        ], '假设列菜单里每列是一个可勾选开关。');
      }
      return hit.locator;
    };

    await openColumnMenu();
    const toggle = await sourceToggle();
    if (await toggle.isChecked().catch(() => true)) await toggle.uncheck().catch(() => toggle.click());
    await expect.poll(async () => (await headerTexts()).includes('来源'),
      { message: '取消勾选后「来源」表头应消失', timeout: 5000 }).toBe(false);

    // 菜单可能已关闭：重新打开再勾回
    if (!(await firstVisible([['checkbox「来源」',
      page.getByRole('checkbox', { name: /来源/ })]]))) {
      await openColumnMenu();
    }
    const toggleBack = await sourceToggle();
    if (!(await toggleBack.isChecked().catch(() => false))) {
      await toggleBack.check().catch(() => toggleBack.click());
    }
    await expect.poll(async () => (await headerTexts()).includes('来源'),
      { message: '重新勾选后「来源」表头应回来', timeout: 5000 }).toBe(true);
    expectClean(page, errors, 'table-columns');
  });
});

/** 筛选 chips 快照：class 含 chip/filter-tag/active-filter 且带移除按钮的可见元素。 */
async function chipTexts(page) {
  return page.evaluate(() => {
    const visible = el => {
      const r = el.getBoundingClientRect();
      return r.width > 0 && r.height > 0;
    };
    return [...document.querySelectorAll(
      '[class*="chip"], [class*="filter-tag"], [class*="active-filter"], [data-filter-chip]')]
      .filter(el => visible(el) && el.querySelector('button')
        && (el.textContent || '').trim().length <= 40)
      .map(el => (el.textContent || '').trim().replace(/\s+/g, ' '));
  });
}

/** 找到含 pattern 的 chip 的移除按钮并打标记，返回其 locator（多策略）。 */
async function chipRemoveButton(page, pattern) {
  const byRole = await firstVisible([
    [`移除按钮 aria-label 含 ${pattern}`,
      page.getByRole('button', { name: new RegExp(`(移除|清除|删除|关闭).*(${pattern})`) })]
  ]);
  if (byRole) return byRole.locator;
  const tagged = await page.evaluate(source => {
    const re = new RegExp(source);
    const chips = [...document.querySelectorAll(
      '[class*="chip"], [class*="filter-tag"], [class*="active-filter"], [data-filter-chip]')]
      .filter(el => re.test(el.textContent || '') && el.querySelector('button'));
    // 取最内层（文本最短）chip，避免命中外层容器里的第一个按钮
    chips.sort((a, b) => a.textContent.length - b.textContent.length);
    const btn = chips[0]?.querySelector(
      'button[aria-label*="移除"], button[aria-label*="清除"], '
      + 'button[aria-label*="删除"], button[aria-label*="关闭"], button');
    if (!btn) return false;
    btn.setAttribute('data-polish-target', 'chip-remove');
    return true;
  }, pattern);
  if (!tagged) {
    throw new Error(`筛选 chip「${pattern}」的移除按钮未找到。已尝试策略：`
      + 'role=button 名称含移除/清除+关键词；chip 容器内 button。'
      + '假设 chip 为 class 含 chip/filter-tag 的元素且内含移除按钮。');
  }
  return page.locator('[data-polish-target="chip-remove"]');
}

test.describe('筛选 chips', () => {
  test('移除单个 chip：对应参数消失、其余筛选保留', async ({ page }) => {
    const errors = watchErrors(page);
    await installAllMocks(page);
    await gotoReady(page, 'vulnerabilities?severity=high&status=open');
    await expect.poll(async () => (await chipTexts(page)).length,
      { message: '带筛选参数进入应显示 chips', timeout: 5000 }).toBeGreaterThanOrEqual(2);
    const chips = await chipTexts(page);
    expect(chips.some(t => /高危|严重度/.test(t)),
      `chips 应包含严重度，实际：${chips.join(' / ')}`).toBe(true);

    await (await chipRemoveButton(page, '高危|严重度')).click();
    await expect.poll(() => page.url(),
      { message: '移除 chip 后 URL 不应再有 severity=high', timeout: 5000 })
      .not.toContain('severity=high');
    expect(page.url(), '其余筛选 status=open 应保留').toContain('status=open');
    await expect.poll(async () =>
      (await chipTexts(page)).some(t => /高危|严重度/.test(t)),
    { message: '严重度 chip 应消失', timeout: 5000 }).toBe(false);
    expectClean(page, errors, 'chip-remove');
  });

  test('清除全部：chips 与筛选参数一并清空', async ({ page }) => {
    const errors = watchErrors(page);
    await installAllMocks(page);
    await gotoReady(page, 'vulnerabilities?severity=high&status=open');
    await expect.poll(async () => (await chipTexts(page)).length,
      { message: '前置：应先有 chips', timeout: 5000 }).toBeGreaterThanOrEqual(1);

    const hit = await firstVisible([
      ['清除全部筛选', page.getByRole('button',
        { name: /清除全部|清空筛选|清除筛选|重置筛选|全部清除/ })]
    ]);
    if (!hit) throw strategyError('清除全部筛选按钮', [['文案含清除全部/清空筛选/重置筛选']]);
    await hit.locator.click();
    await expect.poll(async () => (await chipTexts(page)).length,
      { message: '清除全部后 chips 应为空', timeout: 5000 }).toBe(0);
    expect(page.url()).not.toContain('severity=high');
    expect(page.url()).not.toContain('status=open');
    expectClean(page, errors, 'chip-clear-all');
  });
});

test.describe('批量选择条', () => {
  test('勾选两行出现选择条（计数/批量操作/取消），取消后消失', async ({ page }) => {
    const errors = watchErrors(page);
    await installAllMocks(page, vulnListOverride([vulnRow(1), vulnRow(2), vulnRow(3)]));
    await gotoReady(page, 'vulnerabilities');
    const rowChecks = page.getByRole('checkbox', { name: '选择该行' });
    await expect(rowChecks).toHaveCount(3);

    await rowChecks.nth(0).check();
    await rowChecks.nth(1).check();
    await expect(page.getByText(/已选\s*2|2\s*项已选|已选择\s*2/).first(),
      '选择条应显示已选 2 项').toBeVisible();
    await expect(page.getByRole('button', { name: /批量删除/ }).first(),
      '选择条应有批量删除').toBeVisible();
    const cancel = await firstVisible([
      ['取消选择', page.getByRole('button', { name: /清除选择|取消选择|清空选择|取消已选/ })],
      ['选择条内取消', page.locator(
        '[class*="batch"], [class*="selection-bar"], [class*="bulk"]')
        .getByRole('button', { name: /清除|取消|清空|关闭/ })]
    ]);
    if (!cancel) {
      throw strategyError('批量选择条的取消按钮', [
        ['文案取消选择/清空选择'], ['batch/selection-bar 容器内取消按钮']
      ], '假设选择条带取消选择入口（v1 只有计数+批量删除）。');
    }
    await cancel.locator.click();
    await expect(page.getByText(/已选\s*2|2\s*项已选/).first()).toBeHidden();
    await expect(rowChecks.nth(0)).not.toBeChecked();
    await expect(rowChecks.nth(1)).not.toBeChecked();
    expectClean(page, errors, 'batch-bar');
  });

  test('全选本页与半选状态（indeterminate）', async ({ page }) => {
    const errors = watchErrors(page);
    await installAllMocks(page, vulnListOverride([vulnRow(1), vulnRow(2), vulnRow(3)]));
    await gotoReady(page, 'vulnerabilities');
    const all = page.getByRole('checkbox', { name: '全选本页' });
    const rowChecks = page.getByRole('checkbox', { name: '选择该行' });
    await expect(rowChecks).toHaveCount(3);

    await all.check();
    await expect(page.getByText(/已选\s*3|3\s*项已选|已选择\s*3/).first()).toBeVisible();
    await rowChecks.nth(0).uncheck();
    await expect(page.getByText(/已选\s*2|2\s*项已选|已选择\s*2/).first()).toBeVisible();
    const indeterminate = await all.evaluate(el => el.indeterminate);
    expect(indeterminate, '部分选中时全选框应为半选状态').toBe(true);
    expectClean(page, errors, 'batch-select-all');
  });
});

/* ---------------- 键盘导航抽查 ---------------- */

test.describe('键盘导航', () => {
  test('Tab 逐站焦点可见（outline/box-shadow 指示）', async ({ page }) => {
    const errors = watchErrors(page);
    await installAllMocks(page);
    await gotoReady(page, 'dashboard');
    await blurActive(page);

    const stops = [];
    for (let i = 0; i < 14; i += 1) {
      await page.keyboard.press('Tab');
      stops.push(await page.evaluate(() => {
        const el = document.activeElement;
        if (!el || el === document.body) return { label: '(body)', visible: false };
        const cs = getComputedStyle(el);
        const r = el.getBoundingClientRect();
        const hasOutline = cs.outlineStyle !== 'none'
          && Number.parseFloat(cs.outlineWidth) > 0;
        const hasShadow = cs.boxShadow !== 'none' && cs.boxShadow !== '';
        return {
          label: el.getAttribute('aria-label')
            || (el.textContent || '').trim().slice(0, 30) || el.tagName,
          visible: hasOutline || hasShadow,
          inViewport: r.bottom > 0 && r.top < window.innerHeight
            && r.right > 0 && r.left < window.innerWidth
        };
      }));
    }
    const landed = stops.filter(s => s.label !== '(body)');
    expect(landed.length, `Tab 应能逐站落到可聚焦元素，实际：${JSON.stringify(stops)}`)
      .toBeGreaterThanOrEqual(10);
    const invisible = landed.filter(s => !s.visible);
    expect(invisible,
      `每站焦点都应有可见指示，无指示的站：${JSON.stringify(invisible)}`).toEqual([]);
    expect(landed.every(s => s.inViewport),
      '焦点元素应滚动进视口').toBe(true);
    expectClean(page, errors, 'keyboard-tab-visible');
  });

  test('抽屉：键盘打开、焦点进抽屉、Esc 关闭并返回触发按钮', async ({ page }) => {
    const errors = watchErrors(page);
    await installAllMocks(page);
    await gotoReady(page, 'vulnerabilities');
    const trigger = page.getByRole('button', { name: '新建漏洞' });
    await trigger.focus();
    await page.keyboard.press('Enter');

    const drawer = page.getByRole('dialog', { name: /新建漏洞/ });
    await expect(drawer).toBeVisible();
    await expect.poll(async () => page.evaluate(() => {
      const el = document.activeElement;
      return Boolean(el && el !== document.body
        && el.closest('[role="dialog"], .drawer'));
    }), { message: '抽屉打开后焦点应移入抽屉', timeout: 5000 }).toBe(true);

    await page.keyboard.press('Escape');
    await expect(drawer).toBeHidden();
    await expect.poll(async () => (await activeElementInfo(page)).text,
      { message: 'Esc 关闭抽屉后焦点应回到「新建漏洞」', timeout: 5000 })
      .toContain('新建漏洞');
    expectClean(page, errors, 'drawer-esc-focus');
  });
});

/* ---------------- 1000 行表格性能 ---------------- */

test.describe('大表格性能', () => {
  test('1000 行渲染/滚动在阈值内、操作列可见、末行可达', async ({ page }, testInfo) => {
    test.setTimeout(90_000);
    const errors = watchErrors(page);
    const rows = Array.from({ length: 1000 }, (_, i) => vulnRow(i, '性能漏洞'));
    // mock 直接回 1000 行（不按 limit 截断）：前端要么全渲染要么虚拟滚动，
    // 两条路线都接受——断言的是耗时、末行可达与操作列可见。
    await installAllMocks(page, vulnListOverride(rows));

    const started = Date.now();
    await page.goto('./#/vulnerabilities');
    await expect(page.getByText('性能漏洞-0000').first()).toBeVisible({ timeout: 20000 });
    await expect(page.locator('.skeleton-rows')).toHaveCount(0, { timeout: 20000 });
    const renderMs = Date.now() - started;

    const dom = await page.evaluate(() => {
      const table = document.querySelector('table');
      const actionHead = [...(table?.querySelectorAll('thead th') || [])]
        .find(th => th.textContent.trim() === '操作');
      const r = actionHead?.getBoundingClientRect();
      return {
        domRows: table?.querySelectorAll('tbody tr').length || 0,
        docOverflowPx: Math.max(0,
          document.documentElement.scrollWidth - window.innerWidth),
        actionVisible: r ? r.left < window.innerWidth && r.right <= window.innerWidth + 1
          : false
      };
    });
    expect(dom.docOverflowPx, '1000 行时文档级横向溢出应为 0').toBe(0);
    expect(dom.actionVisible, '操作列首屏应可见').toBe(true);
    expect(dom.domRows, 'DOM 行数应为 1000（全渲染）或虚拟窗口（>=20）')
      .toBeGreaterThanOrEqual(20);

    // 滚动扫掠：逐帧滚主滚动容器到底，量总耗时与最大帧间隔（卡顿）
    const sweep = await page.evaluate(async () => {
      const scrollers = [document.querySelector('.app-content'),
        document.querySelector('.table-wrap'), document.scrollingElement]
        .filter(Boolean);
      const t0 = performance.now();
      let last = t0;
      let maxFrameMs = 0;
      for (let step = 0; step < 40; step += 1) {
        for (const el of scrollers) {
          el.scrollTop = (el.scrollHeight - el.clientHeight) * (step + 1) / 40;
        }
        await new Promise(resolve => requestAnimationFrame(resolve));
        const now = performance.now();
        maxFrameMs = Math.max(maxFrameMs, now - last);
        last = now;
      }
      for (const el of scrollers) el.scrollTop = el.scrollHeight;
      await new Promise(resolve => requestAnimationFrame(
        () => requestAnimationFrame(resolve)));
      return { sweepMs: Math.round(performance.now() - t0), maxFrameMs: Math.round(maxFrameMs) };
    });

    // 末行可达（全渲染时在 DOM，虚拟滚动时滚到底后渲染）
    await expect(page.getByText('性能漏洞-0999').first(),
      '滚动到底后末行应可达').toBeVisible({ timeout: 10000 });

    // 横向滚到底后 sticky 操作列仍可见
    const actionAfterHScroll = await page.evaluate(() => {
      const wrap = document.querySelector('.table-wrap');
      if (wrap) wrap.scrollLeft = wrap.scrollWidth;
      const head = [...document.querySelectorAll('table thead th')]
        .find(th => th.textContent.trim() === '操作');
      const r = head?.getBoundingClientRect();
      return r ? r.left < window.innerWidth && r.right <= window.innerWidth + 1 : false;
    });
    expect(actionAfterHScroll, '横向滚动后操作列应仍可见（sticky）').toBe(true);

    const metrics = { renderMs, domRows: dom.domRows, ...sweep };
    await testInfo.attach('perf-1000-rows.json', {
      body: JSON.stringify(metrics, null, 2), contentType: 'application/json'
    });
    console.log(`[polish perf] ${JSON.stringify(metrics)}`);
    // 阈值取宽松档（共享 CI 抖动）：拦的是数量级退化，不是毫秒级竞赛
    expect(renderMs, `1000 行首屏渲染 ${renderMs}ms 应 < 8000ms`).toBeLessThan(8000);
    expect(sweep.sweepMs, `滚动扫掠 ${sweep.sweepMs}ms 应 < 8000ms`).toBeLessThan(8000);
    expect(sweep.maxFrameMs, `最大帧间隔 ${sweep.maxFrameMs}ms 应 < 1500ms`)
      .toBeLessThan(1500);
    expectClean(page, errors, 'perf-1000-rows');
  });
});
