import { readFileSync } from 'node:fs';
import { expect, test, visit, screenshot, UI_PERMISSIONS } from './fixtures.mjs';
import { buildPattern } from '../src/pages/tool-guard/patterns.js';

const path = '/api/tool-guard';
const dryRun = path + '/test';
const defaults = readFileSync(new URL('../../../rust/crates/csai-server/src/tool_guard.rs', import.meta.url), 'utf8');
const constants = Object.fromEntries(
    Array.from(defaults.matchAll(/const (\w+): &str\s*=\s*r#"(.*?)"#;/gs), ([, name, value]) => [name, value])
);
const policyStart = defaults.indexOf('pub fn default_policy()');
const policyEnd = defaults.indexOf('\n}\n', policyStart) + 3;
const policy = defaults.slice(policyStart, policyEnd);
const rules = Array.from(policy.matchAll(
    /ToolGuardRule\s*\{\s*id:\s*"([^"]+)"\.into\(\),\s*name:\s*"([^"]+)"\.into\(\),\s*enabled:\s*true,\s*pattern:\s*(\w+)\.into\(\),\s*message:\s*"([^"]+)"\.into\(\)/g
), ([, id, name, constant, message]) => ({
    id,
    name,
    message,
    enabled: true,
    pattern: constants[constant]
}));

function seed(mockApi, config = { enabled: true, rules }) {
    mockApi.respond('GET', path, { json: config });
    mockApi.respond('GET', '/api/rbac/me', { json: {
        permissions: mockApi.reads.get('/api/auth/validate').permissions, scope: 'all'
    } });
    mockApi.respond('PUT', path, ({ body }) => ({ json: body, headers: { etag: '"fixture-v2"' } }));
    mockApi.respond('POST', dryRun, { json: { blocked: false } });
}

test.describe('tool-guard editor', () => {
    test.use({ appPermissions: [...UI_PERMISSIONS, 'config:write'] });

    test('summarizes built-ins, retains exact RE2 and saves an ordered draft with its version', async ({ page, mockApi }, testInfo) => {
        expect(rules).toHaveLength(3);
        seed(mockApi);
        const main = await visit(page, 'security?tab=tool-guard');
        await expect(main.getByText('内置', { exact: true })).toHaveCount(3);
        await expect(main.getByText(/\.gov\.cn/)).toBeVisible();
        await expect(main.locator('textarea')).toHaveCount(0);
        await screenshot(page, testInfo, 'rules');
        await main.getByRole('button', { name: '编辑 政府网站保护' }).click();
        const editor = page.getByRole('dialog');
        await expect(editor.getByText(/\.gov\.cn/)).toBeVisible();
        await expect(editor.getByLabel('匹配正则（RE2）')).toHaveCount(0);
        await screenshot(page, testInfo, 'preset');
        await editor.getByText('正则', { exact: true }).click();
        await expect(editor.getByLabel('匹配正则（RE2）')).toHaveValue(rules[0].pattern);
        await editor.getByText('内置', { exact: true }).click();
        await editor.getByLabel('规则名称').fill('政府网站');
        await editor.getByRole('button', { name: '更新列表' }).click();
        await main.getByRole('button', { name: '下移 政府网站' }).click();
        await main.getByRole('switch', { name: '启用 政府网站' }).click();
        await expect(main.getByText('2 / 3 条规则已启用')).toBeVisible();
        expect(mockApi.writes()).toEqual([]);
        const saved = page.waitForRequest(req => req.method() === 'PUT' && req.url().endsWith(path));
        await main.getByRole('button', { name: /保存并生效/ }).click();
        expect((await saved).headers()['if-match']).toBe('"fixture-v1"');
        expect((await saved).postDataJSON()).toEqual({
            enabled: true,
            rules: [rules[1], { ...rules[0], name: '政府网站', enabled: false }, rules[2]]
        });
        await expect(main.getByRole('button', { name: /保存并生效/ })).toBeDisabled();
        await main.getByRole('button', { name: '删除 政府网站' }).click();
        await page.getByRole('button', { name: '取消', exact: true }).click();
        await expect(main.getByRole('button', { name: '删除 政府网站' })).toBeVisible();
        await main.getByRole('button', { name: '删除 政府网站' }).click();
        await page.getByRole('button', { name: '删除', exact: true }).click();
        await expect(main.getByRole('button', { name: '删除 政府网站' })).toHaveCount(0);
        await main.getByRole('button', { name: '撤销修改' }).click();
        await expect(main.getByRole('button', { name: '编辑 政府网站' })).toBeVisible();
        expect(mockApi.calls('PUT', path)).toHaveLength(1);
    });

    test('simple additions, validation, cancellation and single vs full dry runs', async ({ page, mockApi }, testInfo) => {
        seed(mockApi, { enabled: true, rules: [] });
        const main = await visit(page, 'security?tab=tool-guard');
        const editor = page.getByRole('dialog');
        await main.getByRole('button', { name: /添加规则/ }).click();
        await editor.getByRole('button', { name: '添加到列表' }).click();
        await expect(editor.getByText('请填写规则名称。')).toBeVisible();
        await editor.getByLabel('规则名称').fill('站点保护');
        await editor.getByLabel('匹配内容').fill('a.b+[test]');
        await editor.getByText('域名', { exact: true }).click();
        await editor.getByLabel('匹配内容').fill('https://example.com');
        await editor.getByRole('button', { name: '添加到列表' }).click();
        await expect(editor.getByText(/请输入域名/)).toBeVisible();
        await editor.getByLabel('匹配内容').fill('example.com');
        await screenshot(page, testInfo, 'domain');
        await editor.getByText('关键词', { exact: true }).click();
        await expect(editor.getByLabel('匹配内容')).toHaveValue('a.b+[test]');
        await editor.getByRole('switch').click();
        await editor.getByRole('button', { name: /验证本条规则/ }).click();
        await editor.getByRole('button', { name: '测试匹配' }).click();
        await expect(editor.getByText('本条规则未匹配')).toBeVisible();
        expect(mockApi.calls('POST', dryRun)[0].body).toMatchObject({
            config: { enabled: true, rules: [{ enabled: true, pattern: String.raw`(?i:a\.b\+\[test\])` }] },
            arguments: { url: 'a.b+[test]' }, toolName: 'http_request'
        });
        await editor.getByLabel('匹配内容').fill('changed');
        await expect(editor.getByText('本条规则未匹配')).toHaveCount(0);
        await editor.getByText('域名', { exact: true }).click();
        await editor.getByRole('button', { name: '添加到列表' }).click();
        await expect(main.getByText('example.com', { exact: true })).toBeVisible();
        await main.getByRole('button', { name: '编辑 站点保护' }).click();
        await expect(editor.getByLabel('匹配内容')).toHaveValue('example.com');
        await editor.getByLabel('匹配内容').fill('changed.example');
        await editor.getByRole('button', { name: '取消' }).click();
        await main.getByRole('button', { name: /验证全部规则/ }).click();
        await editor.getByText('工具参数（JSON）', { exact: true }).click();
        await editor.getByLabel('工具参数（JSON 对象）').fill('[]');
        await editor.getByRole('button', { name: '测试匹配' }).click();
        await expect(editor.getByText(/工具参数必须是有效的/)).toBeVisible();
        await editor.getByLabel('工具参数（JSON 对象）').fill('{"target":"api.example.com"}');
        await editor.getByRole('button', { name: '测试匹配' }).click();
        await expect(editor.getByText('未命中已启用的规则')).toBeVisible();
        expect(mockApi.calls('POST', dryRun)[1].body).toMatchObject({
            config: { enabled: true, rules: [{ enabled: false, pattern: buildPattern('domain', 'example.com') }] },
            arguments: { target: 'api.example.com' }
        });
        expect(mockApi.calls('PUT', path)).toEqual([]);
    });

    test('mobile list and changed built-in, invalid RE2, conflict and confirmed reload', async ({ page, mockApi }, testInfo) => {
        await page.setViewportSize({ width: 390, height: 844 });
        const changed = { ...rules[0], pattern: '(?P<match>hello)' };
        seed(mockApi, { enabled: true, rules: [changed, ...rules.slice(1)] });
        mockApi.respond('POST', dryRun, { status: 400, json: { error: 'RE2 校验失败' } });
        mockApi.respond('PUT', path, { status: 409, json: { code: 'tool_guard_conflict', error: '版本冲突' } });
        const main = await visit(page, 'security?tab=tool-guard');
        await expect(main.getByText(changed.pattern)).toBeVisible();
        await screenshot(page, testInfo, 'mobile');
        await main.getByRole('button', { name: '编辑 政府网站保护' }).click();
        const editor = page.getByRole('dialog');
        await expect(editor.getByLabel('匹配正则（RE2）')).toHaveValue(changed.pattern);
        await editor.getByLabel('匹配正则（RE2）').fill('[');
        await editor.getByRole('button', { name: '更新列表' }).click();
        await expect(editor.getByText('RE2 校验失败')).toBeVisible();
        await editor.getByRole('button', { name: '取消' }).click();
        await main.getByRole('switch', { name: '启用调用拦截' }).click();
        await main.getByRole('button', { name: /保存并生效/ }).click();
        await expect(main.getByText('版本冲突')).toBeVisible();
        await expect(main.getByText('调用拦截已关闭', { exact: true })).toBeVisible();
        await main.locator('.cs-error-banner').getByRole('button').click();
        await page.getByRole('dialog').getByRole('button', { name: '刷新' }).click();
        await expect(main.getByText('调用拦截已开启', { exact: true })).toBeVisible();
        await expect(main.getByText('版本冲突')).toHaveCount(0);
    });
});

test('tool-guard read-only can view and test but cannot change rules', async ({ page, mockApi }) => {
    seed(mockApi);
    const main = await visit(page, 'security?tab=tool-guard');
    await expect(main.getByRole('button', { name: /添加规则|保存并生效|^(编辑|删除|上移|下移) / })).toHaveCount(0);
    await expect(main.getByRole('switch', { name: '启用 政府网站保护' })).toBeDisabled();
    mockApi.respond('POST', dryRun, { json: { blocked: true, match: {
        ruleName: rules[0].name, matchedText: 'example.gov.cn', message: '已拦截'
    } } });
    await main.getByRole('button', { name: '查看 政府网站保护' }).click();
    const editor = page.getByRole('dialog');
    await expect(editor.getByLabel('规则名称')).toBeDisabled();
    await editor.getByRole('button', { name: /验证本条规则/ }).click();
    await editor.getByRole('button', { name: '测试匹配' }).click();
    await expect(editor.getByText('本条规则匹配成功')).toBeVisible();
    await expect(editor.getByText('example.gov.cn', { exact: true })).toBeVisible();
    expect(mockApi.calls('PUT', path)).toEqual([]);
});

test.describe('tool-guard narrow editor', () => {
    test.use({ appPermissions: [...UI_PERMISSIONS, 'config:write'], viewport: { width: 375, height: 812 }, colorScheme: 'dark' });
    for (const lang of ['en-US', 'ru-RU', 'ar-SA']) {
        test(`localizes and fits the editor in ${lang}`, async ({ page, mockApi }, testInfo) => {
            const { common, toolGuard } = JSON.parse(readFileSync(new URL(`../../static/i18n/${lang}.json`, import.meta.url)));
            await page.addInitScript(locale => localStorage.setItem('csai_lang', locale), lang);
            seed(mockApi);
            const main = await visit(page, 'security?tab=tool-guard');
            await main.getByRole('button', { name: common.edit + ' ' + toolGuard.defaultNames[rules[0].id] }).click();
            const editor = page.getByRole('dialog');
            await expect(editor.getByText(toolGuard.government)).toBeVisible();
            await screenshot(page, testInfo, 'editor-' + lang);
            for (const surface of [main, editor, editor.locator('.semi-sidesheet-body')]) {
                expect(await surface.evaluate(el => el.scrollWidth - el.clientWidth)).toBeLessThanOrEqual(1);
            }
            expect(mockApi.writes()).toEqual([]);
        });
    }
});

test.describe('tool-guard drafts and permission scopes', () => {
    test.use({ appPermissions: [...UI_PERMISSIONS, 'config:write'] });

    test('retains both test formats across edits without carrying over results or submitting again', async ({ page, mockApi }) => {
        seed(mockApi);
        const main = await visit(page, 'security?tab=tool-guard');
        const open = main.getByRole('button', { name: /验证全部规则/ });
        const panel = page.getByRole('dialog');
        const text = panel.getByRole('textbox', { name: '文本或网址' });
        const args = panel.getByLabel('工具参数（JSON 对象）');
        const json = '{\n  "url": "https://qa.example.org/"\n}';
        await open.click();
        await text.fill('保留测试输入');
        await panel.getByText('工具参数（JSON）', { exact: true }).click();
        await panel.getByLabel('工具名称').fill('check_example');
        await args.fill(json);
        await panel.getByRole('button', { name: '测试匹配' }).click();
        await expect(panel.getByText('未命中已启用的规则')).toBeVisible();
        await panel.locator('.semi-sidesheet-close').click();
        await expect(panel).toHaveCount(0);
        await main.getByRole('button', { name: '编辑 政府网站保护' }).click();
        await panel.getByRole('button', { name: /验证本条规则/ }).click();
        await expect(text).toHaveValue('https://example.gov.cn');
        await text.fill('仅用于单条验证');
        await panel.getByRole('button', { name: /验证本条规则/ }).click();
        await panel.getByRole('button', { name: /验证本条规则/ }).click();
        await expect(text).toHaveValue('仅用于单条验证');
        await panel.getByLabel('规则名称').fill('新名称');
        await panel.getByRole('button', { name: '更新列表' }).click();
        await open.click();
        await expect(args).toHaveValue(json);
        await expect(panel.getByLabel('工具名称')).toHaveValue('check_example');
        await expect(panel.getByRole('status')).toHaveCount(0);
        expect(mockApi.calls('POST', dryRun)).toHaveLength(1);
        await panel.getByRole('button', { name: '测试匹配' }).click();
        await expect(panel.getByText('未命中已启用的规则')).toBeVisible();
        const body = mockApi.calls('POST', dryRun)[1].body;
        expect(body.config.rules[0].name).toBe('新名称');
        expect(body.arguments).toEqual(JSON.parse(json));
        await panel.getByText('文本或网址', { exact: true }).click();
        await expect(text).toHaveValue('保留测试输入');
        await page.keyboard.press('Escape');
        await expect(panel).toHaveCount(0);
        await main.getByRole('button', { name: '保存并生效' }).click();
        await expect(main.getByRole('button', { name: /保存并生效/ })).toBeDisabled();
        await open.click();
        await expect(text).toHaveValue('保留测试输入');
        await page.reload();
        await open.click();
        await expect(text).toHaveValue('https://example.gov.cn');
    });

    for (const scope of ['own', 'assigned']) {
        test(`global reads with ${scope} writes keep view and test actions only`, async ({ page, mockApi }) => {
            seed(mockApi);
            mockApi.respond('GET', '/api/rbac/me', { json: {
                permissions: ['config:read', 'config:write'], scope: 'all',
                permission_scopes: { 'config:read': 'all', 'config:write': scope }
            } });
            const main = await visit(page, 'security?tab=tool-guard');
            await expect(main.getByText(/修改规则需要全局配置写入权限/)).toBeVisible();
            await expect(main.getByRole('button', { name: /添加规则|保存并生效|^(编辑|删除|上移|下移) / })).toHaveCount(0);
            await expect(main.getByRole('switch', { name: '启用调用拦截' })).toBeDisabled();
            await expect(main.getByRole('switch', { name: '启用 政府网站保护' })).toBeDisabled();
            await expect(main.getByRole('button', { name: /验证全部规则/ })).toBeEnabled();
            await main.getByRole('button', { name: '查看 政府网站保护' }).click();
            const panel = page.getByRole('dialog');
            await panel.getByRole('button', { name: /验证本条规则/ }).click();
            await panel.getByRole('button', { name: '测试匹配' }).click();
            await expect(panel.getByText('本条规则未匹配')).toBeVisible();
            expect(mockApi.calls('PUT', path)).toHaveLength(0);
        });
    }

    test('scope lookup failure allows reading, refresh restores editing, revoked permission preserves undo', async ({ page, mockApi }) => {
        seed(mockApi);
        mockApi.fail('GET', '/api/rbac/me');
        const main = await visit(page, 'security?tab=tool-guard');
        await expect(main.getByText(/暂时无法确认写入权限/)).toBeVisible();
        await expect(main.getByRole('button', { name: '查看 政府网站保护' })).toBeEnabled();
        await expect(main.getByRole('button', { name: /添加规则/ })).toHaveCount(0);
        seed(mockApi);
        await main.getByRole('button', { name: /刷新/ }).click();
        await main.getByRole('button', { name: '下移 政府网站保护' }).click();
        mockApi.respond('PUT', path, { status: 403, json: { error: '无权访问该资源' } });
        await main.getByRole('button', { name: /保存并生效/ }).click();
        await expect(main.getByText(/修改规则需要全局配置写入权限/)).toBeVisible();
        await expect(main.getByRole('button', { name: /保存并生效/ })).toHaveCount(0);
        await main.getByRole('button', { name: '撤销修改' }).click();
        await expect(main.getByText('有未保存修改')).toHaveCount(0);
    });
});

test.describe('tool-guard roles without auth:self', () => {
    test.use({ appPermissions: ['config:read', 'config:write'] });
    test('uses the validated configuration scope without requiring the RBAC profile endpoint', async ({ page, mockApi }) => {
        seed(mockApi);
        const profile = mockApi.reads.get('/api/auth/validate');
        profile.scope = 'all';
        profile.permission_scopes = { 'config:write': 'own' };
        const main = await visit(page, 'security?tab=tool-guard');
        await expect(main.getByRole('button', { name: '查看 政府网站保护' })).toBeEnabled();
        await expect(main.getByRole('button', { name: /保存并生效/ })).toHaveCount(0);
        profile.permission_scopes = { 'config:write': 'all' };
        await main.getByRole('button', { name: /刷新/ }).click();
        await expect(main.getByRole('button', { name: '编辑 政府网站保护' })).toBeEnabled();
        expect(mockApi.calls('GET', '/api/rbac/me')).toHaveLength(0);
        expect(mockApi.writes()).toHaveLength(0);
    });
});

for (const lang of ['en-US', 'ru-RU', 'ar-SA']) {
    test(`built-in names and messages follow ${lang} without changing custom rules`, async ({ page, mockApi }) => {
        await page.addInitScript(value => localStorage.setItem('csai_lang', value), lang);
        const { toolGuard } = JSON.parse(readFileSync(new URL(`../../static/i18n/${lang}.json`, import.meta.url)));
        const custom = { ...rules[0], id: 'custom' };
        seed(mockApi, { enabled: true, rules: [...rules, custom] });
        const main = await visit(page, 'security?tab=tool-guard');
        const names = main.locator('.tool-guard-name strong');
        await expect(names).toHaveCount(4);
        await expect(names).toHaveText([...rules.map(rule => toolGuard.defaultNames[rule.id]), custom.name]);
        await main.locator('tbody tr').first().getByRole('button').click();
        const dialog = page.getByRole('dialog');
        await expect(dialog.locator('input[type="text"]').first()).toHaveValue(await names.first().innerText());
        await expect(dialog.locator('textarea').first()).toHaveValue(/\{match\}/);
        const { name, message, id } = rules[0];
        const matchedText = 'example.gov';
        mockApi.respond('POST', dryRun, { json: { blocked: true, match: {
            ruleId: id, ruleName: name, matchedText, message: message.replace('{match}', matchedText)
        } } });
        await dialog.getByRole('button', { name: toolGuard.singleTestTitle }).click();
        await dialog.getByRole('button', { name: toolGuard.test, exact: true }).click();
        await expect(dialog.locator('.tool-guard-test-result dd')).toHaveText([
            toolGuard.defaultNames[id], matchedText, toolGuard.defaultMessages[id].replace('{match}', matchedText)
        ]);
        expect(mockApi.calls('POST', dryRun)[0].body.config.rules).toEqual([rules[0]]);
        expect(mockApi.calls('PUT', path)).toEqual([]);
    });
}

test.describe('localized rule edits', () => {
    test.use({ appPermissions: [...UI_PERMISSIONS, 'config:write'] });
    test('only edited fields are saved when working in English', async ({ page, mockApi }) => {
        await page.addInitScript(() => localStorage.setItem('csai_lang', 'en-US'));
        seed(mockApi);
        const main = await visit(page, 'security?tab=tool-guard');
        const editor = page.getByRole('dialog');
        const edit = main.getByRole('button', { name: 'Edit Government website protection' });
        const apply = editor.getByRole('button', { name: 'Update list' });
        const save = main.getByRole('button', { name: 'Save and apply' });
        await edit.click();
        await apply.click();
        await expect(save).toBeDisabled();
        await edit.click();
        await editor.locator('input[type="text"]').first().fill('内部规则');
        await apply.click();
        await expect(main.getByText('内部规则', { exact: true })).toBeVisible();
        await save.click();
        await expect(save).toBeDisabled();
        expect(mockApi.calls('PUT', path)[0].body.rules).toEqual([{ ...rules[0], name: '内部规则' }, ...rules.slice(1)]);
    });
});
