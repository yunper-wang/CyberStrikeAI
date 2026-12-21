/**
 * 基础配置：整份可编辑配置的 YAML 编辑区。
 *
 * 读取 GET /config（密钥已脱敏为 ********），保存走两步：
 *   PUT  /config       写入 config.yaml（后端按出现的字段增量更新）
 *   POST /config/apply 重新加载并重启相关服务
 * 选择 YAML 而不是逐项表单：GET /config 暴露 18 个段落，逐项表单必然漏字段。
 */
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useNavigate } from 'react-router-dom';
import { Banner, Button, Collapse, Space, Tag, TextArea, Typography } from '@douyinfe/semi-ui';
import { IconRefresh, IconTick } from '@douyinfe/semi-icons';
import { api, errorMessage } from '../../../lib/http';
import { useAuth } from '../../../lib/auth';
import { useT } from '../../../lib/i18n';
import { modelChannelName, resolveEffectiveVision } from '../../../lib/model-channel';
import { useResource } from '../../../components/hooks';
import {
    CopyButton, ErrorBanner, JsonViewer, KeyValueList, SectionCard, confirmAction, toastError, toastSuccess, toastWarning
} from '../../../components/ui';
import { formatNumber } from '../../../lib/format';
import { dumpYaml, parseYaml, YamlError } from '../lib/yaml';
import { Hint, LoadingBlock, PermissionBanner } from './common';

const { Paragraph } = Typography;

/** UpdateConfigRequest 接受的顶层段落（rust/crates/csai-server/src/config.rs）。 */
const WRITABLE_SECTIONS = [
    'proxy', 'agent_runtime', 'ai', 'openai', 'vision', 'fofa', 'zoomeye', 'quake', 'shodan',
    'mcp', 'tools', 'agent', 'hitl', 'knowledge', 'robots', 'multi_agent', 'c2', 'storage'
];

const editorHeader = t => [
    t('settings.editor.header'),
    '',
    t('settings.editor.panels'),
    t('settings.editor.masked'),
    t('settings.editor.save'),
    t('settings.editor.changes'),
    t('settings.editor.storage'),
    '· server / auth / log / audit / monitor / database / security / external_mcp / update',
    t('settings.editor.excluded')
].join('\n');

function normalizeTools(tools) {
    if (!Array.isArray(tools)) return undefined;
    return tools.map(tool => ({
        name: tool.name,
        enabled: Boolean(tool.enabled),
        is_external: Boolean(tool.is_external),
        external_mcp: tool.external_mcp || undefined
    }));
}

