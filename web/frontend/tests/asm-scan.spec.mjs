import { test, expect, visit, UI_PERMISSIONS, PROJECT, STAMP } from './fixtures.mjs';

test.use({
    appPermissions: [...UI_PERMISSIONS, 'mcp:write', 'asset:write', 'vulnerability:write', 'assessments:write']
});

const ASM_RESOURCE = {
    id: 'asmres_scopesentry_1',
    name: '内网 ScopeSentry',
    provider: 'scopesentry',
    base_url: 'https://ss.example.internal',
    auth_type: 'password',
    username: 'admin',
    verify_tls: false,
    enabled: true,
    status: 'connected',
    last_test_at: STAMP,
    has_credential: true,
    agent_continuation: { behavior: 'auto', delivery_mode: 'after_turn' }
};

const ASM_TASK = {
    id: 'asmtask_demo_1',
    resource_id: ASM_RESOURCE.id,
    resource_name: ASM_RESOURCE.name,
    provider: 'scopesentry',
    project_id: PROJECT.id,
    auto_ingest: true,
    ingested_assets: 1,
    ingested_vulns: 1,
    creation_source: 'agent_mcp',
    remote_task_id: 'remote_901',
    name: '示例攻击面巡检',
    target: 'localhost',
    status: 'completed',
    progress: 100,
    stage: 'done',
    created_at: STAMP,
    last_synced_at: STAMP,
    result_types: [
        { id: 'site', label: '资产 / 站点', default: true },
        { id: 'vulnerability', label: '漏洞' }
    ],
    result_sync: {
        status: 'completed',
        completed_types: 2,
        total_types: 2,
        item_count: 2,
        types: [
            { asset_type: 'site', status: 'completed', item_count: 1 },
            { asset_type: 'vulnerability', status: 'completed', item_count: 1 }
        ]
    }
};

