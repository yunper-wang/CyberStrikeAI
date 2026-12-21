import { useEffect, useState } from 'react';
import {
    Banner, Button, Input, Select, Space, Spin, Switch, Tag, TextArea, Typography
} from '@douyinfe/semi-ui';
import {
    IconBolt, IconDelete, IconEdit, IconLayers, IconPlus, IconSync
} from '@douyinfe/semi-icons';
import { formatDateTime } from '../../lib/format';
import { useT } from '../../lib/i18n';
import {
    DataTable, Drawer, ErrorBanner, JsonViewer, KeyValueList, SectionCard,
    confirmAction, toastError, toastSuccess
} from '../../components/ui';
import { asmApi, presetMeta, providerMeta, resourceStatusMeta } from './api';

const { Text, Paragraph } = Typography;

function buildProviderOptions(t) {
    return [
        { value: 'arl', label: t('asmScan.resources.providerArlOption', null, 'ARL / 灯塔 (2.6.3)') },
        { value: 'xingrin', label: t('asmScan.resources.providerXingrinOption', null, 'XingRin / 星环 (v1.5.8)') },
        { value: 'scopesentry', label: 'ScopeSentry (v1.9.3)' }
    ];
}

function buildAuthOptions(t) {
    return [
        { value: 'password', label: t('asmScan.resources.authPasswordOption', null, '账号密码登录 (password)') },
        { value: 'api_key', label: 'API Key / Token (api_key)' }
    ];
}

function buildContinuationBehaviorOptions(t) {
    return [
        { value: 'auto', label: t('asmScan.resources.behaviorAutoOption', null, '自动恢复来源对话分析 (auto)') },
        { value: 'notify_only', label: t('asmScan.resources.behaviorNotifyOption', null, '仅记录就绪状态，不自动唤醒 (notify_only)') },
        { value: 'none', label: t('asmScan.resources.behaviorNoneOption', null, '关闭 Agent 联动 (none)') }
    ];
}

function buildDeliveryModeOptions(t) {
    return [
        { value: 'after_turn', label: t('asmScan.resources.deliveryAfterTurnOption', null, '当前回合结束后排队续跑 (after_turn)') },
        { value: 'next_checkpoint', label: t('asmScan.resources.deliveryCheckpointOption', null, '活跃回合下一个安全点立即注入 (next_checkpoint)') }
    ];
}

const EMPTY_FORM = {
    name: '',
    provider: 'arl',
    base_url: '',
    auth_type: 'password',
    username: '',
    credential: '',
    verify_tls: false,
    enabled: true,
    behavior: 'auto',
    delivery_mode: 'after_turn',
    running_prompt: '',
    idle_prompt: ''
};

