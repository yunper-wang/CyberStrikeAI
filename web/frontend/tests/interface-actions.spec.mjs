import { readFileSync } from 'node:fs';
import { test, expect, UI_PERMISSIONS, visit, screenshot, PROJECT, FACT } from './fixtures.mjs';
import { createTranslator } from '../src/lib/messages.js';

// Use the rendered UI, and verify the effect on fixture data or the read request.
// No service calls, task execution, package installation or configuration writes.
function querySent(mockApi, path, key, value) {
    return expect.poll(() => mockApi.calls('GET', path)
        .some(call => new URLSearchParams(call.query).get(key) === value),
    { message: `${path} should receive ${key}=${value}` }).toBe(true);
}

function button(root, name) {
    return root.getByRole('button', { name, exact: true });
}

async function expectLocalUI(root, lang) {
    const copy = await root.evaluate(el => [
        el.innerText,
        ...Array.from(el.querySelectorAll('[placeholder],[title],[aria-label]'))
            .filter(node => node.getClientRects().length)
            .flatMap(node => ['placeholder', 'title', 'aria-label'].map(key => node.getAttribute(key)))
    ].join('\n'));
    expect(copy).not.toMatch(/\{\{\s*\w+\s*\}\}/);
    if (lang !== 'zh-CN') expect(copy).not.toMatch(/\p{Script=Han}/u);
}

const keyword = 'sample-42';
const searchPages = [
    ['chat-files', '/api/chat-uploads', 'search', 'chatFilesPage.searchNamePlaceholder'],
    ['knowledge?tab=management', '/api/knowledge/items', 'search', 'knowledge.library.search'],
    ['skills?tab=management', '/api/skills', 'search', 'skillsPage.catalog.search'],
    ['security?tab=hitl', '/api/hitl/pending', 'q'],
    ['mcp?tab=management', '/api/config/tools', 'search'],
    ['assets?tab=library', '/api/assets', 'q'],
    ['vulnerabilities', '/api/vulnerabilities', 'q'],
    ['deep-assessments', '/api/deep-assessments', 'q', 'deepAssessments.search'],
    ['knowledge?tab=retrieval-logs', '/api/knowledge/retrieval-logs', 'conversationId', 'retrievalLogs.filterByConversation']
];

