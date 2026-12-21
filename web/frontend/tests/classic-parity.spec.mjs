import { readFile } from 'node:fs/promises';
import { read, utils, write } from 'xlsx';
import { test, expect, visit, label, UI_PERMISSIONS, CONVERSATION, VULNERABILITY } from './fixtures.mjs';

test.use({ appPermissions: [...UI_PERMISSIONS, 'files:write', 'asset:write', 'knowledge:write', 'attackchain:read', 'attackchain:write', 'tasks:write', 'workflow:write', 'workflow:execute'] });

async function downloaded(page, activate) {
    const [download] = await Promise.all([page.waitForEvent('download'), activate()]);
    return { name: download.suggestedFilename(), data: await readFile(await download.path()) };
}

test('chat shortcuts and vulnerability downloads keep the row and precise filters', async ({ page, mockApi }) => {
    const main = await visit(page, 'chat');
    await main.locator('.chat-conv-main').click({ button: 'right' });
    await page.getByRole('menuitem', { name: label('contextMenu.viewVulnerabilities') }).click();
    await expect.poll(() => mockApi.calls('GET', '/api/vulnerabilities').at(-1)?.query).toContain('conversation_id=' + CONVERSATION.id);
    await visit(page, 'vulnerabilities?task_id=one-task');
    await expect.poll(() => mockApi.calls('GET', '/api/vulnerabilities').at(-1)?.query).toContain('task_id=one-task');
    const path = '/api/vulnerabilities/' + VULNERABILITY.id + '/download';
    mockApi.respond('GET', path, (_, url) => {
        const format = url.searchParams.get('format');
        return { body: 'report of ' + VULNERABILITY.id, headers: { 'content-disposition': 'attachment; filename="report.' + format + '"' } };
    });
    for (const [format, key] of [['md', 'markdown'], ['docx', 'word']]) {
        await page.getByRole('row').filter({ hasText: VULNERABILITY.title }).getByRole('button', { name: /下载/ }).click();
        const file = await downloaded(page, () => page.getByRole('menuitem', { name: label('vulnerabilityDownload.' + key) }).click());
        expect(file.name).toBe('report.' + format);
        expect(file.data.toString()).toContain(VULNERABILITY.id);
    }
});

test('knowledge refresh scans and a full rebuild uses query mode', async ({ page, mockApi }) => {
    mockApi.respond('POST', '/api/knowledge/scan', { json: { items_to_index: 1 } });
    mockApi.respond('POST', '/api/knowledge/index', { json: { mode: 'full' } });
    const main = await visit(page, 'knowledge?tab=management');
    await main.getByRole('button', { name: /刷新/ }).first().click();
    await expect.poll(() => mockApi.calls('POST', '/api/knowledge/scan').length).toBe(1);
    await main.getByRole('button', { name: '全量重建' }).click();
    await expect.poll(() => mockApi.calls('POST', '/api/knowledge/index')[0]?.query).toBe('?mode=full');
});

test('edits and renames an uploaded note and returns to its conversation', async ({ page, mockApi }) => {
    const item = { name: 'note.txt', relativePath: 'manual/note.txt', conversationId: CONVERSATION.id, source: 'upload' };
    mockApi.respond('GET', '/api/chat-uploads', () => ({ json: { files: [item], total: 1 } }));
    mockApi.respond('GET', '/api/chat-uploads/content', { json: { content: 'original' } });
    mockApi.respond('PUT', '/api/chat-uploads/content', { json: { ok: true } });
    mockApi.respond('PUT', '/api/chat-uploads/rename', entry => {
        item.name = entry.body.newName;
        item.relativePath = 'manual/' + item.name;
        return { json: { relativePath: item.relativePath } };
    });
    const main = await visit(page, 'chat-files');
    const row = main.getByRole('row').filter({ hasText: 'note.txt' });
    await row.getByRole('button', { name: '编辑', exact: true }).click();
    const editor = page.getByRole('textbox', { name: '编辑文件' });
    await expect(editor).toHaveValue('original');
    await editor.fill('updated');
    await page.getByRole('button', { name: '保存', exact: true }).click();
    await expect.poll(() => mockApi.calls('PUT', '/api/chat-uploads/content')[0]?.body).toEqual({ path: 'manual/note.txt', content: 'updated' });
    await row.getByRole('button', { name: '重命名', exact: true }).click();
    await page.getByRole('textbox', { name: '新文件名' }).fill('updated.txt');
    await page.locator('.semi-sidesheet:visible').getByRole('button', { name: '保存', exact: true }).click();
    await main.getByRole('row').filter({ hasText: 'updated.txt' }).getByRole('link', { name: '打开对话' }).click();
    await expect(page).toHaveURL(new RegExp(CONVERSATION.id + '$'));
});

