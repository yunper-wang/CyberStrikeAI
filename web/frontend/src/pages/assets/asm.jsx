import { useEffect, useMemo, useState } from 'react';
import { api, errorMessage } from '../../lib/http.js';
import { useAuth } from '../../lib/auth.jsx';
import { formatNumber, formatTime } from '../../lib/format.js';
import {
  Alert, Button, Card, Checkbox, Confirm, Drawer, Empty, ErrorState, Field,
  Input, JsonView, SearchInput, Select, SkeletonRows, Switch, Table, Tabs, Tag,
  Textarea, Toolbar, useToast
} from '../../components/ui.jsx';
import { listOf, useResource } from './shared.jsx';
import { projectOptions, useProjects } from './library.jsx';

/**
 * ASM 扫描：资源（ARL/星环/ScopeSentry）CRUD/测试/预设模板校准、
 * 任务创建（按平台选项）/列表/详情（结果/同步/截图/导入资产漏洞）、
 * Agent 异步联动记录。深链接：?tab=asm&section=tasks|resources|continuations
 * &task=&project_id=&create=1&add_resource=1
 */

const enc = encodeURIComponent;
const PROVIDERS = {
  arl: { label: 'ARL / 灯塔', version: '2.6.3', presets: true },
  xingrin: { label: 'XingRin / 星环', version: 'v1.5.8', presets: false },
  scopesentry: { label: 'ScopeSentry', version: 'v1.9.3', presets: true }
};
const providerLabel = p => PROVIDERS[String(p || '').toLowerCase()]?.label || p || '未知平台';

const TASK_STATUS = {
  submitted: ['已提交', 'info'], running: ['运行中', 'info'],
  waiting: ['排队等待', 'warning'], scheduled: ['定时定义', 'info'],
  completed: ['已完成', 'success'], stopped: ['已停止', 'warning'],
  failed: ['失败', 'danger']
};
const SYNC_STATUS = {
  waiting: ['等待完成', 'neutral'], pending: ['待本地化', 'info'],
  syncing: ['本地化中', 'info'], completed: ['已本地化', 'success'],
  partial: ['部分完成', 'warning'], failed: ['同步失败', 'danger']
};
const CONTINUATION_STATUS = {
  waiting: ['等待扫描与本地化', 'info'], ready: ['就绪待投递', 'info'],
  queued: ['等待当前回合空闲', 'info'], running: ['正在续跑 Agent', 'info'],
  retry: ['等待重试', 'warning'], completed: ['已唤醒完成', 'success'],
  agent_consumed: ['Agent 已主动读取', 'success'],
  user_stopped: ['用户停止对话已取消', 'warning'],
  cancelled: ['扫描终止已取消', 'neutral'], failed: ['唤醒失败', 'danger']
};
function MetaTag({ map, value }) {
  const meta = map[String(value || '').toLowerCase()]
    || [value ? '未知状态' : '未知', 'neutral'];
  return <Tag tone={meta[1]} dot>{meta[0]}</Tag>;
}
const STAGE_LABELS = {
  queued: '排队中', pending: '待处理', running: '运行中', scanning: '扫描中',
  domain_brute: '子域爆破', port_scan: '端口扫描', site_identify: '站点识别',
  site_capture: '站点截图', nuclei_scan: 'Nuclei 扫描', syncing: '结果同步中',
  completed: '已完成', done: '已完成', failed: '已失败', stopped: '已停止'
};
const stageLabel = v => STAGE_LABELS[String(v || '').toLowerCase()]
  || (v ? '未知阶段' : '');
const TRIGGER_LABELS = {
  manual: '手动触发', agent: 'Agent 触发', schedule: '定时触发',
  scheduled: '定时触发', api: '接口触发', mcp: '工具调用触发',
  auto: '自动触发', system: '系统触发'
};
const triggerLabel = v => TRIGGER_LABELS[String(v || '').toLowerCase()]
  || (v ? '未知来源' : '—');
const SEVERITY_LABELS = {
  critical: '严重', high: '高危', medium: '中危', low: '低危',
  info: '提示', normal: '正常'
};
const severityLabel = v => SEVERITY_LABELS[String(v || '').toLowerCase()] || null;
const resourceStatus = item => {
  if (item.enabled === false) return ['已停用', 'neutral'];
  const key = String(item.status || '').toLowerCase();
  if (key === 'connected' || key === 'ok') return ['连接正常', 'success'];
  if (key === 'error' || key === 'failed') return ['连接异常', 'danger'];
  return ['未测试', 'neutral'];
};

