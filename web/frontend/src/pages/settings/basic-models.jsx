import { useEffect, useMemo, useRef, useState } from 'react';
import { api, errorMessage } from '../../lib/http.js';
import { useAuth } from '../../lib/auth.jsx';
import {
  Alert, Button, Card, Checkbox, Confirm, Field, Input, Modal, Select,
  Switch, Tag, Textarea, Toolbar, useToast
} from '../../components/ui.jsx';
import { ToolsPanel } from '../mcp/index.jsx';
import {
  ApplyRetry, PermissionGate, ProbeResult, PROVIDER_OPTIONS, SectionState,
  applyConfig, focusFirstInvalid, normalizeProvider, numOr0, useDirtyGuard, useLoader
} from './helpers.jsx';
import { dumpYaml, parseYaml } from './yaml.js';

/** 基础配置（config YAML 整体读写）+ 模型与工具（通道/故障切换/审计模型/视觉/工具开关）。 */

const WRITABLE_SECTIONS = [
  'proxy', 'agent_runtime', 'ai', 'openai', 'vision', 'fofa', 'zoomeye', 'quake',
  'shodan', 'mcp', 'tools', 'agent', 'hitl', 'knowledge', 'robots',
  'multi_agent', 'c2', 'storage'
];

const YAML_HEADER = [
  'CyberStrikeAI 配置（config.yaml）',
  '密钥显示为 ******** 时表示沿用已保存的密钥，修改为新值才会更新。',
  '保存时仅提交发生变化的可写段落，随后自动应用；',
  'server / auth / log / audit / monitor / database / security / external_mcp / update 等段落不在此编辑。'
].join('\n');

function normalizeTools(tools) {
  if (!Array.isArray(tools)) return undefined;
  return tools.map(tool => ({
    name: tool.name, enabled: Boolean(tool.enabled),
    is_external: Boolean(tool.is_external),
    external_mcp: tool.external_mcp || undefined
  }));
}