test('asset Excel files round trip through the import preview and workbook downloads', async ({ page, mockApi }) => {
    mockApi.respond('GET', '/api/assets', { json: { assets: [{ id: 'one', target: 'example.org', host: 'example.org' }], total: 1 } });
    const main = await visit(page, 'assets?tab=library');
    const exported = await downloaded(page, () => main.getByRole('button', { name: label('assets.exportXlsx') }).click());
    const book = read(exported.data);
    expect(utils.sheet_to_csv(book.Sheets.Assets)).toContain('example.org');
    await main.getByRole('button', { name: /批量导入/ }).click();
    const template = await downloaded(page, () => page.getByRole('button', { name: label('assets.downloadXlsx') }).click());
    const filled = read(template.data);
    expect(filled.SheetNames).toHaveLength(2);
    utils.sheet_add_aoa(filled.Sheets.Assets, [['example.org']], { origin: 'A2' });
    await page.locator('input[type=file]').setInputFiles({ name: 'items.xlsx', mimeType: 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet', buffer: write(filled, { type: 'buffer', bookType: 'xlsx' }) });
    await expect(page.locator('.semi-sidesheet:visible').getByText('example.org', { exact: true }).first()).toBeVisible();
});

test('saved asset views survive reload and restore classic named filters', async ({ page, mockApi }) => {
    await page.addInitScript(() => {
        if (!localStorage.getItem('cyberstrike.asset_saved_views')) localStorage.setItem('cyberstrike.asset_saved_views',
            JSON.stringify([{ name: '旧视图', values: { 'asset-search': 'archived-note', 'asset-country-filter': 'CN' } }]));
    });
    const main = await visit(page, 'assets?tab=library');
    await main.getByRole('combobox', { name: label('assets.savedViews') }).click();
    await page.getByRole('option', { name: '旧视图' }).click();
    await expect.poll(() => mockApi.calls('GET', '/api/assets').some(req => req.query.includes('country=CN') && req.query.includes('q=archived-note'))).toBe(true);
    await main.getByRole('button', { name: label('assets.saveCurrentView') }).click();
    await page.locator('.semi-sidesheet').getByRole('textbox').fill('本周');
    await page.locator('.semi-sidesheet').getByRole('button', { name: /确定|确认|保存/ }).click();
    await page.reload();
    await main.getByRole('combobox', { name: label('assets.savedViews') }).click();
    await page.getByRole('option', { name: '本周' }).click();
    await main.getByRole('button', { name: label('assets.deleteView') }).click();
    expect(await page.evaluate(() => JSON.parse(localStorage.getItem('cyberstrike.asset_saved_views')).map(view => view.name))).toEqual(['旧视图']);
});

test('exports the current fixture result page in CSV, JSON and XLSX', async ({ page, mockApi }) => {
    const result = { provider: 'fofa', query: 'sample', fields: ['host', 'title'], results: [{ host: 'example.org', title: '样例,含逗号' }], page: 1, size: 10, total: 1 };
    mockApi.respond('POST', '/api/fofa/search', { json: result });
    const main = await visit(page, 'assets?tab=collection');
    await main.locator('textarea.info-collect-query, .info-collect-query textarea').fill('sample');
    await main.getByRole('button', { name: new RegExp(label('infoCollectPage.confirm') + '$') }).click();
    await expect(main.getByText('样例,含逗号', { exact: true }).first()).toBeVisible();
    for (const [fmt, key] of [['csv','Csv'], ['json','Json'], ['xlsx','Xlsx']]) {
        const file = await downloaded(page, () => main.getByRole('button', { name: label('infoCollectPage.export' + key + 'Title') }).click());
        if (fmt === 'csv') expect(file.data.toString()).toContain('"样例,含逗号"');
        if (fmt === 'json') expect(JSON.parse(file.data.toString()).results).toEqual(result.results);
        if (fmt === 'xlsx') expect(utils.sheet_to_json(read(file.data).Sheets.Results)).toEqual(result.results);
    }
});

test('account settings save severity and issue a receive-only binding code on request', async ({ page, mockApi }) => {
    mockApi.respond('GET', '/api/auth/robot-bindings', { json: { bindings: [] } });
    mockApi.respond('GET', '/api/vulnerability-alerts/subscription', { json: { delivery_ready: false, subscription: { enabled: false, min_severity: 'high' } } });
    mockApi.respond('PUT', '/api/vulnerability-alerts/subscription', req => ({ json: req.body }));
    mockApi.respond('POST', '/api/auth/robot-binding-code', { json: { code: 'DEMO-CODE', expires_at: '2026-12-02T00:00:00Z' } });
    await visit(page, 'chat');
    await page.locator('.cs-user-trigger').click();
    await page.getByRole('menuitem', { name: label('vulnerabilityPage.alertTitle') }).click();
    const sheet = page.locator('.semi-sidesheet:visible');
    await sheet.getByRole('switch').click();
    await expect.poll(() => mockApi.calls('PUT', '/api/vulnerability-alerts/subscription')[0]?.body).toEqual({ enabled: true, min_severity: 'high' });
    expect(mockApi.calls('POST', '/api/auth/robot-binding-code')).toHaveLength(0);
    await sheet.getByRole('button', { name: label('vulnerabilityPage.alertBindAction') }).click();
    await expect(sheet.getByText(/DEMO-CODE/)).toBeVisible();
    expect(mockApi.calls('POST', '/api/auth/robot-binding-code')[0].query).toBe('?purpose=alerts');
});

test('an existing queue can stop future scheduled runs without starting or pausing a task', async ({ page, mockApi }) => {
    let queue = { id: 'sample', title: '示例队列', tasks: [], scheduleMode: 'cron', scheduleEnabled: true, status: 'pending' };
    mockApi.respond('GET', '/api/batch-tasks/sample', () => ({ json: { queue } }));
    mockApi.respond('PUT', '/api/batch-tasks/sample/schedule-enabled', entry => {
        queue = { ...queue, ...entry.body };
        return { json: { queue } };
    });
    await visit(page, 'tasks?id=sample');
    const button = page.getByRole('button', { name: '关闭定时调度' });
    await button.click();
    await expect(button).toHaveCount(0);
    expect(mockApi.writes().map(req => req.body)).toEqual([{ scheduleEnabled: false }]);
});

test('workflow canvas edits only node positions and saves them with existing metadata', async ({ page, mockApi }) => {
    const graph = { nodes: [
        { id: 'a', type: 'start', label: '开始', position: { x: 80, y: 100 } },
        { id: 'b', type: 'output', label: '摘要', position: { x: 320, y: 100 } }
    ], edges: [{ id: 'arrow', source: 'a', target: 'b' }], config: { note: 'original' } };
    const record = { id: 'summary', name: '报告格式', description: '测试', graph_json: JSON.stringify(graph), enabled: false };
    mockApi.respond('GET', '/api/workflows', { json: { workflows: [record] } });
    mockApi.respond('GET', '/api/workflows/summary', { json: { workflow: record } });
    mockApi.respond('PUT', '/api/workflows/summary', { json: { workflow: record } });
    const main = await visit(page, 'workflows');
    await main.getByRole('row').filter({ hasText: record.name }).getByRole('button', { name: /编辑/ }).click();
    const sheet = page.locator('.semi-sidesheet:visible');
    await sheet.getByRole('button', { name: label('workflows.autoLayout') }).click();
    const editor = sheet.locator('textarea.workflow-graph-input, .workflow-graph-input textarea');
    const firstPosition = async () => JSON.parse(await editor.inputValue()).nodes[0].position;
    await expect.poll(firstPosition).not.toEqual(graph.nodes[0].position);
    const arranged = await firstPosition();
    const node = sheet.getByRole('img', { name: '关系图' }).locator('g').first();
    const bounds = await node.boundingBox();
    await page.mouse.move(bounds.x + 30, bounds.y + 30);
    await page.mouse.down();
    await page.mouse.move(bounds.x + 50, bounds.y + 40, { steps: 3 });
    await page.mouse.up();
    await expect.poll(firstPosition).not.toEqual(arranged);
    const current = JSON.parse(await editor.inputValue());
    expect(current.nodes[0].position).not.toEqual(graph.nodes[0].position);
    await sheet.getByRole('button', { name: /保存/ }).click();
    await expect.poll(() => mockApi.calls('PUT', '/api/workflows/summary')[0]?.body.graph).toEqual(current);
    expect(current.edges).toEqual(graph.edges);
    expect(current.config).toEqual(graph.config);
});

test('a reviewed conversation graph exports valid SVG and PNG', async ({ page, mockApi }) => {
    mockApi.respond('GET', '/api/attack-chain/' + CONVERSATION.id, { json: {
        nodes: [{ id: 'a', type: 'record', label: '起点' }, { id: 'b', type: 'note', label: '记录' }],
        edges: [{ id: 'ab', source: 'a', target: 'b' }]
    } });
    const main = await visit(page, 'chat');
    await main.locator('.chat-conv-main').click({ button: 'right' });
    await page.getByRole('menuitem', { name: label('contextMenu.viewAttackChain') }).click();
    const svg = await downloaded(page, () => page.getByRole('button', { name: 'SVG', exact: true }).click());
    expect(svg.data.toString()).toContain('起点');
    const png = await downloaded(page, () => page.getByRole('button', { name: 'PNG', exact: true }).click());
    expect(png.data.subarray(0, 8).toString('hex')).toBe('89504e470d0a1a0a');
});

test('natural language workflow draft generation renders onto canvas, dry-runs, and saves', async ({ page, mockApi }) => {
    const draftGraph = {
        nodes: [
            { id: 'start-1', type: 'start', label: '开始', position: { x: 120, y: 150 }, config: { input_keys: 'message, target' } },
            { id: 'tool-2', type: 'tool', label: '端口扫描', position: { x: 330, y: 150 }, config: { tool_name: 'nmap', arguments: '{"target":"{{inputs.target}}"}', timeout_seconds: '120', output_key: 'nmap_result', join_strategy: 'all_merge' } },
            { id: 'output-3', type: 'output', label: '输出报告', position: { x: 540, y: 150 }, config: { output_key: 'result', source_binding: { from: 'previous', field: 'output' }, join_strategy: 'all_merge' } }
        ],
        edges: [
            { id: 'edge-1', source: 'start-1', target: 'tool-2', label: '' },
            { id: 'edge-2', source: 'tool-2', target: 'output-3', label: '' }
        ],
        config: { schema_version: 1, generated_by: 'llm', objective: '对目标做端口扫描并输出报告' }
    };
    mockApi.respond('GET', '/api/workflows', { json: { workflows: [] } });
    mockApi.respond('POST', '/api/workflows/generate-draft', {
        json: {
            result: {
                generator: 'llm',
                meta: { id: 'ai-pentest-scan', name: '自动端口扫描流程', description: '对目标做端口扫描并输出报告', enabled: true },
                graph: draftGraph,
                capabilities: [{ label: '端口扫描', tool_name: 'nmap', tool_candidates: ['nmap'] }],
                audit: { savable: true, validation: [], high_risk: false, risk_warnings: [], assumptions: [] },
                stats: { nodes: 3, edges: 2 }
            }
        }
    });
    mockApi.respond('POST', '/api/workflows/dry-run', {
        json: {
            result: {
                trace: [
                    { nodeId: 'start-1', type: 'start', label: '开始', status: 'completed' },
                    { nodeId: 'tool-2', type: 'tool', label: '端口扫描', status: 'completed' },
                    { nodeId: 'output-3', type: 'output', label: '输出报告', status: 'completed' }
                ]
            }
        }
    });
    mockApi.respond('POST', '/api/workflows', req => ({
        json: { workflow: { id: req.body.id, name: req.body.name, description: req.body.description, enabled: req.body.enabled, graph_json: JSON.stringify(req.body.graph) } }
    }));
    mockApi.respond('GET', '/api/workflows/ai-pentest-scan', {
        json: { workflow: { id: 'ai-pentest-scan', name: '自动端口扫描流程', description: '对目标做端口扫描并输出报告', enabled: true, graph_json: JSON.stringify(draftGraph) } }
    });

    const main = await visit(page, 'workflows');
    await main.getByRole('button', { name: label('workflows.ai.open') }).click();
    const aiSheet = page.locator('.semi-sidesheet:visible');
    await aiSheet.getByRole('textbox', { name: label('workflows.ai.promptLabel') }).fill('对目标做端口扫描并输出报告');
    await aiSheet.getByRole('button', { name: label('workflows.ai.generate') }).click();
    await expect(aiSheet.getByText('端口扫描 → nmap')).toBeVisible();
    await aiSheet.getByRole('button', { name: label('workflows.ai.apply') }).click();

    const formSheet = page.locator('.semi-sidesheet:visible');
    await expect(formSheet.locator('input').first()).toHaveValue('ai-pentest-scan');
    await formSheet.getByRole('button', { name: label('workflows.dryRun') }).click();
    await expect(formSheet.getByText(label('workflows.dryRunTrace'))).toBeVisible();
    expect(mockApi.calls('POST', '/api/workflows/dry-run')).toHaveLength(1);

    await formSheet.getByRole('button', { name: /保存/ }).click();
    await expect.poll(() => mockApi.calls('POST', '/api/workflows')[0]?.body).toMatchObject({
        id: 'ai-pentest-scan',
        name: '自动端口扫描流程',
        graph: draftGraph
    });
});

test('an existing queue can re-enable scheduled runs, edit cron expression, and update metadata', async ({ page, mockApi }) => {
    let queue = {
        id: 'sample',
        title: '旧标题',
        role: '',
        agentMode: 'single',
        hitlPolicy: '',
        concurrency: 1,
        tasks: [],
        scheduleMode: 'cron',
        cronExpr: '0 */2 * * *',
        scheduleEnabled: false,
        status: 'pending'
    };
    mockApi.respond('GET', '/api/batch-tasks/sample', () => ({ json: { queue } }));
    mockApi.respond('PUT', '/api/batch-tasks/sample/schedule-enabled', entry => {
        queue = { ...queue, ...entry.body };
        return { json: { queue } };
    });
    mockApi.respond('PUT', '/api/batch-tasks/sample/schedule', entry => {
        queue = { ...queue, ...entry.body };
        return { json: { queue } };
    });
    mockApi.respond('PUT', '/api/batch-tasks/sample/metadata', entry => {
        queue = { ...queue, ...entry.body };
        return { json: { queue } };
    });

    await visit(page, 'tasks?id=sample');
    const enableBtn = page.getByRole('button', { name: '开启定时调度' });
    await enableBtn.click();
    await expect(page.getByRole('button', { name: '关闭定时调度' })).toBeVisible();
    expect(mockApi.calls('PUT', '/api/batch-tasks/sample/schedule-enabled')[0]?.body).toEqual({ scheduleEnabled: true });

    await page.getByRole('button', { name: label('batchQueueDetailModal.editSchedule') }).click();
    const schedDrawer = page.locator('.semi-sidesheet:visible').last();
    await schedDrawer.getByRole('textbox', { name: label('batchImportModal.cronExpr') }).fill('0 */6 * * *');
    await schedDrawer.getByRole('button', { name: /保存/ }).click();
    await expect.poll(() => mockApi.calls('PUT', '/api/batch-tasks/sample/schedule')[0]?.body).toEqual({
        scheduleMode: 'cron',
        cronExpr: '0 */6 * * *',
        scheduleEnabled: true
    });

    await page.getByRole('button', { name: label('batchQueueDetailModal.editMetadata') }).click();
    const metaDrawer = page.locator('.semi-sidesheet:visible').last();
    await metaDrawer.getByRole('textbox', { name: label('batchImportModal.queueTitle') }).fill('夜间周期巡检');
    await metaDrawer.getByRole('spinbutton', { name: label('batchImportModal.concurrency') }).fill('3');
    await metaDrawer.getByRole('button', { name: /保存/ }).click();
    await expect.poll(() => mockApi.calls('PUT', '/api/batch-tasks/sample/metadata')[0]?.body).toMatchObject({
        title: '夜间周期巡检',
        concurrency: 3
    });
});

test('robot binding supports full RBAC interactive binding and attack chain supports regeneration', async ({ page, mockApi }) => {
    mockApi.respond('GET', '/api/auth/robot-bindings', { json: { bindings: [{ id: 'b1', platform: 'wecom', external_user_hint: '12ab34cd', alerts_only: false }] } });
    mockApi.respond('GET', '/api/vulnerability-alerts/subscription', { json: { delivery_ready: true, subscription: { enabled: true, min_severity: 'high' } } });
    mockApi.respond('POST', '/api/auth/robot-binding-code', { json: { code: 'FULL-CODE', expires_at: '2026-12-03T00:00:00Z' } });
    mockApi.respond('GET', '/api/attack-chain/' + CONVERSATION.id, { json: { nodes: [{ id: 'a', type: 'record', label: '旧节点' }], edges: [] } });
    mockApi.respond('POST', '/api/attack-chain/' + CONVERSATION.id + '/regenerate', { json: { nodes: [{ id: 'b', type: 'record', label: '新节点' }], edges: [] } });

    const main = await visit(page, 'chat');
    await page.locator('.cs-user-trigger').click();
    await page.getByRole('menuitem', { name: label('vulnerabilityPage.alertTitle') }).click();
    const alertSheet = page.locator('.semi-sidesheet:visible');
    await expect(alertSheet.getByText('完整权限')).toBeVisible();
    await alertSheet.getByRole('button', { name: '绑定机器人账号' }).click();
    await expect(alertSheet.getByText(/FULL-CODE/)).toBeVisible();
    expect(mockApi.calls('POST', '/api/auth/robot-binding-code')[0].query).toBe('');
    await alertSheet.locator('.semi-sidesheet-close').click();

    await main.locator('.chat-conv-main').click({ button: 'right' });
    await page.getByRole('menuitem', { name: label('contextMenu.viewAttackChain') }).click();
    const graphSheet = page.locator('.semi-sidesheet:visible');
    await graphSheet.getByRole('button', { name: /重新生成攻击链/ }).click();
    await expect(graphSheet.locator('tspan', { hasText: '新节点' })).toBeVisible();
    expect(mockApi.calls('POST', '/api/attack-chain/' + CONVERSATION.id + '/regenerate')).toHaveLength(1);
});