export default function AsmScan({ query, patch }) {
  const { hasPermission } = useAuth();
  const canManage = hasPermission('mcp:write');
  const canImportAssets = hasPermission('asset:write');
  const canImportVulns = hasPermission('vulnerability:write');
  const projects = useProjects();
  const section = ['tasks', 'resources', 'continuations'].includes(query.section)
    ? query.section : 'tasks';
  const [createOpen, setCreateOpen] = useState(false);
  const [createResourceId, setCreateResourceId] = useState('');
  const [addResourceOpen, setAddResourceOpen] = useState(false);
  const [importState, setImportState] = useState(null); // {kind:'assets'|'vulns', task, itemKeys}

  const resourcesRes = useResource(() => api.get('/asm/resources'), []);
  const resources = listOf(resourcesRes.data, 'resources');

  /* 深链接 create=1 / add_resource=1（无管理权限时不自动打开） */
  useEffect(() => {
    if (query.create === '1') {
      if (canManage) { setCreateOpen(true); }
      patch({ create: null }, { replace: true });
    }
    if (query.add_resource === '1') {
      if (canManage) { setAddResourceOpen(true); patch({ section: 'resources' }, { replace: true }); }
      patch({ add_resource: null }, { replace: true });
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [query.create, query.add_resource, canManage]);

  const openTask = id => patch({ section: 'tasks', task: id || null });

  return (
    <div>
      <Tabs ariaLabel="ASM 页签"
        tabs={[
          { key: 'tasks', label: '扫描任务中心' },
          { key: 'resources', label: `资源与模板（${formatNumber(resources.length)}）` },
          { key: 'continuations', label: 'Agent 异步联动记录' }
        ]}
        value={section}
        onChange={key => patch({ section: key })}
      />
      <div style={{ marginTop: 16 }}>
        {section === 'tasks' ? (
          <TasksSection
            resources={resources} projects={projects}
            canManage={canManage}
            canImportAssets={canImportAssets} canImportVulns={canImportVulns}
            initialProjectId={query.project_id || ''}
            detailTaskId={query.task || ''}
            onOpenTask={openTask}
            onCreate={resourceId => { setCreateResourceId(resourceId || ''); setCreateOpen(true); }}
            onAddResource={() => { patch({ section: 'resources' }); setAddResourceOpen(true); }}
            onImport={(kind, task, itemKeys) => setImportState({ kind, task, itemKeys })}
          />
        ) : section === 'resources' ? (
          <ResourcesSection
            resourcesRes={resourcesRes} resources={resources}
            canManage={canManage}
            addOpen={addResourceOpen} setAddOpen={setAddResourceOpen}
            onCreateTask={resourceId => { setCreateResourceId(resourceId); setCreateOpen(true); }}
          />
        ) : (
          <ContinuationsSection />
        )}
      </div>

      {createOpen ? (
        <CreateTaskDrawer
          resources={resources} projects={projects}
          initialResourceId={createResourceId}
          initialProjectId={query.project_id || ''}
          onClose={() => setCreateOpen(false)}
          onGoAddResource={() => {
            setCreateOpen(false);
            patch({ section: 'resources' });
            setAddResourceOpen(true);
          }}
          onCreated={created => {
            setCreateOpen(false);
            if (created?.local_task_id) openTask(created.local_task_id);
            else patch({ section: 'tasks' });
          }}
        />
      ) : null}
      {importState ? (
        <ImportDrawer
          kind={importState.kind} task={importState.task}
          itemKeys={importState.itemKeys || []} projects={projects}
          onClose={() => setImportState(null)}
        />
      ) : null}
    </div>
  );
}

/* ================= 资源 ================= */

const EMPTY_RESOURCE = {
  name: '', provider: 'arl', base_url: '', auth_type: 'password', username: '',
  credential: '', verify_tls: false, enabled: true,
  behavior: 'auto', delivery_mode: 'after_turn', running_prompt: '', idle_prompt: ''
};

function ResourcesSection({ resourcesRes, resources, canManage, addOpen, setAddOpen, onCreateTask }) {
  const toast = useToast();
  const [editing, setEditing] = useState(null);
  const [templateResource, setTemplateResource] = useState(null);
  const [profileResource, setProfileResource] = useState(null);
  const [confirm, setConfirm] = useState(null);
  const [confirmLoading, setConfirmLoading] = useState(false);
  const [testingId, setTestingId] = useState('');

  const testResource = async item => {
    setTestingId(item.id);
    try {
      await api.post(`/asm/resources/${enc(item.id)}/test`);
      toast.success(`连接成功：${item.name}`);
      resourcesRes.reload(true);
    } catch (err) {
      toast.error(errorMessage(err, `连接测试失败：${item.name}`));
    } finally {
      setTestingId('');
    }
  };

  return (
    <Card title="ASM 资源" extra={canManage ? (
      <Button variant="primary" size="sm" icon="plus" onClick={() => setAddOpen(true)}>
        新增 ASM 资源
      </Button>
    ) : null}>
      {resourcesRes.error && !resourcesRes.loading ? (
        <ErrorState error={resourcesRes.error} onRetry={() => resourcesRes.reload()} />
      ) : (
        <Table
          columns={[
            {
              key: 'name', label: '资源', ellipsis: true, title: r => r.name || '',
              sortValue: r => r.name || '',
              render: r => (
                <span>
                  <strong title={r.name}>{r.name || '—'}</strong>
                  <div className="muted small" title={providerLabel(r.provider)}>
                    {providerLabel(r.provider)}
                    {PROVIDERS[String(r.provider || '').toLowerCase()]?.version
                      ? ` ${PROVIDERS[String(r.provider).toLowerCase()].version}` : ''}
                  </div>
                </span>
              )
            },
            {
              key: 'base_url', label: '服务地址', ellipsis: true,
              title: r => r.base_url || '', sortValue: r => r.base_url || '',
              render: r => (
                <span>
                  <span className="mono small" title={r.base_url}>{r.base_url || '—'}</span>
                  <div className="muted small ellipsis"
                    title={`${r.auth_type === 'api_key' ? 'API Key / Token' : '账号密码登录'}${r.username ? ` · ${r.username}` : ''} · ${r.verify_tls ? '校验 TLS' : '跳过 TLS 校验'}`}>
                    {r.auth_type === 'api_key' ? 'API Key / Token' : '账号密码登录'}
                    {r.username ? ` · ${r.username}` : ''}
                    {' · '}{r.verify_tls ? '校验 TLS' : '跳过 TLS 校验'}
                  </div>
                </span>
              )
            },
            {
              key: 'status', label: '状态', width: 120,
              render: r => {
                const [label, tone] = resourceStatus(r);
                return <Tag tone={tone} dot>{label}</Tag>;
              }
            }
          ]}
          rows={resources} rowKey={r => r.id} loading={resourcesRes.loading}
          emptyTitle="暂无 ASM 资源"
          emptyDescription="添加 ARL / 灯塔、星环或 ScopeSentry 资源后即可创建扫描任务。"
          emptyAction={canManage ? (
            <Button size="sm" variant="primary" icon="plus"
              onClick={() => setAddOpen(true)}>新增 ASM 资源</Button>
          ) : null}
          actions={r => (
            <>
              {canManage && r.enabled !== false ? (
                <Button variant="text" size="sm" onClick={() => onCreateTask(r.id)}>新建任务</Button>
              ) : null}
              <Button variant="text" size="sm" onClick={() => setProfileResource(r)}>
                任务画像
              </Button>
              {PROVIDERS[String(r.provider || '').toLowerCase()]?.presets ? (
                <Button variant="text" size="sm" onClick={() => setTemplateResource(r)}>预设模板</Button>
              ) : null}
              {canManage ? (
                <Button variant="text" size="sm" loading={testingId === r.id}
                  onClick={() => testResource(r)}>测试连接</Button>
              ) : null}
              {canManage ? (
                <Button variant="text" size="sm" onClick={() => setEditing(r)}>编辑</Button>
              ) : null}
              {canManage ? (
                <Button variant="text" size="sm" className="danger" onClick={() => setConfirm({
                  title: `删除 ASM 资源「${r.name}」`, confirmLabel: '删除', danger: true,
                  message: '删除资源不会删除已本地化的任务与结果。确定删除吗？',
                  run: async () => {
                    await api.del(`/asm/resources/${enc(r.id)}`);
                    toast.success('ASM 资源已删除');
                    resourcesRes.reload(true);
                  }
                })}>删除</Button>
              ) : null}
            </>
          )}
        />
      )}
      {addOpen || editing ? (
        <ResourceForm resource={editing}
          onClose={() => { setAddOpen(false); setEditing(null); }}
          onSaved={() => { setAddOpen(false); setEditing(null); resourcesRes.reload(true); }} />
      ) : null}
      {templateResource ? (
        <PresetsDrawer resource={templateResource} canManage={canManage}
          onClose={() => setTemplateResource(null)} />
      ) : null}
      {profileResource ? (
        <TaskProfileDrawer resource={profileResource}
          onClose={() => setProfileResource(null)}
          onCreateTask={canManage && profileResource.enabled !== false
            ? () => { setProfileResource(null); onCreateTask(profileResource.id); }
            : null} />
      ) : null}
      <Confirm open={Boolean(confirm)} title={confirm?.title} message={confirm?.message}
        danger={confirm?.danger} confirmLabel={confirm?.confirmLabel}
        loading={confirmLoading}
        onConfirm={async () => {
          setConfirmLoading(true);
          try { await confirm.run(); setConfirm(null); }
          catch (err) { toast.error(errorMessage(err)); }
          finally { setConfirmLoading(false); }
        }}
        onCancel={() => setConfirm(null)} />
    </Card>
  );
}

/**
 * 任务画像：GET /asm/resources/{id}/task-profile（盘点形状未确认）。
 * 多形状兼容：profile/task_profile/data 包裹、标量字段表、能力/选项列表，
 * 未识别结构以 JSON 兜底，不臆造字段含义。
 */
function TaskProfileDrawer({ resource, onClose, onCreateTask }) {
  const profileRes = useResource(
    () => api.get(`/asm/resources/${enc(resource.id)}/task-profile`),
    [resource.id]);
  const payload = profileRes.data;
  const profile = payload?.profile || payload?.task_profile
    || payload?.taskProfile || payload?.data || payload || null;
  const scalarRows = profile && typeof profile === 'object' && !Array.isArray(profile)
    ? Object.entries(profile).filter(([, v]) =>
      v === null || ['string', 'number', 'boolean'].includes(typeof v))
    : [];
  const listGroups = profile && typeof profile === 'object' && !Array.isArray(profile)
    ? Object.entries(profile).filter(([, v]) => Array.isArray(v) && v.length)
    : [];
  const objectGroups = profile && typeof profile === 'object' && !Array.isArray(profile)
    ? Object.entries(profile).filter(([, v]) =>
      v && typeof v === 'object' && !Array.isArray(v))
    : [];
  const LABELS = {
    provider: '平台', version: '版本', status: '状态', enabled: '启用',
    task_count: '任务数量', running_count: '运行中', completed_count: '已完成',
    failed_count: '失败', last_task_at: '最近任务', last_sync_at: '最近同步',
    concurrency: '并发', max_concurrency: '最大并发', timeout: '超时',
    supports_screenshot: '支持截图', supports_import: '支持导入'
  };
  const renderValue = (key, value) => {
    if (value === null || value === undefined || value === '') return '—';
    if (typeof value === 'boolean') return value ? '是' : '否';
    if (key.endsWith('_at')) return formatTime(value);
    if (key === 'provider') return providerLabel(value);
    return String(value);
  };
  return (
    <Drawer open wide title={`任务画像 · ${resource.name || resource.id}`}
      onClose={onClose}
      footer={onCreateTask ? (
        <Button variant="primary" onClick={onCreateTask}>用该资源新建任务</Button>
      ) : null}>
      <p className="muted small">
        {providerLabel(resource.provider)} · <span className="mono">{resource.base_url || '—'}</span>
        。以下为该资源在扫描平台侧的任务画像（只读）。
      </p>
      {profileRes.error && !profileRes.loading ? (
        <ErrorState error={profileRes.error} onRetry={() => profileRes.reload()} />
      ) : profileRes.loading && !payload ? (
        <SkeletonRows rows={6} />
      ) : !profile || (typeof profile === 'object' && !Object.keys(profile).length) ? (
        <Empty title="暂无任务画像数据"
          description="该资源尚未返回画像信息；先测试连接并创建任务后再查看。" />
      ) : (
        <div>
          {scalarRows.length ? (
            <dl className="kv">
              {scalarRows.map(([key, value]) => (
                <div key={key} style={{ display: 'contents' }}>
                  <dt>{LABELS[key] || key}</dt>
                  <dd>{renderValue(key, value)}</dd>
                </div>
              ))}
            </dl>
          ) : null}
          {listGroups.map(([key, items]) => (
            <div key={key} style={{ marginTop: 18 }}>
              <h4 style={{ margin: '0 0 8px' }}>{LABELS[key] || '其他字段'}（{formatNumber(items.length)}）</h4>
              <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6 }}>
                {items.slice(0, 60).map((item, i) => (
                  <Tag key={i}>
                    {typeof item === 'object'
                      ? String(item.name || item.label || item.id || item.value || JSON.stringify(item))
                      : String(item)}
                  </Tag>
                ))}
                {items.length > 60 ? (
                  <span className="muted small">…另有 {items.length - 60} 项，见原始数据</span>
                ) : null}
              </div>
            </div>
          ))}
          {objectGroups.map(([key, value]) => (
            <div key={key} style={{ marginTop: 18 }}>
              <h4 style={{ margin: '0 0 8px' }}>{LABELS[key] || '其他字段'}</h4>
              <JsonView value={value} maxHeight={220} />
            </div>
          ))}
          <details style={{ marginTop: 18 }}>
            <summary className="muted small" style={{ cursor: 'pointer' }}>
              原始画像数据（JSON）
            </summary>
            <JsonView value={payload} maxHeight={320} />
          </details>
        </div>
      )}
    </Drawer>
  );
}

