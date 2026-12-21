/**
 * 编辑所选模型通道，并使用表单中的值测试连接或探测模型能力。
 */
import { useEffect, useId, useState } from 'react';
import { Banner, Button, Collapse, Input, Select, Space, Tag, Typography } from '@douyinfe/semi-ui';
import { api } from '../../../lib/http';
import { useT } from '../../../lib/i18n';
import { modelChannelName, modelChannelOptions, normalizeModelChannelId, selectedModelChannelName } from '../../../lib/model-channel';
import { ErrorBanner, KeyValueList, SectionCard, confirmAction, toastSuccess } from '../../../components/ui';
import { Hint } from './common';

const { Text } = Typography;

const MAIN_CHANNEL = '__main__';
const NEW_CHANNEL = Symbol('new channel draft');
const NO_CHANNELS = {};
const DEFAULT_FORM_CONTEXT_WINDOW = 1048576;
const PROVIDERS = [
    { value: 'openai_compatible', key: 'settingsProbe.compatible', fallback: '兼容 OpenAI 的接口' },
    { value: 'claude', key: 'settingsBasic.providerClaude', fallback: 'Claude（Anthropic Messages）' }
];
const AUDIT_BACKENDS = [
    { value: 'openai', key: 'settingsProbe.auditBackendChat', fallback: '对话模型' },
    { value: 'typesafe', key: 'settingsProbe.auditBackendTypeSafe', fallback: 'TypeSafe / Jev' }
];
const CONTEXT_PROFILES = ['', 'auto', 'local_auto', 'local', 'economy', 'custom'];
const TOKEN_LIMITS = [
    ['context_window', 'settingsBasic.contextWindow', '模型上下文窗口（Token）'],
    ['max_total_tokens', 'settingsBasic.maxTotalTokens', '最大上下文令牌数'],
    ['max_completion_tokens', 'settingsBasic.maxCompletionTokens', '最大输出令牌数']
];
const EMPTY_PROBE = { key: '', payload: null, error: null };
const CONTEXT_WARNING_KEYS = {
    context_window_unknown: 'contextWarnUnknown',
    context_runtime_unknown: 'contextWarnRuntimeUnknown',
    local_context_window_unknown: 'contextWarnWindowUnknown',
    local_context_window_small: 'contextWarnWindowSmall',
    max_total_tokens_clamped: 'contextWarnBudgetClamped',
    max_completion_tokens_clamped: 'contextWarnCompletionClamped',
    configured_budget_exceeds_context_window: 'contextWarnBudgetExceedsWindow',
    ollama_v1_ignores_num_ctx: 'contextWarnOllamaV1',
    ollama_runtime_context_unknown: 'contextWarnOllamaRuntime',
    llamacpp_parallel_slots: 'contextWarnLlamaCppSlots'
};
const BACKEND_NAMES = { ollama: 'Ollama', llamacpp: 'llama.cpp', lmstudio: 'LM Studio', omlx: 'oMLX', vllm: 'vLLM' };

function profileLabel(t, value) {
    return t('settingsProbe.profiles.' + (value || 'default'), null, value || '使用默认设置');
}

function numberValue(raw) {
    const value = Number(raw);
    return Number.isSafeInteger(value) && value >= 0 ? value : 0;
}

function normalizeAuditProvider(raw) {
    const value = (raw || '').trim();
    const lower = value.toLowerCase();
    if (!lower) return '';
    if (lower === 'openai' || lower === 'openai_compatible') return 'openai_compatible';
    if (lower === 'claude' || lower === 'anthropic') return 'claude';
    return value;
}

function channelValues(channel) {
    let provider = channel.provider || 'openai_compatible';
    if (provider === 'openai') provider = 'openai_compatible';
    if (provider === 'anthropic') provider = 'claude';
    return {
        name: channel.name || '',
        provider,
        base_url: channel.base_url || '',
        api_key: channel.api_key || '',
        model: channel.model || '',
        image_input: channel.image_input || '',
        context_profile: channel.context_profile || '',
        context_window: channel.context_window > 0 ? String(channel.context_window) : '',
        max_total_tokens: channel.max_total_tokens || 0,
        max_completion_tokens: channel.max_completion_tokens || 0,
        headers: channel.headers || undefined
    };
}

function summarizeTest(t, payload) {
    return [
        { label: t('settingsProbe.result', null, '测试结果'), value: <Tag color="green">{t('settingsBasic.testSuccess', null, '连接成功')}</Tag> },
        { label: t('settingsBasic.model', null, '模型'), value: payload.model || '—' },
        {
            label: t('settingsProbe.latency', null, '响应耗时'),
            value: payload.latency_ms != null
                ? t('settingsProbe.milliseconds', { value: payload.latency_ms }, `${payload.latency_ms} 毫秒`)
                : '—'
        }
    ];
}

function summarizeContext(t, payload, fallbackWindow, fallbackSource, isContextOnly = false) {
    const source = payload.context_source;
    const sourceKey = source?.replace(/^omlx_models_(?=max_model_len|context_length|max_context_length|context_window)/, 'openai_models_');
    const backend = payload.context_backend;
    const fallbackLabel = fallbackSource === 'configured'
        ? t('settingsProbe.windowConfigured', null, '手动配置')
        : t('settingsProbe.windowDefault', null, '默认值');
    const summaryHead = isContextOnly
        ? [
            {
                label: t('settingsProbe.result', null, '测试结果'),
                value: payload.context_window
                    ? <Tag color="green">{t('settingsProbe.contextDetected', null, '已检出窗口')}</Tag>
                    : <Tag color="amber">{t('settingsProbe.contextUndetected', null, '未检出窗口')}</Tag>
            },
            { label: t('settingsBasic.model', null, '模型'), value: payload.model || '—' }
        ]
        : summarizeTest(t, payload);
    return [
        ...summaryHead,
        { label: t('settingsProbe.window', null, '上下文窗口'), value: payload.context_window || fallbackWindow || '—' },
        {
            label: t('settingsProbe.backend', null, '模型接口类型'),
            value: backend === 'openai_compatible'
                ? t('settingsProbe.compatible', null, '兼容 OpenAI 的接口')
                : BACKEND_NAMES[backend] || backend || '—'
        },
        {
            label: t('settingsProbe.source', null, '窗口信息来源'),
            value: fallbackWindow ? fallbackLabel : (source ? t('settingsProbe.sources.' + sourceKey, null, source) : '—')
        },
        { label: t('settingsProbe.profile', null, '上下文配置'), value: profileLabel(t, payload.context_profile) },
        { label: t('settingsProbe.effectiveBudget', null, '实际可用上下文令牌数'), value: payload.effective_max_total_tokens ?? '—' }
    ];
}

