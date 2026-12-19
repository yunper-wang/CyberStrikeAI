import { readFileSync } from 'node:fs';
import { ASSESSMENT, expect, ready, test, UI_PERMISSIONS, visit } from './fixtures.mjs';

const locales = ['zh-CN', 'en-US', 'ru-RU', 'ar-SA'];
const catalog = lang => JSON.parse(readFileSync(new URL(`../../static/i18n/${lang}.json`, import.meta.url), 'utf8'));

async function checkCopy(container, lang) {
    if (lang === 'zh-CN') return;
    // Only check UI populated with language-neutral fixtures. User content is never translated.
    const text = await container.innerText();
    const placeholders = await container.locator('[placeholder]').evaluateAll(nodes => nodes.map(node => node.placeholder));
    expect([text, ...placeholders].join('\n')).not.toMatch(/\p{Script=Han}/u);
}

for (const lang of locales) {
    const messages = catalog(lang);
    const DA = messages.deepAssessments;
    const rbac = messages.rbac;

    test.describe(`Interface ${lang}`, () => {
        test.beforeEach(async ({ page }) => {
            await page.addInitScript(value => localStorage.setItem('csai_lang', value), lang);
        });
        test.describe('signed out', () => {
            test.use({ authenticated: false });
            test('sign-in labels and local validation', async ({ page, mockApi }) => {
                await page.goto('/static/app/');
                const form = page.locator('.cs-login-form');
                await expect(page.getByText(messages.login.welcome, { exact: true })).toBeVisible();
                await form.getByRole('button', { name: messages.login.submit }).click();
                await expect(form.getByText(messages.login.usernameRequired, { exact: true })).toBeVisible();
                await checkCopy(page.getByRole('main'), lang);
                expect(mockApi.writes()).toEqual([]);
            });
        });
        test('navigation, retrieval records and detail labels', async ({ page, mockApi }) => {
            mockApi.respond('GET', '/api/knowledge/retrieval-logs', { json: { logs: [
                { id: 'item1', query: 'Example', retrievedItems: [], conversationId: 'sample-1' },
                { id: 'item2', query: '', retrievedItems: [] }
            ] } });
            const main = await visit(page, 'knowledge-retrieval-logs');
            await expect(page.locator('html')).toHaveAttribute('lang', lang);
            await expect(page.locator('html')).toHaveAttribute('dir', lang === 'ar-SA' ? 'rtl' : 'ltr');
            await expect(page.locator('.cs-nav-section-label')).toHaveText(Object.values(messages.navGroups));
            await expect(main.locator('.cs-page-title')).toHaveText(messages.nav.knowledgeRetrievalLogs);
            await expect(main.getByPlaceholder(messages.retrievalLogs.filterByConversation)).toBeVisible();
            await expect(main.getByRole('columnheader', { name: messages.retrievalLogs.query })).toBeVisible();
            await checkCopy(main, lang);
            await expect(main.getByRole('button', { name: messages.retrievalLogs.noQuery })).toBeVisible();
            await main.getByRole('button', { name: 'Example' }).click();
            const dialog = page.getByRole('dialog');
            await expect(dialog).toContainText(messages.retrievalLogs.detailsTitle);
            await checkCopy(dialog, lang);
            expect(mockApi.writes()).toEqual([]);
        });
        test.describe('role and user labels', () => {
            test.use({ appPermissions: [...UI_PERMISSIONS, 'rbac:write'] });
            test('built-in roles are localized, custom roles and member names are verbatim', async ({ page, mockApi }) => {
                const roles = [
                    { id: 'admin', name: '管理员', description: '全局管理权限', scope: 'all', is_system: true },
                    { id: 'other', name: '自定义角色', description: '自定义说明', scope: 'assigned', is_system: false }
                ];
                mockApi.respond('GET', '/api/rbac/roles', { json: { roles } });
                mockApi.respond('GET', '/api/rbac/users', { json: { users: [{ id: 'u', username: 'demo', display_name: '示例成员', roles: ['admin'] }] } });
                mockApi.respond('GET', '/api/rbac/resources', { json: { resources: [], total: 0 } });
                const main = await visit(page, 'platform-rbac');
                await expect(main.locator('.cs-page-title')).toHaveText(rbac.title);
                const row = main.getByRole('row').filter({ hasText: rbac.systemRoles.admin.name });
                await expect(row).toContainText(rbac.systemRoles.admin.description);
                await expect(row).toContainText(rbac.scopes.all.label);
                await checkCopy(row, lang);
                await expect(main.getByText('自定义角色', { exact: true })).toBeVisible();
                await expect(main.getByText('自定义说明')).toBeVisible();
                await main.getByText(rbac.createRole, { exact: true }).click();
                await expect(page.getByRole('dialog')).toContainText(rbac.roleName);
                await expect(page.getByRole('dialog').locator('[title="rbac:read"]')).toHaveText(rbac.actions.read);
                await checkCopy(page.getByRole('dialog'), lang);
                await page.keyboard.press('Escape');
                await main.getByRole('tab').filter({ hasText: rbac.userTab }).click();
                await expect(main.getByText('示例成员')).toBeVisible();
                await expect(main.getByRole('row').filter({ hasText: '示例成员' })).toContainText(rbac.systemRoles.admin.name);
                await main.getByRole('tab').filter({ hasText: rbac.tabAssignments }).click();
                await main.getByRole('button', { name: rbac.addGrant }).click();
                const grant = page.getByRole('dialog');
                await expect(grant).toContainText(rbac.resourceTypes.project);
                await expect(grant.getByPlaceholder(rbac.separateIds)).toBeVisible();
                await checkCopy(grant, lang);
                expect(mockApi.writes()).toEqual([]);
            });
        });
        test('knowledge and model settings use the selected language', async ({ page, mockApi }) => {
            mockApi.respond('GET', '/api/config', { json: {
                ai: { default_channel: 'sample', channels: {
                    sample: { name: 'Sample', model: 'sample-model', base_url: 'https://example.test' }
                } },
                image_input_defaults: { sample: false }, tools: []
            } });
            const knowledge = (await visit(page, 'settings?section=knowledge')).locator('.settings-knowledge-panel');
            await expect(knowledge.getByRole('button', { name: messages.settings.knowledge.testModel })).toBeVisible();
            await checkCopy(knowledge, lang);
            const models = await visit(page, 'settings?section=models');
            await expect(models.getByRole('combobox', { name: messages.settingsProbe.imageInput, exact: true }))
                .toContainText(messages.settingsProbe.imageAutoNo);
            await expect(models.getByText(messages.settingsProbe.imageHint)).toBeVisible();
            await checkCopy(models, lang);
            expect(mockApi.writes()).toEqual([]);
        });

        test('model preferences show localized status and options', async ({ page, mockApi }) => {
            mockApi.respond('GET', '/api/config', { json: { ai: { channels: {} }, vision: { enabled: false }, tools: [] } });
            const main = await visit(page, 'chat');
            await main.locator('.chat-composer-model').click();
            const panel = page.locator('.chat-reasoning-picker');
            await expect(panel.getByText(messages.chat.visionUnavailable, { exact: true })).toBeVisible();
            await expect(panel.getByRole('button', { name: messages.chat.configureVision })).toBeVisible();
            await checkCopy(panel, lang);
            expect(mockApi.writes()).toEqual([]);
        });

        test('mobile retrieval history keeps the localized detail panel inside the viewport', async ({ page, mockApi }) => {
            await page.setViewportSize({ width: 390, height: 844 });
            mockApi.respond('GET', '/api/knowledge/retrieval-logs', { json: { logs: [{ id: '1', query: 'Example' }] } });
            const main = await visit(page, 'knowledge-retrieval-logs');
            await main.getByRole('button', { name: 'Example' }).click();
            const dialog = page.getByRole('dialog');
            await expect(dialog).toContainText(messages.retrievalLogs.detailsTitle);
            await expect.poll(async () => {
                const box = await dialog.boundingBox();
                return box && box.x >= -1 && box.x + box.width <= 391;
            }).toBe(true);
            await checkCopy(dialog, lang);
            expect(mockApi.writes()).toEqual([]);
        });

        test('stored assessment activity and report use the interface language', async ({ page, mockApi }) => {
            const base = `/api/deep-assessments/${ASSESSMENT.id}`;
            const events = [
                ['planning', '根据最新结果更新计划。'],
                ['goals_decomposed', '已完成验收子目标与任务操作边界拆解。'],
                ['started', '开始/继续任务'],
                ['settled', '本轮调度结束，进度已保存。'],
                ['stop_requested', '停止派发新步骤，等待执行资源收尾。'],
                ['guidance', '根据最新结果更新计划。']
            ].map(([kind, message], id) => ({ kind, message, id: id + 1 }));
            mockApi.respond('GET', `${base}/events`, { json: { events } });
            mockApi.respond('GET', `${base}/report`, (_, url) => ({
                contentType: 'text/markdown', body: `## ${url.searchParams.get('lang') || '未指定'}`
            }));
            const main = await visit(page, `deep-assessments?id=${ASSESSMENT.id}`);
            const activity = main.locator('.assessment-timeline');
            await expect(activity.locator('.assessment-event-message')).toHaveCount(events.length);
            const rows = activity.locator('.assessment-event-message');
            await expect(rows.first()).toHaveText(events.at(-1).message);
            for (const [index, event] of events.slice(0, -1).entries()) {
                const row = rows.nth(events.length - 1 - index);
                await checkCopy(row, lang);
                await expect(row).toHaveText(DA.eventMessages[event.kind]);
            }
            await expect(activity).toContainText(DA.workbench.events.goals_decomposed);
            await main.getByRole('tab', { name: DA.reportTab, exact: true }).click();
            await expect(main.locator('.assessment-report h2')).toHaveText(lang);
            await page.evaluate(() => Object.defineProperty(navigator, 'clipboard', {
                value: { writeText: async text => { window.copiedReport = text; } }
            }));
            await main.getByRole('button', { name: DA.reportPage.copyMarkdown, exact: true }).click();
            expect(await page.evaluate(() => window.copiedReport)).toBe(`## ${lang}`);
            const download = page.waitForEvent('download');
            await main.getByRole('button', { name: DA.report, exact: true }).click();
            expect(readFileSync(await (await download).path(), 'utf8')).toBe(`## ${lang}`);
            expect(mockApi.writes()).toEqual([]);
        });

        test('stored audit messages in list and detail preserve unknown text', async ({ page, mockApi }) => {
            const logs = [
                { id: 'a', category: 'conversation', action: 'create', message: '创建对话' },
                { id: 'b', category: 'task', action: 'deep_assessment_start', message: '更新深度测评' },
                { id: 'c', category: 'conversation', action: 'create', message: '自定义说明' }
            ];
            mockApi.respond('GET', '/api/audit/meta', { json: { enabled: true } });
            mockApi.respond('GET', '/api/audit/summary', { json: { total: logs.length } });
            mockApi.respond('GET', '/api/audit/logs', { json: { logs, total: logs.length } });
            mockApi.respond('GET', '/api/audit/logs/a', { json: { log: logs[0] } });
            const main = await visit(page, 'settings?section=audit');
            const rows = main.locator('tbody tr');
            await expect(rows).toHaveCount(3);
            await checkCopy(rows.nth(0), lang);
            await checkCopy(rows.nth(1), lang);
            await expect(rows.nth(1)).toContainText(messages.settingsAudit.messages.updateAssessment);
            await expect(rows.nth(2)).toContainText('自定义说明');
            await rows.first().getByText(messages.settingsAudit.messages.createConversation, { exact: true }).click();
            await expect(page.locator('.settings-audit-message-block')).toContainText(messages.settingsAudit.messages.createConversation);
            expect(mockApi.writes()).toEqual([]);
        });

        test('new draft, placeholders, defaults and required fields', async ({ page, mockApi }) => {
            mockApi.respond('GET', '/api/deep-assessments', { json: { tasks: [] } });
            mockApi.respond('GET', '/api/deep-assessments/options', { json: { models: [], roles: ['默认'], projects: [] } });
            const main = await visit(page, 'deep-assessments');
            await expect(main.locator('.cs-page-title')).toHaveText(DA.title);
            await checkCopy(main, lang);
            await main.getByText(DA.create, { exact: true }).click();
            const dialog = page.getByRole('dialog', { name: DA.create });
            await expect(dialog.getByPlaceholder(DA.form.nameHint)).toBeVisible();
            await expect(dialog.getByRole('combobox', { name: DA.role, exact: true })).toContainText(messages.chat.defaultRole);
            await expect(dialog.getByRole('combobox', { name: DA.project, exact: true })).toContainText(DA.none);
            await dialog.getByRole('button', { name: DA.save, exact: true }).click();
            await expect(dialog.getByText(DA.form.objectiveRequired)).toBeVisible();
            await checkCopy(dialog, lang);
            expect(mockApi.writes()).toEqual([]);
        });
    });
}