function ResourceForm({ resource, onClose, onSaved }) {
  const toast = useToast();
  const editing = Boolean(resource?.id);
  const [form, setForm] = useState(() => editing ? {
    name: resource.name || '', provider: resource.provider || 'arl',
    base_url: resource.base_url || '', auth_type: resource.auth_type || 'password',
    username: resource.username || '', credential: '',
    verify_tls: Boolean(resource.verify_tls), enabled: resource.enabled !== false,
    behavior: resource.agent_continuation?.behavior || 'auto',
    delivery_mode: resource.agent_continuation?.delivery_mode || 'after_turn',
    running_prompt: resource.agent_continuation?.running_prompt || '',
    idle_prompt: resource.agent_continuation?.idle_prompt || ''
  } : EMPTY_RESOURCE);
  const [saving, setSaving] = useState(false);
  const [errors, setErrors] = useState({});
  const [confirmClose, setConfirmClose] = useState(false);
  const [initialForm] = useState(() => JSON.stringify(form));
  const dirty = JSON.stringify(form) !== initialForm;
  const requestClose = () => {
    if (saving) return;
    if (dirty) setConfirmClose(true);
    else onClose();
  };
  const update = patch => {
    setForm(prev => ({ ...prev, ...patch }));
    setErrors(prev => {
      const next = { ...prev };
      for (const key of Object.keys(patch)) delete next[key];
      return next;
    });
  };

  const submit = async () => {
    const nextErrors = {};
    if (!form.name.trim()) nextErrors.name = '请填写资源名称';
    if (!form.base_url.trim()) nextErrors.base_url = '请填写服务地址';
    setErrors(nextErrors);
    const firstKey = ['name', 'base_url'].find(k => nextErrors[k]);
    if (firstKey) {
      toast.error('请修正标红的字段后再保存');
      document.getElementById(`asm-resource-${firstKey}`)?.focus();
      return;
    }
    setSaving(true);
    try {
      const payload = {
        name: form.name.trim(), provider: form.provider,
        base_url: form.base_url.trim(), auth_type: form.auth_type,
        username: form.username.trim(),
        verify_tls: Boolean(form.verify_tls), enabled: Boolean(form.enabled),
        agent_continuation: {
          behavior: form.behavior, delivery_mode: form.delivery_mode,
          running_prompt: form.running_prompt, idle_prompt: form.idle_prompt
        }
      };
      if (form.credential.trim() || !editing) payload.credential = form.credential;
      if (editing) await api.put(`/asm/resources/${enc(resource.id)}`, payload);
      else await api.post('/asm/resources', payload);
      toast.success(editing ? 'ASM 资源已保存' : 'ASM 资源已添加');
      onSaved();
    } catch (err) {
      toast.error(errorMessage(err, '保存 ASM 资源失败'));
    } finally {
      setSaving(false);
    }
  };

  return (
    <Drawer open wide title={editing ? `编辑 ASM 资源 · ${resource.name}` : '新增 ASM 资源'}
      onClose={requestClose}
      footer={(
        <>
          <Button onClick={requestClose} disabled={saving}>取消</Button>
          <Button variant="primary" loading={saving} onClick={submit}>保存</Button>
        </>
      )}>
      <div className="form-grid">
        <Field label="资源名称" required error={errors.name} htmlFor="asm-resource-name">
          <Input id="asm-resource-name" value={form.name} placeholder="例如：内网灯塔 ARL"
            invalid={Boolean(errors.name)}
            onChange={e => update({ name: e.target.value })} />
        </Field>
        <Field label="平台类型">
          <Select value={form.provider}
            options={Object.entries(PROVIDERS).map(([value, meta]) => ({
              value, label: `${meta.label} (${meta.version})`
            }))}
            onChange={e => update({ provider: e.target.value })} />
        </Field>
      </div>
      <Field label="服务地址" required error={errors.base_url} htmlFor="asm-resource-base_url">
        <Input id="asm-resource-base_url" value={form.base_url}
          placeholder="https://arl.example.internal:5003"
          invalid={Boolean(errors.base_url)}
          onChange={e => update({ base_url: e.target.value })} />
      </Field>
      <div className="form-grid">
        <Field label="认证方式">
          <Select value={form.auth_type}
            options={[
              { value: 'password', label: '账号密码登录 (password)' },
              { value: 'api_key', label: 'API Key / Token (api_key)' }
            ]}
            onChange={e => update({ auth_type: e.target.value })} />
        </Field>
        <Field label="登录账号" hint="Password 模式填写">
          <Input value={form.username} onChange={e => update({ username: e.target.value })} />
        </Field>
      </div>
      <Field label={form.auth_type === 'api_key' ? 'API Key / Token' : '登录密码'}
        hint={editing ? '留空表示不修改已保存凭据' : '加密保存，不回显'}>
        <Input type="password" autoComplete="new-password" value={form.credential}
          onChange={e => update({ credential: e.target.value })} />
      </Field>
      <div style={{ display: 'flex', gap: 24, flexWrap: 'wrap', margin: '6px 0 16px' }}>
        <Switch checked={form.verify_tls} onChange={v => update({ verify_tls: v })}
          ariaLabel="校验 TLS 证书" label="校验 TLS 证书" />
        <Switch checked={form.enabled} onChange={v => update({ enabled: v })}
          ariaLabel="启用该资源" label="启用该资源" />
      </div>
      <h4 style={{ margin: '8px 0 10px' }}>Agent 异步联动</h4>
      <div className="form-grid">
        <Field label="联动行为">
          <Select value={form.behavior}
            options={[
              { value: 'auto', label: '自动恢复来源对话分析 (auto)' },
              { value: 'notify_only', label: '仅记录就绪状态，不自动唤醒 (notify_only)' },
              { value: 'none', label: '关闭 Agent 联动 (none)' }
            ]}
            onChange={e => update({ behavior: e.target.value })} />
        </Field>
        <Field label="投递方式">
          <Select value={form.delivery_mode}
            options={[
              { value: 'after_turn', label: '当前回合结束后排队续跑 (after_turn)' },
              { value: 'next_checkpoint', label: '活跃回合下一个安全点立即注入 (next_checkpoint)' }
            ]}
            onChange={e => update({ delivery_mode: e.target.value })} />
        </Field>
      </div>
      <Field label="运行中提示词" hint="扫描进行中注入来源对话的提示（可选）">
        <Textarea rows={3} value={form.running_prompt}
          onChange={e => update({ running_prompt: e.target.value })} />
      </Field>
      <Field label="空闲提示词" hint="扫描完成且对话空闲时唤醒 Agent 的提示（可选）">
        <Textarea rows={3} value={form.idle_prompt}
          onChange={e => update({ idle_prompt: e.target.value })} />
      </Field>
      <Confirm open={confirmClose} title="放弃未保存的修改？" danger
        confirmLabel="放弃修改"
        message="资源表单有未保存的修改，关闭后将丢失。确定放弃吗？"
        onConfirm={() => { setConfirmClose(false); onClose(); }}
        onCancel={() => setConfirmClose(false)} />
    </Drawer>
  );
}

function PresetsDrawer({ resource, canManage, onClose }) {
  const toast = useToast();
  const [calibrating, setCalibrating] = useState('');
  const [inspect, setInspect] = useState(null);
  const presetsRes = useResource(
    () => api.get(`/asm/resources/${enc(resource.id)}/task-options`,
      { kind: 'template_presets' }),
    [resource.id]);
  const upstreamKind = resource.provider === 'arl' ? 'policies' : 'templates';
  const upstreamRes = useResource(
    () => api.get(`/asm/resources/${enc(resource.id)}/task-options`,
      { kind: upstreamKind, page: 1, page_size: 50 }),
    [resource.id, upstreamKind]);
  const presets = listOf(presetsRes.data?.options || presetsRes.data, 'items');
  const upstream = listOf(upstreamRes.data?.options || upstreamRes.data, 'items');

  const calibrate = async preset => {
    setCalibrating(preset.id);
    try {
      const created = await api.post(`/asm/resources/${enc(resource.id)}/templates`,
        { preset_id: preset.id });
      toast.success(`已同步校准上游模板：${created?.template_name || preset.name || preset.id}`);
      upstreamRes.reload(true);
    } catch (err) {
      toast.error(errorMessage(err, '校准上游模板失败'));
    } finally {
      setCalibrating('');
    }
  };
  const inspectUpstream = async row => {
    const id = row.id || row._id;
    try {
      const detailKind = resource.provider === 'arl' ? 'policy_detail' : 'template_detail';
      const detail = await api.get(`/asm/resources/${enc(resource.id)}/task-options`,
        { kind: detailKind, option_id: String(id) });
      setInspect({ title: row.name || String(id), data: detail });
    } catch (err) {
      toast.error(errorMessage(err, '读取上游配置详情失败'));
    }
  };

  return (
    <Drawer open wide title={`预设模板 · ${resource.name}`} onClose={onClose}>
      <p className="muted small" style={{ marginTop: 0 }}>
        内置四级预设模板与 MCP 工具共用同一份受控预设；重复校准会自动对齐同名上游策略/模板。
      </p>
      {presetsRes.error && !presetsRes.loading ? (
        <ErrorState error={presetsRes.error} onRetry={() => presetsRes.reload()} />
      ) : presetsRes.loading && !presets.length ? <SkeletonRows rows={4} />
        : !presets.length ? <Empty title="暂无内置预设" />
          : (
            <div className="grid grid-2">
              {presets.map(preset => (
                <Card key={preset.id} pad>
                  <strong>{preset.name || preset.id}</strong>
                  {preset.level ? <> <Tag tone="info">{preset.level}</Tag></> : null}
                  <p className="muted small">{preset.description || preset.summary || '—'}</p>
                  {canManage ? (
                    <Button size="sm" loading={calibrating === preset.id}
                      onClick={() => calibrate(preset)}>同步校准到上游</Button>
                  ) : null}
                </Card>
              ))}
            </div>
          )}
      <h4 style={{ margin: '22px 0 10px' }}>
        上游{resource.provider === 'arl' ? '策略' : '模板'}（{formatNumber(upstream.length)}）
      </h4>
      {upstreamRes.error && !upstreamRes.loading ? (
        <ErrorState error={upstreamRes.error} onRetry={() => upstreamRes.reload()} />
      ) : (
        <Table sortable={false}
          columns={[
            {
              key: 'name', label: '名称', ellipsis: true, title: r => r.name || '',
              render: r => r.name || '—'
            },
            {
              key: 'id', label: 'ID', width: 220,
              render: r => <span className="mono small">{r.id || r._id || '—'}</span>
            }
          ]}
          rows={upstream} rowKey={r => r.id || r._id} loading={upstreamRes.loading}
          emptyTitle="上游暂无配置"
          actions={r => (
            <Button variant="text" size="sm" onClick={() => inspectUpstream(r)}>查看详情</Button>
          )}
        />
      )}
      {inspect ? (
        <div style={{ marginTop: 16 }}>
          <h4 style={{ marginBottom: 8 }}>{inspect.title}</h4>
          <JsonView value={inspect.data} />
        </div>
      ) : null}
    </Drawer>
  );
}

/* ================= 任务 ================= */

