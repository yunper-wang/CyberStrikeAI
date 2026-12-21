import { test, expect, visit, label, UI_PERMISSIONS } from './fixtures.mjs';

test.use({ appPermissions: [...UI_PERMISSIONS, 'c2:write', 'c2:delete'] });

test('c2 workspace uses canonical tabs as the only route state', async ({ page, mockApi }) => {
    const main = await visit(page, 'c2?tab=listeners');
    await expect(page).toHaveURL(/#\/c2\?tab=listeners$/);
    await expect(main.getByRole('tab', { name: label('nav.c2Listeners') })).toHaveAttribute('aria-selected', 'true');
    await expect.poll(() => mockApi.calls('GET', '/api/c2/listeners').length).toBeGreaterThan(0);

    await main.getByRole('tab', { name: label('nav.c2Sessions') }).click();
    await expect(page).toHaveURL(/#\/c2\?tab=sessions$/);
    await expect.poll(() => mockApi.calls('GET', '/api/c2/sessions').length).toBeGreaterThan(0);

    await main.getByRole('tab', { name: label('nav.c2Profiles') }).click();
    await expect(page).toHaveURL(/#\/c2\?tab=profiles$/);
    await expect.poll(() => mockApi.calls('GET', '/api/c2/profiles').length).toBeGreaterThan(0);
    expect(mockApi.writes()).toEqual([]);
});

test('c2 event audit connects to the live SSE feed and refreshes on an event', async ({ page, mockApi }) => {
    mockApi.respond('GET', '/api/c2/events', { json: { events: [], total: 0, level_counts: {} } });
    mockApi.respond('GET', '/api/c2/events/stream', async () => {
        await new Promise(resolve => setTimeout(resolve, 500));
        return {
            contentType: 'text/event-stream',
            body: 'data: {"id":"e_live","level":"info","category":"task","message":"live"}\n\n'
        };
    });
    const main = await visit(page, 'c2?tab=events');
    await expect(main.getByRole('tab', { name: label('nav.c2Events') })).toHaveAttribute('aria-selected', 'true');
    await expect.poll(() => mockApi.calls('GET', '/api/c2/events/stream').length).toBeGreaterThan(0);
    await expect.poll(() => mockApi.calls('GET', '/api/c2/events').length).toBeGreaterThan(0);
    const baseline = mockApi.calls('GET', '/api/c2/events').length;
    await expect.poll(() => mockApi.calls('GET', '/api/c2/events').length).toBeGreaterThan(baseline);
});

test('canonical sidebar keeps the active workspace tab when the parent entry is clicked', async ({ page }) => {
    const main = await visit(page, 'c2?tab=sessions');
    await expect(page).toHaveURL(/#\/c2\?tab=sessions$/);
    await expect(main.getByRole('tab', { name: label('nav.c2Sessions') })).toHaveAttribute('aria-selected', 'true');

    const sidebar = page.locator('.cs-sider');
    await expect(sidebar.getByRole('menuitem', { name: label('nav.c2Sessions') })).toHaveCount(0);
    await sidebar.getByRole('menuitem', { name: 'C2', exact: true }).click();
    await expect(page).toHaveURL(/#\/c2\?tab=sessions$/);
    await expect(main.getByRole('tab', { name: label('nav.c2Sessions') })).toHaveAttribute('aria-selected', 'true');
});

test('knowledge and skills workspaces use canonical tabs only', async ({ page, mockApi }) => {
    const knowledge = await visit(page, 'knowledge?tab=retrieval-logs');
    await expect(page).toHaveURL(/#\/knowledge\?tab=retrieval-logs$/);
    await expect(knowledge.getByRole('tab', { name: label('nav.knowledgeRetrievalLogs') })).toHaveAttribute('aria-selected', 'true');
    await knowledge.getByRole('tab', { name: label('nav.knowledgeManagement') }).click();
    await expect(page).toHaveURL(/#\/knowledge\?tab=management$/);
    await expect.poll(() => mockApi.calls('GET', '/api/knowledge/items').length).toBeGreaterThan(0);

    const skills = await visit(page, 'skills?tab=monitor');
    await expect(page).toHaveURL(/#\/skills\?tab=monitor$/);
    await expect(skills.getByRole('tab', { name: label('nav.skillsMonitor') })).toHaveAttribute('aria-selected', 'true');
    await skills.getByRole('tab', { name: label('nav.skillsManagement') }).click();
    await expect(page).toHaveURL(/#\/skills\?tab=management$/);
    await expect.poll(() => mockApi.calls('GET', '/api/skills').length).toBeGreaterThan(0);
    expect(mockApi.writes()).toEqual([]);
});

test('security, assets and MCP workspaces expose canonical tab URLs', async ({ page, mockApi }) => {
    const security = await visit(page, 'security?tab=hitl');
    await expect(security.getByRole('tab', { name: label('nav.hitl') })).toHaveAttribute('aria-selected', 'true');
    await security.getByRole('tab', { name: label('nav.toolGuard') }).click();
    await expect(page).toHaveURL(/#\/security\?tab=tool-guard$/);
    await expect.poll(() => mockApi.calls('GET', '/api/tool-guard').length).toBeGreaterThan(0);

    const assets = await visit(page, 'assets?tab=overview');
    await expect(assets.getByRole('tab', { name: label('nav.assetOverview') })).toHaveAttribute('aria-selected', 'true');
    await assets.getByRole('tab', { name: label('nav.assetLibrary') }).click();
    await expect(page).toHaveURL(/#\/assets\?tab=library$/);
    await expect.poll(() => mockApi.calls('GET', '/api/assets').length).toBeGreaterThan(0);

    const mcp = await visit(page, 'mcp?tab=monitor');
    await expect(mcp.getByRole('tab', { name: label('nav.mcpMonitor') })).toHaveAttribute('aria-selected', 'true');
    await mcp.getByRole('tab', { name: label('nav.mcpManagement') }).click();
    await expect(page).toHaveURL(/#\/mcp\?tab=management$/);
    await expect.poll(() => mockApi.calls('GET', '/api/external-mcp').length).toBeGreaterThan(0);
    expect(mockApi.writes()).toEqual([]);
});

test('removed legacy workspace aliases return 404 instead of silently redirecting', async ({ page }) => {
    for (const route of ['hitl', 'asset-library', 'c2-sessions', 'mcp-monitor', 'knowledge-management', 'skills-monitor', 'agents-management']) {
        await page.goto(`/static/app/#/${route}`);
        await expect(page.getByText('404', { exact: true })).toBeVisible();
    }
});