function ProbeOutput({ state, defaultWindow, defaultWindowSource, model, onModelChange, disabled }) {
    const t = useT();
    const pickerLabelId = useId();
    const { key, payload, error } = state;
    if (error) return <ErrorBanner error={error} />;
    if (!payload) return null;

    if (key === 'list') {
        if (!payload.success) {
            return (
                <Banner
                    type={payload.supported === false ? 'info' : 'danger'}
                    bordered
                    closeIcon={null}
                    description={payload.error || t('settingsBasic.modelsListFailed', null, '获取模型列表失败')}
                />
            );
        }
        const models = Array.isArray(payload.models) ? payload.models : [];
        const selectLabel = t('settingsBasic.modelsListSelectPlaceholder', null, '请选择模型');
        return (
            <div className="settings-probe-result">
                <Space wrap spacing={8}>
                    <Text>{t('settingsBasic.modelsListSuccess', { count: payload.count ?? models.length }, `已获取 ${payload.count ?? models.length} 个模型`)}</Text>
                    <span id={pickerLabelId} hidden>{selectLabel}</span>
                    {models.length > 0 && (
                        <Select
                            filter
                            aria-labelledby={pickerLabelId}
                            placeholder={selectLabel}
                            value={models.includes(model) ? model : undefined}
                            optionList={models.map(id => ({ value: id, label: id }))}
                            onChange={onModelChange}
                            disabled={disabled}
                            className="settings-model-picker"
                        />
                    )}
                </Space>
            </div>
        );
    }

    if (key === 'audit') {
        return (
            <div className="settings-probe-result">
                {payload.success ? (
                    <KeyValueList columns={3} items={summarizeTest(t, payload)} />
                ) : (
                    <Banner type="danger" bordered closeIcon={null} description={payload.error || t('settingsBasic.testFailed', null, '连接失败')} />
                )}
            </div>
        );
    }

    if (!payload.success) {
        return <Banner type="danger" bordered closeIcon={null} description={payload.error || t('settingsBasic.testFailed', null, '连接失败')} />;
    }
    const isContextOnly = key === 'context';
    const fallbackWindow = !isContextOnly && !payload.context_window && !payload.context_runtime_unknown ? defaultWindow : 0;
    const warnings = (Array.isArray(payload.context_warnings) ? payload.context_warnings : [])
        .filter(code => isContextOnly || !fallbackWindow || code !== 'context_window_unknown');
    return (
        <div className="settings-probe-result">
            <KeyValueList columns={3} items={summarizeContext(t, payload, fallbackWindow, defaultWindowSource, isContextOnly)} />
            {warnings.length > 0 && (
                <Banner
                    type="warning"
                    bordered
                    closeIcon={null}
                    description={(
                        <div>
                            <Text strong>{t('settingsProbe.warnings', null, '上下文提示')}</Text>
                            <ul>
                                {[...new Set(warnings)].map(code => (
                                    <li key={code}>
                                        {Object.hasOwn(CONTEXT_WARNING_KEYS, code)
                                            ? t('settingsBasic.' + CONTEXT_WARNING_KEYS[code], null, code)
                                            : t('settingsProbe.unknownWarning', { code }, `收到未识别的上下文提示（${code}）`)}
                                    </li>
                                ))}
                            </ul>
                        </div>
                    )}
                />
            )}
        </div>
    );
}