function TasksSection({
  resources, projects, canManage, canImportAssets, canImportVulns,
  initialProjectId, detailTaskId, onOpenTask, onCreate, onAddResource, onImport
}) {
  const toast = useToast();
  const [filters, setFilters] = useState({
    provider: '', resourceId: '', projectId: initialProjectId || '',
    status: '', query: '', page: 1, pageSize: 20
  });
  const [queryDraft, setQueryDraft] = useState('');
  const [confirm, setConfirm] = useState(null);
  const [confirmLoading, setConfirmLoading] = useState(false);
  const patchFilters = patch => setFilters(prev => ({ ...prev, ...patch, page: patch.page || 1 }));

  const tasksRes = useResource(
    () => api.get('/asm/tasks', {
      provider: filters.provider || undefined,
      resource_id: filters.resourceId || undefined,
      project_id: filters.projectId || undefined,
      status: filters.status || undefined,
      query: filters.query || undefined,
      page: filters.page, page_size: filters.pageSize
    }),
    [JSON.stringify(filters)],
    { pollMs: 15000 }
  );
  const tasks = listOf(tasksRes.data, 'tasks');
  const total = Number(tasksRes.data?.total ?? tasks.length);
  const hasActive = tasks.some(t => ['running', 'submitted', 'waiting'].includes(t.status));

  return (
    <Card title="扫描任务" extra={canManage ? (
      <Button variant="primary" size="sm" icon="plus" onClick={() => onCreate('')}>
        新建扫描任务
      </Button>
    ) : null}>
      <div>
        <Toolbar>
          <SearchInput value={queryDraft} placeholder="搜索任务名称、目标…"
            onChange={setQueryDraft}
            onSubmit={v => patchFilters({ query: v.trim() })} />
          <Button icon="search" onClick={() => patchFilters({ query: queryDraft.trim() })}>
            搜索
          </Button>
          <Select value={filters.provider} placeholder="全部平台" aria-label="平台"
            options={Object.entries(PROVIDERS).map(([value, meta]) => ({ value, label: meta.label }))}
            onChange={e => patchFilters({ provider: e.target.value })} />
          <Select value={filters.resourceId} placeholder="全部资源" aria-label="资源"
            options={resources.map(r => ({ value: r.id, label: r.name }))}
            onChange={e => patchFilters({ resourceId: e.target.value })} />
          <Select value={filters.projectId} placeholder="全部项目" aria-label="项目"
            options={projectOptions(projects, filters.projectId)}
            onChange={e => patchFilters({ projectId: e.target.value })} />
          <Select value={filters.status} placeholder="全部状态" aria-label="任务状态"
            options={Object.entries(TASK_STATUS).map(([value, [label]]) => ({ value, label }))}
            onChange={e => patchFilters({ status: e.target.value })} />
          {(filters.query || filters.provider || filters.resourceId
            || filters.projectId || filters.status) ? (
            <Button size="sm" variant="text" onClick={() => {
              setQueryDraft('');
              setFilters({
                provider: '', resourceId: '', projectId: '', status: '',
                query: '', page: 1, pageSize: filters.pageSize
              });
            }}>清除筛选</Button>
          ) : null}
          <Toolbar.Spacer />
          {hasActive ? <span className="muted small">有任务运行中，自动刷新</span> : null}
          <Button icon="refresh" loading={tasksRes.loading} onClick={() => tasksRes.reload()}>
            刷新
          </Button>
        </Toolbar>
      </div>
      {tasksRes.error && !tasksRes.loading ? (
        <ErrorState error={tasksRes.error} onRetry={() => tasksRes.reload()} />
      ) : !tasksRes.loading && !resources.length && !tasks.length
        && !filters.query && !filters.status && !filters.provider ? (
          <Empty icon="target" title="先添加 ASM 资源"
            description="接入 ARL / 灯塔、星环或 ScopeSentry 后，即可在此创建扫描任务。"
            action={canManage ? (
              <Button variant="primary" icon="plus" onClick={onAddResource}>新增 ASM 资源</Button>
            ) : null} />
        ) : (
          <Table sortable={false}
            columns={[
              {
                key: 'name', label: '任务', ellipsis: true,
                title: r => [r.name, r.target].filter(Boolean).join(' · '),
                render: r => (
                  <span>
                    <strong title={r.name || r.target}>{r.name || r.target || '未命名任务'}</strong>
                    <div className="muted small ellipsis" title={r.target}>{r.target || '—'}</div>
                  </span>
                )
              },
              {
                key: 'resource_name', label: '资源 / 平台', width: 180, ellipsis: true,
                title: r => [r.resource_name || r.resource_id, providerLabel(r.provider)]
                  .filter(Boolean).join(' · '),
                render: r => (
                  <span>
                    {r.resource_name || r.resource_id || '—'}
                    <div className="muted small">{providerLabel(r.provider)}</div>
                  </span>
                )
              },
              {
                key: 'status', label: '状态', width: 150,
                render: r => (
                  <span>
                    <MetaTag map={TASK_STATUS} value={r.status} />
                    {r.progress !== undefined && r.progress !== null ? (
                      <span className="muted small"> {(Number(r.progress) || 0).toFixed(1)}%</span>
                    ) : null}
                    {r.stage ? <div className="muted small">{stageLabel(r.stage)}</div> : null}
                  </span>
                )
              },
              {
                key: 'result_sync', label: '结果本地化', width: 140,
                render: r => <MetaTag map={SYNC_STATUS} value={r.result_sync?.status} />
              },
              {
                key: 'created_at', label: '创建时间', width: 150,
                render: r => (
                  <span title={formatTime(r.created_at, { seconds: true })}>
                    {formatTime(r.created_at)}
                  </span>
                )
              }
            ]}
            rows={tasks} rowKey={r => r.id} loading={tasksRes.loading}
            emptyTitle={(filters.query || filters.provider || filters.resourceId
              || filters.projectId || filters.status)
              ? '没有符合条件的结果' : '暂无扫描任务'}
            emptyDescription={(filters.query || filters.provider || filters.resourceId
              || filters.projectId || filters.status)
              ? '当前筛选下没有扫描任务。'
              : '新建扫描任务后，进度与结果本地化状态会显示在这里。'}
            emptyAction={(filters.query || filters.provider || filters.resourceId
              || filters.projectId || filters.status) ? (
              <Button size="sm" onClick={() => {
                setQueryDraft('');
                setFilters({
                  provider: '', resourceId: '', projectId: '', status: '',
                  query: '', page: 1, pageSize: filters.pageSize
                });
              }}>清除筛选</Button>
            ) : canManage ? (
              <Button size="sm" variant="primary" icon="plus"
                onClick={() => onCreate('')}>新建扫描任务</Button>
            ) : null}
            onRowClick={r => onOpenTask(r.id)}
            pagination={{
              page: filters.page, pageSize: filters.pageSize, total,
              onPage: page => setFilters(prev => ({ ...prev, page })),
              onPageSize: size => setFilters(prev => ({ ...prev, pageSize: size, page: 1 }))
            }}
            actions={r => (
              <>
                <Button variant="text" size="sm" onClick={() => onOpenTask(r.id)}>详情</Button>
                {canManage && ['running', 'submitted', 'waiting'].includes(r.status) ? (
                  <Button variant="text" size="sm" className="danger" onClick={() => setConfirm({
                    title: '停止扫描任务', confirmLabel: '停止任务', danger: true,
                    message: `确定停止任务「${r.name || r.target || r.id}」吗？已产生的结果仍可同步。`,
                    run: async () => {
                      await api.post(`/asm/tasks/${enc(r.id)}/stop`);
                      toast.success('任务已停止');
                      tasksRes.reload(true);
                    }
                  })}>停止</Button>
                ) : null}
                {canImportAssets ? (
                  <Button variant="text" size="sm"
                    onClick={() => onImport('assets', r, [])}>导入资产</Button>
                ) : null}
                {canImportVulns ? (
                  <Button variant="text" size="sm"
                    onClick={() => onImport('vulns', r, [])}>导入漏洞</Button>
                ) : null}
              </>
            )}
          />
        )}
      {detailTaskId ? (
        <TaskDetailDrawer taskId={detailTaskId} canManage={canManage}
          canImportAssets={canImportAssets} canImportVulns={canImportVulns}
          onClose={() => onOpenTask('')}
          onImport={onImport}
          onChanged={() => tasksRes.reload(true)} />
      ) : null}
      <Confirm open={Boolean(confirm)} title={confirm?.title} message={confirm?.message}
        danger={confirm?.danger} confirmLabel={confirm?.confirmLabel}
        loading={confirmLoading}
        onConfirm={async () => {
          setConfirmLoading(true);
          try { await confirm.run(); setConfirm(null); }
          catch (err) { toast.error(errorMessage(err)); }
          finally { setConfirmLoading(false); }
        }}
        onCancel={() => setConfirm(null)} />
    </Card>
  );
}