test('asm-scan: task center, detail drawer, asset/vulnerability imports, resources and continuations tabs', async ({ page, mockApi }) => {
    mockApi.respond('GET', '/api/asm/resources', {
        json: {
            resources: [ASM_RESOURCE],
            providers: [{ id: 'scopesentry', name: 'ScopeSentry', implemented: true }]
        }
    });
    mockApi.respond('GET', '/api/asm/tasks', {
        json: {
            tasks: [ASM_TASK],
            total: 1,
            page: 1,
            page_size: 20
        }
    });
    mockApi.respond('GET', `/api/asm/tasks/${ASM_TASK.id}`, { json: ASM_TASK });
    mockApi.respond('GET', `/api/asm/tasks/${ASM_TASK.id}/results`, (_entry, url) => {
        const type = url.searchParams.get('asset_type') || 'site';
        if (type === 'vulnerability') {
            return {
                json: {
                    task_id: ASM_TASK.id,
                    asset_type: 'vulnerability',
                    sync: ASM_TASK.result_sync,
                    payload: {
                        total: 1,
                        items: [{ id: 'v1', url: 'http://localhost:8080/actuator/env', vul_name: 'Spring Actuator Exposure', severity: 'high' }]
                    }
                }
            };
        }
        return {
            json: {
                task_id: ASM_TASK.id,
                asset_type: 'site',
                sync: ASM_TASK.result_sync,
                payload: {
                    total: 1,
                    items: [{ id: 's1', url: 'http://localhost:8080', ip: '127.0.0.1', title: 'Local Portal', webServer: 'nginx' }]
                }
            }
        };
    });

    let importedAssetsBody = null;
    mockApi.respond('POST', `/api/asm/tasks/${ASM_TASK.id}/import-assets`, entry => {
        importedAssetsBody = entry.body;
        return {
            json: {
                task_id: ASM_TASK.id,
                created: 1,
                updated: 0,
                skipped: 0,
                collection: { id: 'col_1', name: entry.body?.collection_name || 'ASM 集合' }
            }
        };
    });

    let importedVulnsBody = null;
    mockApi.respond('POST', `/api/asm/tasks/${ASM_TASK.id}/import-vulnerabilities`, entry => {
        importedVulnsBody = entry.body;
        return {
            json: {
                task_id: ASM_TASK.id,
                created: 1,
                skipped_duplicate: 0,
                skipped_severity: 0
            }
        };
    });

    mockApi.respond('GET', '/api/asm/agent-continuations', {
        json: {
            items: [{
                id: 'cont_1',
                conversation_id: 'fixture-conversation',
                conversation_title: '示例会话',
                trigger_source: 'agent_mcp',
                behavior: 'auto',
                delivery_mode: 'after_turn',
                status: 'completed',
                updated_at: STAMP,
                tasks: [{ id: ASM_TASK.id, provider: 'scopesentry', name: ASM_TASK.name, target: 'localhost', status: 'completed' }]
            }],
            total: 1,
            page: 1,
            page_size: 20,
            status_counts: { completed: 1 }
        }
    });

    const main = await visit(page, 'assets?tab=asm');
    await expect(main.getByText('示例攻击面巡检', { exact: true })).toBeVisible();
    await expect(main.getByText('已汇入 1 资产 / 1 漏洞')).toBeVisible();

    // Open Task Detail Drawer
    await main.getByRole('button', { name: '结果与详情' }).click();
    const detailDialog = page.getByRole('dialog', { name: /ASM 任务详情/ });
    await expect(detailDialog).toBeVisible();
    await expect(detailDialog.getByText('Local Portal')).toBeVisible();

    // Switch to vulnerability result category inside drawer
    await detailDialog.getByRole('button', { name: /漏洞 \(1\)/ }).click();
    await expect(detailDialog.getByText('Spring Actuator Exposure')).toBeVisible();

    // Trigger Import Assets Drawer from detail drawer
    await detailDialog.getByRole('button', { name: '导入统一资产库' }).click();
    const assetImportDialog = page.getByRole('dialog', { name: '导入统一资产库' });
    await expect(assetImportDialog).toBeVisible();
    await assetImportDialog.getByRole('button', { name: '开始导入资产库' }).click();
    await expect.poll(() => importedAssetsBody).not.toBeNull();
    await assetImportDialog.getByRole('button', { name: '取消' }).click();

    // Trigger Import Vulnerabilities Drawer
    await detailDialog.getByRole('button', { name: '导入漏洞管理（支持复测）' }).click();
    const vulnImportDialog = page.getByRole('dialog', { name: /导入漏洞管理/ });
    await expect(vulnImportDialog).toBeVisible();
    await vulnImportDialog.getByRole('button', { name: '开始导入漏洞管理' }).click();
    await expect.poll(() => importedVulnsBody).not.toBeNull();
    await vulnImportDialog.getByRole('button', { name: '取消' }).click();
    await expect(vulnImportDialog).toBeHidden();

    // Close detail drawer and check Resources & Continuations tabs
    await detailDialog.locator('.semi-sidesheet-close').click();
    await expect(detailDialog).toBeHidden();
    await main.getByRole('tab', { name: /资源与模板/ }).click();
    await expect(main.getByText('内网 ScopeSentry')).toBeVisible();

    await main.getByRole('tab', { name: 'Agent 异步联动记录' }).click();
    await expect(main.getByText('已唤醒完成')).toBeVisible();
});

test('asm-scan: unified source label in asset-library and one-click push to ASM scan', async ({ page, mockApi }) => {
    mockApi.respond('GET', '/api/assets', {
        json: {
            assets: [{
                id: 'asset_asm_1',
                host: 'portal.localhost',
                domain: 'portal.localhost',
                ip: '127.0.0.1',
                port: 8443,
                protocol: 'https',
                project_id: PROJECT.id,
                project_name: PROJECT.name,
                source: 'asm:scopesentry',
                status: 'active',
                risk_level: 'high',
                vulnerability_count: 1,
                last_seen_at: STAMP,
                last_scan_at: STAMP,
                last_scan_task_id: ASM_TASK.id
            }],
            total: 1,
            page: 1,
            page_size: 20
        }
    });
    mockApi.respond('GET', '/api/asm/resources', {
        json: { resources: [ASM_RESOURCE], providers: [{ id: 'scopesentry', name: 'ScopeSentry', implemented: true }] }
    });
    mockApi.respond('GET', `/api/asm/resources/${ASM_RESOURCE.id}/task-options`, {
        json: { items: [] }
    });

    const libMain = await visit(page, 'assets?tab=library');
    await expect(libMain.getByText('ASM · ScopeSentry')).toBeVisible();

    // Select the asset row and push to ASM scan
    await libMain.locator('tbody .semi-checkbox').first().click();
    await libMain.getByRole('button', { name: '推送至 ASM 扫描' }).click();

    const createDialog = page.getByRole('dialog', { name: '新建外部 ASM 扫描任务' });
    await expect(createDialog).toBeVisible();
    await expect(createDialog.locator('textarea').first()).toHaveValue('portal.localhost');
});