export default function ResourcesTab({ resourcesRes, canManage, openCreateSignal = 0, onSelectResourceForTask }) {
    const t = useT();
    const [editorOpen, setEditorOpen] = useState(false);
    const [editingItem, setEditingItem] = useState(null);
    const [form, setForm] = useState(EMPTY_FORM);
    const [saving, setSaving] = useState(false);
    const [testingId, setTestingId] = useState('');

    const [templateResource, setTemplateResource] = useState(null);
    const [presets, setPresets] = useState([]);
    const [upstreamItems, setUpstreamItems] = useState([]);
    const [templateLoading, setTemplateLoading] = useState(false);
    const [calibratingPreset, setCalibratingPreset] = useState('');
    const [inspectTarget, setInspectTarget] = useState(null);

    const resources = Array.isArray(resourcesRes.data?.resources) ? resourcesRes.data.resources : [];

    const openCreate = () => {
        setEditingItem(null);
        setForm({ ...EMPTY_FORM });
        setEditorOpen(true);
    };

    useEffect(() => {
        if (!openCreateSignal || !canManage) return;
        openCreate();
    }, [openCreateSignal, canManage]);

    const openEdit = item => {
        const cont = item.agent_continuation || {};
        setEditingItem(item);
        setForm({
            name: item.name || '',
            provider: item.provider || 'arl',
            base_url: item.base_url || '',
            auth_type: item.auth_type || 'password',
            username: item.username || '',
            credential: '',
            verify_tls: Boolean(item.verify_tls),
            enabled: item.enabled !== false,
            behavior: cont.behavior || 'auto',
            delivery_mode: cont.delivery_mode || 'after_turn',
            running_prompt: cont.running_prompt || '',
            idle_prompt: cont.idle_prompt || ''
        });
        setEditorOpen(true);
    };

    const saveResource = async () => {
        if (!form.name.trim() || !form.base_url.trim()) {
            toastError(t('asmScan.resources.nameUrlRequired', null, '请填写资源名称与服务地址'));
            return;
        }
        setSaving(true);
        try {
            const payload = {
                name: form.name.trim(),
                provider: form.provider,
                base_url: form.base_url.trim(),
                auth_type: form.auth_type,
                username: form.username.trim(),
                verify_tls: Boolean(form.verify_tls),
                enabled: Boolean(form.enabled),
                agent_continuation: {
                    behavior: form.behavior,
                    delivery_mode: form.delivery_mode,
                    running_prompt: form.running_prompt,
                    idle_prompt: form.idle_prompt
                }
            };
            if (form.credential.trim() || !editingItem) {
                payload.credential = form.credential;
            }
            if (editingItem) {
                await asmApi.updateResource(editingItem.id, payload);
                toastSuccess(t('asmScan.resources.updated', null, 'ASM 资源已更新'));
            } else {
                await asmApi.createResource(payload);
                toastSuccess(t('asmScan.resources.created', null, 'ASM 资源已创建'));
            }
            setEditorOpen(false);
            resourcesRes.reload({ silent: true });
        } catch (err) {
            toastError(err, t('asmScan.resources.saveFailed', null, '保存 ASM 资源失败'));
        } finally {
            setSaving(false);
        }
    };

    const testConnection = async item => {
        setTestingId(item.id);
        try {
            await asmApi.testResource(item.id);
            toastSuccess(t('asmScan.resources.testSuccess', { name: item.name }, '连接成功：{{name}}'));
            resourcesRes.reload({ silent: true });
        } catch (err) {
            toastError(err, t('asmScan.resources.testFailed', { name: item.name }, '连接测试失败：{{name}}'));
            resourcesRes.reload({ silent: true });
        } finally {
            setTestingId('');
        }
    };

    const removeResource = item => {
        confirmAction({
            title: t('asmScan.resources.deleteConfirmTitle', { name: item.name }, '确定删除 ASM 资源「{{name}}」？'),
            content: t('asmScan.resources.deleteConfirmContent', null, '删除后关联凭据立即销毁，本地已缓存历史任务结果仍保留备查。'),
            onOk: async () => {
                try {
                    await asmApi.deleteResource(item.id);
                    toastSuccess(t('asmScan.resources.deleted', null, 'ASM 资源已删除'));
                    resourcesRes.reload({ silent: true });
                } catch (err) {
                    toastError(err, t('projects.deleteFailed', null, '删除失败'));
                }
            }
        });
    };

    const loadTemplatesForResource = async item => {
        setTemplateResource(item);
        setInspectTarget(null);
        setTemplateLoading(true);
        try {
            const presetRes = await asmApi.listTaskOptions(item.id, { kind: 'template_presets' });
            const presetList = Array.isArray(presetRes?.options?.items)
                ? presetRes.options.items
                : (Array.isArray(presetRes?.items) ? presetRes.items : []);
            setPresets(presetList);

            const upstreamKind = item.provider === 'arl'
                ? 'policies'
                : (item.provider === 'scopesentry' ? 'templates' : 'engines');
            const upRes = await asmApi.listTaskOptions(item.id, { kind: upstreamKind, page: 1, page_size: 50 });
            const upList = Array.isArray(upRes?.items)
                ? upRes.items
                : (Array.isArray(upRes?.options?.items) ? upRes.options.items : []);
            setUpstreamItems(upList);
        } catch (err) {
            toastError(err, t('asmScan.resources.loadTemplatesFailed', null, '读取模板与预设失败'));
        } finally {
            setTemplateLoading(false);
        }
    };

    useEffect(() => {
        if (!templateResource) return;
        const fresh = resources.find(r => r.id === templateResource.id);
        if (fresh) setTemplateResource(fresh);
    }, [resources, templateResource]);

    const handleCalibratePreset = async preset => {
        if (!templateResource) return;
        setCalibratingPreset(preset.id);
        try {
            const created = await asmApi.createTemplate(templateResource.id, { preset_id: preset.id });
            toastSuccess(t('asmScan.resources.calibrated', { name: created.template_name || preset.name }, '已同步校准上游模板：{{name}}'));
            await loadTemplatesForResource(templateResource);
        } catch (err) {
            toastError(err, t('asmScan.resources.calibrateFailed', null, '创建或校准预设模板失败'));
        } finally {
            setCalibratingPreset('');
        }
    };

    const inspectUpstreamDetail = async row => {
        if (!templateResource) return;
        const id = row.id || row._id || row.policy_id || row.template_id;
        if (!id) {
            setInspectTarget({ title: row.name || t('asmScan.resources.upstreamConfig', null, '上游配置'), data: row });
            return;
        }
        const detailKind = templateResource.provider === 'arl'
            ? 'policy_detail'
            : (templateResource.provider === 'scopesentry' ? 'template_detail' : 'engines');
        try {
            const detail = await asmApi.listTaskOptions(templateResource.id, { kind: detailKind, option_id: String(id) });
            setInspectTarget({ title: t('asmScan.resources.liveDetail', { name: row.name || id }, '{{name}} 实时详情'), data: detail });
        } catch (err) {
            toastError(err, t('asmScan.resources.loadUpstreamDetailFailed', null, '读取上游配置详情失败'));
        }
    };

    const columns = [
        {
            title: t('asmScan.resources.colName', null, '资源名称 / 平台'),
            dataIndex: 'name',
            render: (_, item) => {
                const meta = providerMeta(item.provider);
                return (
                    <div className="asm-provider-badge">
                        {meta.logo && <img src={meta.logo} alt={meta.label} className="asm-provider-logo" />}
                        <div>
                            <div><Text strong>{item.name}</Text></div>
                            <Text type="tertiary" size="small">{meta.label} {meta.version && `· ${meta.version}`}</Text>
                        </div>
                    </div>
                );
            }
        },
        {
            title: t('asmScan.resources.colAddress', null, '服务地址 / 认证'),
            dataIndex: 'base_url',
            render: (_, item) => (
                <div>
                    <div className="asm-mono">{item.base_url}</div>
                    <Text type="tertiary" size="small">
                        {item.auth_type || 'password'}{item.username ? ` · ${item.username}` : ''} · {item.verify_tls ? t('asmScan.resources.verifyTls', null, '校验 TLS') : t('asmScan.resources.skipTlsVerify', null, '跳过 TLS 校验')}
                    </Text>
                </div>
            )
        },
        {
            title: t('asmScan.resources.colStatus', null, '连接状态'),
            dataIndex: 'status',
            width: 150,
            render: (_, item) => {
                const st = resourceStatusMeta(item.status, item.enabled);
                return (
                    <Space vertical align="start" spacing={2}>
                        <Tag color={st.color}>{st.label}</Tag>
                        {item.last_test_at && <Text type="tertiary" size="small">{formatDateTime(item.last_test_at)}</Text>}
                    </Space>
                );
            }
        },
        {
            title: t('asmScan.resources.colAgentPolicy', null, 'Agent 联动策略'),
            dataIndex: 'agent_continuation',
            width: 190,
            render: cont => {
                const behavior = cont?.behavior || 'auto';
                const mode = cont?.delivery_mode || 'after_turn';
                return (
                    <Space wrap spacing={4}>
                        <Tag color={behavior === 'auto' ? 'blue' : 'grey'}>{behavior}</Tag>
                        {behavior === 'auto' && <Tag color="cyan">{mode}</Tag>}
                    </Space>
                );
            }
        },
        {
            title: t('common.actions', null, '操作'),
            key: 'actions',
            width: 310,
            render: (_, item) => (
                <Space wrap spacing={6}>
                    {canManage && (
                        <Button
                            size="small"
                            icon={<IconSync />}
                            loading={testingId === item.id}
                            onClick={() => testConnection(item)}
                        >
                            {t('settingsBasic.testConnection', null, '测试连接')}
                        </Button>
                    )}
                    <Button
                        size="small"
                        icon={<IconLayers />}
                        onClick={() => loadTemplatesForResource(item)}
                    >
                        {t('asmScan.resources.templatesBtn', null, '模板与策略')}
                    </Button>
                    {canManage && item.enabled && (
                        <Button
                            size="small"
                            type="primary"
                            theme="light"
                            icon={<IconBolt />}
                            onClick={() => onSelectResourceForTask?.(item)}
                        >
                            {t('asmScan.resources.dispatchScan', null, '下发扫描')}
                        </Button>
                    )}
                    {canManage && (
                        <Button size="small" theme="borderless" icon={<IconEdit />} onClick={() => openEdit(item)} aria-label={t('common.edit', null, '编辑')} />
                    )}
                    {canManage && (
                        <Button size="small" theme="borderless" type="danger" icon={<IconDelete />} onClick={() => removeResource(item)} aria-label={t('common.delete', null, '删除')} />
                    )}
                </Space>
            )
        }
    ];

    return (
        <>
            <ErrorBanner error={resourcesRes.error} onRetry={resourcesRes.reload} />
            <SectionCard
                title={t('asmScan.resources.configuredTitle', null, '已配置 ASM 平台资源')}
                extra={canManage && (
                    <Button theme="solid" type="primary" icon={<IconPlus />} onClick={openCreate}>
                        {t('asmScan.resources.addTitle', null, '新增 ASM 资源')}
                    </Button>
                )}
            >
                <DataTable
                    columns={columns}
                    dataSource={resources}
                    loading={resourcesRes.loading}
                    emptyText={t('asmScan.resources.emptyText', null, '尚未配置外部 ASM 平台资源，点击右上角「新增 ASM 资源」接入 ARL、星环或 ScopeSentry')}
                />
            </SectionCard>

            <Drawer
                title={editingItem ? t('asmScan.resources.editTitle', { name: editingItem.name }, '编辑 ASM 资源 · {{name}}') : t('asmScan.resources.addTitle', null, '新增 ASM 资源')}
                visible={editorOpen}
                onCancel={() => setEditorOpen(false)}
                width={620}
                confirmLoading={saving}
                onOk={saveResource}
                okText={editingItem ? t('projects.saveSettings', null, '保存更改') : t('asmScan.resources.createBtn', null, '创建资源')}
            >
                <div className="asm-form-stack">
                    <div className="asm-form-grid-2">
                        <div className="asm-form-field">
                            <Text strong>{t('asmScan.resources.nameLabel', null, '资源名称')}</Text>
                            <Input value={form.name} onChange={v => setForm(p => ({ ...p, name: v }))} placeholder={t('asmScan.resources.namePlaceholder', null, '例如：内网灯塔 ARL')} />
                        </div>
                        <div className="asm-form-field">
                            <Text strong>{t('asmScan.resources.providerLabel', null, '平台类型')}</Text>
                            <Select
                                optionList={buildProviderOptions(t)}
                                value={form.provider}
                                onChange={v => setForm(p => ({ ...p, provider: v }))}
                                style={{ width: '100%' }}
                            />
                        </div>
                    </div>

                    <div className="asm-form-field">
                        <Text strong>{t('asmScan.resources.baseUrlLabel', null, '服务地址 (Base URL)')}</Text>
                        <Input value={form.base_url} onChange={v => setForm(p => ({ ...p, base_url: v }))} placeholder="https://arl.example.internal:5003" />
                    </div>

                    <div className="asm-form-grid-2">
                        <div className="asm-form-field">
                            <Text strong>{t('asmScan.resources.authLabel', null, '认证方式')}</Text>
                            <Select
                                optionList={buildAuthOptions(t)}
                                value={form.auth_type}
                                onChange={v => setForm(p => ({ ...p, auth_type: v }))}
                                style={{ width: '100%' }}
                            />
                        </div>
                        <div className="asm-form-field">
                            <Text strong>{t('asmScan.resources.usernameLabel', null, '登录账号（Password 模式填写）')}</Text>
                            <Input value={form.username} onChange={v => setForm(p => ({ ...p, username: v }))} placeholder="admin" />
                        </div>
                    </div>

                    <div className="asm-form-field">
                        <Text strong>{editingItem ? t('asmScan.resources.credentialEditLabel', null, '密码 / API Token（留空保持原加密凭据不变）') : t('asmScan.resources.credentialLabel', null, '密码 / API Token')}</Text>
                        <Input
                            mode="password"
                            value={form.credential}
                            onChange={v => setForm(p => ({ ...p, credential: v }))}
                            placeholder={editingItem?.has_credential ? t('asmScan.resources.credentialPlaceholderExisting', null, '已配置加密凭据，如需更换请输入新值') : t('asmScan.resources.credentialPlaceholder', null, '输入登录密码或 Token')}
                        />
                    </div>

                    <div className="asm-form-grid-2">
                        <div className="asm-switch-item">
                            <Text strong>{t('asmScan.resources.enabledLabel', null, '启用该资源（对 Agent 与任务中心可见）')}</Text>
                            <Switch checked={form.enabled} onChange={v => setForm(p => ({ ...p, enabled: v }))} />
                        </div>
                        <div className="asm-switch-item">
                            <Text strong>{t('asmScan.resources.verifyTlsLabel', null, '严格校验上游 HTTPS 证书')}</Text>
                            <Switch checked={form.verify_tls} onChange={v => setForm(p => ({ ...p, verify_tls: v }))} />
                        </div>
                    </div>

                    <div className="asm-subcard">
                        <Text strong>{t('asmScan.resources.continuationTitle', null, 'Agent 扫描完成自动联动设置')}</Text>
                        <Text type="tertiary" size="small">
                            {t('asmScan.resources.continuationDesc', null, '当 Agent 通过 MCP 创建或恢复任务后，后台等待远端扫描和结果/截图本地化全部完成，再按以下策略恢复原对话。')}
                        </Text>
                        <div className="asm-form-grid-2">
                            <div className="asm-form-field">
                                <Text size="small" strong>{t('asmScan.resources.behaviorLabel', null, '完成动作')}</Text>
                                <Select
                                    optionList={buildContinuationBehaviorOptions(t)}
                                    value={form.behavior}
                                    onChange={v => setForm(p => ({ ...p, behavior: v }))}
                                    style={{ width: '100%' }}
                                />
                            </div>
                            <div className="asm-form-field">
                                <Text size="small" strong>{t('asmScan.resources.deliveryLabel', null, '投递时机（Agent Runtime）')}</Text>
                                <Select
                                    optionList={buildDeliveryModeOptions(t)}
                                    value={form.delivery_mode}
                                    onChange={v => setForm(p => ({ ...p, delivery_mode: v }))}
                                    style={{ width: '100%' }}
                                />
                            </div>
                        </div>
                        {form.behavior === 'auto' && (
                            <>
                                <div className="asm-form-field">
                                    <Text size="small" strong>{t('asmScan.resources.idlePromptLabel', null, '对话空闲时的唤醒提示词（留空采用系统默认模板）')}</Text>
                                    <TextArea rows={3} value={form.idle_prompt} onChange={v => setForm(p => ({ ...p, idle_prompt: v }))} placeholder={t('asmScan.resources.promptPlaceholders', null, '支持占位符：{{provider}} {{task_id}} {{task_name}} {{targets}} {{sync_status}}')} />
                                </div>
                                <div className="asm-form-field">
                                    <Text size="small" strong>{t('asmScan.resources.runningPromptLabel', null, '对话仍在运行时的提示词（留空采用系统默认模板）')}</Text>
                                    <TextArea rows={3} value={form.running_prompt} onChange={v => setForm(p => ({ ...p, running_prompt: v }))} placeholder={t('asmScan.resources.promptPlaceholders', null, '支持占位符：{{provider}} {{task_id}} {{task_name}} {{targets}} {{sync_status}}')} />
                                </div>
                            </>
                        )}
                    </div>
                </div>
            </Drawer>

            <Drawer
                title={templateResource ? t('asmScan.resources.templatesDrawerTitle', { name: templateResource.name }, '扫描模板与策略库 · {{name}}') : t('asmScan.resources.templatesDrawerTitlePlain', null, '模板与策略库')}
                visible={Boolean(templateResource)}
                onCancel={() => setTemplateResource(null)}
                width={760}
            >
                {templateLoading ? (
                    <div style={{ padding: 32, textAlign: 'center' }}><Spin size="large" /></div>
                ) : (
                    <div className="asm-form-stack">
                        {providerMeta(templateResource?.provider).supportsPresets ? (
                            <SectionCard
                                title={t('asmScan.resources.presetsTitle', null, 'CyberStrikeAI 内置四级预设模板')}
                                description={t('asmScan.resources.presetsDesc', null, '与 MCP 工具 asm_create_template 共用同一份受控预设；重复点击会自动校准同名上游策略/模板。')}
                            >
                                <div className="asm-preset-grid">
                                    {presets.map(preset => {
                                        const meta = presetMeta(preset.id, preset.level);
                                        return (
                                            <div key={preset.id} className="asm-preset-card">
                                                <div>
                                                    <Space wrap style={{ marginBottom: 6 }}>
                                                        <Text strong>{preset.name || preset.id}</Text>
                                                        <Tag color={meta.color}>{meta.badge}</Tag>
                                                    </Space>
                                                    <Paragraph type="tertiary" size="small" style={{ marginBottom: 0 }}>
                                                        {preset.summary || preset.description || ''}
                                                    </Paragraph>
                                                </div>
                                                <Space wrap>
                                                    {canManage && (
                                                        <Button
                                                            size="small"
                                                            theme="solid"
                                                            type="primary"
                                                            loading={calibratingPreset === preset.id}
                                                            onClick={() => handleCalibratePreset(preset)}
                                                        >
                                                            {t('asmScan.resources.calibrateBtn', null, '一键创建/校准到上游')}
                                                        </Button>
                                                    )}
                                                    <Button
                                                        size="small"
                                                        onClick={() => setInspectTarget({ title: t('asmScan.resources.presetConfigTitle', { name: preset.name || preset.id }, '{{name}} 精确平台配置'), data: preset })}
                                                    >
                                                        {t('asmScan.resources.viewConfig', null, '查看配置')}
                                                    </Button>
                                                </Space>
                                            </div>
                                        );
                                    })}
                                </div>
                            </SectionCard>
                        ) : (
                            <Banner type="info" bordered closeIcon={null} description={t('asmScan.resources.xingrinNoTemplate', null, 'XingRin 平台使用受控 YAML 与上游扫描引擎配置，不开放模板克隆保存接口。')} />
                        )}

                        <SectionCard
                            title={t('asmScan.resources.upstreamListTitle', null, '上游现有策略 / 模板 / 引擎列表')}
                            extra={<Button size="small" icon={<IconSync />} onClick={() => loadTemplatesForResource(templateResource)}>{t('asmScan.resources.refreshUpstream', null, '刷新上游列表')}</Button>}
                        >
                            <DataTable
                                size="small"
                                dataSource={upstreamItems}
                                rowKey={row => String(row.id || row._id || row.name)}
                                pagination={{ pageSize: 8 }}
                                columns={[
                                    { title: t('webshell.colName', null, '名称'), dataIndex: 'name', render: (v, r) => <Text strong>{v || r.title || r.id}</Text> },
                                    { title: t('asmScan.resources.upstreamId', null, '上游 ID'), dataIndex: 'id', render: (v, r) => <span className="asm-mono">{v || r._id || '—'}</span> },
                                    {
                                        title: t('common.actions', null, '操作'),
                                        width: 120,
                                        render: (_, r) => (
                                            <Button size="small" onClick={() => inspectUpstreamDetail(r)}>{t('asmScan.resources.readDetail', null, '读取详情')}</Button>
                                        )
                                    }
                                ]}
                            />
                        </SectionCard>

                        {inspectTarget && (
                            <KeyValueList items={[{ label: t('asmScan.resources.currentView', null, '当前查看'), value: inspectTarget.title }]} columns={1} />
                        )}
                        {inspectTarget && <JsonViewer title={inspectTarget.title} value={inspectTarget.data} />}
                    </div>
                )}
            </Drawer>
        </>
    );
}