for (const lang of ['zh-CN', 'en-US', 'ru-RU', 'ar-SA']) {
    const catalog = JSON.parse(readFileSync(new URL(`../../static/i18n/${lang}.json`, import.meta.url), 'utf8'));
    const t = createTranslator(catalog);
    test.describe(`UI actions ${lang}`, () => {
        test.beforeEach(async ({ page, mockApi }) => {
            await page.addInitScript(value => localStorage.setItem('csai_lang', value), lang);
            mockApi.respond('GET', '/api/projects', { json: { projects: [{ ...PROJECT, name: 'Sample', description: 'Demo' }], total: 1 } });
            mockApi.respond('GET', '/api/vulnerabilities', { json: { vulnerabilities: [], total: 0 } });
            mockApi.respond('GET', '/api/deep-assessments', { json: { tasks: [], has_more: false } });
        });
        test.afterEach(async ({ mockApi }) => {
            expect(mockApi.writes()).toEqual([]);
        });

        for (const [id, path, key, label] of searchPages) {
            test(id + ' submits a localized filter and clears it', async ({ page, mockApi }) => {
                const main = await visit(page, id);
                const field = label ? main.getByPlaceholder(t(label), { exact: true }) : main.locator('input[placeholder]:visible').first();
                await expect(field).toBeEditable();
                await expect(field).toHaveAttribute('placeholder', /\S/);
                await field.fill(keyword);
                await querySent(mockApi, path, key, keyword);
                await expect(field).toHaveValue(keyword);
                const count = mockApi.calls('GET', path).length;
                await field.clear();
                await expect.poll(() => mockApi.calls('GET', path).length).toBeGreaterThan(count);
                expect(new URLSearchParams(mockApi.calls('GET', path).at(-1).query).get(key) || '').toBe('');
                await expectLocalUI(main, lang);
            });
        }

        test('dashboard opens the usage report from the token metric', async ({ page, mockApi }) => {
            const main = await visit(page, 'dashboard');
            await button(main, t('dashboard.tokenUsage')).click();
            await expect(page).toHaveURL(/#\/settings\?section=token-usage/);
            await expect(main.getByRole('tab', { name: t('settings.nav.tokenUsage'), exact: true })).toHaveAttribute('aria-selected', 'true');
            await expect.poll(() => mockApi.calls('GET', '/api/usage/tokens').length).toBeGreaterThan(1);
        });

        test('chat filters conversation history without changing original titles', async ({ page, mockApi }) => {
            const main = await visit(page, 'chat');
            const search = main.locator('input[placeholder]:visible').first();
            await expect(main.getByText('示例会话', { exact: true }).first()).toBeVisible();
            await search.fill(keyword);
            await querySent(mockApi, '/api/conversations', 'search', keyword);
            await expect(main.getByText('示例会话', { exact: true })).toHaveCount(0);
            await search.clear();
            await expect(main.getByText('示例会话', { exact: true }).first()).toBeVisible();
        });

        test('projects show localized categories and filter facts by their original keys', async ({ page, mockApi }) => {
            const path = `/api/projects/${PROJECT.id}/facts`;
            mockApi.respond('GET', path, { json: [{ ...FACT, summary: 'Example', body: 'Example', project_name: 'Sample' }] });
            const main = await visit(page, 'projects');
            const row = main.getByRole('row').filter({ hasText: FACT.fact_key });
            await expect(row).toContainText(t('projects.graphNodeTypes.target'));
            await expect(row).toContainText(t('projects.graphConfidence.confirmed'));
            await main.getByPlaceholder(t('projects.searchFactsPlaceholder')).fill(keyword);
            await querySent(mockApi, path, 'search', keyword);
            await expectLocalUI(row, lang);
        });

        test('skills monitor recovers from a failed read and shows refreshed statistics', async ({ page, mockApi }) => {
            mockApi.fail('GET', '/api/skills/stats', 'Fixture offline');
            const main = await visit(page, 'skills?tab=monitor');
            const banner = main.locator('.cs-error-banner');
            await expect(banner).toContainText('Fixture offline');
            mockApi.respond('GET', '/api/skills/stats', { json: {
                total_calls: 7, total_success: 5, stats: [{ skill_name: keyword, total_calls: 7, success_calls: 5, failed_calls: 2 }]
            } });
            await button(banner, t('common.refresh')).click();
            await expect(banner).toHaveCount(0);
            const calls = await page.evaluate(language => new Intl.NumberFormat(language).format(7), lang);
            await expect(main.getByRole('row').filter({ hasText: keyword }).getByText(calls, { exact: true })).toBeVisible();
            await expectLocalUI(main, lang);
        });

        test('agents directory filters by filename and keeps names intact', async ({ page, mockApi }) => {
            mockApi.respond('GET', '/api/multi-agent/markdown-agents', { json: { agents: [
                { id: '1', name: 'Alpha', filename: 'notes.md' }, { id: '2', name: 'Beta', filename: 'other.md' }
            ] } });
            const main = await visit(page, 'agents?tab=catalog');
            await expect(main.getByText('Beta', { exact: true })).toBeVisible();
            await main.getByPlaceholder(t('agentsPage.catalog.search')).fill('notes.md');
            await expect(main.getByText('Alpha', { exact: true })).toBeVisible();
            await expect(main.getByText('Beta', { exact: true })).toHaveCount(0);
            await expectLocalUI(main, lang);
        });

        test.describe('role editor', () => {
            test.use({ appPermissions: [...UI_PERMISSIONS, 'roles:write'] });
            test('roles-management validates required fields and dismisses the unsaved form', async ({ page }) => {
                const main = await visit(page, 'roles-management');
                await main.getByRole('button', { name: t('rbac.createRole') }).click();
                const drawer = page.getByRole('dialog');
                await expect(drawer.getByPlaceholder(t('roles.editor.example'))).toBeVisible();
                await button(drawer, t('common.save')).click();
                await expect(drawer.getByText(t('rbac.requireRole'), { exact: true })).toBeVisible();
                await expectLocalUI(drawer, lang);
                await drawer.getByPlaceholder(t('roles.editor.example')).fill('Demo');
                await expect(drawer.getByText(t('rbac.requireRole'), { exact: true })).toHaveCount(0);
                await page.keyboard.press('Escape');
                await expect(drawer).toBeHidden();
            });
        });

        test.describe('backup validation', () => {
            test.use({ appPermissions: [...UI_PERMISSIONS, 'config:write'] });
            test('settings rejects short and mismatched backup passphrases before any upload', async ({ page }) => {
                const main = await visit(page, 'settings?section=backup');
                const submit = button(main, t('backup.exportBtn'));
                await submit.click();
                await expect(main.locator('.cs-error-banner')).toContainText(t('backup.passphraseShort'));
                await main.getByPlaceholder(t('backup.exportPassPlaceholder')).fill('fixture-only');
                await main.getByPlaceholder(t('backup.exportConfirmPlaceholder')).fill('different-fixture');
                await submit.click();
                await expect(main.locator('.cs-error-banner')).toContainText(t('backup.passphraseMismatch'));
                await expectLocalUI(main, lang);
            });
        });

        test('storage uses the category key instead of the server language for names and tooltips', async ({ page, mockApi }, testInfo) => {
            const key = 'chat_uploads';
            mockApi.respond('GET', '/api/storage/meta', { json: { categories: [
                { key, label: '原始名称', hint: '原始提示', enabled: true, retention_days: 7 }
            ] } });
            mockApi.respond('GET', '/api/storage/status', { json: { categories: [{ key, bytes: 100 }] } });
            const main = await visit(page, 'settings?section=storage');
            const label = main.getByText(t('settingsStorage.cat.chat_uploads'), { exact: true });
            await expect(label).toBeVisible();
            await expect(main).not.toContainText('原始名称');
            await label.hover();
            const tooltip = page.getByText(t('settingsStorage.catHint.chat_uploads'), { exact: true });
            await expect(tooltip).toBeInViewport();
            // The popup is mounted before the entrance animation makes it readable.
            await expect.poll(() => tooltip.evaluate(node => {
                for (let el = node; el; el = el.parentElement) {
                    const style = getComputedStyle(el);
                    if (style.opacity !== '1' || style.visibility !== 'visible') return false;
                }
                return true;
            })).toBe(true);
            await screenshot(page, testInfo, 'storage-' + lang);
            await expectLocalUI(main, lang);
        });

        test('search preferences show the read-only provider and privacy notice without making a search', async ({ page, mockApi }) => {
            mockApi.respond('GET', '/api/config/web-search', { json: { enabled: false, provider: 'keenable' } });
            const main = await visit(page, 'settings?section=web-search');
            await expect(main.getByText(t('webSearch.keenableHint'), { exact: true })).toBeVisible();
            await expect(button(main, t('webSearch.save'))).toBeDisabled();
            await expect(main.getByRole('switch', { name: t('webSearch.enabled') })).toBeDisabled();
            await expectLocalUI(main, lang);
        });

        test('service list localizes status and tool count while preserving names', async ({ page, mockApi }) => {
            mockApi.respond('GET', '/api/external-mcp', { json: { servers: {
                Example: { status: 'disconnected', tool_count: 7 }
            } } });
            const main = await visit(page, 'mcp?tab=management');
            const card = main.locator('.mcp-management-mcp-card').filter({ hasText: 'Example' });
            await expect(card).toContainText(t('dashboard.toolsCountLabel', { count: 7 }));
            await expect(card).toContainText(t('mcp.connections.disconnected'));
            await expectLocalUI(card, lang);
        });

        test('settings keeps appearance preference after switching tabs', async ({ page }) => {
            const main = await visit(page, 'settings?section=appearance');
            await main.getByText(t('theme.dark'), { exact: true }).first().click();
            await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark');
            await main.getByRole('tab', { name: t('settings.nav.basic'), exact: true }).click();
            await expect(main.locator('.settings-yaml-input')).toBeVisible();
            await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark');
        });

        test('API docs switch response panels and filter paths locally', async ({ page, mockApi }) => {
            mockApi.respond('GET', '/api/openapi/spec', { json: { openapi: '3.0.3', info: { title: 'Example', version: '1' },
                paths: { '/api/example': { get: { summary: 'Example', responses: { 200: { description: 'Example response' } } } } }
            } });
            const main = await visit(page, 'api-docs');
            const tab = main.getByRole('tab', { name: t('apiDocs.sectionResponse'), exact: true });
            await tab.click();
            await expect(tab).toHaveAttribute('aria-selected', 'true');
            const search = main.getByPlaceholder(t('apiDocs.viewer.search'));
            await search.fill('no-match');
            await expect(main.getByRole('button', { name: 'GET /api/example' })).toHaveCount(0);
            await search.clear();
            await expect(main.getByRole('button', { name: 'GET /api/example' })).toBeVisible();
        });

        test('tool guard opens the preview and switches input formats locally', async ({ page, mockApi }) => {
            mockApi.respond('GET', '/api/tool-guard', { json: {
                enabled: true, rules: [{ id: 'sample', name: 'Demo', pattern: 'example', message: 'Demo', enabled: true }]
            } });
            const main = await visit(page, 'security?tab=tool-guard');
            await main.getByRole('button', { name: t('toolGuard.testAll') }).click();
            const panel = page.getByRole('dialog');
            await panel.getByText(t('toolGuard.jsonTest'), { exact: true }).click();
            await expect(panel.getByLabel(t('toolGuard.testArguments'), { exact: true })).toBeVisible();
            await panel.getByText(t('toolGuard.plainTest'), { exact: true }).click();
            await expect(panel.getByLabel(t('toolGuard.plainTest'), { exact: true }).filter({ visible: true }).last()).toBeVisible();
            await expectLocalUI(panel, lang);
        });

        test('evidence switches to model diagnostics and refreshes the list', async ({ page, mockApi }) => {
            const main = await visit(page, 'mcp?tab=evidence');
            const picker = main.getByRole('combobox').filter({ hasText: t('evidence.kindHttp') });
            await picker.click();
            await page.getByRole('option', { name: t('evidence.kindLlm') }).click();
            await querySent(mockApi, '/api/evidence', 'kind', 'llm');
            await expect(main.getByRole('combobox')).toContainText(t('evidence.kindLlm'));
            await expectLocalUI(main, lang);
        });

        test('plugin hub swaps between the catalog and installed entries', async ({ page }) => {
            const main = await visit(page, 'plugin-hub');
            for (const label of [t('pluginHub.marketTitle'), t('pluginHub.tabInstalled')]) {
                const tab = main.getByRole('tab').filter({ hasText: label });
                await tab.click();
                await expect(tab).toHaveAttribute('aria-selected', 'true');
                await expectLocalUI(main, lang);
            }
        });

        test('MCP monitor changes the reporting interval', async ({ page, mockApi }) => {
            const main = await visit(page, 'mcp?tab=monitor');
            const picker = main.getByRole('combobox').filter({ hasText: t('mcpMonitor.timelineRange7d') });
            await picker.click();
            await page.getByRole('option', { name: t('mcpMonitor.timelineRange30d') }).click();
            await querySent(mockApi, '/api/monitor/calls-timeline', 'range', '30d');
            await expect(main.getByText(t('mcpMonitor.noTiming'))).toBeVisible();
            await expectLocalUI(main, lang);
        });

        test('asset overview changes the statistics period', async ({ page, mockApi }) => {
            const main = await visit(page, 'assets?tab=overview');
            await main.getByText(t('assets.intervals', { days: 90 }), { exact: true }).click();
            await querySent(mockApi, '/api/assets/stats', 'days', '90');
            await expectLocalUI(main, lang);
        });

        test('tasks filter by status and show localized activity labels', async ({ page, mockApi }) => {
            mockApi.respond('GET', '/api/batch-tasks', { json: { queues: [
                { id: 't1', title: 'Example', status: 'paused', agentMode: 'single', scheduleMode: 'manual', tasks: [] }
            ], total: 1 } });
            const main = await visit(page, 'tasks');
            await main.getByRole('combobox').filter({ hasText: t('common.allStatuses') }).click();
            await page.getByRole('option', { name: t('tasks.statusPaused') }).click();
            await querySent(mockApi, '/api/batch-tasks', 'status', 'paused');
            const row = main.getByRole('row').filter({ hasText: 'Example' });
            await expect(row).toContainText(t('tasks.statusPaused'));
            await expect(row).toContainText(t('tasks.activity.mode.single'));
            await main.getByRole('tab', { name: t('tasks.liveTab') }).click();
            await expect(main.getByText(t('tasks.liveTitle'), { exact: true })).toBeVisible();
            await expect(main.getByRole('row').filter({ hasText: '示例任务 1' })).toContainText(t('tasks.statusRunning'));
        });

        test('workflows filter disabled records without changing them', async ({ page, mockApi }) => {
            const graph_json = JSON.stringify({ nodes: [], edges: [] });
            const workflow = { id: 'sample', name: 'Enabled example', enabled: true, graph_json };
            mockApi.respond('GET', '/api/workflows/sample', { json: { workflow } });
            mockApi.respond('GET', '/api/workflows', { json: { workflows: [
                workflow,
                { id: 'old', name: 'Archived example', enabled: false, graph_json }
            ] } });
            const main = await visit(page, 'workflows');
            await expect(main.getByText(t('workflows.showDisabled'))).toBeVisible();
            const record = main.getByText('Archived example', { exact: true });
            const visible = await record.isVisible();
            await main.getByRole('switch').first().click();
            await expect(record).toHaveCount(visible ? 0 : 1);
            await main.getByText('Enabled example', { exact: true }).click();
            const detail = page.getByRole('dialog');
            await expect(detail.getByText(t('workflows.structureValid'), { exact: true })).toBeVisible();
            await expect(detail.getByText(t('workflows.noNodes'), { exact: true })).toBeVisible();
            await expectLocalUI(detail, lang);
            await expectLocalUI(main, lang);
        });

        test('approval inbox and audit detail keep read-only controls disabled and preserve record text', async ({ page, mockApi }) => {
            const entry = {
                id: 'history-1', toolName: 'Demo', reviewer: 'human', mode: 'approval', conversationId: 'example',
                payload: { userMessage: 'Original message', hitlApproval: { timeoutSeconds: 0 } }
            };
            const review = { ...entry, status: 'decided', decision: 'reject', decidedBy: 'human', comment: 'Example' };
            mockApi.respond('GET', '/api/hitl/pending', { json: { items: [entry], total: 1 } });
            mockApi.respond('GET', '/api/hitl/logs', { json: { items: [review], total: 1 } });
            mockApi.respond('GET', '/api/hitl/logs/history-1', { json: review });
            const main = await visit(page, 'security?tab=hitl');
            await expect(main.getByText('Original message', { exact: true })).toBeVisible();
            await expect(main.getByText(t('hitl.review.noLimit'), { exact: true })).toBeVisible();
            await expect(button(main, t('hitl.reject'))).toBeDisabled();
            await expect(button(main, t('hitl.decisionApprove'))).toBeDisabled();
            await expectLocalUI(main, lang);
            await main.getByRole('tab').filter({ hasText: t('hitl.tabLogs') }).click();
            const row = main.getByRole('row').filter({ hasText: 'Demo' });
            await expect(row).toContainText(t('hitl.decisionReject'));
            await row.getByRole('button', { name: t('common.view') }).click();
            const drawer = page.getByRole('dialog');
            await expect(drawer).toContainText(t('hitl.review.decided'));
            await expect(drawer).toContainText(t('hitl.review.reviewedAt'));
            await expectLocalUI(drawer, lang);
        });

        test.describe('audit log confirmation', () => {
            test.use({ appPermissions: [...UI_PERMISSIONS, 'hitl:write'] });
            test('cancelling the clear dialog keeps the record and makes no write', async ({ page, mockApi }, testInfo) => {
                const items = [{ id: 'entry-1', toolName: 'Sample', status: 'decided', decision: 'reject' }];
                mockApi.respond('GET', '/api/hitl/logs', { json: { items, total: 1 } });
                const main = await visit(page, 'security?tab=hitl');
                await main.getByRole('tab').filter({ hasText: t('hitl.tabLogs') }).click();
                const row = main.getByRole('row').filter({ hasText: 'Sample' });
                await expect(row).toBeVisible();
                await button(main, t('hitl.clearAll')).click();
                const warning = page.getByText(t('hitl.review.clearEverything'), { exact: true });
                await expect(warning).toBeVisible();
                await screenshot(page, testInfo, 'confirmation-' + lang);
                await button(page, t('common.cancel')).click();
                await expect(warning).not.toBeVisible();
                await expect(row).toBeVisible();
            });
        });

        test('approval policy and global list render read-only settings in the interface language', async ({ page, mockApi }) => {
            const config = { defaultMode: 'approval', defaultReviewer: 'human', defaultTimeoutSeconds: 120 };
            mockApi.respond('GET', '/api/hitl/default-config', { json: config });
            mockApi.respond('GET', '/api/hitl/audit-strategy', { json: {} });
            mockApi.respond('GET', '/api/hitl/tool-whitelist', { json: { ...config, toolWhitelist: [] } });
            const main = await visit(page, 'security?tab=hitl');
            await main.getByRole('tab').filter({ hasText: t('hitl.tabWhitelist') }).click();
            await expect(main.getByText(t('hitl.review.count', { count: 0 }), { exact: false })).toBeVisible();
            await expectLocalUI(main, lang);
            await main.getByRole('tab').filter({ hasText: t('hitl.tabStrategy') }).click();
            await expect(main.getByText(t('hitl.review.modeHint.approval'))).toBeVisible();
            await expect(main.getByText(t('hitl.review.defaultMode'), { exact: true })).toBeVisible();
            await expectLocalUI(main, lang);
        });

        test('platform permissions show a failed user lookup and recover on refresh', async ({ page, mockApi }) => {
            mockApi.fail('GET', '/api/rbac/users', 'Directory unavailable');
            const main = await visit(page, 'platform-rbac');
            await main.getByRole('tab').filter({ hasText: t('rbac.userTab') }).click();
            const banner = main.locator('.cs-error-banner:visible');
            await expect(banner).toContainText('Directory unavailable');
            mockApi.respond('GET', '/api/rbac/users', { json: { users: [{ id: 'u1', username: 'Sample', display_name: 'Example' }] } });
            await button(banner, t('common.refresh')).click();
            await expect(main.getByText('Sample', { exact: true })).toBeVisible();
            await expect(banner).toHaveCount(0);
        });
    });
}
