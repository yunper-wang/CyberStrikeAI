import { test, expect, ready, UI_PERMISSIONS } from './fixtures.mjs';

function modelConfig() {
    return {
        ai: {
            default_channel: 'primary',
            channels: {
                primary: { provider: 'openai', model: 'primary-model', base_url: 'https://primary.example.test', api_key: '********' },
                'qwen-max': { provider: 'openai_compatible', model: 'deepseek-flash', base_url: 'https://secondary.example.test', api_key: '********' }
            }
        },
        tools: []
    };
}

test.describe('model channel editing', () => {
    test.use({ appPermissions: [...UI_PERMISSIONS, 'config:write'] });

    test('confirms the exact channel before deleting it and returns to the default', async ({ page, mockApi }) => {
        const config = modelConfig();
        const id = 'qwen-max';
        config.ai.channels.primary.name = '同名模型';
        config.ai.channels[id].name = '同名模型';
        mockApi.respond('GET', '/api/config', () => ({ json: config }));
        await page.goto('/static/app/#/settings?section=models');
        const panel = (await ready(page)).locator('.settings-channel-panel');
        const remove = panel.getByRole('button', { name: '删除通道', exact: true });
        const channel = panel.getByRole('combobox', { name: '通道', exact: true });
        const model = panel.locator('.settings-probe-form').getByLabel('模型', { exact: true });
        const dialog = page.getByRole('dialog');
        const confirm = dialog.getByRole('button', { name: '删除', exact: true });

        await expect(remove).toBeDisabled();
        await channel.click();
        await page.getByRole('option', { name: '同名模型 · ID qwen-max' }).click();
        await expect(model).toHaveValue('deepseek-flash');
        await model.fill('unsaved-model');
        await expect(panel.getByRole('button', { name: '保存通道' })).toBeEnabled();
        await remove.click();
        await expect(dialog.getByText('确定删除 AI 通道「同名模型 · ID qwen-max」吗？')).toBeVisible();
        await dialog.getByRole('button', { name: '取消' }).click();
        await expect(model).toHaveValue('unsaved-model');
        expect(mockApi.writes()).toEqual([]);

        mockApi.fail('PUT', '/api/config', '写入配置失败');
        await remove.click();
        await confirm.click();
        await expect(panel.getByText('写入配置失败', { exact: true })).toBeVisible();
        await expect(model).toHaveValue('unsaved-model');
        expect(mockApi.calls('POST', '/api/config/apply')).toHaveLength(0);

        mockApi.respond('PUT', '/api/config', ({ body }) => {
            delete config.ai.channels[body.ai_channel.channel_id];
            return { json: {} };
        });
        mockApi.fail('POST', '/api/config/apply', '应用失败');
        await remove.click();
        await confirm.click();
        await expect(model).toHaveValue('primary-model');
        await expect(remove).toBeDisabled();
        expect(mockApi.calls('PUT', '/api/config').map(call => call.body)).toEqual([
            { ai_channel: { channel_id: id, delete: true } },
            { ai_channel: { channel_id: id, delete: true } }
        ]);
        mockApi.respond('POST', '/api/config/apply', { json: {} });
        await panel.getByRole('button', { name: '重试应用' }).click();
        await expect(panel.getByRole('button', { name: '重试应用' })).toHaveCount(0);
        expect(mockApi.calls('PUT', '/api/config')).toHaveLength(2);
        await page.reload();
        await expect(remove).toBeDisabled();
        await channel.click();
        await expect(page.getByRole('option')).toHaveCount(1);
    });

    test('creates and selects a separate channel while preserving the original draft and default', async ({ page, mockApi }) => {
        const config = modelConfig();
        mockApi.respond('GET', '/api/config', () => ({ json: config }));
        mockApi.respond('PUT', '/api/config', ({ body }) => {
            const { create, channel_id, make_default, ...channel } = body.ai_channel;
            config.ai.channels[channel_id] = channel;
            return { json: {} };
        });
        mockApi.respond('POST', '/api/config/apply', { json: {} });
        mockApi.respond('POST', '/api/config/test-openai', { json: { success: true, model: 'new-model' } });
        await page.goto('/static/app/#/settings?section=models');
        const panel = (await ready(page)).locator('.settings-channel-panel');
        const form = panel.locator('.settings-probe-form');
        const model = form.getByLabel('模型', { exact: true });
        const id = form.getByLabel('通道 ID', { exact: true });
        const name = form.getByLabel('通道名称', { exact: true });
        const key = form.getByLabel('API 密钥', { exact: true });
        const channel = form.getByRole('combobox', { name: '通道', exact: true });
        const create = panel.getByRole('button', { name: '新建通道' });
        const save = panel.getByRole('button', { name: '保存通道' });

        await model.fill('original-draft');
        await create.click();
        await expect(panel.getByRole('button', { name: '删除通道' })).toHaveCount(0);
        await expect(model).toHaveValue('');
        await expect(key).toHaveValue('');
        await name.fill('discard this');
        await panel.getByRole('button', { name: '取消', exact: true }).click();
        await expect(model).toHaveValue('original-draft');
        expect(mockApi.writes()).toEqual([]);

        await create.click();
        await expect(name).toHaveValue('');
        await expect(id).toHaveValue('channel-1');
        await name.fill('备用通道');
        await id.fill('primary');
        await save.click();
        await expect(panel.getByText('这个通道 ID 已被使用，请换一个')).toBeVisible();
        await id.fill('backup');
        await save.click();
        await expect(panel.getByText('请填写模型名称')).toBeVisible();
        expect(mockApi.writes()).toEqual([]);
        await model.fill('new-model');
        await form.getByLabel('API 地址').fill('https://backup.example.test/v1');
        await key.fill('fixture-new');
        await panel.getByRole('button', { name: '测试连接', exact: true }).click();
        await expect(panel.getByText('连接成功', { exact: true })).toBeVisible();
        const probe = mockApi.calls('POST', '/api/config/test-openai')[0].body;
        expect(probe).toMatchObject({ api_key: 'fixture-new', model: 'new-model', credential_scope: 'new_channel' });
        expect(probe.channel_id).toBeUndefined();
        await save.click();
        await expect(channel).toHaveText('备用通道');
        await expect(model).toHaveValue('new-model');
        expect(mockApi.calls('PUT', '/api/config')[0].body.ai_channel).toMatchObject({
            create: true, channel_id: 'backup', make_default: false, name: '备用通道', provider: 'openai_compatible'
        });
        expect(mockApi.calls('POST', '/api/config/apply')).toHaveLength(1);
        await channel.click();
        await page.getByRole('option', { name: 'primary' }).click();
        await expect(model).toHaveValue('original-draft');
        await page.reload();
        await expect(model).toHaveValue('primary-model');
        await channel.click();
        await page.getByRole('option', { name: '备用通道' }).click();
        await expect(model).toHaveValue('new-model');
    });

    test('selects a fetched model beyond the first 120 and saves it on the active channel', async ({ page, mockApi }) => {
        const config = modelConfig();
        config.ai.default_channel = 'qwen-max';
        const models = Array.from({ length: 125 }, (_, index) => `fixture-model-${index}`);
        mockApi.respond('GET', '/api/config', () => ({ json: config }));
        mockApi.respond('POST', '/api/config/list-models', { json: { success: true, models } });
        mockApi.respond('PUT', '/api/config', ({ body }) => {
            const { channel_id, model, context_window } = body.ai_channel;
            Object.assign(config.ai.channels[channel_id], { model, context_window });
            return { json: {} };
        });
        mockApi.respond('POST', '/api/config/apply', { json: {} });
        await page.goto('/static/app/#/settings?section=models');
        const panel = (await ready(page)).locator('.settings-channel-panel');
        const model = panel.locator('.settings-probe-form').getByLabel('模型', { exact: true });
        const picker = panel.getByRole('combobox', { name: '请选择模型' });
        await panel.getByRole('button', { name: '获取模型列表' }).click();
        await expect(model).toHaveValue('deepseek-flash');
        await picker.click();
        await picker.getByRole('textbox').fill('124');
        await page.getByRole('option').filter({ hasText: 'fixture-model-124' }).click();
        await expect(model).toHaveValue('fixture-model-124');
        await expect(panel.getByLabel('模型上下文窗口（Token）', { exact: true })).toHaveValue('1048576');
        expect(mockApi.calls('PUT', '/api/config')).toEqual([]);
        await panel.getByRole('button', { name: '保存通道' }).click();
        await expect(panel.getByRole('button', { name: '保存通道' })).toBeDisabled();
        await expect.poll(() => mockApi.calls('POST', '/api/config/apply').length).toBe(1);
        await page.reload();
        await expect(model).toHaveValue('fixture-model-124');
        expect(config.ai.channels['qwen-max'].context_window).toBe(1048576);
        expect(config.ai.channels.primary.model).toBe('primary-model');
    });

    test('switching from Flash to Pro previews its context window and image capability', async ({ page, mockApi }) => {
        const config = modelConfig();
        config.ai.channels.primary.model = 'deepseek-flash';
        config.context_window_defaults = { primary: 1048576 };
        config.image_input_defaults = { primary: true };
        mockApi.respond('GET', '/api/config', { json: config });
        mockApi.respond('POST', '/api/config/list-models', { json: {
            success: true, models: ['deepseek-flash', 'deepseek-v4-pro'],
            model_defaults: {
                'deepseek-flash': { context_window: 1048576, image_input: true },
                'deepseek-v4-pro': { context_window: 1048576, image_input: false }
            }
        } });
        await page.goto('/static/app/#/settings?section=models');
        const panel = (await ready(page)).locator('.settings-channel-panel');
        const window = panel.getByLabel('模型上下文窗口（Token）', { exact: true });
        const image = panel.getByText('支持图片', { exact: true });
        const picker = panel.getByRole('combobox', { name: '请选择模型' });
        await panel.getByRole('button', { name: '获取模型列表' }).click();
        await expect(image).toBeVisible();
        await picker.click();
        await page.getByRole('option').filter({ hasText: 'deepseek-v4-pro' }).click();
        await expect(window).toHaveValue('1048576');
        await expect(image).toHaveCount(0);
        await window.fill('65536');
        await picker.click();
        await page.getByRole('option').filter({ hasText: 'deepseek-flash' }).click();
        await expect(image).toBeVisible();
        await expect(window).toHaveValue('65536');
        expect(mockApi.calls('PUT', '/api/config')).toEqual([]);
    });

    test('uses the server default until a manual context window is saved', async ({ page, mockApi }) => {
        const config = modelConfig();
        config.ai.default_channel = 'qwen-max';
        config.context_window_defaults = { 'qwen-max': 1048576 };
        mockApi.respond('GET', '/api/config', () => ({ json: config }));
        mockApi.respond('POST', '/api/config/test-openai', { json: {
            success: true, model: 'deepseek-flash', context_warnings: ['context_window_unknown']
        } });
        mockApi.respond('PUT', '/api/config', ({ body }) => {
            config.ai.channels['qwen-max'].context_window = body.ai_channel.context_window;
            return { json: {} };
        });
        mockApi.respond('POST', '/api/config/apply', { json: {} });
        await page.goto('/static/app/#/settings?section=models');
        const panel = (await ready(page)).locator('.settings-channel-panel');
        const window = panel.getByLabel('模型上下文窗口（Token）', { exact: true });
        const save = panel.getByRole('button', { name: '保存通道', exact: true });
        await expect(window).toHaveValue('1048576');
        await expect(panel.locator('.settings-probe-form').getByText('默认值', { exact: true })).toHaveCount(0);
        await expect(save).toBeDisabled();
        await panel.getByRole('button', { name: '测试连接', exact: true }).click();
        await expect(panel.getByRole('cell', { name: /上下文窗口.*1048576/ })).toBeVisible();
        await expect(panel.getByText('未检测到上下文窗口，请手动填写', { exact: true })).toHaveCount(0);
        await expect(save).toBeDisabled();

        await window.fill('65536');
        await save.click();
        await expect(save).toBeDisabled();
        await expect(window).toHaveValue('65536');
        await window.clear();
        await save.click();
        await expect(window).toHaveValue('1048576');
        expect(mockApi.calls('PUT', '/api/config').map(({ body }) => body.ai_channel.context_window)).toEqual([65536, 0]);
    });

    test('starts at 1M, fills a detected context window, and saves it explicitly', async ({ page, mockApi }) => {
        const config = modelConfig();
        const model = config.ai.channels['qwen-max'];
        config.ai.default_channel = 'qwen-max';
        mockApi.respond('GET', '/api/config', () => ({ json: config }));
        const result = {
            success: true, model: 'deepseek-flash', context_window: 131072,
            context_source: 'openai_models_context_window'
        };
        mockApi.respond('POST', '/api/config/test-openai', { json: result });
        mockApi.respond('POST', '/api/config/detect-context', { json: { ...result, context_runtime_unknown: true } });
        mockApi.respond('PUT', '/api/config', ({ body }) => {
            model.context_window = body.ai_channel.context_window;
            return { json: {} };
        });
        mockApi.respond('POST', '/api/config/apply', { json: {} });
        await page.goto('/static/app/#/settings?section=models');
        const panel = (await ready(page)).locator('.settings-channel-panel');
        const window = panel.getByLabel('模型上下文窗口（Token）', { exact: true });
        const detect = panel.getByRole('button', { name: '自动检测', exact: true });
        const connection = panel.getByRole('button', { name: '测试连接', exact: true });
        const save = panel.getByRole('button', { name: '保存通道', exact: true });
        await expect(window).toHaveValue('1048576');
        await expect(save).toBeDisabled();

        await connection.click();
        await expect(window).toHaveValue('131072');
        await expect(panel.getByText('模型接口返回的上下文窗口', { exact: true })).toBeVisible();
        await window.fill('65536');
        await connection.click();
        await expect(connection).toBeEnabled();
        await expect(window).toHaveValue('65536');
        await detect.click();
        await expect(detect).toBeEnabled();
        await expect(window).toHaveValue('65536');

        mockApi.respond('POST', '/api/config/detect-context', { json: result });
        await detect.click();
        await expect(window).toHaveValue('131072');
        expect(mockApi.calls('PUT', '/api/config')).toEqual([]);
        await save.click();
        await expect(save).toBeDisabled();
        expect(mockApi.calls('PUT', '/api/config')[0].body).toMatchObject({
            ai_channel: { channel_id: 'qwen-max', context_window: 131072 }
        });
        await page.reload();
        await expect(window).toHaveValue('131072');
    });

    test('manual edits are saved on the selected channel and the default changes explicitly', async ({ page, mockApi }) => {
        const config = modelConfig();
        mockApi.respond('GET', '/api/config', () => ({ json: config }));
        mockApi.respond('PUT', '/api/config', ({ body }) => {
            const { channel_id, make_default, ...changes } = body.ai_channel;
            Object.assign(config.ai.channels[channel_id], changes);
            if (make_default) config.ai.default_channel = channel_id;
            return { json: {} };
        });
        mockApi.respond('POST', '/api/config/apply', { json: {} });
        mockApi.respond('POST', '/api/config/test-openai', { json: { success: true, model: 'manual-model' } });
        await page.goto('/static/app/#/settings?section=models');
        const panel = (await ready(page)).locator('.settings-channel-panel');
        const model = panel.locator('.settings-probe-form').getByLabel('模型', { exact: true });
        const channel = panel.getByRole('combobox', { name: '通道', exact: true });
        const save = panel.getByRole('button', { name: '保存通道', exact: true });
        await expect(model).toHaveValue('primary-model');
        await expect(channel).toHaveText('primary');
        await expect(save).toBeDisabled();
        await channel.click();
        await page.getByRole('option', { name: /\bqwen-max$/ }).click();
        await expect(channel).toHaveText('qwen-max');
        await expect(model).toHaveValue('deepseek-flash');
        await panel.getByLabel('通道名称', { exact: true }).fill('deepseek');
        await model.fill('manual-model');
        await panel.getByLabel('模型上下文窗口（Token）', { exact: true }).fill('65536');

        await panel.getByRole('button', { name: '测试连接', exact: true }).click();
        await expect(panel.getByText('连接成功', { exact: true })).toBeVisible();
        expect(mockApi.calls('PUT', '/api/config')).toEqual([]);
        expect(mockApi.calls('POST', '/api/config/test-openai')[0].body).toMatchObject({
            channel_id: 'qwen-max', model: 'manual-model', api_key: '********'
        });

        await save.click();
        await expect(model).toHaveValue('manual-model');
        await expect(channel).toHaveText('deepseek');
        await expect(save).toBeDisabled();
        expect(mockApi.calls('PUT', '/api/config')[0].body).toEqual({
            ai_channel: { channel_id: 'qwen-max', make_default: false, name: 'deepseek', model: 'manual-model', context_window: 65536 }
        });
        expect(config.ai.default_channel).toBe('primary');
        expect(config.ai.channels.primary.model).toBe('primary-model');

        const setDefault = panel.getByRole('button', { name: '设为默认', exact: true });
        await setDefault.click();
        await expect(setDefault).toHaveCount(0);
        await expect(panel.locator('.settings-probe-form').getByText('默认', { exact: true })).toHaveCount(0);
        await expect(channel).toHaveText('deepseek');
        expect(mockApi.calls('POST', '/api/config/apply')).toHaveLength(2);
        await page.reload();
        await expect(model).toHaveValue('manual-model');
        await expect(channel).toHaveText('deepseek');
        await expect(panel.getByLabel('模型上下文窗口（Token）', { exact: true })).toHaveValue('65536');
        await page.getByRole('tab', { name: '基本设置' }).click();
        await expect(page.getByRole('cell', { name: /默认 AI 通道.*deepseek/ })).toBeVisible();
    });

    test('save errors retain the draft and apply errors allow retrying the saved change', async ({ page, mockApi }) => {
        const config = modelConfig();
        mockApi.respond('GET', '/api/config', () => ({ json: config }));
        mockApi.fail('PUT', '/api/config', '示例通道保存失败');
        await page.goto('/static/app/#/settings?section=models');
        const panel = (await ready(page)).locator('.settings-channel-panel');
        const model = panel.locator('.settings-probe-form').getByLabel('模型', { exact: true });
        const save = panel.getByRole('button', { name: '保存通道' });
        await model.fill('manual-model');
        await save.click();
        await expect(panel.getByText('示例通道保存失败', { exact: true })).toBeVisible();
        await expect(model).toHaveValue('manual-model');
        expect(mockApi.calls('POST', '/api/config/apply')).toEqual([]);

        mockApi.respond('PUT', '/api/config', () => {
            config.ai.channels.primary.model = 'manual-model';
            return { json: {} };
        });
        mockApi.fail('POST', '/api/config/apply', '示例配置应用失败');
        await save.click();
        const retry = panel.getByRole('button', { name: '重试应用' });
        await expect(retry).toBeEnabled();
        await expect(model).toHaveValue('manual-model');
        mockApi.respond('POST', '/api/config/apply', { json: {} });
        await retry.click();
        await expect(retry).toHaveCount(0);
        expect(mockApi.calls('PUT', '/api/config')).toHaveLength(2);
        expect(mockApi.calls('POST', '/api/config/apply')).toHaveLength(2);
    });

    test('generic OpenAI-compatible channel uses 1M default context window during probe without false unknown warning', async ({ page, mockApi }) => {
        const config = modelConfig();
        mockApi.respond('GET', '/api/config', () => ({ json: config }));
        mockApi.respond('POST', '/api/config/test-openai', ({ body }) => ({
            json: {
                success: true,
                model: body.model,
                context_backend: 'openai_compatible',
                effective_max_total_tokens: body.context_window ? 120000 : undefined,
                context_warnings: ['context_window_unknown']
            }
        }));

        await page.goto('/static/app/#/settings?section=models');
        const panel = (await ready(page)).locator('.settings-channel-panel');
        await expect(panel.getByLabel('模型上下文窗口（Token）', { exact: true })).toHaveValue('1048576');

        await panel.getByRole('button', { name: '测试连接', exact: true }).click();
        expect(mockApi.calls('POST', '/api/config/test-openai')[0].body.context_window).toBe(1048576);
        await expect(panel.getByRole('cell', { name: /上下文窗口.*1048576/ })).toBeVisible();
        await expect(panel.getByRole('cell', { name: /窗口信息来源.*默认值/ })).toBeVisible();
        await expect(panel.getByRole('cell', { name: /实际可用上下文令牌数.*120000/ })).toBeVisible();
        await expect(panel.getByText('未检测到上下文窗口，请手动填写', { exact: true })).toHaveCount(0);
    });

    test('context auto-detection surfaces metadata failures and missing context window warnings without claiming connection success', async ({ page, mockApi }) => {
        const config = modelConfig();
        mockApi.respond('GET', '/api/config', () => ({ json: config }));
        mockApi.respond('POST', '/api/config/detect-context', { json: {
            success: false,
            model: 'primary-model',
            error: '模型元数据接口返回 HTTP 503，无法自动检测上下文窗口，请检查服务状态或手动填写',
            status_code: 503
        } });
        await page.goto('/static/app/#/settings?section=models');
        const panel = (await ready(page)).locator('.settings-channel-panel');
        const detect = panel.getByRole('button', { name: '自动检测', exact: true });
        await detect.click();
        await expect(panel.getByText(/HTTP 503/)).toBeVisible();
        await expect(panel.getByText('连接成功', { exact: true })).toHaveCount(0);

        mockApi.respond('POST', '/api/config/detect-context', { json: {
            success: true,
            model: 'primary-model',
            context_backend: 'openai_compatible',
            context_warnings: ['context_window_unknown']
        } });
        await detect.click();
        await expect(panel.getByText('未检出窗口', { exact: true })).toBeVisible();
        await expect(panel.getByText('未检测到上下文窗口，请手动填写', { exact: true })).toBeVisible();
        await expect(panel.getByText('连接成功', { exact: true })).toHaveCount(0);
    });

    test('configures model failover channel chain and protects active failover channels from deletion', async ({ page, mockApi }) => {
        const config = {
            ...modelConfig(),
            multi_agent: {
                enabled: true,
                model_failover_channels: [],
                model_failover_max_retries: 0
            }
        };
        config.ai.channels['qwen-max'].name = '备用通道';
        mockApi.respond('GET', '/api/config', () => ({ json: config }));
        mockApi.respond('PUT', '/api/config', ({ body }) => {
            if (body.multi_agent) {
                config.multi_agent = {
                    ...config.multi_agent,
                    ...body.multi_agent
                };
            }
            return { json: {} };
        });
        mockApi.respond('POST', '/api/config/apply', { json: {} });

        await page.goto('/static/app/#/settings?section=models');
        const panel = (await ready(page)).locator('.settings-channel-panel');

        // Expand failover collapse panel and select backup channel
        await panel.getByText('Agent 模型 Failover 备用通道').first().click();
        const failoverSelect = panel.getByRole('combobox', { name: 'Agent 模型 Failover 备用通道' });
        await failoverSelect.click();
        await page.getByRole('option', { name: '备用通道' }).click();
        await page.keyboard.press('Escape');
        await panel.getByLabel('Agent 模型 Failover 最大切换次数').fill('2');
        await panel.getByRole('button', { name: '保存备用通道链', exact: true }).click();

        expect(mockApi.calls('PUT', '/api/config')[0].body).toEqual({
            multi_agent: {
                model_failover_channels: ['qwen-max'],
                model_failover_max_retries: 2
            }
        });
        expect(config.multi_agent.enabled).toBe(true);

        // Selecting qwen-max now shows delete disabled because it is in the failover chain
        const channel = panel.getByRole('combobox', { name: '通道', exact: true });
        await channel.click();
        await page.getByRole('option', { name: '备用通道' }).click();
        await expect(panel.getByRole('button', { name: '删除通道', exact: true })).toBeDisabled();
    });
});