function TaskDetailDrawer({
  taskId, canManage, canImportAssets, canImportVulns, onClose, onImport, onChanged
}) {
  const toast = useToast();
  const [activeType, setActiveType] = useState('');
  const [query, setQuery] = useState('');
  const [appliedQuery, setAppliedQuery] = useState('');
  const [page, setPage] = useState(1);
  const [selectedKeys, setSelectedKeys] = useState([]);
  const [detailRow, setDetailRow] = useState(null);
  const [screenshotUrl, setScreenshotUrl] = useState('');
  const [busyAction, setBusyAction] = useState('');
  const [confirmStop, setConfirmStop] = useState(false);

  const taskRes = useResource(
    () => api.get(`/asm/tasks/${enc(taskId)}`), [taskId], { pollMs: 10000 });
  const task = taskRes.data?.task || taskRes.data;
  const resultTypes = useMemo(() => {
    const types = Array.isArray(task?.result_types) ? task.result_types : [];
    return types.length ? types : [{ id: 'site', label: '站点' }];
  }, [task]);
  useEffect(() => {
    if (resultTypes.length && !resultTypes.some(t => t.id === activeType)) {
      setActiveType((resultTypes.find(t => t.default) || resultTypes[0]).id);
    }
  }, [resultTypes, activeType]);

  const resultsRes = useResource(
    () => (activeType
      ? api.get(`/asm/tasks/${enc(taskId)}/results`, {
        asset_type: activeType, query: appliedQuery || undefined, page, page_size: 20
      })
      : Promise.resolve(null)),
    [taskId, activeType, appliedQuery, page]
  );
  const resultRows = useMemo(() => {
    const items = resultsRes.data?.payload?.items
      || resultsRes.data?.results?.items || resultsRes.data?.items || [];
    return Array.isArray(items) ? items : [];
  }, [resultsRes.data]);
  const resultTotal = Number(
    resultsRes.data?.payload?.total ?? resultsRes.data?.results?.total
    ?? resultsRes.data?.total ?? resultRows.length);
  const rowKeyOf = (row, i) => String(row.key || row.id || row._id || row.url || row.host || i);

  useEffect(() => () => { if (screenshotUrl) URL.revokeObjectURL(screenshotUrl); }, [screenshotUrl]);

  const runAction = async (name, fn, successText) => {
    setBusyAction(name);
    try {
      await fn();
      toast.success(successText);
      taskRes.reload(true);
      resultsRes.reload(true);
      onChanged?.();
    } catch (err) {
      toast.error(errorMessage(err, '操作失败'));
    } finally {
      setBusyAction('');
    }
  };

  const openRowDetail = async (row, i) => {
    const key = rowKeyOf(row, i);
    setDetailRow({ row, loading: true, data: null, error: null });
    try {
      const data = await api.get(`/asm/tasks/${enc(taskId)}/results/detail`,
        { asset_type: activeType, key });
      setDetailRow({ row, loading: false, data, error: null });
      const screenshotId = data?.screenshot_id || row.screenshot_id;
      if (screenshotId) {
        const res = await api.raw(`/asm/screenshots/${enc(screenshotId)}/content`);
        setScreenshotUrl(URL.createObjectURL(await res.blob()));
      }
    } catch (err) {
      setDetailRow({ row, loading: false, data: null, error: err });
    }
  };

  const syncTypes = resultsRes.data?.sync?.types || task?.result_sync?.types || [];

  return (
    <Drawer open wide title={task?.name || task?.target || 'ASM 任务详情'} onClose={onClose}>
      {taskRes.error && !taskRes.loading ? (
        <ErrorState error={taskRes.error} onRetry={() => taskRes.reload()} />
      ) : taskRes.loading && !task ? <SkeletonRows rows={5} /> : task ? (
        <>
          <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', alignItems: 'center' }}>
            <MetaTag map={TASK_STATUS} value={task.status} />
            <MetaTag map={SYNC_STATUS} value={task.result_sync?.status} />
            <span className="muted small">
              {providerLabel(task.provider)} · {task.resource_name || task.resource_id || '—'}
            </span>
            <span style={{ flex: 1 }} />
            {canManage && ['running', 'submitted', 'waiting'].includes(task.status) ? (
              <Button size="sm" variant="danger" icon="stop"
                onClick={() => setConfirmStop(true)}>停止任务</Button>
            ) : null}
          </div>
          <dl className="kv" style={{ marginTop: 14 }}>
            <dt>任务 ID</dt><dd className="mono small">{task.id}</dd>
            <dt>目标</dt><dd>{task.target || '—'}</dd>
            {task.remote_task_id ? (<><dt>上游任务 ID</dt><dd className="mono small">{task.remote_task_id}</dd></>) : null}
            {task.progress !== undefined && task.progress !== null ? (
              <><dt>进度</dt><dd>{(Number(task.progress) || 0).toFixed(1)}%{task.stage ? ` · ${stageLabel(task.stage)}` : ''}</dd></>
            ) : null}
            <dt>结果本地化</dt>
            <dd>
              {formatNumber(task.result_sync?.completed_types || 0)} / {formatNumber(task.result_sync?.total_types || 0)} 类完成
              {task.last_synced_at ? ` · 最近同步 ${formatTime(task.last_synced_at)}` : ''}
            </dd>
            <dt>已沉淀</dt>
            <dd>资产 {formatNumber(task.ingested_assets || 0)} · 漏洞 {formatNumber(task.ingested_vulns || 0)}</dd>
            <dt>创建时间</dt><dd>{formatTime(task.created_at)}</dd>
          </dl>
          {task.last_error ? (
            <div style={{ marginTop: 12 }}>
              <Alert tone="warning">最近提示：{task.last_error}</Alert>
            </div>
          ) : null}

          <Toolbar>
            {canManage ? (
              <Button size="sm" icon="refresh" loading={busyAction === 'sync'}
                onClick={() => runAction('sync',
                  () => api.post(`/asm/tasks/${enc(task.id)}/sync`), '任务状态已同步')}>
                同步任务状态
              </Button>
            ) : null}
            {canManage ? (
              <Button size="sm" loading={busyAction === 'results'}
                onClick={() => runAction('results',
                  () => api.post(`/asm/tasks/${enc(task.id)}/results/sync`), '结果同步已触发')}>
                同步结果
              </Button>
            ) : null}
            {canManage ? (
              <Button size="sm" loading={busyAction === 'shots'}
                onClick={() => runAction('shots',
                  () => api.post(`/asm/tasks/${enc(task.id)}/screenshots/sync`), '截图同步已触发')}>
                同步截图
              </Button>
            ) : null}
            {canImportAssets ? (
              <Button size="sm" variant="primary"
                onClick={() => onImport('assets', task, selectedKeys)}>
                导入资产{selectedKeys.length ? `（所选 ${formatNumber(selectedKeys.length)}）` : ''}
              </Button>
            ) : null}
            {canImportVulns ? (
              <Button size="sm"
                onClick={() => onImport('vulns', task, selectedKeys)}>
                导入漏洞{selectedKeys.length ? `（所选 ${formatNumber(selectedKeys.length)}）` : ''}
              </Button>
            ) : null}
          </Toolbar>

          <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', margin: '4px 0 12px' }}>
            {resultTypes.map(type => {
              const state = syncTypes.find(s => s.asset_type === type.id);
              return (
                <Button key={type.id} size="sm"
                  variant={activeType === type.id ? 'primary' : 'default'}
                  onClick={() => { setActiveType(type.id); setPage(1); setSelectedKeys([]); }}>
                  {type.label || type.id}
                  {state?.count !== undefined ? ` (${formatNumber(state.count)})` : ''}
                </Button>
              );
            })}
          </div>
          <Toolbar>
            <SearchInput value={query} placeholder="在当前结果类型中搜索…"
              onChange={setQuery}
              onSubmit={v => { setAppliedQuery(v.trim()); setPage(1); setSelectedKeys([]); }} />
            <Button icon="search"
              onClick={() => { setAppliedQuery(query.trim()); setPage(1); setSelectedKeys([]); }}>
              查询
            </Button>
            <Toolbar.Spacer />
            <span className="muted small">
              共 {formatNumber(resultTotal)} 条结果
              {selectedKeys.length
                ? ` · 已选 ${formatNumber(selectedKeys.length)} 项（仅本页，翻页/搜索将清除选择）`
                : ''}
            </span>
            <Button icon="refresh" loading={resultsRes.loading}
              onClick={() => resultsRes.reload()}>刷新结果</Button>
          </Toolbar>

          {resultsRes.error && !resultsRes.loading ? (
            <ErrorState error={resultsRes.error} onRetry={() => resultsRes.reload()} />
          ) : (
            <Table sortable={false}
              columns={[
                {
                  key: 'title', label: '结果', ellipsis: true,
                  title: r => [r.title || r.host || r.url || r.domain || r.ip || r.name,
                    r.url, r.server || r.service].filter(Boolean).join(' · '),
                  render: r => (
                    <span>
                      <strong>{r.title || r.host || r.url || r.domain || r.ip || r.name || '—'}</strong>
                      <div className="muted small ellipsis">
                        {[r.url && r.url !== r.title ? r.url : '', r.ip, r.port ? `:${r.port}` : '',
                          r.server || r.service].filter(Boolean).join(' · ') || ' '}
                      </div>
                    </span>
                  )
                },
                {
                  key: 'severity', label: '严重度/状态', width: 140, ellipsis: true,
                  title: r => severityLabel(r.severity) || r.status || r.extra || '',
                  render: r => severityLabel(r.severity)
                    || (r.status
                      ? (TASK_STATUS[String(r.status).toLowerCase()]?.[0] || '未知状态')
                      : r.extra || '—')
                }
              ]}
              rows={resultRows} rowKey={(r) => rowKeyOf(r, resultRows.indexOf(r))}
              loading={resultsRes.loading}
              emptyTitle={appliedQuery ? '没有符合条件的结果' : '暂无本地化结果'}
              emptyDescription={appliedQuery
                ? '当前搜索下没有结果。'
                : '任务完成并同步结果后，资产与漏洞结果会显示在这里。'}
              emptyAction={appliedQuery ? (
                <Button size="sm" onClick={() => {
                  setQuery(''); setAppliedQuery(''); setPage(1); setSelectedKeys([]);
                }}>清除筛选</Button>
              ) : null}
              selection={{
                selected: new Set(selectedKeys),
                onToggle: (row, checked) => {
                  const key = rowKeyOf(row, resultRows.indexOf(row));
                  setSelectedKeys(prev => checked
                    ? [...new Set([...prev, key])]
                    : prev.filter(k => k !== key));
                },
                onToggleAll: checked => setSelectedKeys(
                  checked ? resultRows.map((r, i) => rowKeyOf(r, i)) : [])
              }}
              pagination={{
                page, pageSize: 20, total: resultTotal,
                onPage: next => { setPage(next); setSelectedKeys([]); }, onPageSize: () => {}
              }}
              actions={(r, i) => (
                <Button variant="text" size="sm" onClick={() => openRowDetail(r, i)}>详情</Button>
              )}
            />
          )}

          {detailRow ? (
            <div style={{ marginTop: 16 }}>
              <h4 style={{ marginBottom: 8 }}>结果详情</h4>
              {detailRow.loading ? <SkeletonRows rows={4} />
                : detailRow.error ? (
                  <ErrorState error={detailRow.error}
                    onRetry={() => openRowDetail(detailRow.row, 0)} />
                ) : (
                  <>
                    {screenshotUrl ? (
                      <img src={screenshotUrl} alt="站点截图"
                        style={{ maxWidth: '100%', borderRadius: 'var(--radius)', marginBottom: 12 }} />
                    ) : null}
                    <JsonView value={detailRow.data} />
                  </>
                )}
            </div>
          ) : null}
        </>
      ) : null}
      <Confirm open={confirmStop} title="停止扫描任务" danger confirmLabel="停止任务"
        message={`确定停止任务「${task?.name || task?.target || taskId}」吗？已产生的结果仍可同步。`}
        loading={busyAction === 'stop'}
        onConfirm={async () => {
          await runAction('stop', () => api.post(`/asm/tasks/${enc(taskId)}/stop`), '任务已停止');
          setConfirmStop(false);
        }}
        onCancel={() => setConfirmStop(false)} />
    </Drawer>
  );
}

/* ================= 新建任务 ================= */