export function BasicSection({ onNavigate }) {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const canRead = hasPermission('config:read');
  const canWrite = hasPermission('config:write');
  const config = useLoader(() => api.get('/config'), [canRead], { skip: !canRead });
  const [text, setText] = useState('');
  const [baseline, setBaseline] = useState('');
  const [parseError, setParseError] = useState('');
  const [saveError, setSaveError] = useState(null);
  const [notice, setNotice] = useState('');
  const [phase, setPhase] = useState('idle');
  const [confirmSave, setConfirmSave] = useState(null); // {payload, changed, ignored}
  const loadedFor = useRef(null);

  const dirty = baseline !== '' && text !== baseline;
  useDirtyGuard(dirty, '基础配置 YAML');
  const [confirmReload, setConfirmReload] = useState(false);
  useEffect(() => {
    if (!config.data || loadedFor.current === config.data) return;
    loadedFor.current = config.data;
    const { context_window_defaults, image_input_defaults, ...configuration } = config.data;
    const next = dumpYaml(configuration, YAML_HEADER);
    setText(next);
    setBaseline(next);
    setParseError('');
  }, [config.data]);

  if (!canRead) return <PermissionGate permission="config:read" label="读取基础配置" />;

  const summary = (() => {
    const data = config.data;
    if (!data) return [];
    const channels = data.ai?.channels || {};
    const names = Object.entries(channels).map(([id, ch]) => ch?.name || id);
    const defaultId = data.ai?.default_channel;
    const tools = Array.isArray(data.tools) ? data.tools : [];
    return [
      { label: '默认 AI 通道', value: defaultId ? (channels[defaultId]?.name || defaultId) : '—' },
      { label: '已保存通道', value: `${names.length}${names.length ? `（${names.slice(0, 4).join('、')}）` : ''}` },
      { label: '已启用工具', value: `${tools.filter(t => t.enabled).length} / ${tools.length}` },
      { label: '视觉模型', value: data.vision?.enabled ? (data.vision.model || '已启用') : '未启用',
        action: () => onNavigate?.('models', { focus: 'vision' }), actionLabel: '配置' },
      // 概览读的是配置开关（GET /config 的 knowledge.enabled），与后端
      // 运行时是否真正启用（/knowledge/* 是否报 disabled）可能不一致，
      // 文案标注口径，避免与知识页「未启用」提示互相矛盾。
      { label: '知识库', value: data.knowledge?.enabled ? '已启用（配置开关）' : '未启用（配置开关）',
        action: () => onNavigate?.('knowledge'), actionLabel: '配置' },
      { label: 'C2', value: data.c2?.enabled ? '已启用' : '未启用' }
    ];
  })();

  const prepareSave = () => {
    let parsed;
    try { parsed = parseYaml(text); }
    catch (err) { setParseError(err.message); focusFirstInvalid(); return; }
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
      setParseError('配置顶层必须是映射（键: 值）结构。');
      focusFirstInvalid();
      return;
    }
    setParseError('');
    const ignored = Object.keys(parsed).filter(k => !WRITABLE_SECTIONS.includes(k));
    const payload = {};
    for (const key of WRITABLE_SECTIONS) {
      if (parsed[key] !== undefined
        && JSON.stringify(parsed[key]) !== JSON.stringify(config.data?.[key])) {
        payload[key] = parsed[key];
      }
    }
    if (payload.tools) payload.tools = normalizeTools(payload.tools);
    if (!Object.keys(payload).length) {
      setNotice('没有检测到可写段落的变更。');
      if (ignored.length) toast.warning(`以下段落不通过此页保存，已忽略：${ignored.join('、')}`);
      return;
    }
    setConfirmSave({ payload, changed: Object.keys(payload), ignored });
  };

  const doSave = async () => {
    const { payload, ignored } = confirmSave;
    setPhase('saving'); setSaveError(null); setNotice('');
    try {
      await api.put('/config', payload);
    } catch (err) {
      setPhase('idle');
      setSaveError(err);
      setConfirmSave(null);
      toast.error(errorMessage(err, '保存配置失败'));
      return;
    }
    setConfirmSave(null);
    setPhase('applying');
    const applied = await applyConfig(toast, '配置已成功应用');
    setPhase('idle');
    if (!applied) setNotice('配置已写入 config.yaml，但应用失败；部分改动需要重启后才能生效。');
    if (ignored.length) toast.warning(`已忽略后端不接收的字段：${ignored.join('、')}`);
    loadedFor.current = null;
    await config.reload();
  };

  const formatEditor = () => {
    try {
      const value = parseYaml(text);
      if (!value || typeof value !== 'object' || Array.isArray(value)) {
        setParseError('配置顶层必须是映射（键: 值）结构。');
        return;
      }
      setText(dumpYaml(value, YAML_HEADER));
      setParseError('');
    } catch (err) { setParseError(err.message); }
  };

  const copyText = async () => {
    try { await navigator.clipboard.writeText(text); toast.success('配置已复制'); }
    catch { toast.error('复制失败，请手动选择复制。'); }
  };

  return (
    <SectionState resource={config}>
      <Card title="配置概览" pad>
        <dl className="kv">
          {summary.map(item => (
            <div key={item.label} style={{ display: 'contents' }}>
              <dt>{item.label}</dt>
              <dd>
                {item.value}
                {item.action ? (
                  <> <Button variant="text" size="sm" onClick={item.action}>{item.actionLabel}</Button></>
                ) : null}
              </dd>
            </div>
          ))}
        </dl>
      </Card>

      <Card title="config.yaml 编辑" extra={(
        <Toolbar>
          {dirty ? <Tag tone="warning">有未保存修改</Tag> : <Tag tone="success">已同步</Tag>}
          <Button size="sm" icon="copy" onClick={copyText}>复制</Button>
          <Button size="sm" disabled={!dirty || phase !== 'idle'} onClick={formatEditor}>格式化</Button>
          <Button size="sm" icon="refresh" disabled={phase !== 'idle'}
            onClick={() => {
              if (dirty) { setConfirmReload(true); return; }
              loadedFor.current = null;
              setNotice('');
              config.reload();
            }}>重新加载</Button>
          <Button size="sm" variant="primary" loading={phase !== 'idle'}
            disabled={!canWrite || !dirty} onClick={prepareSave}>
            {phase === 'saving' ? '保存中…' : phase === 'applying' ? '应用中…' : '保存并应用'}
          </Button>
        </Toolbar>
      )}>
        <div>
          {!canWrite ? <Alert tone="info">当前账号无 config:write 权限，配置为只读。</Alert> : null}
          {notice ? <Alert tone="warning">{notice}</Alert> : null}
          {saveError ? <Alert tone="error">{errorMessage(saveError, '保存失败')}</Alert> : null}
          {parseError ? <Alert tone="error">YAML 解析错误：{parseError}</Alert> : null}
          <Textarea code rows={28} className="pgb-yaml" value={text} invalid={Boolean(parseError)}
            disabled={!canWrite || phase !== 'idle'}
            aria-label="config.yaml 内容"
            onChange={e => setText(e.target.value)} />
          <p className="muted small" style={{ marginTop: 8 }}>
            整体读写：保存前会列出变更段落供确认；仅变更的可写段落会提交，随后自动应用。
          </p>
        </div>
      </Card>

      <Confirm open={confirmReload} danger title="放弃未保存的修改？"
        message="基础配置 YAML 有未保存的修改，重新加载将丢失这些修改。确定重新加载吗？"
        confirmLabel="放弃修改并重新加载"
        onCancel={() => setConfirmReload(false)}
        onConfirm={() => {
          setConfirmReload(false);
          loadedFor.current = null;
          setNotice('');
          config.reload();
        }} />
      <Modal open={Boolean(confirmSave)} title="确认保存配置" onClose={() => setConfirmSave(null)}
        footer={(
          <>
            <Button onClick={() => setConfirmSave(null)} disabled={phase !== 'idle'}>取消</Button>
            <Button variant="primary" loading={phase !== 'idle'} onClick={doSave}>确认保存并应用</Button>
          </>
        )}>
        {confirmSave ? (
          <div>
            <p>以下段落将写入 config.yaml 并立即应用：</p>
            <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap', margin: '10px 0' }}>
              {confirmSave.changed.map(key => <Tag key={key} tone="brand">{key}</Tag>)}
            </div>
            {confirmSave.ignored.length ? (
              <Alert tone="warning">
                以下段落不在可写范围内，将被忽略：{confirmSave.ignored.join('、')}
              </Alert>
            ) : null}
            <p className="muted small">密钥显示为 ******** 的字段将沿用已保存值。</p>
          </div>
        ) : null}
      </Modal>
    </SectionState>
  );
}

/* ================= 模型与工具 ================= */

const CONTEXT_PROFILES = [
  ['', '使用默认设置'], ['auto', '自动'], ['local_auto', '本地自动'],
  ['local', '本地模型'], ['economy', '经济模式'], ['custom', '自定义']
];
export function validateChannelForm(form, { requireModel = false } = {}) {
  const errors = {};
  const url = String(form.base_url || '').trim();
  if (url) {
    try {
      const parsed = new URL(url);
      if (!['http:', 'https:'].includes(parsed.protocol)) {
        errors.base_url = '接口地址须以 http:// 或 https:// 开头。';
      }
    } catch {
      errors.base_url = '接口地址格式不正确，示例：https://api.openai.com/v1';
    }
  }
  if (requireModel && !String(form.model || '').trim()) {
    errors.model = '模型名称为必填项。';
  }
  return errors;
}

const TOKEN_FIELDS = [
  ['context_window', '模型上下文窗口（Token）'],
  ['max_total_tokens', '最大上下文令牌数'],
  ['max_completion_tokens', '最大输出令牌数']
];

function channelBaseline(channel) {
  return {
    name: channel?.name || '',
    provider: normalizeProvider(channel?.provider),
    base_url: channel?.base_url || '',
    api_key: channel?.api_key || '',
    model: channel?.model || '',
    image_input: channel?.image_input || '',
    context_profile: channel?.context_profile || '',
    context_window: channel?.context_window > 0 ? String(channel.context_window) : '',
    max_total_tokens: channel?.max_total_tokens ? String(channel.max_total_tokens) : '',
    max_completion_tokens: channel?.max_completion_tokens ? String(channel.max_completion_tokens) : '',
    headers: channel?.headers ? JSON.stringify(channel.headers, null, 2) : ''
  };
}