test('switching languages updates labels without resetting a filter or rewriting records', async ({ page, mockApi }) => {
    mockApi.respond('GET', '/api/knowledge/retrieval-logs', { json: { logs: [{ id: 'example', query: '原始问题' }] } });
    const main = await visit(page, 'knowledge-retrieval-logs');
    await main.getByPlaceholder(catalog('zh-CN').retrievalLogs.filterByConversation).fill('sample');
    let previous = 'zh-CN';
    for (const [lang, label] of [['en-US', 'English'], ['ru-RU', 'Русский'], ['ar-SA', 'العربية'], ['zh-CN', '简体中文']]) {
        await page.getByRole('button', { name: previous, exact: true }).click();
        await page.getByRole('menuitem', { name: label, exact: true }).click();
        await expect(main.locator('.cs-page-title')).toHaveText(catalog(lang).nav.knowledgeRetrievalLogs);
        await expect(main.getByPlaceholder(catalog(lang).retrievalLogs.filterByConversation)).toHaveValue('sample');
        await expect(main.getByRole('button', { name: '原始问题' })).toBeVisible();
        await expect(page.locator('html')).toHaveAttribute('dir', lang === 'ar-SA' ? 'rtl' : 'ltr');
        previous = lang;
    }
    expect(mockApi.writes()).toEqual([]);
});