const ARL_BOOL_OPTIONS = [
  ['domain_brute', '子域爆破'], ['alt_dns', 'AltDNS'], ['dns_query_plugin', 'DNS 查询插件'],
  ['search_engines', '搜索引擎'], ['port_scan', '端口扫描'],
  ['service_detection', '服务识别'], ['os_detection', '操作系统识别'],
  ['skip_scan_cdn_ip', '跳过 CDN IP'], ['site_identify', '站点识别'],
  ['site_capture', '站点截图'], ['site_spider', '站点爬虫'],
  ['file_leak', '文件泄露'], ['ssl_cert', 'SSL 证书'], ['nuclei_scan', 'Nuclei 扫描'],
  ['web_info_hunter', 'Web 信息狩猎']
];
const XINGRIN_BOOL_OPTIONS = [
  ['port_scan', '端口扫描'], ['site_identify', '站点识别'], ['site_capture', '站点截图'],
  ['nuclei_scan', 'Nuclei 扫描'], ['subdomain_discovery', '子域发现'],
  ['directory_scan', '目录扫描'], ['url_fetch', 'URL 抓取']
];

function CreateTaskDrawer({
  resources, projects, initialResourceId, initialProjectId,
  onClose, onGoAddResource, onCreated
}) {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const enabledResources = resources.filter(r => r.enabled !== false);
  const [resourceId, setResourceId] = useState(
    initialResourceId || enabledResources[0]?.id || '');
  const [name, setName] = useState('');
  const [target, setTarget] = useState('');
  const [projectId, setProjectId] = useState(initialProjectId || '');
  const [autoIngest, setAutoIngest] = useState(true);
  const [agentEnabled, setAgentEnabled] = useState(false);
  const [agentMode, setAgentMode] = useState('single');
  const [roleName, setRoleName] = useState('默认');
  const [reviewMode, setReviewMode] = useState('');
  const [agentPrompt, setAgentPrompt] = useState('');
  const [submitting, setSubmitting] = useState(false);
  const [arl, setArl] = useState({
    task_mode: 'direct', policy_id: '', port_scan_type: 'top100',
    domain_brute_type: 'test', domain_brute: false, alt_dns: false,
    dns_query_plugin: false, search_engines: false, port_scan: true,
    service_detection: true, os_detection: false, skip_scan_cdn_ip: true,
    site_identify: true, site_capture: false, site_spider: false,
    file_leak: false, ssl_cert: false, nuclei_scan: false, web_info_hunter: false
  });
  const [xingrin, setXingrin] = useState({
    port_scan: true, site_identify: true, site_capture: false, nuclei_scan: false,
    subdomain_discovery: false, directory_scan: false, url_fetch: false,
    ports: '80,443,8080,8083', rate_limit: 20, concurrency: 5, engine_ids: []
  });
  const [scopeSentry, setScopeSentry] = useState({
    mode: 'low_load', template_id: '', template_verification_token: '',
    port_scan: true, site_identify: true, site_capture: false, tls_probe: false,
    ports: '80,443,8080,8082', concurrency: 20, all_nodes: true, node_names: []
  });

  const resource = resources.find(r => r.id === resourceId);
  const provider = String(resource?.provider || '').toLowerCase();

  const rolesRes = useResource(
    () => api.get('/roles').catch(() => ({ roles: [] })), [],
    { skip: !hasPermission('roles:read') });
  const roleOptions = useMemo(() => {
    const names = new Set(['默认']);
    for (const role of listOf(rolesRes.data, 'roles')) {
      const key = role?.name || role;
      if (key) names.add(key);
    }
    return [...names].map(value => ({ value, label: value }));
  }, [rolesRes.data]);

  const optionsKind = provider === 'arl' ? 'policies'
    : provider === 'xingrin' ? 'engines' : provider === 'scopesentry' ? 'templates' : '';
  const optionsRes = useResource(
    () => (resourceId && optionsKind
      ? api.get(`/asm/resources/${enc(resourceId)}/task-options`,
        { kind: optionsKind, page: 1, page_size: 100 }).catch(() => ({ items: [] }))
      : Promise.resolve(null)),
    [resourceId, optionsKind]
  );
  const upstreamOptions = listOf(optionsRes.data?.options || optionsRes.data, 'items');
  const nodesRes = useResource(
    () => (provider === 'scopesentry' && resourceId
      ? api.get(`/asm/resources/${enc(resourceId)}/task-options`,
        { kind: 'nodes', page: 1, page_size: 100 }).catch(() => ({ items: [] }))
      : Promise.resolve(null)),
    [resourceId, provider]
  );
  const nodes = listOf(nodesRes.data?.options || nodesRes.data, 'items');

  const selectScopeTemplate = async templateId => {
    setScopeSentry(prev => ({ ...prev, template_id: templateId, template_verification_token: '' }));
    if (!templateId) return;
    try {
      const detail = await api.get(`/asm/resources/${enc(resourceId)}/task-options`,
        { kind: 'template_detail', option_id: templateId });
      const token = detail?.verification_token || detail?.template_verification_token
        || detail?.options?.verification_token || '';
      setScopeSentry(prev => ({ ...prev, template_verification_token: token }));
      if (!token) toast.warning('模板校验令牌尚未就绪，请重新选择模板');
    } catch (err) {
      toast.error(errorMessage(err, '读取 ScopeSentry 模板校验信息失败'));
    }
  };

  const buildOptions = () => {
    if (provider === 'arl') {
      if (arl.task_mode === 'policy') {
        if (!arl.policy_id) throw new Error('请选择 ARL 策略模板');
        return { task_mode: 'policy', policy_id: arl.policy_id };
      }
      const out = {
        task_mode: 'direct', port_scan_type: arl.port_scan_type,
        domain_brute_type: arl.domain_brute_type
      };
      for (const [key] of ARL_BOOL_OPTIONS) out[key] = Boolean(arl[key]);
      return out;
    }
    if (provider === 'xingrin') {
      // BUG-26 数字字段非法显式报错，不静默改默认值
      if (!(Number(xingrin.rate_limit) > 0) || !(Number(xingrin.concurrency) > 0)) {
        throw new Error('速率限制与并发数须为正数');
      }
      const out = { ports: xingrin.ports, rate_limit: Number(xingrin.rate_limit),
        concurrency: Number(xingrin.concurrency) };
      for (const [key] of XINGRIN_BOOL_OPTIONS) out[key] = Boolean(xingrin[key]);
      if (xingrin.engine_ids.length) {
        out.engine_ids = xingrin.engine_ids.map(Number).filter(Number.isFinite);
      }
      return out;
    }
    if (provider === 'scopesentry') {
      if (scopeSentry.mode === 'template') {
        if (!scopeSentry.template_id) throw new Error('请选择 ScopeSentry 上游模板');
        if (!scopeSentry.template_verification_token) {
          throw new Error('模板校验令牌尚未就绪，请重新选择模板');
        }
        return {
          mode: 'template', template_id: scopeSentry.template_id,
          template_verification_token: scopeSentry.template_verification_token,
          all_nodes: Boolean(scopeSentry.all_nodes),
          ...(scopeSentry.all_nodes ? {} : { node_names: scopeSentry.node_names })
        };
      }
      return {
        mode: scopeSentry.mode, port_scan: Boolean(scopeSentry.port_scan),
        site_identify: Boolean(scopeSentry.site_identify),
        site_capture: Boolean(scopeSentry.site_capture),
        tls_probe: Boolean(scopeSentry.tls_probe),
        ports: scopeSentry.ports,
        concurrency: (() => {
          const n = Number(scopeSentry.concurrency);
          if (!(n > 0)) throw new Error('并发数须为正数'); // BUG-26
          return n;
        })(),
        all_nodes: Boolean(scopeSentry.all_nodes),
        ...(scopeSentry.all_nodes ? {} : { node_names: scopeSentry.node_names })
      };
    }
    return {};
  };

  const [createErrors, setCreateErrors] = useState({});
  const [confirmClose, setConfirmClose] = useState(false);
  const dirty = Boolean(name.trim() || target.trim() || agentPrompt.trim());
  const requestClose = () => {
    if (submitting) return;
    if (dirty) setConfirmClose(true);
    else onClose();
  };
  const submit = async () => {
    const nextErrors = {};
    if (!resourceId) nextErrors.resourceId = '请先选择 ASM 资源';
    if (!target.trim()) nextErrors.target = '请输入已获授权的扫描目标';
    if (provider === 'arl' && arl.task_mode === 'policy' && !arl.policy_id) {
      nextErrors.policy_id = '请选择 ARL 策略模板';
    }
    if (provider === 'scopesentry' && scopeSentry.mode === 'template'
      && !scopeSentry.template_id) {
      nextErrors.template_id = '请选择 ScopeSentry 上游模板';
    }
    setCreateErrors(nextErrors);
    const firstKey = ['resourceId', 'target', 'policy_id', 'template_id']
      .find(k => nextErrors[k]);
    if (firstKey) {
      toast.error('请修正标红的字段后再提交');
      document.getElementById(`asm-create-${firstKey}`)?.focus();
      return;
    }
    let options;
    try {
      options = buildOptions();
    } catch (err) {
      toast.error(err.message);
      return;
    }
    setSubmitting(true);
    try {
      const created = await api.post(`/asm/resources/${enc(resourceId)}/tasks`, {
        name: name.trim(),
        target: target.trim(),
        project_id: projectId,
        auto_ingest: autoIngest,
        options,
        agent_trigger: agentEnabled ? {
          enabled: true, project_id: projectId, agent_mode: agentMode,
          role_name: roleName, review_mode: reviewMode, prompt: agentPrompt
        } : undefined
      });
      toast.success('ASM 扫描任务已提交');
      onCreated(created);
    } catch (err) {
      toast.error(errorMessage(err, '创建 ASM 扫描任务失败'));
    } finally {
      setSubmitting(false);
    }
  };

  if (!enabledResources.length) {
    return (
      <Drawer open title="新建 ASM 扫描任务" onClose={onClose}>
        <Empty icon="target" title="暂无可用 ASM 资源"
          description="先添加并启用 ARL / 灯塔、星环或 ScopeSentry 资源。"
          action={<Button variant="primary" icon="plus" onClick={onGoAddResource}>新增 ASM 资源</Button>} />
      </Drawer>
    );
  }

  return (
    <Drawer open wide title="新建 ASM 扫描任务" onClose={requestClose}
      footer={(
        <>
          <Button onClick={requestClose} disabled={submitting}>取消</Button>
          <Button variant="primary" loading={submitting} onClick={submit}>提交扫描</Button>
        </>
      )}>
      <div className="form-grid">
        <Field label="ASM 资源" required error={createErrors.resourceId}
          htmlFor="asm-create-resourceId">
          <Select id="asm-create-resourceId" value={resourceId}
            invalid={Boolean(createErrors.resourceId)}
            options={enabledResources.map(r => ({
              value: r.id, label: `${r.name} (${providerLabel(r.provider)})`
            }))}
            onChange={e => { setResourceId(e.target.value); setCreateErrors(prev => ({ ...prev, resourceId: undefined })); }} />
        </Field>
        <Field label="关联项目" hint="自动校验项目目标与排除边界">
          <Select value={projectId} placeholder="不绑定项目"
            options={projectOptions(projects, projectId)}
            onChange={e => setProjectId(e.target.value)} />
        </Field>
      </div>
      <Field label="任务名称" hint="可选，留空将自动按目标生成任务名">
        <Input value={name} onChange={e => setName(e.target.value)} />
      </Field>
      <Field label="扫描目标" required error={createErrors.target}
        htmlFor="asm-create-target"
        hint="仅填写已获授权的目标，多个目标按平台约定分隔">
        <Textarea id="asm-create-target" rows={3} value={target} placeholder="example.com"
          invalid={Boolean(createErrors.target)}
          onChange={e => { setTarget(e.target.value); setCreateErrors(prev => ({ ...prev, target: undefined })); }} />
      </Field>
      <Switch checked={autoIngest} onChange={setAutoIngest}
        ariaLabel="扫描完成后自动沉淀资产与漏洞" label="扫描完成后自动沉淀资产与漏洞" />

      {provider === 'arl' ? (
        <div style={{ marginTop: 18 }}>
          <h4 style={{ marginBottom: 10 }}>ARL 扫描选项</h4>
          <div className="form-grid">
            <Field label="任务模式">
              <Select value={arl.task_mode}
                options={[
                  { value: 'direct', label: '直接配置 (direct)' },
                  { value: 'policy', label: '策略模板 (policy)' }
                ]}
                onChange={e => setArl(prev => ({ ...prev, task_mode: e.target.value }))} />
            </Field>
            {arl.task_mode === 'policy' ? (
              <Field label="策略模板" required error={createErrors.policy_id}
                htmlFor="asm-create-policy_id">
                <Select id="asm-create-policy_id" value={arl.policy_id}
                  placeholder="选择 ARL 策略" invalid={Boolean(createErrors.policy_id)}
                  options={upstreamOptions.map(p => ({
                    value: String(p.id || p._id), label: `${p.name} (${p.id || p._id})`
                  }))}
                  onChange={e => setArl(prev => ({ ...prev, policy_id: e.target.value }))} />
              </Field>
            ) : (
              <>
                <Field label="端口扫描类型">
                  <Select value={arl.port_scan_type}
                    options={[
                      { value: 'top100', label: 'Top 100' },
                      { value: 'top1000', label: 'Top 1000' },
                      { value: 'all', label: '全部端口' }
                    ]}
                    onChange={e => setArl(prev => ({ ...prev, port_scan_type: e.target.value }))} />
                </Field>
                <Field label="子域爆破字典">
                  <Select value={arl.domain_brute_type}
                    options={[
                      { value: 'test', label: 'test（小字典）' },
                      { value: 'big', label: 'big（大字典）' }
                    ]}
                    onChange={e => setArl(prev => ({ ...prev, domain_brute_type: e.target.value }))} />
                </Field>
              </>
            )}
          </div>
          {arl.task_mode === 'direct' ? (
            <div style={{ display: 'flex', gap: 16, flexWrap: 'wrap' }}>
              {ARL_BOOL_OPTIONS.map(([key, label]) => (
                <Checkbox key={key} checked={Boolean(arl[key])} label={label}
                  onChange={v => setArl(prev => ({ ...prev, [key]: v }))} />
              ))}
            </div>
          ) : null}
        </div>
      ) : null}

      {provider === 'xingrin' ? (
        <div style={{ marginTop: 18 }}>
          <h4 style={{ marginBottom: 10 }}>星环扫描选项</h4>
          <div style={{ display: 'flex', gap: 16, flexWrap: 'wrap', marginBottom: 12 }}>
            {XINGRIN_BOOL_OPTIONS.map(([key, label]) => (
              <Checkbox key={key} checked={Boolean(xingrin[key])} label={label}
                onChange={v => setXingrin(prev => ({ ...prev, [key]: v }))} />
            ))}
          </div>
          <div className="form-grid">
            <Field label="端口">
              <Input value={xingrin.ports}
                onChange={e => setXingrin(prev => ({ ...prev, ports: e.target.value }))} />
            </Field>
            <Field label="速率限制">
              <Input type="number" value={xingrin.rate_limit}
                onChange={e => setXingrin(prev => ({ ...prev, rate_limit: e.target.value }))} />
            </Field>
            <Field label="并发">
              <Input type="number" value={xingrin.concurrency}
                onChange={e => setXingrin(prev => ({ ...prev, concurrency: e.target.value }))} />
            </Field>
          </div>
          {upstreamOptions.length ? (
            <Field label="扫描引擎" hint="不选则使用平台默认引擎">
              <div style={{ display: 'flex', gap: 16, flexWrap: 'wrap' }}>
                {upstreamOptions.map(engine => (
                  <Checkbox key={engine.id} label={`${engine.name} (#${engine.id})`}
                    checked={xingrin.engine_ids.includes(engine.id)}
                    onChange={v => setXingrin(prev => ({
                      ...prev,
                      engine_ids: v
                        ? [...prev.engine_ids, engine.id]
                        : prev.engine_ids.filter(id => id !== engine.id)
                    }))} />
                ))}
              </div>
            </Field>
          ) : null}
        </div>
      ) : null}

      {provider === 'scopesentry' ? (
        <div style={{ marginTop: 18 }}>
          <h4 style={{ marginBottom: 10 }}>ScopeSentry 扫描选项</h4>
          <div className="form-grid">
            <Field label="模式">
              <Select value={scopeSentry.mode}
                options={[
                  { value: 'low_load', label: '低负载 (low_load)' },
                  { value: 'template', label: '上游模板 (template)' }
                ]}
                onChange={e => setScopeSentry(prev => ({ ...prev, mode: e.target.value }))} />
            </Field>
            {scopeSentry.mode === 'template' ? (
              <Field label="上游模板" required error={createErrors.template_id}
                htmlFor="asm-create-template_id"
                hint={scopeSentry.template_id
                  ? (scopeSentry.template_verification_token ? '模板校验令牌已就绪' : '校验令牌获取中…')
                  : undefined}>
                <Select id="asm-create-template_id" value={scopeSentry.template_id}
                  placeholder="选择 ScopeSentry 模板"
                  invalid={Boolean(createErrors.template_id)}
                  options={upstreamOptions.map(tpl => ({
                    value: String(tpl.id || tpl._id), label: `${tpl.name} (${tpl.id || tpl._id})`
                  }))}
                  onChange={e => selectScopeTemplate(e.target.value)} />
              </Field>
            ) : (
              <>
                <Field label="端口">
                  <Input value={scopeSentry.ports}
                    onChange={e => setScopeSentry(prev => ({ ...prev, ports: e.target.value }))} />
                </Field>
                <Field label="并发">
                  <Input type="number" value={scopeSentry.concurrency}
                    onChange={e => setScopeSentry(prev => ({ ...prev, concurrency: e.target.value }))} />
                </Field>
              </>
            )}
          </div>
          {scopeSentry.mode !== 'template' ? (
            <div style={{ display: 'flex', gap: 16, flexWrap: 'wrap', marginBottom: 12 }}>
              {[['port_scan', '端口扫描'], ['site_identify', '站点识别'],
                ['site_capture', '站点截图'], ['tls_probe', 'TLS 探测']].map(([key, label]) => (
                <Checkbox key={key} checked={Boolean(scopeSentry[key])} label={label}
                  onChange={v => setScopeSentry(prev => ({ ...prev, [key]: v }))} />
              ))}
            </div>
          ) : null}
          <Switch checked={scopeSentry.all_nodes}
            onChange={v => setScopeSentry(prev => ({ ...prev, all_nodes: v }))}
            ariaLabel="使用全部扫描节点" label="使用全部扫描节点" />
          {!scopeSentry.all_nodes && nodes.length ? (
            <div style={{ display: 'flex', gap: 16, flexWrap: 'wrap', marginTop: 10 }}>
              {nodes.map(node => {
                const nodeName = node.name || node.id;
                return (
                  <Checkbox key={nodeName} label={nodeName}
                    checked={scopeSentry.node_names.includes(nodeName)}
                    onChange={v => setScopeSentry(prev => ({
                      ...prev,
                      node_names: v
                        ? [...prev.node_names, nodeName]
                        : prev.node_names.filter(n => n !== nodeName)
                    }))} />
                );
              })}
            </div>
          ) : null}
        </div>
      ) : null}

      <div style={{ marginTop: 20 }}>
        <Switch checked={agentEnabled} onChange={setAgentEnabled}
          ariaLabel="扫描完成后触发 Agent 分析" label="扫描完成后触发 Agent 分析" />
        {agentEnabled ? (
          <div style={{ marginTop: 12 }}>
            <div className="form-grid">
              <Field label="代理模式">
                <Select value={agentMode}
                  options={[
                    { value: 'single', label: '单代理' },
                    { value: 'deep', label: 'Deep' },
                    { value: 'plan_execute', label: 'Plan-Execute' },
                    { value: 'supervisor', label: 'Supervisor' }
                  ]}
                  onChange={e => setAgentMode(e.target.value)} />
              </Field>
              <Field label="角色预设">
                <Select value={roleName} options={roleOptions}
                  onChange={e => setRoleName(e.target.value)} />
              </Field>
              <Field label="审批模式">
                <Select value={reviewMode} placeholder="沿用全局设置"
                  options={[
                    { value: 'off', label: '关闭审批' },
                    { value: 'human', label: '人工审批' },
                    { value: 'audit_agent', label: 'Agent 审批' },
                    { value: 'review_edit', label: 'Agent 审查编辑' }
                  ]}
                  onChange={e => setReviewMode(e.target.value)} />
              </Field>
            </div>
            <Field label="分析提示词" hint="可选，留空使用任务中心默认提示">
              <Textarea rows={3} value={agentPrompt}
                onChange={e => setAgentPrompt(e.target.value)} />
            </Field>
          </div>
        ) : null}
      </div>
      <Confirm open={confirmClose} title="放弃未提交的扫描任务？" danger
        confirmLabel="放弃填写"
        message="扫描任务表单有未提交的内容，关闭后将丢失。确定放弃吗？"
        onConfirm={() => { setConfirmClose(false); onClose(); }}
        onCancel={() => setConfirmClose(false)} />
    </Drawer>
  );
}