export function ModelsSection({ focus }) {
  const { hasPermission } = useAuth();
  const canRead = hasPermission('config:read');
  const canWrite = hasPermission('config:write');
  const config = useLoader(
    () => api.get('/config', { include_tools: 0 }), [canRead], { skip: !canRead });
  const visionRef = useRef(null);
  const [toolsDirty, setToolsDirty] = useState(false);
  useDirtyGuard(toolsDirty, '工具开关');

  useEffect(() => {
    if (focus === 'vision' && config.data && visionRef.current) {
      visionRef.current.scrollIntoView({ behavior: 'smooth', block: 'start' });
    }
  }, [focus, config.data]);

  if (!canRead) return <PermissionGate permission="config:read" label="读取模型与工具配置" />;
  return (
    <div>
      <SectionState resource={config}>
        {config.data ? (
          <>
            <ChannelPanel config={config.data} canWrite={canWrite} reloadConfig={config.reload} />
            <div ref={visionRef} className="pgb-sec">
              <VisionPanel config={config.data} canWrite={canWrite}
                reloadConfig={config.reload} focused={focus === 'vision'} />
            </div>
          </>
        ) : null}
      </SectionState>
      <div className="pgb-sec">
        <ToolsPanel canWrite={canWrite} title="工具开关" onDirtyChange={setToolsDirty} />
      </div>
    </div>
  );
}