test('model configuration remains readable with view permission', async ({ page, mockApi }) => {
    mockApi.respond('GET', '/api/config', { json: modelConfig() });
    await page.setViewportSize({ width: 390, height: 844 });
    await page.goto('/static/app/#/settings?section=models');
    const panel = (await ready(page)).locator('.settings-channel-panel');
    const model = panel.locator('.settings-probe-form').getByLabel('模型', { exact: true });
    await expect(model).toHaveValue('primary-model');
    await expect(model).not.toBeEditable();
    await expect(panel.getByRole('button', { name: '保存通道' })).toHaveCount(0);
    await expect(panel.getByRole('button', { name: '新建通道' })).toHaveCount(0);
    await expect(panel.getByRole('button', { name: '删除通道' })).toHaveCount(0);
    expect(mockApi.writes()).toEqual([]);
});

test('model channels with the same name can be selected by their IDs in the menu', async ({ page, mockApi }) => {
    const config = modelConfig();
    config.ai.channels.primary.name = 'deepseek';
    config.ai.channels['qwen-max'].name = 'deepseek';
    mockApi.respond('GET', '/api/config', { json: config });
    await page.goto('/static/app/#/settings?section=models');
    const panel = (await ready(page)).locator('.settings-channel-panel');
    const channel = panel.getByRole('combobox', { name: '通道', exact: true });
    await channel.click();
    await expect(page.getByRole('option', { selected: true })).toHaveText('deepseek · ID primary');
    await page.getByRole('option', { name: /deepseek · ID qwen-max$/ }).click();
    await expect(channel).toHaveText('deepseek');
    await expect(panel.locator('.settings-probe-form').getByLabel('模型', { exact: true })).toHaveValue('deepseek-flash');
});