export default function ProbePanel({ config, canWrite, reloadConfig }) {
    const t = useT();
    const channelLabelId = useId();
    const imageModeLabelId = useId();
    const channels = config.ai?.channels || NO_CHANNELS;
    const channelIds = Object.keys(channels);
    const defaultId = config.ai?.default_channel;
    const [selectedId, setSelectedId] = useState('');
    const [newChannelId, setNewChannelId] = useState(null);
    const creating = newChannelId !== null;
    const channelId = [selectedId, defaultId].find(id => Object.hasOwn(channels, id)) || channelIds[0] || MAIN_CHANNEL;
    const legacy = channelId === MAIN_CHANNEL;
    const savedChannel = legacy ? config.openai : channels[channelId];
    const baseline = channelValues(creating ? {} : (savedChannel || {}));
    const draftKey = creating ? NEW_CHANNEL : legacy ? (defaultId || 'default') : channelId;
    const [drafts, setDrafts] = useState({});
    const draft = drafts[draftKey] || {};
    const form = { ...baseline, ...draft };
    const [listedDefaults, setListedDefaults] = useState(null);
    const listedModel = listedDefaults && Object.hasOwn(listedDefaults, form.model) ? listedDefaults[form.model] : undefined;
    const sameModelEndpoint = !creating && ['model', 'base_url', 'provider'].every(field => form[field] === baseline[field]);
    const imageMode = draft.image_input ?? (sameModelEndpoint ? baseline.image_input : '');
    const imageDefault = sameModelEndpoint ? config.image_input_defaults?.[legacy ? '' : channelId] : listedModel?.image_input;
    const imageEnabled = imageMode === 'enabled' || (imageMode !== 'disabled' && imageDefault === true);
    const defaultWindow = sameModelEndpoint && form.context_profile === baseline.context_profile
        ? config.context_window_defaults?.[legacy ? '' : channelId]
        : listedModel?.context_window;
    const isLocalProfile = ['local', 'local_auto'].includes(String(form.context_profile || '').trim().toLowerCase());
    const needsDefaultWindow = Boolean(form.model.trim()) && !form.context_window;
    const useDefaultWindow = needsDefaultWindow && !Object.hasOwn(draft, 'context_window');
    const explicitWindow = numberValue(form.context_window);
    const probeFallbackWindow = explicitWindow > 0
        ? explicitWindow
        : (useDefaultWindow ? (isLocalProfile ? (defaultWindow || 0) : (defaultWindow || DEFAULT_FORM_CONTEXT_WINDOW)) : 0);
    const probeFallbackSource = explicitWindow > 0 ? 'configured' : (probeFallbackWindow > 0 ? 'default' : '');
    const matchesServerDefault = defaultWindow === DEFAULT_FORM_CONTEXT_WINDOW;
    const dirty = Object.keys(draft).length > 0;
    const [busy, setBusy] = useState('');
    const [state, setState] = useState(EMPTY_PROBE);
    const [saving, setSaving] = useState(false);
    const [saveError, setSaveError] = useState(null);
    const [applyPending, setApplyPending] = useState(false);
    const locked = !canWrite || saving || busy === 'list' || busy === 'delete';
    const visionChannelId = normalizeModelChannelId(config.vision?.channel_id);
    const savedFailoverList = Array.isArray(config.multi_agent?.model_failover_channels)
        ? config.multi_agent.model_failover_channels.map(item => String(item || '').trim()).filter(Boolean)
        : [];
    const channelInFailover = !legacy && savedFailoverList.some(item => {
        const lower = item.toLowerCase();
        if (lower === channelId.toLowerCase() || normalizeModelChannelId(item) === normalizeModelChannelId(channelId)) return true;
        const chName = String(channels[channelId]?.name || '').trim().toLowerCase();
        return Boolean(chName && chName === lower);
    });
    const deleteHint = channelIds.length <= 1 || legacy ? t('settingsProbe.keepOneChannel')
        : channelId === defaultId ? t('settingsProbe.changeDefaultFirst')
            : channelInFailover
                ? t('settingsProbe.failoverChannelInUse', null, '此通道已用于模型故障切换，请先从下方备用模型链中移除')
                : (visionChannelId && visionChannelId === normalizeModelChannelId(channelId))
                    ? t('settingsProbe.visionChannelInUse', null, '此通道已用于视觉分析，请先在视觉分析中切换其他通道')
                    : '';
    const channelOptions = legacy
        ? [{ value: MAIN_CHANNEL, label: t('settingsProbe.mainChannel', null, '主模型通道') }]
        : modelChannelOptions(Object.entries(channels));
    const providerOptions = PROVIDERS.map(({ value, key, fallback }) => ({ value, label: t(key, null, fallback) }));
    if (!providerOptions.some(option => option.value === form.provider)) {
        providerOptions.push({ value: form.provider, label: form.provider });
    }

    const clearDraft = () => {
        setDrafts(current => {
            const next = { ...current };
            delete next[draftKey];
            return next;
        });
    };
    const update = (key, value) => {
        const listChanged = ['provider', 'base_url', 'api_key', 'context_profile'].includes(key);
        if (listChanged) setListedDefaults(null);
        if (state.key !== 'list' || !state.payload?.success || listChanged) {
            setState(EMPTY_PROBE);
        }
        setDrafts(current => {
            const next = { ...current[draftKey] };
            const modelFields = ['model', 'base_url', 'provider'];
            if (modelFields.includes(key) && value !== form[key]) delete next.image_input;
            const baselineValue = key === 'image_input' && !sameModelEndpoint ? '' : baseline[key];
            if (value === String(baselineValue)) delete next[key];
            else next[key] = value;
            return { ...current, [draftKey]: next };
        });
    };
    const selectChannel = id => {
        setListedDefaults(null);
        setSelectedId(id);
        setState(EMPTY_PROBE);
        if (!applyPending) setSaveError(null);
    };

    const startCreating = () => {
        let n = 1;
        while (Object.hasOwn(channels, 'channel-' + n)) n++;
        setNewChannelId('channel-' + n);
        setListedDefaults(null);
        setState(EMPTY_PROBE);
        if (!applyPending) setSaveError(null);
    };

    const discardDraft = () => {
        setListedDefaults(null);
        clearDraft();
        setState(EMPTY_PROBE);
        if (!applyPending) setSaveError(null);
    };

    const apply = async message => {
        try {
            await api.post('/config/apply');
            setApplyPending(false);
            toastSuccess(message);
        } catch (error) {
            setApplyPending(true);
            setSaveError(error);
        }
    };

    const save = async (makeDefault = false) => {
        if (locked || busy || (!dirty && !makeDefault)) return;
        setSaveError(null);
        const targetId = creating ? newChannelId.trim() : legacy ? '' : channelId;
        if (creating) {
            if (!/^[a-z0-9]+(-[a-z0-9]+)*$/.test(targetId)) {
                setSaveError(new Error(t('settingsProbe.invalidChannelId')));
                return;
            }
            if (Object.hasOwn(channels, targetId)) {
                setSaveError(new Error(t('settingsProbe.duplicateChannelId')));
                return;
            }
            if (!form.model.trim()) {
                setSaveError(new Error(t('settingsProbe.modelRequired')));
                return;
            }
        }
        const invalidLimit = TOKEN_LIMITS.find(([key]) => !/^\d*$/.test(String(form[key]).trim())
            || !Number.isSafeInteger(Number(form[key])));
        if (invalidLimit) {
            const [, key, fallback] = invalidLimit;
            setSaveError(new Error(t('settingsProbe.invalidLimit', { field: t(key, null, fallback) }, '请输入非负整数')));
            return;
        }
        const changes = { ...draft };
        for (const [key] of TOKEN_LIMITS) {
            if (Object.hasOwn(changes, key)) changes[key] = numberValue(form[key]);
        }

        if (dirty && needsDefaultWindow && !matchesServerDefault) {
            changes.context_window = DEFAULT_FORM_CONTEXT_WINDOW;
        }

        setSaving(true);
        try {
            await api.put('/config', { ai_channel: {
                channel_id: targetId, make_default: makeDefault,
                ...(creating ? { create: true, provider: form.provider } : {}), ...changes
            } });
            await apply(makeDefault
                ? t('settingsBasic.aiChannelDefaultSaved', null, '已设为默认通道')
                : t('settingsBasic.aiChannelSaved', null, '通道已保存'));
            await reloadConfig({ silent: true, force: true });
            clearDraft();
            if (creating) {
                setSelectedId(targetId);
                setNewChannelId(null);
            }
        } catch (error) {
            setSaveError(error);
        } finally {
            setSaving(false);
        }
    };

    const retryApply = async () => {
        if (locked || !applyPending) return;
        setSaving(true);
        setSaveError(null);
        try {
            await apply(t('settings.apply.applySuccess', null, '配置已成功应用'));
        } finally {
            setSaving(false);
        }
    };

    const requestDelete = () => {
        if (creating || locked || busy || deleteHint) return;
        const name = savedChannel.name?.trim();
        const label = name && name !== channelId ? `${name} · ID ${channelId}` : channelId;
        confirmAction({
            title: t('settingsProbe.deleteChannel'),
            content: t('settingsBasic.aiChannelDeleteConfirm', { name: label }),
            okText: t('common.delete'),
            cancelText: t('common.cancel'),
            onOk: async () => {
                setBusy('delete');
                setSaveError(null);
                try {
                    await api.put('/config', { ai_channel: { channel_id: channelId, delete: true } });
                    clearDraft();
                    selectChannel('');
                    await apply(t('settingsBasic.aiChannelDeleted'));
                    await reloadConfig({ silent: true, force: true });
                } catch (error) {
                    setSaveError(error);
                } finally {
                    setBusy('');
                }
            }
        });
    };

    const run = async (key, path, body) => {
        if (locked || busy) return;
        setBusy(key);
        if (key === 'list') setListedDefaults(null);
        setState(EMPTY_PROBE);
        try {
            const payload = await api.post(path, body);
            if (key === 'list' && payload.success) setListedDefaults(payload.model_defaults || null);
            const detectedWindow = payload.context_window;
            const fillWindow = key === 'context' || (key === 'test' && ['', '0'].includes(form.context_window.trim()));
            if (fillWindow && payload.success && Number.isSafeInteger(detectedWindow) && detectedWindow > 0
                && !payload.context_runtime_unknown && !(useDefaultWindow && matchesServerDefault && detectedWindow === defaultWindow)) {
                const value = String(detectedWindow);
                setDrafts(current => {
                    const next = { ...current[draftKey] };
                    // The response may arrive after the user has changed the model or window.
                    if (['provider', 'base_url', 'api_key', 'model', 'context_window'].some(field => next[field] !== draft[field])) {
                        return current;
                    }
                    if (value === baseline.context_window) delete next.context_window;
                    else next.context_window = value;
                    return { ...current, [draftKey]: next };
                });
            }
            setState({ key, payload, error: null });
        } catch (error) {
            setState({ key, payload: null, error });
        } finally {
            setBusy('');
        }
    };

    const probeChannel = {
        channel_id: creating || legacy ? undefined : channelId,
        credential_scope: creating ? 'new_channel' : legacy ? 'openai' : undefined
    };
    const probeBody = () => ({
        provider: form.provider,
        ...probeChannel,
        base_url: form.base_url,
        api_key: form.api_key,
        model: form.model,
        headers: form.headers,
        context_window: probeFallbackWindow || undefined,
        max_total_tokens: numberValue(form.max_total_tokens),
        max_completion_tokens: numberValue(form.max_completion_tokens),
        context_profile: form.context_profile
    });

    // Global Agent model failover chain (multi_agent.runtime.model_failover_channels & model_failover_max_retries).
    const failoverChannelsLabelId = useId();
    const failoverMaxRetriesLabelId = useId();
    const failoverBaselineMaxRetries = String(Math.max(0, Number(config.multi_agent?.model_failover_max_retries) || 0));
    const [failoverDraftChannels, setFailoverDraftChannels] = useState(null);
    const [failoverDraftMaxRetries, setFailoverDraftMaxRetries] = useState(null);
    const [failoverSaving, setFailoverSaving] = useState(false);
    const [failoverSaveError, setFailoverSaveError] = useState(null);
    const [failoverApplyPending, setFailoverApplyPending] = useState(false);
    const savedFailoverSignature = savedFailoverList.join('\n');
    useEffect(() => {
        setFailoverDraftChannels(null);
        setFailoverDraftMaxRetries(null);
    }, [savedFailoverSignature, failoverBaselineMaxRetries]);
    const failoverChannelsValue = failoverDraftChannels ?? savedFailoverList;
    const failoverMaxRetriesValue = failoverDraftMaxRetries ?? failoverBaselineMaxRetries;
    const failoverDirty = (failoverDraftChannels !== null && failoverDraftChannels.join('\n') !== savedFailoverSignature)
        || (failoverDraftMaxRetries !== null && failoverDraftMaxRetries !== failoverBaselineMaxRetries);
    const failoverLocked = !canWrite || failoverSaving;
    const failoverOptionMap = new Map((legacy ? [] : channelOptions).map(opt => [opt.value, opt]));
    for (const rawId of failoverChannelsValue) {
        if (!failoverOptionMap.has(rawId)) {
            const matched = Object.entries(channels).find(([id, ch]) => (
                id.toLowerCase() === rawId.toLowerCase()
                || String(ch?.name || '').trim().toLowerCase() === rawId.toLowerCase()
            ));
            failoverOptionMap.set(rawId, {
                value: rawId,
                label: matched ? `${modelChannelName(matched[0], matched[1])} (${rawId})` : rawId
            });
        }
    }
    const failoverSelectOptions = [...failoverOptionMap.values()];
    const failoverSummary = savedFailoverList.length > 0
        ? savedFailoverList.map(id => {
            if (Object.hasOwn(channels, id)) return modelChannelName(id, channels[id]);
            const byName = Object.entries(channels).find(([k, ch]) => (
                k.toLowerCase() === id.toLowerCase() || String(ch?.name || '').trim().toLowerCase() === id.toLowerCase()
            ));
            return byName ? modelChannelName(byName[0], byName[1]) : id;
        }).join(' → ')
        : t('common.disabled', null, '未启用');

    const discardFailoverDraft = () => {
        setFailoverDraftChannels(null);
        setFailoverDraftMaxRetries(null);
        if (!failoverApplyPending) setFailoverSaveError(null);
    };

    const applyFailover = async message => {
        try {
            await api.post('/config/apply');
            setFailoverApplyPending(false);
            toastSuccess(message);
        } catch (error) {
            setFailoverApplyPending(true);
            setFailoverSaveError(error);
        }
    };

    const saveFailover = async () => {
        if (failoverLocked || saving || !!busy || !failoverDirty) return;
        const trimmedMax = String(failoverMaxRetriesValue).trim();
        if (!/^\d*$/.test(trimmedMax) || !Number.isSafeInteger(Number(trimmedMax || '0'))) {
            setFailoverSaveError(new Error(t('settingsProbe.invalidLimit', {
                field: t('settingsBasic.agentModelFailoverMaxRetries', null, 'Agent 模型 Failover 最大切换次数')
            }, '请输入非负整数')));
            return;
        }
        setFailoverSaveError(null);
        setFailoverSaving(true);
        try {
            await api.put('/config', {
                multi_agent: {
                    model_failover_channels: failoverChannelsValue,
                    model_failover_max_retries: Number(trimmedMax || '0')
                }
            });
            setFailoverDraftChannels(null);
            setFailoverDraftMaxRetries(null);
            await applyFailover(t('settingsProbe.failoverSaved', null, '备用模型故障切换链已保存'));
            await reloadConfig({ silent: true });
        } catch (error) {
            setFailoverSaveError(error);
        } finally {
            setFailoverSaving(false);
        }
    };

    const retryFailoverApply = async () => {
        if (failoverLocked || saving || !!busy || !failoverApplyPending) return;
        setFailoverSaving(true);
        setFailoverSaveError(null);
        try {
            await applyFailover(t('settings.apply.applySuccess', null, '配置已成功应用'));
        } finally {
            setFailoverSaving(false);
        }
    };

    // Audit model configuration and connection probe (hitl.audit_backend + hitl.audit_model).
    const auditBackendLabelId = useId();
    const auditProviderLabelId = useId();
    const auditModel = config.hitl?.audit_model || {};
    const rawAuditBackend = (config.hitl?.audit_backend || '').trim().toLowerCase();
    const savedAuditTypeSafe = ['typesafe', 'jev', 'type-safe', 'typesafe-ai'].includes(rawAuditBackend);
    const auditBaseline = {
        audit_backend: savedAuditTypeSafe ? 'typesafe' : 'openai',
        provider: normalizeAuditProvider(auditModel.provider),
        base_url: auditModel.base_url || '',
        api_key: auditModel.api_key || '',
        model: auditModel.model || ''
    };
    const [auditDraft, setAuditDraft] = useState({});
    const auditForm = { ...auditBaseline, ...auditDraft };
    const auditDirty = Object.entries(auditDraft)
        .some(([field, value]) => (value ?? '') !== (auditBaseline[field] ?? ''));
    const auditTypeSafe = auditForm.audit_backend === 'typesafe';
    const auditProvider = auditForm.provider || config.openai?.provider || 'openai';
    const auditClaude = ['claude', 'anthropic'].includes(auditProvider.toLowerCase());
    const auditProtocol = auditTypeSafe ? 'TypeSafe / Jev'
        : auditClaude ? 'Claude (Anthropic Messages)'
            : t('settingsProbe.compatible', null, '兼容 OpenAI 的接口');
    const savedAuditProvider = auditModel.provider?.trim() || config.openai?.provider || 'openai';
    const savedAuditProtocol = savedAuditTypeSafe ? 'TypeSafe / Jev'
        : ['claude', 'anthropic'].includes(savedAuditProvider.toLowerCase()) ? 'Claude (Anthropic Messages)'
            : t('settingsProbe.compatible', null, '兼容 OpenAI 的接口');
    const auditSource = savedAuditTypeSafe || ['provider', 'base_url', 'api_key', 'model'].some(key => auditModel[key])
        ? auditModel.model || savedAuditProtocol
        : t('settingsProbe.auditInherit', null, '继承主模型');
    const auditURLPlaceholder = auditTypeSafe ? 'https://api.typesafe.ai'
        : config.openai?.base_url || (auditClaude ? 'https://api.anthropic.com' : 'https://api.openai.com/v1');
    const auditBackendOptions = AUDIT_BACKENDS.map(({ value, key, fallback }) => ({ value, label: t(key, null, fallback) }));
    const auditProviderOptions = [
        { value: '', label: t('settingsProbe.auditInherit', null, '继承主模型') },
        ...PROVIDERS.map(({ value, key, fallback }) => ({ value, label: t(key, null, fallback) }))
    ];
    if (auditForm.provider && !auditProviderOptions.some(option => option.value === auditForm.provider)) {
        auditProviderOptions.push({ value: auditForm.provider, label: auditForm.provider });
    }
    const [auditState, setAuditState] = useState(EMPTY_PROBE);
    const [auditBusy, setAuditBusy] = useState(false);
    const [auditSaving, setAuditSaving] = useState(false);
    const [auditSaveError, setAuditSaveError] = useState(null);
    const [auditApplyPending, setAuditApplyPending] = useState(false);
    const auditLocked = !canWrite || auditSaving || auditBusy;
    useEffect(() => {
        setAuditDraft({});
        setAuditState(EMPTY_PROBE);
    }, [auditBaseline.audit_backend, auditBaseline.provider, auditBaseline.base_url, auditBaseline.api_key, auditBaseline.model]);

    const updateAudit = (field, value) => {
        const nextValue = value ?? '';
        setAuditState(EMPTY_PROBE);
        if (!auditApplyPending) setAuditSaveError(null);
        setAuditDraft(current => {
            const next = { ...current };
            if (nextValue === (auditBaseline[field] ?? '')) delete next[field];
            else next[field] = nextValue;
            return next;
        });
    };

    const discardAuditDraft = () => {
        setAuditDraft({});
        setAuditState(EMPTY_PROBE);
        if (!auditApplyPending) setAuditSaveError(null);
    };

    const applyAudit = async message => {
        try {
            await api.post('/config/apply');
            setAuditApplyPending(false);
            toastSuccess(message);
        } catch (error) {
            setAuditApplyPending(true);
            setAuditSaveError(error);
        }
    };

    const saveAuditModel = async () => {
        if (auditLocked || saving || !!busy || !auditDirty) return;
        setAuditSaveError(null);
        setAuditSaving(true);
        try {
            await api.put('/config', { hitl_audit_model: auditDraft });
            setAuditDraft({});
            await applyAudit(t('settingsProbe.auditModelSaved', null, '审计模型已保存'));
            await reloadConfig({ silent: true });
        } catch (error) {
            setAuditSaveError(error);
        } finally {
            setAuditSaving(false);
        }
    };

    const retryAuditApply = async () => {
        if (auditLocked || saving || !!busy || !auditApplyPending) return;
        setAuditSaving(true);
        setAuditSaveError(null);
        try {
            await applyAudit(t('settings.apply.applySuccess', null, '配置已成功应用'));
        } finally {
            setAuditSaving(false);
        }
    };

    const testAuditModel = async () => {
        if (auditLocked) return;
        setAuditBusy(true);
        setAuditState({ key: 'audit', payload: null, error: null });
        const body = {
            base_url: auditForm.base_url,
            api_key: auditForm.api_key,
            model: auditForm.model,
            ...(Object.hasOwn(auditDraft, 'audit_backend') ? { audit_backend: auditForm.audit_backend } : {}),
            ...(Object.hasOwn(auditDraft, 'provider') ? { provider: auditForm.provider } : {}),
            ...(auditBaseline.api_key !== '' && auditForm.api_key === '' ? { clear_api_key: true } : {})
        };
        try {
            const payload = await api.post('/config/test-audit-model', body);
            setAuditState({ key: 'audit', payload, error: null });
        } catch (error) {
            setAuditState({ key: 'audit', payload: null, error });
        } finally {
            setAuditBusy(false);
        }
    };

    return (
        <SectionCard
            title={t('settingsProbe.channelTitle', null, '模型通道与连接测试')}
            description={t('settingsProbe.channelHelp', null, '保存后应用所选通道的设置。显示 ******** 时沿用已保存的密钥。')}
            className="settings-channel-panel"
            extra={canWrite ? (
                <Space wrap>
                    {creating ? (
                        <Button disabled={saving || !!busy} onClick={() => { discardDraft(); setNewChannelId(null); }}>
                            {t('common.cancel', null, '取消')}
                        </Button>
                    ) : (
                        <Button disabled={saving || !!busy} onClick={startCreating}>
                            {t('settingsProbe.newChannel')}
                        </Button>
                    )}
                    {dirty && !creating && (
                        <Button disabled={saving || !!busy} onClick={discardDraft}>
                            {t('toolGuard.reset', null, '撤销修改')}
                        </Button>
                    )}
                    {!creating && !legacy && channelId !== defaultId && (
                        <Button disabled={saving || !!busy} onClick={() => save(true)}>
                            {t('settingsBasic.aiChannelSetDefault', null, '设为默认')}
                        </Button>
                    )}
                    {!creating && (
                        <span title={deleteHint || undefined}>
                            <Button type="danger" disabled={Boolean(deleteHint) || saving || !!busy} onClick={requestDelete}>
                                {t('settingsProbe.deleteChannel')}
                            </Button>
                        </span>
                    )}
                    <Button theme="solid" type="primary" loading={saving} disabled={!dirty || !!busy} onClick={() => save()}>
                        {t('settingsProbe.saveChannel', null, '保存通道')}
                    </Button>
                </Space>
            ) : (
                <Tag color="grey" size="small">{t('settingsProbe.channelReadOnly', null, '只读')}</Tag>
            )}
        >
            <div className="settings-probe-form">
                {creating ? (
                    <label className="settings-field">
                        <Text type="tertiary" size="small">{t('settingsProbe.channelId')}</Text>
                        <Input autoFocus value={newChannelId} onChange={setNewChannelId} readOnly={locked} />
                    </label>
                ) : (
                    <div className="settings-field">
                        <Text id={channelLabelId} type="tertiary" size="small">{t('settings.checkChannel', null, '通道')}</Text>
                        <Select
                            value={channelId}
                            onChange={selectChannel}
                            optionList={channelOptions}
                            renderSelectedItem={selectedModelChannelName}
                            aria-labelledby={channelLabelId}
                            disabled={saving || !!busy}
                            style={{ width: '100%' }}
                        />
                    </div>
                )}
                <label className="settings-field">
                    <Text type="tertiary" size="small">{t('settingsBasic.apiProvider', null, 'API 提供商')}</Text>
                    <Select
                        value={form.provider}
                        onChange={value => update('provider', value)}
                        optionList={providerOptions}
                        disabled={locked}
                        style={{ width: '100%' }}
                    />
                </label>
                <label className="settings-field settings-field-wide">
                    <Text type="tertiary" size="small">{t('settingsBasic.baseUrl', null, 'API 地址')}</Text>
                    <Input value={form.base_url} onChange={value => update('base_url', value)} readOnly={locked} placeholder="https://api.openai.com/v1" />
                </label>
                <label className="settings-field">
                    <Space spacing={6}>
                        <Text type="tertiary" size="small">{t('settingsBasic.model', null, '模型')}</Text>
                        {imageEnabled && (
                            <Tag size="small" color="green">{t('settingsProbe.imageInputSupported', null, '支持图片')}</Tag>
                        )}
                    </Space>
                    <Input value={form.model} onChange={value => update('model', value)} readOnly={locked} placeholder="gpt-4o-mini" />
                </label>
                <label className="settings-field">
                    <Text type="tertiary" size="small">{t('settingsBasic.aiChannelName', null, '通道名称')}</Text>
                    <Input value={form.name} onChange={value => update('name', value)} readOnly={locked} placeholder={creating ? newChannelId : legacy ? '' : channelId} />
                </label>
                <label className="settings-field">
                    <Text type="tertiary" size="small">{t('settingsBasic.apiKey', null, 'API 密钥')}</Text>
                    <Input mode="password" autoComplete="new-password" value={form.api_key} onChange={value => update('api_key', value)} readOnly={locked} />
                </label>
                <label className="settings-field">
                    <Text type="tertiary" size="small">{t('settingsProbe.profile', null, '上下文配置')}</Text>
                    <Select
                        value={form.context_profile || ''}
                        onChange={value => update('context_profile', value)}
                        disabled={locked}
                        optionList={[...new Set([...CONTEXT_PROFILES, form.context_profile || ''])].map(value => ({
                            value, label: profileLabel(t, value)
                        }))}
                        style={{ width: '100%' }}
                    />
                </label>
                <div className="settings-field">
                    <Text id={imageModeLabelId} type="tertiary" size="small">{t('settingsProbe.imageInput')}</Text>
                    <Select
                        value={imageMode || ''}
                        onChange={value => update('image_input', value)}
                        disabled={locked}
                        aria-labelledby={imageModeLabelId}
                        optionList={[
                            {
                                value: '',
                                label: imageDefault === true
                                    ? t('settingsProbe.imageAutoYes')
                                    : imageDefault === false
                                        ? t('settingsProbe.imageAutoNo')
                                        : t('settingsProbe.imageAuto')
                            },
                            { value: 'enabled', label: t('settingsProbe.imageNative') },
                            { value: 'disabled', label: t('settingsProbe.imageOff') }
                        ]}
                        style={{ width: '100%' }}
                    />
                </div>
                {TOKEN_LIMITS.map(([field, key, fallback]) => {
                    const isWindow = field === 'context_window';
                    const showDefault = isWindow && useDefaultWindow;
                    const labelId = `${channelLabelId}-${field}`;
                    return (
                        <label className="settings-field" key={field}>
                            <Text id={labelId} type="tertiary" size="small">{t(key, null, fallback)}</Text>
                            <Input
                                aria-labelledby={labelId}
                                value={String(showDefault ? DEFAULT_FORM_CONTEXT_WINDOW : form[field])}
                                onChange={value => update(field, value)}
                                inputMode="numeric"
                                readOnly={locked}
                                placeholder={isWindow
                                    ? t('settingsProbe.windowExample', { value: t('settingsBasic.contextWindowPlaceholder', null, '131072') }, '例如 131072')
                                    : '0'}
                            />
                        </label>
                    );
                })}
            </div>

            {(applyPending || saveError) && (
                <div className="settings-channel-notices">
                    {applyPending && (
                        <Banner type="warning" bordered closeIcon={null} description={(
                            <Space wrap>
                                {t('settingsProbe.savedApplyFailed', null, '通道配置修改已保存，应用失败。')}
                                <Button size="small" disabled={locked || !!busy} onClick={retryApply}>
                                    {t('settingsProbe.retryApply', null, '重试应用')}
                                </Button>
                            </Space>
                        )} />
                    )}
                    <ErrorBanner error={saveError} />
                </div>
            )}

            <Space wrap className="settings-probe-actions">
                <Button
                    loading={busy === 'test'}
                    disabled={locked || !!busy}
                    onClick={() => run('test', '/config/test-openai', probeBody())}
                >
                    {t('settingsBasic.test', null, '测试连接')}
                </Button>
                <Button
                    loading={busy === 'context'}
                    disabled={locked || !!busy}
                    onClick={() => run('context', '/config/detect-context', probeBody())}
                >
                    {t('settingsBasic.detectContext', null, '探测上下文窗口')}
                </Button>
                <Button
                    loading={busy === 'list'}
                    disabled={locked || !!busy}
                    onClick={() => run('list', '/config/list-models', {
                        context_profile: form.context_profile,
                        provider: form.provider,
                        ...probeChannel,
                        base_url: form.base_url,
                        api_key: form.api_key
                    })}
                >
                    {t('settingsBasic.modelsList', null, '获取模型列表')}
                </Button>
            </Space>
            <ProbeOutput
                state={state}
                defaultWindow={probeFallbackWindow}
                defaultWindowSource={probeFallbackSource}
                model={form.model}
                onModelChange={value => update('model', value)}
                disabled={locked}
            />
            {!imageEnabled && (
                <div className="settings-image-fallback-tip">
                    <Hint>
                        {t('settingsProbe.imageHint')}
                    </Hint>
                </div>
            )}

            <Collapse className="settings-audit-model">
                <Collapse.Panel itemKey="failover-models" header={(
                    <Space wrap spacing={8}>
                        <Text strong>{t('settingsBasic.agentModelFailoverChannels', null, '备用模型故障切换链')}</Text>
                        <Text type="tertiary" size="small">{failoverSummary}</Text>
                        {failoverDirty && (
                            <Tag size="small" color="amber">{t('settings.unsaved', null, '有未保存修改')}</Tag>
                        )}
                    </Space>
                )}>
                    <div className="settings-probe-card">
                        <Hint>
                            {t(
                                'settingsBasic.agentModelFailoverChannelsHint',
                                null,
                                '当当前模型通道发生配额耗尽、鉴权异常、风控拒答或连续重试失败时，按所选顺序自动切换至备用通道。支持同模型不同 API Key 的多账号容灾。'
                            )}
                        </Hint>
                        <div className="settings-probe-inline">
                            <div className="settings-field settings-field-wide">
                                <Text id={failoverChannelsLabelId} type="tertiary" size="small">
                                    {t('settingsBasic.agentModelFailoverChannels', null, 'Agent 模型 Failover 备用通道')}
                                </Text>
                                <Select
                                    multiple
                                    filter
                                    value={failoverChannelsValue}
                                    onChange={values => {
                                        if (!failoverApplyPending) setFailoverSaveError(null);
                                        setFailoverDraftChannels(Array.isArray(values) ? values : []);
                                    }}
                                    optionList={failoverSelectOptions}
                                    aria-labelledby={failoverChannelsLabelId}
                                    placeholder={t('settingsProbe.failoverSelectPlaceholder', null, '按切换优先级依次选择已保存的备用 AI 通道')}
                                    disabled={failoverLocked || legacy}
                                    style={{ width: '100%' }}
                                />
                            </div>
                            <label className="settings-field">
                                <Text id={failoverMaxRetriesLabelId} type="tertiary" size="small">
                                    {t('settingsBasic.agentModelFailoverMaxRetries', null, 'Agent 模型 Failover 最大切换次数')}
                                </Text>
                                <Input
                                    aria-labelledby={failoverMaxRetriesLabelId}
                                    value={failoverMaxRetriesValue}
                                    onChange={value => {
                                        if (!failoverApplyPending) setFailoverSaveError(null);
                                        setFailoverDraftMaxRetries(value);
                                    }}
                                    inputMode="numeric"
                                    readOnly={failoverLocked}
                                    placeholder="0"
                                />
                            </label>
                        </div>
                        <Hint>
                            {t('settingsBasic.agentModelFailoverMaxRetriesHint', null, '0 表示尝试全部已配置备用通道；大于 0 时限制最多切换几个通道。')}
                        </Hint>
                        {(failoverApplyPending || failoverSaveError) && (
                            <div className="settings-channel-notices">
                                {failoverApplyPending && (
                                    <Banner type="warning" bordered closeIcon={null} description={(
                                        <Space wrap>
                                            {t('settingsProbe.failoverSavedApplyFailed', null, '备用模型配置已保存，但应用失败。')}
                                            <Button size="small" disabled={failoverLocked || saving || !!busy} onClick={retryFailoverApply}>
                                                {t('settingsProbe.retryApply', null, '重试应用')}
                                            </Button>
                                        </Space>
                                    )} />
                                )}
                                <ErrorBanner error={failoverSaveError} />
                            </div>
                        )}
                        {canWrite && (
                            <Space wrap>
                                <Button
                                    size="small"
                                    theme="solid"
                                    type="primary"
                                    loading={failoverSaving}
                                    disabled={!failoverDirty || saving || !!busy}
                                    onClick={saveFailover}
                                >
                                    {t('settingsProbe.saveFailover', null, '保存备用通道链')}
                                </Button>
                                {failoverDirty && (
                                    <Button size="small" disabled={failoverSaving} onClick={discardFailoverDraft}>
                                        {t('toolGuard.reset', null, '撤销修改')}
                                    </Button>
                                )}
                            </Space>
                        )}
                    </div>
                </Collapse.Panel>
                <Collapse.Panel itemKey="audit-model" header={(
                    <Space wrap spacing={8}>
                        <Text strong>{t('settingsProbe.auditModelTitle', null, '审计模型')}</Text>
                        <Text type="tertiary" size="small">{auditSource}</Text>
                        {auditDirty && (
                            <Tag size="small" color="amber">{t('settings.unsaved', null, '有未保存修改')}</Tag>
                        )}
                    </Space>
                )}>
                    <div className="settings-probe-card">
                        {!auditTypeSafe && !auditForm.provider && (
                            <div><Tag size="small">{auditProtocol}</Tag></div>
                        )}
                        <Hint>
                            {auditTypeSafe
                                ? t('settingsProbe.auditTypeSafeHint', null, '点击「保存审计模型」后生效。地址和模型留空使用 Jev 默认值；密钥必须独立配置，不继承主模型。')
                                : t('settingsProbe.auditChatHint', null, '点击「保存审计模型」后生效。地址、提供商和模型留空继承主模型；密钥显示 ******** 时沿用已保存的审计密钥，留空则继承主模型。')}
                        </Hint>
                        <div className="settings-probe-inline">
                            <div className="settings-field">
                                <Text id={auditBackendLabelId} type="tertiary" size="small">
                                    {t('settingsProbe.auditBackendLabel', null, '审计后端')}
                                </Text>
                                <Select
                                    value={auditForm.audit_backend}
                                    onChange={value => updateAudit('audit_backend', value)}
                                    optionList={auditBackendOptions}
                                    aria-labelledby={auditBackendLabelId}
                                    disabled={auditLocked}
                                    style={{ width: '100%' }}
                                />
                            </div>
                            {!auditTypeSafe && (
                                <div className="settings-field">
                                    <Text id={auditProviderLabelId} type="tertiary" size="small">
                                        {t('settingsBasic.apiProvider', null, 'API 提供商')}
                                    </Text>
                                    <Select
                                        value={auditForm.provider}
                                        onChange={value => updateAudit('provider', value)}
                                        optionList={auditProviderOptions}
                                        aria-labelledby={auditProviderLabelId}
                                        disabled={auditLocked}
                                        style={{ width: '100%' }}
                                    />
                                </div>
                            )}
                            {[
                                ['base_url', 'baseUrl', 'API 地址', auditURLPlaceholder],
                                [
                                    'api_key',
                                    'apiKey',
                                    'API 密钥',
                                    auditTypeSafe
                                        ? t('settingsProbe.auditKeyRequiredPlaceholder', null, '必填，不继承主模型')
                                        : t('settingsProbe.auditKeyInheritPlaceholder', null, '留空继承主模型')
                                ],
                                ['model', 'model', '模型', auditTypeSafe ? 'jev-latest' : config.openai?.model || '']
                            ].map(([field, key, fallback, placeholder]) => (
                                <label key={field} className="settings-field">
                                    <Text type="tertiary" size="small">{t('settingsBasic.' + key, null, fallback)}</Text>
                                    <Input
                                        value={auditForm[field]}
                                        onChange={value => updateAudit(field, value)}
                                        placeholder={placeholder}
                                        readOnly={auditLocked}
                                        mode={field === 'api_key' ? 'password' : undefined}
                                        autoComplete={field === 'api_key' ? 'new-password' : undefined}
                                    />
                                </label>
                            ))}
                        </div>
                        {(auditApplyPending || auditSaveError) && (
                            <div className="settings-channel-notices">
                                {auditApplyPending && (
                                    <Banner type="warning" bordered closeIcon={null} description={(
                                        <Space wrap>
                                            {t('settingsProbe.auditSavedApplyFailed', null, '审计模型已写入配置，应用失败。')}
                                            <Button size="small" disabled={auditLocked || saving || !!busy} onClick={retryAuditApply}>
                                                {t('settingsProbe.retryApply', null, '重试应用')}
                                            </Button>
                                        </Space>
                                    )} />
                                )}
                                <ErrorBanner error={auditSaveError} />
                            </div>
                        )}
                        <Space wrap>
                            {canWrite && (
                                <Button
                                    size="small"
                                    theme="solid"
                                    type="primary"
                                    loading={auditSaving}
                                    disabled={!auditDirty || auditBusy || saving || !!busy}
                                    onClick={saveAuditModel}
                                >
                                    {t('settingsProbe.saveAuditModel', null, '保存审计模型')}
                                </Button>
                            )}
                            <Button size="small" loading={auditBusy} disabled={!canWrite || auditSaving} onClick={testAuditModel}>
                                {t('settingsProbe.testAuditModel', null, '测试审计模型')}
                            </Button>
                            {canWrite && auditDirty && (
                                <Button size="small" disabled={auditSaving || auditBusy} onClick={discardAuditDraft}>
                                    {t('toolGuard.reset', null, '撤销修改')}
                                </Button>
                            )}
                        </Space>
                        <ProbeOutput state={auditState} />
                    </div>
                </Collapse.Panel>
            </Collapse>
        </SectionCard>
    );
}