function ChannelPanel({ config, canWrite, reloadConfig }) {
  const toast = useToast();
  const channels = config.ai?.channels || {};
  const channelIds = Object.keys(channels);
  const legacy = channelIds.length === 0;
  const defaultId = config.ai?.default_channel || '';
  const [selectedId, setSelectedId] = useState(null); // null=默认/首个，'__new__'=新建
  const [newChannelId, setNewChannelId] = useState('');
  const [draft, setDraft] = useState({});
  const [probe, setProbe] = useState(null);
  const [busy, setBusy] = useState('');
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState(null);
  const [applyPending, setApplyPending] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [touched, setTouched] = useState(false);

  const creating = selectedId === '__new__';
  const channelId = creating ? '' : (selectedId ?? (defaultId || channelIds[0] || ''));
  const savedChannel = legacy ? (config.openai || {}) : (channels[channelId] || {});
  const baseline = useMemo(() => channelBaseline(savedChannel),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [JSON.stringify(savedChannel)]);
  const form = { ...baseline, ...draft };
  const fieldErrors = validateChannelForm(form, { requireModel: creating });
  const dirty = Object.keys(draft).length > 0;
  const locked = !canWrite || saving || Boolean(busy);
  useDirtyGuard(dirty || (creating && Boolean(newChannelId.trim())), '模型通道');
  const [pendingChannel, setPendingChannel] = useState(null); // {id|null} null=取消新建
  const requestChannel = next => {
    if (dirty || (creating && newChannelId.trim())) {
      setPendingChannel({ id: next }); return;
    }
    setSelectedId(next);
  };

  const update = (key, value) => {
    setProbe(null);
    setDraft(prev => {
      const next = { ...prev };
      if (value === baseline[key]) delete next[key];
      else next[key] = value;
      return next;
    });
  };

  const failoverList = Array.isArray(config.multi_agent?.model_failover_channels)
    ? config.multi_agent.model_failover_channels : [];
  const deleteHint = creating || legacy ? '当前通道不可删除'
    : channelId === defaultId ? '默认通道不可删除，请先切换默认通道'
      : failoverList.includes(channelId) ? '该通道已用于模型故障切换，请先从备用链移除'
        : config.vision?.channel_id === channelId ? '该通道已用于视觉分析，请先切换视觉通道'
          : '';

  const probeBody = () => ({
    provider: form.provider,
    channel_id: creating || legacy ? undefined : channelId,
    credential_scope: creating ? 'new_channel' : legacy ? 'openai' : undefined,
    base_url: form.base_url, api_key: form.api_key, model: form.model,
    headers: parseHeaders(form.headers, true),
    context_window: numOr0(form.context_window) || undefined,
    max_total_tokens: numOr0(form.max_total_tokens) ?? 0,
    max_completion_tokens: numOr0(form.max_completion_tokens) ?? 0,
    context_profile: form.context_profile
  });

  function parseHeaders(text, silent = false) {
    if (!String(text || '').trim()) return undefined;
    try {
      const parsed = JSON.parse(text);
      if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) throw new Error('bad');
      return parsed;
    } catch {
      if (silent) return undefined;
      throw new Error('自定义请求头必须是 JSON 对象。');
    }
  }

  const runProbe = async (key, path, body) => {
    const fieldErrors = validateChannelForm(form, { requireModel: key === 'test' });
    if (Object.keys(fieldErrors).length) {
      setTouched(true);
      focusFirstInvalid();
      setProbe({ key, error: new Error(Object.values(fieldErrors)[0]) });
      return;
    }
    setBusy(key); setProbe(null);
    const startedAt = Date.now();
    try {
      const payload = await api.post(path, body);
      setProbe({ key, payload, elapsedMs: Date.now() - startedAt });
      if ((key === 'context' || key === 'test') && payload?.success
        && Number.isSafeInteger(payload.context_window) && payload.context_window > 0
        && !form.context_window) {
        update('context_window', String(payload.context_window));
      }
    } catch (err) { setProbe({ key, error: err, elapsedMs: Date.now() - startedAt }); }
    finally { setBusy(''); }
  };

  const save = async (makeDefault = false) => {
    setError(null);
    setTouched(true);
    if (Object.keys(fieldErrors).length) {
      setError(new Error(Object.values(fieldErrors)[0]));
      focusFirstInvalid();
      return;
    }
    const targetId = creating ? newChannelId.trim() : legacy ? '' : channelId;
    if (creating) {
      if (!/^[a-z0-9]+(-[a-z0-9]+)*$/.test(targetId)) {
        setError(new Error('通道 ID 只能包含小写字母、数字和连字符。'));
        return;
      }
      if (Object.hasOwn(channels, targetId)) {
        setError(new Error('该通道 ID 已存在。'));
        return;
      }
      if (!form.model.trim()) { setError(new Error('请填写模型名称。')); return; }
    }
    for (const [key, label] of TOKEN_FIELDS) {
      if (numOr0(form[key]) === null) {
        setError(new Error(`${label}请输入非负整数。`)); focusFirstInvalid(); return;
      }
    }
    let headers;
    try { headers = parseHeaders(form.headers); }
    catch (err) { setError(err); focusFirstInvalid(); return; }

    const changes = { ...draft };
    for (const [key] of TOKEN_FIELDS) {
      if (Object.hasOwn(changes, key)) changes[key] = numOr0(form[key]) ?? 0;
    }
    if (Object.hasOwn(changes, 'headers')) changes.headers = headers;
    if (creating) {
      // 新建时提交完整表单（草稿可能为空）
      Object.assign(changes, {
        name: form.name, provider: form.provider, base_url: form.base_url,
        api_key: form.api_key, model: form.model, image_input: form.image_input,
        context_profile: form.context_profile,
        context_window: numOr0(form.context_window) ?? 0,
        max_total_tokens: numOr0(form.max_total_tokens) ?? 0,
        max_completion_tokens: numOr0(form.max_completion_tokens) ?? 0,
        headers
      });
    }
    setSaving(true);
    try {
      await api.put('/config', {
        ai_channel: {
          channel_id: targetId, make_default: makeDefault,
          ...(creating ? { create: true, provider: form.provider } : {}),
          ...changes
        }
      });
      const applied = await applyConfig(toast,
        makeDefault ? '已设为默认通道' : '通道已保存并应用');
      setApplyPending(!applied);
      setDraft({});
      if (creating) { setSelectedId(targetId); setNewChannelId(''); }
      await reloadConfig();
    } catch (err) { setError(err); }
    finally { setSaving(false); }
  };

  const deleteChannel = async () => {
    setBusy('delete');
    try {
      await api.put('/config', { ai_channel: { channel_id: channelId, delete: true } });
      const applied = await applyConfig(toast, '通道已删除');
      setApplyPending(!applied);
      setConfirmDelete(false);
      setSelectedId(null);
      await reloadConfig();
    } catch (err) { setError(err); }
    finally { setBusy(''); }
  };

  const listedModels = probe?.key === 'list' && Array.isArray(probe.payload?.models)
    ? probe.payload.models : [];

  return (
    <Card title="模型通道与连接测试" extra={(
      <Toolbar>
        {canWrite && !creating ? (
          <Button size="sm" icon="plus" disabled={locked}
            onClick={() => { setNewChannelId(''); requestChannel('__new__'); }}>新建通道</Button>
        ) : null}
        {creating ? (
          <Button size="sm" disabled={locked} onClick={() => requestChannel(null)}>取消新建</Button>
        ) : null}
        {dirty && !creating ? (
          <Button size="sm" disabled={locked} onClick={() => setDraft({})}>撤销修改</Button>
        ) : null}
      </Toolbar>
    )}>
      <div>
        <p className="muted small">
          保存后应用所选通道的设置；API Key 显示 ******** 时沿用已保存的密钥。
          {!canWrite ? '当前账号无 config:write 权限，为只读。' : ''}
        </p>
        {error ? <Alert tone="error">{errorMessage(error)}</Alert> : null}
        <ApplyRetry pending={applyPending} busy={saving}
          onRetry={async () => setApplyPending(!(await applyConfig(toast, '配置已成功应用')))} />

        <div className="form-grid">
          {creating ? (
            <Field label="新通道 ID" required hint="小写字母、数字和连字符。"
              error={touched && newChannelId && !/^[a-z0-9]+(-[a-z0-9]+)*$/.test(newChannelId.trim())
                ? '通道 ID 只能包含小写字母、数字和连字符，且不能以连字符开头或结尾。'
                : touched && !newChannelId.trim() ? '通道 ID 为必填项。' : undefined}>
              <Input value={newChannelId} disabled={locked} placeholder="例如：claude-main"
                invalid={Boolean(touched && !/^[a-z0-9]+(-[a-z0-9]+)*$/.test(newChannelId.trim()))}
                onBlur={() => setTouched(true)}
                onChange={e => setNewChannelId(e.target.value)} />
            </Field>
          ) : (
            <Field label="AI 通道">
              <Select value={channelId} disabled={locked || legacy} aria-label="AI 通道"
                onChange={e => requestChannel(e.target.value)}
                options={legacy
                  ? [{ value: '', label: `主通道（旧版配置）${config.openai?.model ? ` · ${config.openai.model}` : ''}` }]
                  : channelIds.map(id => ({
                    value: id,
                    label: `${channels[id]?.name || id}${id === defaultId ? '（默认）' : ''} · ${channels[id]?.model || '未填模型'}`
                  }))} />
            </Field>
          )}
          <Field label="服务商">
            <Select value={form.provider} disabled={locked}
              onChange={e => update('provider', e.target.value)}
              options={PROVIDER_OPTIONS.some(o => o.value === form.provider)
                ? PROVIDER_OPTIONS
                : [...PROVIDER_OPTIONS, { value: form.provider, label: form.provider }]} />
          </Field>
          <Field label="接口地址（Base URL）"
            hint="留空使用服务商默认地址；填写时须为 http(s) URL。"
            error={touched ? fieldErrors.base_url : undefined}>
            <Input value={form.base_url} disabled={locked} placeholder="https://api.openai.com/v1"
              invalid={Boolean(touched && fieldErrors.base_url)}
              onBlur={() => setTouched(true)}
              onChange={e => update('base_url', e.target.value)} />
          </Field>
          <Field label="模型" required={creating}
            hint={creating ? '新建通道必填。' : undefined}
            error={touched ? fieldErrors.model : undefined}>
            <Input value={form.model} disabled={locked} placeholder="gpt-4o-mini"
              invalid={Boolean(touched && fieldErrors.model)}
              onBlur={() => setTouched(true)}
              onChange={e => update('model', e.target.value)} />
          </Field>
          <Field label="通道名称">
            <Input value={form.name} disabled={locked} placeholder={creating ? newChannelId : channelId}
              onChange={e => update('name', e.target.value)} />
          </Field>
          <Field label="API Key">
            <Input type="password" autoComplete="new-password" value={form.api_key} disabled={locked}
              onChange={e => update('api_key', e.target.value)} />
          </Field>
          <Field label="上下文配置">
            <Select value={form.context_profile} disabled={locked}
              onChange={e => update('context_profile', e.target.value)}
              options={CONTEXT_PROFILES.map(([value, label]) => ({ value, label }))} />
          </Field>
          <Field label="图片输入">
            <Select value={form.image_input} disabled={locked}
              onChange={e => update('image_input', e.target.value)}
              options={[
                { value: '', label: '自动判断' },
                { value: 'enabled', label: '原生支持图片' },
                { value: 'disabled', label: '关闭图片输入' }
              ]} />
          </Field>
          {TOKEN_FIELDS.map(([key, label]) => (
            <Field key={key} label={label}
              error={touched && numOr0(form[key]) === null ? '请输入非负整数。' : undefined}>
              <Input type="number" min="0" step="1" value={form[key]} disabled={locked}
                invalid={Boolean(touched && numOr0(form[key]) === null)}
                placeholder={key === 'context_window' ? '留空自动探测' : '0 表示不限制'}
                onBlur={() => setTouched(true)}
                onChange={e => update(key, e.target.value)} />
            </Field>
          ))}
        </div>
        <Field label="自定义请求头（JSON，可选）"
          error={touched && form.headers.trim() && (() => { try { const v = JSON.parse(form.headers); return !v || typeof v !== 'object' || Array.isArray(v); } catch { return true; } })()
            ? '自定义请求头必须是 JSON 对象。' : undefined}>
          <Textarea code rows={3} value={form.headers} disabled={locked}
            invalid={Boolean(touched && form.headers.trim() && (() => { try { const v = JSON.parse(form.headers); return !v || typeof v !== 'object' || Array.isArray(v); } catch { return true; } })())}
            onBlur={() => setTouched(true)}
            placeholder={'{"X-Custom-Header": "value"}'}
            onChange={e => update('headers', e.target.value)} />
        </Field>

        <Toolbar>
          <Button size="sm" loading={busy === 'test'} disabled={locked}
            onClick={() => runProbe('test', '/config/test-openai', probeBody())}>连接测试</Button>
          <Button size="sm" loading={busy === 'context'} disabled={locked}
            onClick={() => runProbe('context', '/config/detect-context', probeBody())}>探测上下文窗口</Button>
          <Button size="sm" loading={busy === 'list'} disabled={locked}
            onClick={() => runProbe('list', '/config/list-models', {
              provider: form.provider,
              credential_scope: creating ? 'new_channel' : legacy ? 'openai' : undefined,
              channel_id: creating || legacy ? undefined : channelId,
              base_url: form.base_url, api_key: form.api_key
            })}>获取模型列表</Button>
          <Toolbar.Spacer />
          {!creating && !legacy && channelId !== defaultId ? (
            <Button size="sm" disabled={locked} loading={saving} onClick={() => save(true)}>设为默认</Button>
          ) : null}
          {!creating && !legacy ? (
            <Button size="sm" variant="danger" disabled={locked || Boolean(deleteHint)}
              title={deleteHint} onClick={() => setConfirmDelete(true)}>删除通道</Button>
          ) : null}
          <Button size="sm" variant="primary" loading={saving}
            disabled={locked || (!dirty && !creating)} onClick={() => save(false)}>
            {creating ? '创建通道' : '保存通道'}
          </Button>
        </Toolbar>
        {deleteHint && !creating && !legacy ? <p className="muted small">{deleteHint}。</p> : null}
        {probe ? <div style={{ marginTop: 12 }}><ProbeResult probe={probe} /></div> : null}
        {listedModels.length ? (
          <Field label="从模型列表选择">
            <Select value={listedModels.includes(form.model) ? form.model : ''}
              placeholder="请选择模型" disabled={locked}
              options={listedModels.map(id => ({ value: id, label: id }))}
              onChange={e => update('model', e.target.value)} />
          </Field>
        ) : null}
      </div>

      <FailoverPanel config={config} canWrite={canWrite} reloadConfig={reloadConfig} />
      <AuditModelPanel config={config} canWrite={canWrite} reloadConfig={reloadConfig} />

      <Confirm open={Boolean(pendingChannel)} danger title="放弃未保存的修改？"
        message="当前通道有未保存的修改，切换通道将丢失这些修改。确定切换吗？"
        confirmLabel="放弃修改并切换"
        onCancel={() => setPendingChannel(null)}
        onConfirm={() => { setSelectedId(pendingChannel.id); setPendingChannel(null); }} />
      <Confirm open={confirmDelete} danger title="删除模型通道"
        message={`确定删除通道「${savedChannel.name || channelId}」吗？`}
        confirmLabel="删除" loading={busy === 'delete'}
        onCancel={() => setConfirmDelete(false)} onConfirm={deleteChannel} />
    </Card>
  );
}