/* ================= 导入资产 / 漏洞 ================= */

function ImportDrawer({ kind, task, itemKeys, projects, onClose }) {
  const toast = useToast();
  const isAssets = kind === 'assets';
  const [projectId, setProjectId] = useState(task.project_id || '');
  const [createCollection, setCreateCollection] = useState(true);
  const [collectionName, setCollectionName] = useState(
    `ASM · ${providerLabel(task.provider)} · ${task.name || task.target || task.id}`);
  const [assetTypes, setAssetTypes] = useState(['site', 'service', 'ip', 'domain']);
  const [minSeverity, setMinSeverity] = useState('low');
  const [includeExposures, setIncludeExposures] = useState(false);
  const [resultTypes, setResultTypes] = useState(['vuln', 'nuclei']);
  const [submitting, setSubmitting] = useState(false);
  const [result, setResult] = useState(null);

  const toggleIn = (list, setList, value, checked) => setList(
    checked ? [...new Set([...list, value])] : list.filter(v => v !== value));

  const submit = async () => {
    setSubmitting(true);
    try {
      const payload = isAssets
        ? await api.post(`/asm/tasks/${enc(task.id)}/import-assets`, {
          project_id: projectId,
          create_collection: Boolean(projectId && createCollection),
          collection_name: projectId && createCollection ? collectionName.trim() : '',
          asset_types: assetTypes,
          item_keys: itemKeys
        })
        : await api.post(`/asm/tasks/${enc(task.id)}/import-vulnerabilities`, {
          project_id: projectId,
          min_severity: minSeverity,
          include_exposures: includeExposures,
          result_types: resultTypes,
          item_keys: itemKeys
        });
      setResult(payload);
      toast.success(isAssets
        ? `导入完成：新增 ${payload?.created || 0} 条，更新 ${payload?.updated || 0} 条`
        : `漏洞导入完成：新建 ${payload?.created || 0} 条，去重跳过 ${payload?.skipped_duplicate || 0} 条`);
    } catch (err) {
      toast.error(errorMessage(err, isAssets ? '导入统一资产库失败' : '导入漏洞管理失败'));
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <Drawer open title={isAssets ? '导入统一资产库' : '导入漏洞管理'} onClose={onClose}
      footer={(
        <>
          <Button onClick={onClose} disabled={submitting}>关闭</Button>
          <Button variant="primary" loading={submitting} onClick={submit}>
            {isAssets ? '开始导入资产' : '开始导入漏洞'}
          </Button>
        </>
      )}>
      <p className="muted small" style={{ marginTop: 0 }}>
        来源任务：{task.name || task.target || task.id}
        {itemKeys.length ? ` · 仅导入所选 ${formatNumber(itemKeys.length)} 条结果` : ' · 导入全部匹配结果'}
      </p>
      <Field label="目标项目">
        <Select value={projectId} placeholder="不绑定项目"
          options={projectOptions(projects, projectId)}
          onChange={e => setProjectId(e.target.value)} />
      </Field>
      {isAssets ? (
        <>
          <Field label="资产类型">
            <div style={{ display: 'flex', gap: 16, flexWrap: 'wrap' }}>
              {[['site', '站点'], ['service', '服务'], ['ip', 'IP'], ['domain', '域名']]
                .map(([value, label]) => (
                  <Checkbox key={value} label={label} checked={assetTypes.includes(value)}
                    onChange={v => toggleIn(assetTypes, setAssetTypes, value, v)} />
                ))}
            </div>
          </Field>
          <Switch checked={createCollection} onChange={setCreateCollection}
            ariaLabel="同时创建资产集合（需绑定项目）" label="同时创建资产集合（需绑定项目）" />
          {projectId && createCollection ? (
            <Field label="集合名称" >
              <Input value={collectionName}
                onChange={e => setCollectionName(e.target.value)} />
            </Field>
          ) : null}
        </>
      ) : (
        <>
          <Field label="最低严重度">
            <Select value={minSeverity}
              options={[
                { value: 'critical', label: '严重' }, { value: 'high', label: '高危' },
                { value: 'medium', label: '中危' }, { value: 'low', label: '低危' },
                { value: 'info', label: '信息' }
              ]}
              onChange={e => setMinSeverity(e.target.value)} />
          </Field>
          <Field label="结果类型">
            <div style={{ display: 'flex', gap: 16, flexWrap: 'wrap' }}>
              {[['vuln', '漏洞'], ['nuclei', 'Nuclei'], ['fileleak', '文件泄露'],
                ['sensitive', '敏感信息']].map(([value, label]) => (
                <Checkbox key={value} label={label} checked={resultTypes.includes(value)}
                  onChange={v => toggleIn(resultTypes, setResultTypes, value, v)} />
              ))}
            </div>
          </Field>
          <Switch checked={includeExposures}
            onChange={v => {
              setIncludeExposures(v);
              setResultTypes(prev => {
                const set = new Set(prev);
                if (v) { set.add('fileleak'); set.add('sensitive'); }
                else { set.delete('fileleak'); set.delete('sensitive'); }
                return [...set];
              });
            }}
            ariaLabel="包含文件泄露与敏感信息暴露" label="包含文件泄露与敏感信息暴露" />
        </>
      )}
      {result ? (
        <div style={{ marginTop: 16 }}>
          <Alert tone="success">
            {isAssets
              ? `新增 ${result.created || 0}、更新 ${result.updated || 0}、跳过 ${result.skipped || 0}`
              : `新建 ${result.created || 0}、去重跳过 ${result.skipped_duplicate || 0}`}
          </Alert>
          <div style={{ marginTop: 12 }}><JsonView value={result} /></div>
        </div>
      ) : null}
    </Drawer>
  );
}

/* ================= Agent 联动记录 ================= */

function ContinuationsSection() {
  const [status, setStatus] = useState('');
  const [query, setQuery] = useState('');
  const [appliedQuery, setAppliedQuery] = useState('');
  const [page, setPage] = useState(1);
  const res = useResource(
    () => api.get('/asm/agent-continuations', {
      status: status || undefined, query: appliedQuery || undefined,
      page, page_size: 20
    }),
    [status, appliedQuery, page],
    { pollMs: 15000 }
  );
  const items = listOf(res.data, 'items');
  const total = Number(res.data?.total ?? items.length);
  const hasActive = items.some(item =>
    ['waiting', 'ready', 'queued', 'running', 'retry'].includes(item.status));

  return (
    <Card title="Agent 异步联动记录">
      <div>
        <Toolbar>
          <SearchInput value={query} placeholder="搜索对话、任务…"
            onChange={setQuery}
            onSubmit={v => { setAppliedQuery(v.trim()); setPage(1); }} />
          <Button icon="search"
            onClick={() => { setAppliedQuery(query.trim()); setPage(1); }}>筛选</Button>
          <Select value={status} placeholder="全部状态" aria-label="联动状态"
            options={Object.entries(CONTINUATION_STATUS)
              .map(([value, [label]]) => ({ value, label }))}
            onChange={e => { setStatus(e.target.value); setPage(1); }} />
          {(appliedQuery || status) ? (
            <Button size="sm" variant="text" onClick={() => {
              setQuery(''); setAppliedQuery(''); setStatus(''); setPage(1);
            }}>清除筛选</Button>
          ) : null}
          <Toolbar.Spacer />
          {hasActive ? <span className="muted small">有联动进行中，自动刷新</span> : null}
          <Button icon="refresh" loading={res.loading} onClick={() => res.reload()}>刷新</Button>
        </Toolbar>
      </div>
      {res.error && !res.loading ? (
        <ErrorState error={res.error} onRetry={() => res.reload()} />
      ) : (
        <Table sortable={false}
          columns={[
            {
              key: 'conversation_title', label: '来源对话', ellipsis: true,
              title: r => r.conversation_title || r.conversation_id || '',
              render: r => r.conversation_title || r.conversation_id || '—'
            },
            {
              key: 'trigger_source', label: '触发来源', width: 150,
              render: r => triggerLabel(r.trigger_source)
            },
            {
              key: 'status', label: '状态', width: 190,
              render: r => <MetaTag map={CONTINUATION_STATUS} value={r.status} />
            },
            {
              key: 'tasks', label: '关联扫描任务', ellipsis: true,
              title: r => (Array.isArray(r.tasks) ? r.tasks : [])
                .map(t => t.name || t.target || t.id).join('、'),
              render: r => {
                const tasks = Array.isArray(r.tasks) ? r.tasks : [];
                if (!tasks.length) return '—';
                return (
                  <span style={{ display: 'inline-flex', gap: 6, flexWrap: 'wrap' }}>
                    {tasks.map((t, i) => (
                      <Tag key={t.id || i} tone="info">
                        {t.name || t.target || t.id} · {TASK_STATUS[String(t.status || '').toLowerCase()]?.[0] || (t.status ? '未知状态' : '')}
                      </Tag>
                    ))}
                  </span>
                );
              }
            },
            {
              key: 'updated_at', label: '更新时间', width: 150,
              render: r => (
                <span title={formatTime(r.updated_at, { seconds: true })}>
                  {formatTime(r.updated_at)}
                </span>
              )
            }
          ]}
          rows={items} rowKey={r => r.id} loading={res.loading}
          emptyTitle={(appliedQuery || status) ? '没有符合条件的结果' : '暂无联动记录'}
          emptyDescription={(appliedQuery || status)
            ? '当前筛选下没有联动记录。'
            : 'ASM 扫描完成后唤醒 Agent 的记录会显示在这里。'}
          emptyAction={(appliedQuery || status) ? (
            <Button size="sm" onClick={() => {
              setQuery(''); setAppliedQuery(''); setStatus(''); setPage(1);
            }}>清除筛选</Button>
          ) : null}
          pagination={{
            page, pageSize: 20, total,
            onPage: next => { setPage(next); setSelectedKeys([]); }, onPageSize: () => {}
          }}
        />
      )}
    </Card>
  );
}