// Use the application's real navigation and translated strings. No backend operations.
const shellPages = [
    'dashboard', 'chat', 'deep-assessments', 'projects', 'chat-files', 'knowledge-management',
    'knowledge-retrieval-logs', 'skills-monitor', 'skills-management', 'agents-management', 'runtime-missions',
    'roles-management', 'settings', 'api-docs', 'tool-guard', 'hitl', 'evidence', 'plugin-hub',
    'mcp-management', 'mcp-monitor', 'asset-library', 'asset-overview', 'info-collect', 'asm-scan',
    'vulnerabilities', 'tasks', 'workflows', 'webshell',
    'c2-events', 'c2-listeners', 'c2-payloads', 'c2-profiles', 'c2-sessions', 'c2-tasks'
];

for (const lang of locales) {
    const resources = catalog(lang);
    test.describe(`Shell ${lang}`, () => {
        test.beforeEach(async ({ page }) => {
            await page.addInitScript(value => localStorage.setItem('csai_lang', value), lang);
        });
        for (const id of shellPages) {
            test(`page title and navigation: ${id}`, async ({ page, mockApi }) => {
                const main = await visit(page, id);
                const navKey = id.replace(/-([a-z])/g, (_, ch) => ch.toUpperCase());
                const title = id === 'api-docs' ? resources.apiDocs.title : resources.nav[navKey];
                expect(title).toBeTruthy();
                await expect(page).toHaveTitle(title + ' · CyberStrikeAI');
                await expect(page.locator('.cs-nav-section-label')).toHaveText(Object.values(resources.navGroups));
                await expect(main.locator('.cs-error-banner')).toHaveCount(0);
                const heading = main.locator('.cs-page-title, .chat-header-title');
                await expect(heading).not.toHaveText('');
                if (lang !== 'zh-CN' && id !== 'chat') await expect(heading).not.toContainText(/\p{Script=Han}/u);
                if (['knowledge-management', 'chat-files', 'settings'].includes(id)) await checkCopy(main, lang);
                expect(mockApi.writes()).toEqual([]);
            });
        }
    });
}