function FailoverPanel({ config, canWrite, reloadConfig }) {
  const toast = useToast();
  const channels = config.ai?.channels || {};
  const savedList = Array.isArray(config.multi_agent?.model_failover_channels)
    ? config.multi_agent.model_failover_channels.map(s => String(s).trim()).filter(Boolean) : [];
  const savedRetries = String(Math.max(0, Number(config.multi_agent?.model_failover_max_retries) || 0));
  const [draftList, setDraftList] = useState(null);
  const [draftRetries, setDraftRetries] = useState(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState(null);
  const [applyPending, setApplyPending] = useState(false);

  const list = draftList ?? savedList;
  const retries = draftRetries ?? savedRetries;
  const dirty = (draftList !== null && draftList.join('\n') !== savedList.join('\n'))
    || (draftRetries !== null && draftRetries !== savedRetries);
  const locked = !canWrite || saving;
  useDirtyGuard(dirty, '模型故障切换');
  const [retriesTouched, setRetriesTouched] = useState(false);

  const toggle = (id, checked) => setDraftList(prev => {
    const current = prev ?? savedList;
    return checked ? [...current, id] : current.filter(x => x !== id);
  });

  const save = async () => {
    if (numOr0(retries) === null) {
      setRetriesTouched(true);
      setError(new Error('最大切换次数请输入非负整数。'));
      focusFirstInvalid();
      return;
    }
    setSaving(true); setError(null);
    try {
      await api.put('/config', {
        multi_agent: {
          model_failover_channels: list,
          model_failover_max_retries: numOr0(retries) ?? 0
        }
      });
      setDraftList(null); setDraftRetries(null);
      setApplyPending(!(await applyConfig(toast, '备用模型故障切换链已保存')));
      await reloadConfig();
    } catch (err) { setError(err); }
    finally { setSaving(false); }
  };

  return (
    <div className="pgb-subsec">
      <h4 style={{ margin: '8px 0' }}>模型故障切换（备用链）</h4>
      <p className="muted small">
        主通道失败时按勾选顺序切换到备用通道。
        {savedList.length ? `当前链：${savedList.map(id => channels[id]?.name || id).join(' → ')}` : '当前未配置备用链。'}
      </p>
      {error ? <Alert tone="error">{errorMessage(error)}</Alert> : null}
      <ApplyRetry pending={applyPending} busy={saving}
        onRetry={async () => setApplyPending(!(await applyConfig(toast, '配置已成功应用')))} />
      <div style={{ display: 'flex', gap: 14, flexWrap: 'wrap', margin: '10px 0' }}>
        {Object.keys(channels).length ? Object.keys(channels).map(id => (
          <Checkbox key={id} checked={list.includes(id)} disabled={locked}
            onChange={checked => toggle(id, checked)}
            label={`${channels[id]?.name || id}${list.includes(id) ? `（第 ${list.indexOf(id) + 1} 顺位）` : ''}`} />
        )) : <span className="muted small">暂无已保存通道可作为备用。</span>}
      </div>
      <Toolbar>
        <Field label="最大切换次数"
          error={retriesTouched && numOr0(retries) === null ? '请输入非负整数。' : undefined}>
          <Input type="number" min="0" step="1" value={retries} disabled={locked} style={{ width: 140 }}
            invalid={Boolean(retriesTouched && numOr0(retries) === null)}
            onBlur={() => setRetriesTouched(true)}
            onChange={e => setDraftRetries(e.target.value)} />
        </Field>
        <Button size="sm" variant="primary" loading={saving} disabled={locked || !dirty} onClick={save}>
          保存备用链
        </Button>
        {dirty ? (
          <Button size="sm" disabled={locked}
            onClick={() => { setDraftList(null); setDraftRetries(null); }}>撤销修改</Button>
        ) : null}
      </Toolbar>
    </div>
  );
}

function AuditModelPanel({ config, canWrite, reloadConfig }) {
  const toast = useToast();
  const auditModel = config.hitl?.audit_model || {};
  const rawBackend = String(config.hitl?.audit_backend || '').trim().toLowerCase();
  const baseline = {
    audit_backend: ['typesafe', 'jev', 'type-safe', 'typesafe-ai'].includes(rawBackend)
      ? 'typesafe' : 'openai',
    provider: auditModel.provider ? normalizeProvider(auditModel.provider) : '',
    base_url: auditModel.base_url || '',
    api_key: auditModel.api_key || '',
    model: auditModel.model || ''
  };
  const [draft, setDraft] = useState({});
  const [probe, setProbe] = useState(null);
  const [busy, setBusy] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState(null);
  const [applyPending, setApplyPending] = useState(false);
  const form = { ...baseline, ...draft };
  const dirty = Object.entries(draft).some(([k, v]) => (v ?? '') !== (baseline[k] ?? ''));
  const locked = !canWrite || saving || busy;
  useDirtyGuard(dirty, 'HITL 审计模型');
  const [touched, setTouched] = useState(false);
  const urlError = validateChannelForm({ base_url: form.base_url }).base_url;
  const typeSafe = form.audit_backend === 'typesafe';

  const update = (key, value) => {
    setProbe(null);
    setDraft(prev => {
      const next = { ...prev };
      if (value === baseline[key]) delete next[key];
      else next[key] = value;
      return next;
    });
  };

  const save = async () => {
    setTouched(true);
    if (urlError) { setError(new Error(urlError)); focusFirstInvalid(); return; }
    setSaving(true); setError(null);
    try {
      await api.put('/config', { hitl_audit_model: draft });
      setDraft({});
      setApplyPending(!(await applyConfig(toast, '审计模型已保存')));
      await reloadConfig();
    } catch (err) { setError(err); }
    finally { setSaving(false); }
  };

  const test = async () => {
    setBusy(true); setProbe(null);
    try {
      const body = {
        base_url: form.base_url, api_key: form.api_key, model: form.model,
        ...(Object.hasOwn(draft, 'audit_backend') ? { audit_backend: form.audit_backend } : {}),
        ...(Object.hasOwn(draft, 'provider') ? { provider: form.provider } : {}),
        ...(baseline.api_key !== '' && form.api_key === '' ? { clear_api_key: true } : {})
      };
      const startedAt = Date.now();
      const payload = await api.post('/config/test-audit-model', body);
      setProbe({ payload, elapsedMs: Date.now() - startedAt });
    } catch (err) { setProbe({ error: err }); }
    finally { setBusy(false); }
  };

  return (
    <div className="pgb-subsec">
      <h4 style={{ margin: '8px 0' }}>HITL 审计模型</h4>
      <p className="muted small">人工审批的自动审计所用模型；留空继承主模型。</p>
      {error ? <Alert tone="error">{errorMessage(error)}</Alert> : null}
      <ApplyRetry pending={applyPending} busy={saving}
        onRetry={async () => setApplyPending(!(await applyConfig(toast, '配置已成功应用')))} />
      <div className="form-grid">
        <Field label="审计后端">
          <Select value={form.audit_backend} disabled={locked}
            onChange={e => update('audit_backend', e.target.value)}
            options={[
              { value: 'openai', label: '对话模型' },
              { value: 'typesafe', label: 'TypeSafe / Jev' }
            ]} />
        </Field>
        <Field label="服务商">
          <Select value={form.provider} disabled={locked}
            onChange={e => update('provider', e.target.value)}
            options={[{ value: '', label: '继承主模型' }, ...PROVIDER_OPTIONS]} />
        </Field>
        <Field label="接口地址" error={touched ? urlError : undefined}>
          <Input value={form.base_url} disabled={locked}
            invalid={Boolean(touched && urlError)}
            onBlur={() => setTouched(true)}
            placeholder={typeSafe ? 'https://api.typesafe.ai' : config.openai?.base_url || 'https://api.openai.com/v1'}
            onChange={e => update('base_url', e.target.value)} />
        </Field>
        <Field label="模型">
          <Input value={form.model} disabled={locked}
            onChange={e => update('model', e.target.value)} />
        </Field>
        <Field label="API Key">
          <Input type="password" autoComplete="new-password" value={form.api_key} disabled={locked}
            onChange={e => update('api_key', e.target.value)} />
        </Field>
      </div>
      <Toolbar>
        <Button size="sm" loading={busy} disabled={locked} onClick={test}>连接测试</Button>
        <Button size="sm" variant="primary" loading={saving} disabled={locked || !dirty} onClick={save}>
          保存审计模型
        </Button>
        {dirty ? <Button size="sm" disabled={locked} onClick={() => setDraft({})}>撤销修改</Button> : null}
      </Toolbar>
      {probe ? <div style={{ marginTop: 12 }}><ProbeResult probe={probe} /></div> : null}
    </div>
  );
}

const VISION_NUM_FIELDS = [
  ['timeout_seconds', '超时（秒）'], ['max_image_bytes', '原始文件上限（字节）'],
  ['max_dimension', '长边缩放像素'], ['jpeg_quality', 'JPEG 质量（0–100）'],
  ['max_payload_bytes', '送 API 体积上限（字节）'],
  ['skip_preprocess_below_bytes', '低于该字节可原图直传']
];

function VisionPanel({ config, canWrite, reloadConfig, focused }) {
  const toast = useToast();
  const vision = config.vision || {};
  const channels = config.ai?.channels || {};
  const baseline = {
    enabled: Boolean(vision.enabled),
    channel_id: String(vision.channel_id || '').trim(),
    provider: vision.provider ? normalizeProvider(vision.provider) : '',
    base_url: vision.base_url || '', api_key: vision.api_key || '',
    model: vision.model || '', detail: vision.detail || '',
    timeout_seconds: vision.timeout_seconds > 0 ? String(vision.timeout_seconds) : '',
    max_image_bytes: vision.max_image_bytes > 0 ? String(vision.max_image_bytes) : '',
    max_dimension: vision.max_dimension > 0 ? String(vision.max_dimension) : '',
    jpeg_quality: vision.jpeg_quality > 0 ? String(vision.jpeg_quality) : '',
    max_payload_bytes: vision.max_payload_bytes > 0 ? String(vision.max_payload_bytes) : '',
    skip_preprocess_below_bytes: vision.skip_preprocess_below_bytes != null
      ? String(vision.skip_preprocess_below_bytes) : ''
  };
  const [draft, setDraft] = useState({});
  const [probe, setProbe] = useState(null);
  const [busy, setBusy] = useState('');
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState(null);
  const [applyPending, setApplyPending] = useState(false);
  const form = { ...baseline, ...draft };
  const dirty = Object.keys(draft).length > 0;
  const locked = !canWrite || saving || Boolean(busy);
  useDirtyGuard(dirty, '视觉分析模型');
  const [touched, setTouched] = useState(false);
  const channelMissing = Boolean(form.channel_id) && !channels[form.channel_id];
  const inheritedChannel = form.channel_id ? channels[form.channel_id] : null;
  const effectiveModel = form.model.trim() || inheritedChannel?.model || '';

  const update = (key, value) => {
    setProbe(null);
    setDraft(prev => {
      const next = { ...prev };
      if (value === baseline[key]) delete next[key];
      else next[key] = value;
      return next;
    });
  };

  const buildPayload = () => {
    const nums = {};
    for (const [key, label] of VISION_NUM_FIELDS) {
      const n = numOr0(form[key]);
      if (n === null) throw new Error(`${label}请输入非负整数。`);
      nums[key] = n;
    }
    if (nums.jpeg_quality > 100) throw new Error('JPEG 质量须在 0–100 之间。');
    return {
      enabled: Boolean(form.enabled), channel_id: form.channel_id.trim(),
      provider: form.provider.trim(), base_url: form.base_url.trim(),
      api_key: form.api_key, model: form.model.trim(), detail: form.detail.trim(),
      ...nums
    };
  };

  const save = async () => {
    setError(null);
    setTouched(true);
    if (channelMissing) {
      setError(new Error('视觉分析所选模型通道不存在，请重新选择通道。'));
      return;
    }
    if (form.enabled && !effectiveModel) {
      setError(new Error('启用视觉分析时请填写视觉模型名称，或选择已配置模型的 AI 通道。'));
      return;
    }
    let payload;
    try { payload = buildPayload(); }
    catch (err) { setError(err); focusFirstInvalid(); return; }
    setSaving(true);
    try {
      await api.put('/config', { vision: payload });
      setDraft({});
      setApplyPending(!(await applyConfig(toast, '视觉模型配置已保存并应用')));
      await reloadConfig();
    } catch (err) { setError(err); }
    finally { setSaving(false); }
  };

  const runProbe = async (key, path, body) => {
    setBusy(key); setProbe(null);
    const startedAt = Date.now();
    try {
      const payload = await api.post(path, body);
      setProbe({ key, payload, elapsedMs: Date.now() - startedAt });
    } catch (err) {
      setProbe({ key, error: err, elapsedMs: Date.now() - startedAt });
    }
    finally { setBusy(''); }
  };

  const probeBody = () => ({
    channel_id: form.channel_id || undefined,
    vision: {
      enabled: form.enabled, channel_id: form.channel_id, provider: form.provider,
      base_url: form.base_url, api_key: form.api_key, model: form.model, detail: form.detail
    },
    openai: {
      provider: form.provider || inheritedChannel?.provider || config.openai?.provider,
      base_url: form.base_url || inheritedChannel?.base_url || config.openai?.base_url,
      api_key: form.api_key || inheritedChannel?.api_key || config.openai?.api_key,
      model: effectiveModel
    }
  });

  const listedModels = probe?.key === 'list' && Array.isArray(probe.payload?.models)
    ? probe.payload.models : [];

  return (
    <Card title="视觉分析模型" extra={(
      <Tag tone={form.enabled ? 'success' : 'neutral'}>{form.enabled ? '已启用' : '未启用'}</Tag>
    )} style={focused ? { background: 'var(--brand-soft)', borderRadius: 'var(--radius-xl)', padding: '20px 22px', marginInline: -22 } : undefined}>
      <div>
        {error ? <Alert tone="error">{errorMessage(error)}</Alert> : null}
        <ApplyRetry pending={applyPending} busy={saving}
          onRetry={async () => setApplyPending(!(await applyConfig(toast, '配置已成功应用')))} />
        <Field label="启用视觉分析">
          <Switch checked={form.enabled} disabled={locked}
            ariaLabel="启用视觉分析"
            label={form.enabled ? '已启用' : '已停用'}
            onChange={v => update('enabled', v)} />
        </Field>
        <div className="form-grid">
          <Field label="复用模型通道" hint="选择后可继承该通道的地址与密钥。">
            <Select value={form.channel_id} disabled={locked} placeholder="不复用，独立配置"
              onChange={e => update('channel_id', e.target.value)}
              options={Object.keys(channels).map(id => ({
                value: id, label: `${channels[id]?.name || id} · ${channels[id]?.model || ''}`
              }))} />
          </Field>
          <Field label="视觉模型" required={form.enabled}
            error={touched && form.enabled && !effectiveModel
              ? '启用视觉分析时请填写视觉模型，或选择已配置模型的通道。' : undefined}>
            <Input value={form.model} disabled={locked}
              invalid={Boolean(touched && form.enabled && !effectiveModel)}
              onBlur={() => setTouched(true)}
              placeholder={inheritedChannel?.model || '例如：gpt-4o'}
              onChange={e => update('model', e.target.value)} />
          </Field>
          <Field label="服务商">
            <Select value={form.provider} disabled={locked}
              onChange={e => update('provider', e.target.value)}
              options={[{ value: '', label: '继承通道 / 主模型' }, ...PROVIDER_OPTIONS]} />
          </Field>
          <Field label="接口地址">
            <Input value={form.base_url} disabled={locked}
              placeholder={inheritedChannel?.base_url || 'https://api.openai.com/v1'}
              onChange={e => update('base_url', e.target.value)} />
          </Field>
          <Field label="API Key">
            <Input type="password" autoComplete="new-password" value={form.api_key} disabled={locked}
              onChange={e => update('api_key', e.target.value)} />
          </Field>
          <Field label="细节等级（detail）">
            <Select value={form.detail} disabled={locked}
              onChange={e => update('detail', e.target.value)}
              options={[
                { value: '', label: '自动' }, { value: 'low', label: '低' },
                { value: 'high', label: '高' }, { value: 'original', label: '原图' }
              ]} />
          </Field>
          {VISION_NUM_FIELDS.map(([key, label]) => {
            const bad = numOr0(form[key]) === null
              || (key === 'jpeg_quality' && numOr0(form[key]) > 100);
            return (
              <Field key={key} label={label}
                error={touched && bad
                  ? (key === 'jpeg_quality' ? '须为 0–100 的整数。' : '请输入非负整数。')
                  : undefined}>
                <Input type="number" min="0" step="1"
                  max={key === 'jpeg_quality' ? '100' : undefined}
                  value={form[key]} disabled={locked}
                  invalid={Boolean(touched && bad)}
                  placeholder="留空使用系统默认值"
                  onBlur={() => setTouched(true)}
                  onChange={e => update(key, e.target.value)} />
              </Field>
            );
          })}
        </div>
        {channelMissing ? <Alert tone="warning">所选通道不存在，请重新选择。</Alert> : null}
        <Toolbar>
          <Button size="sm" loading={busy === 'vision'} disabled={locked}
            onClick={() => runProbe('vision', '/config/test-vision', probeBody())}>连接测试</Button>
          <Button size="sm" loading={busy === 'list'} disabled={locked}
            onClick={() => runProbe('list', '/config/list-models', {
              provider: form.provider || inheritedChannel?.provider || 'openai_compatible',
              credential_scope: form.api_key ? undefined : 'vision',
              channel_id: form.channel_id || undefined,
              base_url: form.base_url || inheritedChannel?.base_url,
              api_key: form.api_key || inheritedChannel?.api_key
            })}>获取模型列表</Button>
          <Toolbar.Spacer />
          {dirty ? <Button size="sm" disabled={locked} onClick={() => setDraft({})}>撤销修改</Button> : null}
          <Button size="sm" variant="primary" loading={saving} disabled={locked || !dirty} onClick={save}>
            保存视觉配置
          </Button>
        </Toolbar>
        {probe ? <div style={{ marginTop: 12 }}><ProbeResult probe={probe} modelLabel="视觉模型" /></div> : null}
        {listedModels.length ? (
          <Field label="从模型列表选择">
            <Select value={listedModels.includes(form.model) ? form.model : ''} placeholder="请选择模型"
              disabled={locked} options={listedModels.map(id => ({ value: id, label: id }))}
              onChange={e => update('model', e.target.value)} />
          </Field>
        ) : null}
        <p className="muted small">当前生效模型：{effectiveModel || '—'}；图片预处理参数留空使用系统默认值。</p>
      </div>
    </Card>
  );
}