export default function BasicSection({ active = true }) {
    const t = useT();
    const navigate = useNavigate();
    const { hasPermission } = useAuth();
    const canRead = hasPermission('config:read');
    const canWrite = hasPermission('config:write');
    const loader = useCallback(({ signal } = {}) => api.get('/config', null, { signal }), []);
    const config = useResource(loader, [canRead], { skip: !canRead });
    const prevActive = useRef(active);

    const [text, setText] = useState('');
    const [baseline, setBaseline] = useState('');
    const [parseError, setParseError] = useState(null);
    const [saveError, setSaveError] = useState(null);
    const [notice, setNotice] = useState('');
    const [phase, setPhase] = useState('idle');

    const loaded = useRef(null);
    const dirty = baseline !== '' && text !== baseline;
    useEffect(() => {
        if (!config.data) return;
        // A locale change may refresh generated comments, never an edited YAML draft.
        if (loaded.current === config.data && dirty) return;
        loaded.current = config.data;
        const {
            context_window_defaults: _defaults,
            image_input_defaults: _imageDefaults,
            ...configuration
        } = config.data;
        const next = dumpYaml(configuration, { header: editorHeader(t) });
        setText(next);
        setBaseline(next);
        setParseError(null);
    }, [config.data, t, dirty]);
    const busy = phase !== 'idle';

    useEffect(() => {
        if (active && !prevActive.current && canRead && !dirty && !busy) {
            config.reload({ silent: true });
        }
        prevActive.current = active;
    }, [active, busy, canRead, config.reload, dirty]);

    const summary = useMemo(() => {
        const data = config.data;
        if (!data) return [];
        const channels = data.ai?.channels || {};
        const channelNames = Object.entries(channels).map(([id, channel]) => modelChannelName(id, channel));
        const defaultId = data.ai?.default_channel;
        const tools = Array.isArray(data.tools) ? data.tools : [];
        const enabledTools = tools.filter(tool => tool.enabled).length;
        const visionState = resolveEffectiveVision(data);
        const visionOn = visionState.ready;
        const knowledgeOn = Boolean(data.knowledge?.enabled);
        return [
            { label: t('settings.defaultChannel', null, '默认 AI 通道'), value: defaultId ? modelChannelName(defaultId, channels[defaultId]) : '—' },
            {
                label: t('settingsBasic.aiChannelSavedList', null, '已保存通道'),
                value: `${formatNumber(channelNames.length)}${channelNames.length ? `（${channelNames.slice(0, 4).join('、')}）` : ''}`
            },
            {
                label: t('settings.toolsEnabled', null, '已启用工具'),
                value: `${formatNumber(enabledTools)} / ${formatNumber(tools.length)}`
            },
            {
                label: t('settings.visionLabel', null, '视觉模型'),
                value: (
                    <span className="settings-overview-inline">
                        <span>{data.vision?.enabled ? (visionState.model || t('settings.editor.on')) : t('settings.editor.off')}</span>
                        <Button
                            size="small"
                            theme="borderless"
                            type="primary"
                            className="settings-overview-link"
                            onClick={() => navigate('/settings?section=models&focus=vision')}
                        >
                            {visionOn ? t('settings.editor.configure') : t('settings.editor.enable')}
                        </Button>
                    </span>
                )
            },
            {
                label: t('settings.knowledge.title', null, '知识库设置'),
                value: (
                    <span className="settings-overview-inline">
                        <span>{knowledgeOn ? t('settings.editor.on') : t('settings.editor.off')}</span>
                        <Button
                            size="small"
                            theme="borderless"
                            type="primary"
                            className="settings-overview-link"
                            onClick={() => navigate('/settings?section=knowledge')}
                        >
                            {knowledgeOn ? t('settings.editor.configure') : t('settings.editor.enable')}
                        </Button>
                    </span>
                )
            },
            { label: 'C2', value: data.c2?.enabled ? t('settings.editor.on') : t('settings.editor.off') },
            {
                label: t('settings.editor.sources'),
                value: (
                    <span className="settings-overview-inline">
                        <span>{t('settings.editor.sourceNames')}</span>
                        <Button
                            size="small"
                            theme="borderless"
                            type="primary"
                            className="settings-overview-link"
                            onClick={() => navigate('/assets?tab=asm&section=resources')}
                        >
                            {t('settings.editor.go')}
                        </Button>
                    </span>
                )
            }
        ];
    }, [config.data, navigate, t]);

    const doReload = useCallback(async () => {
        setSaveError(null);
        setNotice('');
        await config.reload();
    }, [config.reload]);

    const reload = useCallback(() => {
        if (dirty) {
            confirmAction({
                title: t('settings.editor.reload'),
                content: t('settings.editor.confirmReload'),
                okText: t('common.ok'),
                onOk: doReload
            });
            return;
        }
        doReload();
    }, [doReload, dirty, t]);

    const formatEditor = () => {
        try {
            const value = parseYaml(text);
            if (!value || typeof value !== 'object' || Array.isArray(value)) {
                setParseError(new YamlError('settings.editor.mapping'));
                return;
            }
            setText(dumpYaml(value, { header: editorHeader(t) }));
            setParseError(null);
        } catch (error) {
            setParseError(error);
        }
    };

    const save = async () => {
        let parsed;
        try {
            parsed = parseYaml(text);
        } catch (error) {
            setParseError(error);
            return;
        }
        if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
            setParseError(new YamlError('settings.editor.mapping'));
            return;
        }
        setParseError(null);
        setSaveError(null);
        setNotice('');

        const ignored = Object.keys(parsed).filter(key => !WRITABLE_SECTIONS.includes(key));
        const payload = {};
        for (const key of WRITABLE_SECTIONS) {
            if (parsed[key] !== undefined && JSON.stringify(parsed[key]) !== JSON.stringify(config.data?.[key])) {
                payload[key] = parsed[key];
            }
        }
        if (payload.tools) payload.tools = normalizeTools(payload.tools);
        if (!Object.keys(payload).length) {
            setNotice(t('settings.editor.noChanges'));
            if (ignored.length) toastWarning(t('settings.apply.ignoredSections', { list: ignored.join(', ') }));
            return;
        }

        setPhase('saving');
        try {
            await api.put('/config', payload);
        } catch (error) {
            setPhase('idle');
            setSaveError(error);
            toastError(error, t('settings.apply.applyFailed', null, '保存配置失败'));
            return;
        }

        let applyError = null;
        setPhase('applying');
        try {
            await api.post('/config/apply');
        } catch (error) {
            applyError = error;
        }
        setPhase('idle');

        if (applyError) {
            setSaveError(applyError);
            setNotice(t('settings.apply.appliedWithError', null, '配置已写入 config.yaml，但应用失败；部分改动需要重启后才能生效。'));
            toastWarning(t('settings.apply.appliedWithError', null, '配置已写入，但应用失败'));
        } else {
            toastSuccess(t('settings.apply.applySuccess', null, '配置已成功应用'));
        }
        if (ignored.length) {
            toastWarning(t('settings.apply.ignoredSections', { list: ignored.join(', ') }, `已忽略后端不接收的字段：${ignored.join(', ')}`));
        }
        await config.reload();
    };

    if (!canRead) {
        return <PermissionBanner permission="config:read" label={t('settings.nav.basic', null, '读取基础配置')} />;
    }
    if (config.loading && !config.data) return <LoadingBlock rows={8} />;

    return (
        <>
            <ErrorBanner error={config.error} onRetry={reload} />
            {config.data && (
                <>
                    <SectionCard title={t('settings.overviewTitle', null, '当前配置概览')}>
                        <KeyValueList items={summary} columns={3} />
                    </SectionCard>

                    <SectionCard
                        title={t('settings.rawTitle', null, '原始 YAML 配置')}
                        description={t('settingsDisplay.rawYamlHelp', null, '查看或批量修改服务端高级配置。保存会写入支持的改动并尝试应用。')}
                        extra={(
                            <Space>
                                <Tag color={dirty ? 'amber' : 'green'} size="small">
                                    {dirty ? t('settings.unsaved', null, '有未保存修改') : t('settings.savedState', null, '已与服务端同步')}
                                </Tag>
                                <CopyButton text={text} label={t('common.copy', null, '复制')} />
                            </Space>
                        )}
                    >
                        {notice && (
                            <Banner type="warning" bordered closeIcon={null} className="settings-yaml-notice" description={notice} />
                        )}
                        {parseError && <ErrorBanner error={parseError instanceof YamlError
                            ? parseError.localized(t)
                            : errorMessage(parseError, t('settings.editor.invalid'))} />}
                        <ErrorBanner error={saveError} onRetry={reload} />
                        <div className="settings-yaml-toolbar">
                            <Space>
                                <Button
                                    theme="solid"
                                    type="primary"
                                    icon={<IconTick />}
                                    loading={busy}
                                    disabled={!canWrite || !dirty}
                                    onClick={save}
                                >
                                    {phase === 'applying'
                                        ? t('settings.applying', null, '正在应用…')
                                        : t('settings.saveAndApply', null, '保存并应用')}
                                </Button>
                                <Button onClick={formatEditor} disabled={busy}>
                                    {t('settings.formatAndValidate', null, '格式化并校验')}
                                </Button>
                                <Button
                                    onClick={() => { setText(baseline); setParseError(null); setNotice(''); }}
                                    disabled={!dirty || busy}
                                >
                                    {t('toolGuard.reset', null, '撤销修改')}
                                </Button>
                                <Button icon={<IconRefresh />} onClick={reload} loading={config.loading} disabled={busy}>
                                    {t('common.refresh', null, '刷新')}
                                </Button>
                            </Space>
                            <Hint>{t('settings.lineCount', { count: text.split('\n').length }, `${text.split('\n').length} 行`)}</Hint>
                        </div>
                        {!canWrite && (
                            <Paragraph type="tertiary" size="small" className="settings-hint">
                                {t('settings.readOnlyHint', null, '当前账号没有 config:write 权限，只能查看配置，无法保存。')}
                            </Paragraph>
                        )}
                        <TextArea
                            className="settings-yaml-input"
                            value={text}
                            onChange={value => { setText(value); setNotice(''); }}
                            readOnly={!canWrite || busy}
                            spellCheck={false}
                            autosize={false}
                            rows={24}
                        />
                    </SectionCard>

                    <SectionCard title={t('settings.jsonTitle', null, '只读参考')}>
                        <Collapse>
                            <Collapse.Panel
                                header={t('settings.jsonPanel', null, 'GET /config 原始响应（JSON，便于核对字段名）')}
                                itemKey="json"
                            >
                                <JsonViewer value={config.data} collapsed title="GET /config" />
                            </Collapse.Panel>
                        </Collapse>
                    </SectionCard>
                </>
            )}
        </>
    );
}