test.describe('language changes with local edits', () => {
    test.use({ appPermissions: [...UI_PERMISSIONS, 'config:write'] });
    test('switching text direction preserves the unsaved settings draft', async ({ page, mockApi }) => {
        const main = await visit(page, 'settings');
        const editor = main.locator('textarea.settings-yaml-input, .settings-yaml-input textarea');
        await expect(editor).toBeEditable();
        const draft = 'sample: 123\n\tinvalid: 456';
        await editor.fill(draft);
        const initial = catalog('zh-CN').settings;
        await main.getByRole('button', { name: initial.formatAndValidate }).click();
        await expect(main.locator('.cs-error-banner')).toContainText(initial.yaml.tab);
        for (const [previous, lang, name] of [['zh-CN', 'ar-SA', 'العربية'], ['ar-SA', 'en-US', 'English'], ['en-US', 'ru-RU', 'Русский']]) {
            await page.getByRole('button', { name: previous, exact: true }).click();
            await page.getByRole('menuitem', { name, exact: true }).click();
            await expect(main.getByText(catalog(lang).settings.unsaved, { exact: true })).toBeVisible();
            await expect(main.locator('.cs-error-banner')).toContainText(catalog(lang).settings.yaml.tab);
            await expect(editor).toHaveValue(draft);
        }
        expect(mockApi.writes()).toEqual([]);
    });
});

test('a late response cannot undo a newer language choice, including on reload', async ({ page, mockApi }) => {
    let resume;
    const delayed = new Promise(resolve => { resume = resolve; });
    await page.route('**/static/i18n/ru-RU.json', async route => {
        await delayed;
        await route.fulfill({ json: catalog('ru-RU') });
    });
    const main = await visit(page, 'knowledge-retrieval-logs');
    const choose = async name => {
        await page.getByRole('button', { name: 'zh-CN', exact: true }).click();
        await page.getByRole('menuitem', { name, exact: true }).click();
    };
    const pending = page.waitForRequest('**/static/i18n/ru-RU.json');
    try {
        await choose('Русский');
        await pending;
        await expect(main.locator('.cs-page-title')).toHaveText(catalog('zh-CN').nav.knowledgeRetrievalLogs);
        await choose('العربية');
        await expect(page.locator('html')).toHaveAttribute('dir', 'rtl');
    } finally {
        resume();
    }
    await expect(main.locator('.cs-page-title')).toHaveText(catalog('ar-SA').nav.knowledgeRetrievalLogs);
    await page.reload();
    await ready(page);
    await expect(page.locator('html')).toHaveAttribute('lang', 'ar-SA');
    await expect(main.locator('.cs-page-title')).toHaveText(catalog('ar-SA').nav.knowledgeRetrievalLogs);
    expect(mockApi.writes()).toEqual([]);
});

test('a temporary language file error uses English and does not poison subsequent loads', async ({ page, mockApi }) => {
    await page.route('**/static/i18n/ru-RU.json', route => route.fulfill({ status: 503, body: '' }), { times: 1 });
    const main = await visit(page, 'knowledge-retrieval-logs');
    for (const [previous, choice, selected, displayed] of [
        ['zh-CN', 'Русский', 'ru-RU', 'en-US'],
        ['ru-RU', '简体中文', 'zh-CN', 'zh-CN'],
        ['zh-CN', 'Русский', 'ru-RU', 'ru-RU']
    ]) {
        await page.getByRole('button', { name: previous, exact: true }).click();
        await page.getByRole('menuitem', { name: choice, exact: true }).click();
        await expect(page.locator('html')).toHaveAttribute('lang', selected);
        await expect(main.locator('.cs-page-title')).toHaveText(catalog(displayed).nav.knowledgeRetrievalLogs);
    }
    expect(mockApi.writes()).toEqual([]);
});

test('open report is fetched again when switching languages', async ({ page, mockApi }) => {
    const base = `/api/deep-assessments/${ASSESSMENT.id}`;
    mockApi.respond('GET', `${base}/events`, { json: { events: [] } });
    mockApi.respond('GET', `${base}/report`, (_, url) => ({
        contentType: 'text/markdown', body: `## ${url.searchParams.get('lang')}`
    }));
    const main = await visit(page, `deep-assessments?id=${ASSESSMENT.id}`);
    await main.getByRole('tab', { name: catalog('zh-CN').deepAssessments.reportTab, exact: true }).click();
    await expect(main.locator('.assessment-report h2')).toHaveText('zh-CN');
    await page.getByRole('button', { name: 'zh-CN', exact: true }).click();
    await page.getByRole('menuitem', { name: 'English', exact: true }).click();
    await expect(main.locator('.assessment-report h2')).toHaveText('en-US');
    expect(mockApi.writes()).toEqual([]);
});
