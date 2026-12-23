import { useCallback, useEffect, useState } from 'react';
import { api, errorMessage } from '../../lib/http.js';
import { navigate, patchQuery, useQuery } from '../../lib/router.js';
import { useAuth } from '../../lib/auth.jsx';
import {
  displayValue, formatNumber, formatRelative, formatTime
} from '../../lib/format.js';
import {
  Alert, Button, Card, Checkbox, Confirm, Drawer, Empty, ErrorState, Field,
  Input, JsonView, MarkdownView, Menu, PageHeader, SearchInput, Select,
  SkeletonRows, Switch, Table, Tabs, Tag, Textarea, Toolbar, useToast
} from '../../components/ui.jsx';
import {
  AcceptanceTab, AssetsTab, AssessmentStatusTag, EvidenceTab,
  FactsTab, FindingsTab, GraphTab, IntentsTab, PanelState, ReportTab,
  STATUS_LABELS, enumLabel, isRevisionConflict, listOf, titleOf, useLoad
} from './tabs.jsx';
import {
  AuthorizationTag, ScopeDisciplineFields, ScopeDisciplinePanel
} from '../../components/ScopeDiscipline.jsx';
import {
  disciplineFromAssessment, payloadFromForm, validateDisciplineForm
} from '../../lib/scope-discipline.js';

/**
 * 深度测评（契约盘点 §5）：列表 / 新建 / 删除 / 控制动作；
 * 详情 9 页签（概览/意图/事实/资产/图谱/漏洞/验收/证据/报告）。
 * 深链接：?id=&tab=&create=1&project_id=&criterion=&step_id=&fact_id=&observation=
 * 写操作携带 revision 乐观锁，冲突时提示并刷新。
 */

const TABS = [
  { key: 'overview', label: '概览' },
  { key: 'intents', label: '探索意图' },
  { key: 'facts', label: '事实' },
  { key: 'assets', label: '资产与攻击面' },
  { key: 'graph', label: '探索图谱' },
  { key: 'findings', label: '漏洞' },
  { key: 'acceptance', label: '验收' },
  { key: 'evidence', label: '证据' },
  { key: 'report', label: '报告' }
];
const ACTIVE_STATUSES = ['running', 'pausing', 'cancelling'];
const FILTER_STATUSES = [
  'draft', 'pending', 'running', 'paused', 'blocked', 'needs_review',
  'completed', 'failed', 'cancelled', 'stopped_no_yield'
];


/** R5 停滞对象人话化，不暴露原始 JSON。 */
export function formatStall(stall) {
  if (!stall) return '';
  if (typeof stall === 'string') return stall;
  const parts = [];
  const reason = stall.reason || stall.message || stall.detail;
  if (reason) parts.push(String(reason));
  const blocked = stall.blocked_ids || stall.blockedIds || [];
  if (Array.isArray(blocked) && blocked.length) parts.push(`受阻步骤 ${blocked.length} 个`);
  if (stall.can_auto_resolve === false || stall.canAutoResolve === false) {
    parts.push('无法自动恢复，需要人工处理');
  } else if (stall.can_auto_resolve || stall.canAutoResolve) {
    parts.push('可自动恢复');
  }
  if (stall.since || stall.stalled_since) parts.push(`自 ${stall.since || stall.stalled_since} 起无进展`);
  return parts.join('；') || '测评长时间无进展，请查看意图与步骤状态';
}

function optionsOf(payload, key, labelKeys = ['name', 'label', 'title']) {
  return listOf(payload, key).map(item => {
    if (typeof item === 'string') return { value: item, label: item };
    const value = item.id ?? item.name ?? item.value;
    const label = labelKeys.map(k => item[k]).find(Boolean) || value;
    return { value: String(value), label: String(label) };
  }).filter(o => o.value && o.value !== 'undefined');
}

export default function DeepAssessmentsPage() {
  const { hasPermission } = useAuth();
  const [query] = useQuery();
  const id = query.id || query.assessment_id || '';
  const canRead = hasPermission('assessments:read');
  const canWrite = hasPermission('assessments:write');
  const canDelete = hasPermission('assessments:delete');
  const canExecute = hasPermission('agent:execute');

  if (!canRead) {
    return (
      <div>
        <PageHeader title="深度测评" description="面向目标的长时间自主探索测评。" />
        <Card pad>
          <Empty icon="lock" title="无权访问深度测评"
            description="当前账号没有深度测评读取权限（assessments:read），请联系管理员开通。" />
        </Card>
      </div>
    );
  }
  return (
    <div className="pg-deep">
      <style>{`.pg-deep .toolbar{row-gap:8px}.pg-deep .toolbar .select,.pg-deep .toolbar>.input{border-radius:var(--radius-pill);min-height:34px;padding-left:14px}.pg-deep .toolbar .select{padding-right:28px;min-width:132px}.pg-deep .toolbar .search-input{flex:0 1 320px}.pg-deep .toolbar .search-input .input{border-radius:var(--radius-pill);min-height:34px}.pg-deep .toolbar .btn:not(.btn-primary):not(.btn-danger):not(.btn-text){border-color:transparent;background:var(--surface-2)}.pg-deep .toolbar .btn:not(.btn-primary):not(.btn-danger):not(.btn-text):hover:not(:disabled){background:var(--surface-hover)}.pg-deep .grid-stats{padding-bottom:18px;border-bottom:1px solid var(--hairline-2);margin-bottom:22px!important}.pg-deep .stat-value,.pg-deep .table td{font-variant-numeric:tabular-nums}.pg-deep .card-head{padding-bottom:10px}.pg-deep h4{font-size:14px}.pg-deep .kv{row-gap:10px}.pg-deep .tabs{margin-bottom:20px}.pg-deep details>summary{padding:4px 0}.pg-deep details>summary:hover{color:var(--brand)}.pg-deep .grid{gap:28px 40px}.pg-deep .table .input,.pg-deep .table .select{min-height:32px;border-radius:8px}.pg-deep .sheet-body .toolbar .select{min-width:0}`}</style>
      {id
        ? <Workbench id={id} query={query} canWrite={canWrite}
          canDelete={canDelete} canExecute={canExecute} />
        : <AssessmentList query={query} canWrite={canWrite} canDelete={canDelete} />}
    </div>
  );
}

/* ================= 列表 ================= */
function AssessmentList({ query, canWrite, canDelete }) {
  const toast = useToast();
  const [search, setSearch] = useState('');
  const [appliedSearch, setAppliedSearch] = useState('');
  const [status, setStatus] = useState('');
  const [archived, setArchived] = useState(false);
  const [page, setPage] = useState(0);
  const [createOpen, setCreateOpen] = useState(false);
  const [deleteTarget, setDeleteTarget] = useState(null);
  const [deleting, setDeleting] = useState(false);

  useEffect(() => {
    if (query.create === '1' && canWrite) setCreateOpen(true);
  }, [query.create, canWrite]);

  const { data, loading, error, reload } = useLoad(
    () => api.get('/deep-assessments', {
      q: appliedSearch || undefined,
      status: status || undefined,
      limit: 20,
      offset: page * 20,
      archived: archived ? 1 : undefined
    }),
    [appliedSearch, status, page, archived]);
  const rows = listOf(data, 'tasks', 'items');

  const doDelete = async () => {
    if (!deleteTarget) return;
    setDeleting(true);
    try {
      await api.del(`/deep-assessments/${encodeURIComponent(deleteTarget.id)}`);
      toast.success('已删除测评');
      setDeleteTarget(null);
      reload();
    } catch (err) {
      toast.error(errorMessage(err, '删除测评失败'));
    } finally {
      setDeleting(false);
    }
  };

  return (
    <div>
      <PageHeader title="深度测评"
        description="面向目标的长时间自主探索：规划意图、沉淀事实、关联证据并生成报告。"
        actions={canWrite ? (
          <Button variant="primary" icon="plus" onClick={() => setCreateOpen(true)}>
            新建测评
          </Button>
        ) : null} />
      <Card pad>
        <Toolbar>
          <SearchInput value={search} placeholder="搜索测评名称或目标…"
            onChange={setSearch} onSubmit={v => { setAppliedSearch(v.trim()); setPage(0); }} />
          <Button icon="search"
            onClick={() => { setAppliedSearch(search.trim()); setPage(0); }}>搜索</Button>
          <Select value={status} aria-label="测评状态" style={{ width: 170 }}
            options={[{ value: '', label: '全部状态' },
              ...FILTER_STATUSES.map(v => ({ value: v, label: STATUS_LABELS[v] || '未知状态' }))]}
            onChange={e => { setStatus(e.target.value); setPage(0); }} />
          <Switch checked={archived} ariaLabel="含已归档" label="含已归档"
            onChange={v => { setArchived(v); setPage(0); }} />
          {(appliedSearch || status || archived) ? (
            <Button size="sm" variant="text" onClick={() => {
              setSearch(''); setAppliedSearch(''); setStatus('');
              setArchived(false); setPage(0);
            }}>清除筛选</Button>
          ) : null}
          <Toolbar.Spacer />
          <Button icon="refresh" loading={loading} onClick={reload}>刷新</Button>
        </Toolbar>
        <PanelState loading={loading} error={error} empty={!rows.length} onRetry={reload}
          emptyTitle={(appliedSearch || status || archived)
            ? '没有符合条件的结果' : '暂无测评'}
          emptyDescription={(appliedSearch || status || archived)
            ? '没有匹配筛选条件的测评。' : '点击「新建测评」创建第一个深度测评。'}
          emptyAction={(appliedSearch || status || archived) ? (
            <Button size="sm" onClick={() => {
              setSearch(''); setAppliedSearch(''); setStatus('');
              setArchived(false); setPage(0);
            }}>清除筛选</Button>
          ) : canWrite ? (
            <Button size="sm" variant="primary" icon="plus"
              onClick={() => setCreateOpen(true)}>新建测评</Button>
          ) : null}>
          <Table sortable={false} rows={rows} rowKey={row => row.id}
            columns={[
              {
                key: 'name', label: '测评', ellipsis: true,
                title: row => [row.name, row.objective].filter(Boolean).join(' · '),
                render: row => (
                  <span>
                    <strong title={row.name}>{row.name || '未命名测评'}</strong>
                    {row.objective ? (
                      <span className="muted small ellipsis"
                        style={{ display: 'block' }} title={row.objective}>
                        {row.objective}
                      </span>
                    ) : null}
                  </span>
                )
              },
              {
                key: 'status', label: '状态', width: 150,
                render: row => (
                  <span style={{ display: 'inline-flex', gap: 6, flexWrap: 'wrap' }}>
                    <AssessmentStatusTag status={row.status} />
                    <AuthorizationTag discipline={disciplineFromAssessment(row)} />
                    {row.archived ? <Tag>已归档</Tag> : null}
                    {row.review_count > 0 ? (
                      <Tag tone="warning">待核对 {formatNumber(row.review_count)}</Tag>
                    ) : null}
                  </span>
                )
              },
              {
                key: 'role', label: '角色', width: 130, ellipsis: true,
                title: row => row.role || '', render: row => displayValue(row.role)
              },
              {
                key: 'tokens_used', label: 'Token', width: 110, numeric: true,
                sortValue: row => Number(row.tokens_used) || 0,
                render: row => formatNumber(row.tokens_used)
              },
              {
                key: 'updated_at', label: '更新时间', width: 160,
                render: row => (
                  <span title={formatTime(row.updated_at || row.created_at,
                    { seconds: true })}>
                    {formatRelative(row.updated_at || row.created_at)}
                  </span>
                )
              }
            ]}
            actions={row => (
              <>
                <Button variant="text" size="sm"
                  onClick={() => patchQuery({ id: row.id, tab: 'overview', create: null })}>
                  打开
                </Button>
                <Button variant="text" size="sm"
                  onClick={() => patchQuery({ id: row.id, tab: 'report', create: null })}>
                  报告
                </Button>
                {canDelete ? (
                  <Button variant="text" size="sm" className="danger"
                    onClick={() => setDeleteTarget(row)}>删除</Button>
                ) : null}
              </>
            )} />
          <div style={{ borderTop: '1px solid var(--hairline-2)', paddingTop: 12 }}>
          <Toolbar>
            <span className="muted small">第 {formatNumber(page + 1)} 页 · 本页 {formatNumber(rows.length)} 条</span>
            <Toolbar.Spacer />
            <Button size="sm" disabled={page <= 0} onClick={() => setPage(p => p - 1)}>
              上一页
            </Button>
            <Button size="sm" disabled={!data?.has_more && rows.length < 20}
              onClick={() => setPage(p => p + 1)}>下一页</Button>
          </Toolbar>
          </div>
        </PanelState>
      </Card>

      <CreateDrawer open={createOpen} initialProjectId={query.project_id || ''}
        onClose={() => { setCreateOpen(false); patchQuery({ create: null }, { replace: true }); }}
        onCreated={task => {
          setCreateOpen(false);
          reload();
          if (task?.id) patchQuery({ id: task.id, tab: 'overview', create: null });
        }} />
      <Confirm open={Boolean(deleteTarget)} title="删除测评" danger confirmLabel="删除"
        message={`确定删除测评「${deleteTarget?.name || '未命名测评'}」吗？其意图、事实与证据将一并移除，不可恢复。`}
        loading={deleting} onConfirm={doDelete} onCancel={() => setDeleteTarget(null)} />
    </div>
  );
}

/* ================= 新建 ================= */
function CreateDrawer({ open, initialProjectId, onClose, onCreated }) {
  const toast = useToast();
  const [form, setForm] = useState({
    name: '', objective: '', scope: '', criteria: '', project_id: initialProjectId,
    role: '', model: '', language: 'zh-CN', hitl_policy: '', noise_profile: '',
    capability_policy: 'shadow', no_yield_minutes: 0,
    no_yield_min_severity: 'medium', proxy_mode: 'inherit',
    proxy_url: '', proxy_pool: '', concurrency: 2, auto_resume: true,
    discipline: {
      targetsText: '', authorizer: '', confirmed: false,
      acceptanceItems: [{ id: 'a1', text: '', achieved: false, evidenceNote: '' }],
      timeBudgetMinutes: 0, costBudgetYuan: 0
    }
  });
  const [disciplineErrors, setDisciplineErrors] = useState({});
  const [saving, setSaving] = useState(false);
  const [objectiveError, setObjectiveError] = useState('');
  const [confirmClose, setConfirmClose] = useState(false);
  const dirty = Boolean(form.name.trim() || form.objective.trim()
    || form.discipline.targetsText.trim() || form.discipline.authorizer.trim()
    || form.hitl_policy.trim());
  const requestClose = () => {
    if (saving) return;
    if (dirty) setConfirmClose(true);
    else onClose();
  };
  const options = useLoad(
    () => (open ? api.get('/deep-assessments/options') : Promise.resolve(null)), [open]);
  const set = (key, value) => setForm(prev => ({ ...prev, [key]: value }));

  useEffect(() => {
    if (open && initialProjectId) set('project_id', initialProjectId);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, initialProjectId]);

  const submit = async () => {
    if (!form.objective.trim()) {
      setObjectiveError('请填写测评目标');
      toast.error('请修正标红的字段后再创建');
      document.getElementById('deep-objective')?.focus();
      return;
    }
    setObjectiveError('');
    const disciplineCheck = validateDisciplineForm(
      form.discipline, [form.objective]);
    const nextDisciplineErrors = { ...disciplineCheck.errors };
    if (!form.discipline.confirmed) {
      nextDisciplineErrors.confirmed = '请勾选授权确认后再创建';
    }
    setDisciplineErrors(nextDisciplineErrors);
    if (Object.keys(nextDisciplineErrors).length) {
      toast.error('请修正标红的字段后再创建');
      return;
    }
    if (!Number.isInteger(Number(form.concurrency)) || Number(form.concurrency) < 1
      || Number(form.concurrency) > 16 || String(form.concurrency).trim() === '') {
      toast.error('并发数须为 1–16 的整数，不会自动改成默认值'); // BUG-26
      return;
    }
    const disciplinePayload = payloadFromForm(form.discipline, disciplineCheck.targets);
    setSaving(true);
    const proxyPolicy = form.proxy_mode === 'fixed'
      ? { mode: 'fixed', proxy_url: form.proxy_url.trim() }
      : form.proxy_mode === 'pool'
        ? { mode: 'pool', proxy_pool: form.proxy_pool.trim(), strategy: 'round_robin' }
        : undefined;
    try {
      const payload = await api.post('/deep-assessments', {
        name: form.name.trim(),
        objective: form.objective.trim(),
        scope: disciplinePayload.authorizedTargets.join('\n'),
        criteria: disciplinePayload.acceptanceItems.map(item => item.text).join('\n'),
        authorized_targets: disciplinePayload.authorizedTargets,
        authorizer: disciplinePayload.authorizer,
        authorization_confirmed: disciplinePayload.authorizationConfirmed,
        acceptance_items: disciplinePayload.acceptanceItems,
        time_budget_minutes: disciplinePayload.timeBudgetMinutes,
        cost_budget_cents: disciplinePayload.costBudgetCents,
        cost_currency: disciplinePayload.costCurrency,
        project_id: form.project_id || '',
        role: form.role || '',
        model: form.model || '',
        language: form.language || 'zh-CN',
        fallback_models: [],
        hitl_policy: form.hitl_policy || '',
        noise_profile: form.noise_profile || '',
        capability_policy: form.capability_policy || 'shadow',
        no_yield_minutes: Math.max(0, Number(form.no_yield_minutes) || 0),
        no_yield_min_severity: form.no_yield_min_severity || 'medium',
        proxy_mode: form.proxy_mode,
        proxy_policy: proxyPolicy,
        concurrency: Number(form.concurrency),
        auto_resume: form.auto_resume !== false
      });
      toast.success('已创建测评');
      onCreated?.(payload?.task || payload);
    } catch (err) {
      toast.error(errorMessage(err, '创建测评失败'));
    } finally {
      setSaving(false);
    }
  };

  return (
    <Drawer open={open} wide title="新建测评" onClose={requestClose}
      footer={(
        <>
          <Button onClick={requestClose} disabled={saving}>取消</Button>
          <Button variant="primary" loading={saving} onClick={submit}>创建</Button>
        </>
      )}>
      {options.error ? (
        <div style={{ marginBottom: 12 }}>
          <Alert tone="warning">选项加载失败，模型/角色/项目可留空使用默认：
            {errorMessage(options.error)}</Alert>
        </div>
      ) : null}
      <div className="form-grid">
        <Field label="测评名称">
          <Input value={form.name} placeholder="例如：支付系统深度测评"
            onChange={e => set('name', e.target.value)} />
        </Field>
        <Field label="关联项目">
          <Select value={form.project_id}
            options={[{ value: '', label: '不关联项目' },
              ...optionsOf(options.data, 'projects')]}
            onChange={e => set('project_id', e.target.value)} />
        </Field>
      </div>
      <Field label="目标" required error={objectiveError} htmlFor="deep-objective"
        hint="描述要探索的目标、范围边界与期望成果">
        <Textarea id="deep-objective" rows={3} value={form.objective}
          invalid={Boolean(objectiveError)}
          onChange={e => { set('objective', e.target.value); setObjectiveError(''); }} />
      </Field>
      <ScopeDisciplineFields value={form.discipline} errors={disciplineErrors}
        idPrefix="deep-scope"
        onChange={discipline => {
          set('discipline', discipline);
          setDisciplineErrors({});
        }} />
      <div className="form-grid">
        <Field label="模型渠道">
          <Select value={form.model}
            options={[{ value: '', label: '默认渠道' },
              ...optionsOf(options.data, 'models')]}
            onChange={e => set('model', e.target.value)} />
        </Field>
        <Field label="角色">
          <Select value={form.role}
            options={[{ value: '', label: '默认角色' },
              ...optionsOf(options.data, 'roles')]}
            onChange={e => set('role', e.target.value)} />
        </Field>
        <Field label="并发数">
          <Input type="number" min="1" max="16" value={form.concurrency}
            onChange={e => set('concurrency', e.target.value)} />
        </Field>
        <Field label="输出语言">
          <Select value={form.language}
            options={[{ value: 'zh-CN', label: '简体中文' },
              { value: 'en-US', label: 'English' }]}
            onChange={e => set('language', e.target.value)} />
        </Field>
        <Field label="能力策略">
          <Select value={form.capability_policy}
            options={[{ value: 'shadow', label: '影子模式（shadow）' },
              { value: 'enforce', label: '强制执行（enforce）' },
              { value: 'off', label: '关闭（off）' }]}
            onChange={e => set('capability_policy', e.target.value)} />
        </Field>
        <Field label="噪声档位">
          <Select value={form.noise_profile}
            options={[{ value: '', label: '默认' },
              { value: 'quiet', label: '低噪声' },
              { value: 'normal', label: '常规' },
              { value: 'aggressive', label: '高强度' }]}
            onChange={e => set('noise_profile', e.target.value)} />
        </Field>
        <Field label="无成果止损（分钟，0 关闭）">
          <Input type="number" min="0" value={form.no_yield_minutes}
            onChange={e => set('no_yield_minutes', e.target.value)} />
        </Field>
        <Field label="止损最低严重度">
          <Select value={form.no_yield_min_severity}
            options={[{ value: 'low', label: '低危' }, { value: 'medium', label: '中危' },
              { value: 'high', label: '高危' }, { value: 'critical', label: '严重' }]}
            onChange={e => set('no_yield_min_severity', e.target.value)} />
        </Field>
        <Field label="代理模式">
          <Select value={form.proxy_mode}
            options={[{ value: 'inherit', label: '跟随全局' },
              { value: 'direct', label: '直连' },
              { value: 'fixed', label: '固定代理' },
              { value: 'pool', label: '代理池' }]}
            onChange={e => set('proxy_mode', e.target.value)} />
        </Field>
        {form.proxy_mode === 'fixed' ? (
          <Field label="代理地址">
            <Input value={form.proxy_url} placeholder="http://127.0.0.1:8080"
              onChange={e => set('proxy_url', e.target.value)} />
          </Field>
        ) : null}
        {form.proxy_mode === 'pool' ? (
          <Field label="代理池">
            <Input value={form.proxy_pool} placeholder="代理池标识或地址列表"
              onChange={e => set('proxy_pool', e.target.value)} />
          </Field>
        ) : null}
      </div>
      <Field label="人工审核策略（选填）">
        <Input value={form.hitl_policy} placeholder="留空使用全局默认策略"
          onChange={e => set('hitl_policy', e.target.value)} />
      </Field>
      <Checkbox checked={form.auto_resume} label="中断后自动恢复（auto_resume）"
        onChange={v => set('auto_resume', v)} />
      <Confirm open={confirmClose} title="放弃未保存的测评草稿？" danger
        confirmLabel="放弃填写"
        message="新建测评表单有未保存的内容，关闭后将丢失。确定放弃吗？"
        onConfirm={() => { setConfirmClose(false); onClose(); }}
        onCancel={() => setConfirmClose(false)} />
    </Drawer>
  );
}

/* ================= 详情工作台 ================= */
function Workbench({ id, query, canWrite, canDelete, canExecute }) {
  const toast = useToast();
  const tab = TABS.some(t => t.key === query.tab) ? query.tab : 'overview';
  const [busy, setBusy] = useState('');
  const [messageMode, setMessageMode] = useState('');
  const [messageText, setMessageText] = useState('');
  const [deleteOpen, setDeleteOpen] = useState(false);
  const [runtimeOpen, setRuntimeOpen] = useState(false);
  const [reopenOpen, setReopenOpen] = useState(false);

  const detail = useLoad(() => api.get(`/deep-assessments/${id}`), [id]);
  const task = detail.data?.task || detail.data || null;
  const isActive = ACTIVE_STATUSES.includes(task?.status);
  const discipline = disciplineFromAssessment(task);

  // 运行中轮询刷新（5 秒），终态停止。
  useEffect(() => {
    if (!isActive) return undefined;
    const timer = setInterval(() => { if (!document.hidden) detail.reload(true); }, 5000); // BUG-44
    return () => clearInterval(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [isActive, id]);

  const control = useCallback(async (action, extra = {}) => {
    setBusy(action);
    try {
      const payload = await api.post(`/deep-assessments/${id}/control/${action}`, {
        revision: task?.revision, ...extra
      });
      if (payload?.start_error) toast.warning(`启动提示：${payload.start_error}`);
      else toast.success('操作已提交');
      detail.reload();
      return payload;
    } catch (err) {
      toast.error(isRevisionConflict(err)
        ? '版本冲突：测评已被其他操作修改，已刷新，请确认后重试'
        : errorMessage(err, '操作失败'));
      if (isRevisionConflict(err)) detail.reload();
      return null;
    } finally {
      setBusy('');
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [id, task?.revision]);

  const submitMessage = async () => {
    if (!messageText.trim()) return;
    setBusy('message');
    try {
      await api.post(`/deep-assessments/${id}/control/${messageMode}`, {
        revision: task?.revision, message: messageText.trim()
      });
      toast.success(messageMode === 'answer' ? '已提交答复' : '已提交补充方向');
      setMessageMode('');
      setMessageText('');
      detail.reload();
    } catch (err) {
      toast.error(isRevisionConflict(err)
        ? '版本冲突：已刷新，请重新提交'
        : errorMessage(err, '提交失败'));
      if (isRevisionConflict(err)) detail.reload();
    } finally {
      setBusy('');
    }
  };

  const doDelete = async () => {
    setBusy('delete');
    try {
      await api.del(`/deep-assessments/${encodeURIComponent(id)}`);
      toast.success('已删除测评');
      patchQuery({ id: null, assessment_id: null, tab: null });
    } catch (err) {
      toast.error(errorMessage(err, '删除测评失败'));
    } finally {
      setBusy('');
      setDeleteOpen(false);
    }
  };

  if (detail.loading && !task) {
    return (
      <div>
        <PageHeader title="深度测评" description="正在加载测评详情…" />
        <SkeletonRows rows={8} />
      </div>
    );
  }
  if (detail.error && !task) {
    return (
      <div>
        <PageHeader title="深度测评" description="测评详情加载失败。"
          actions={<Button onClick={() => patchQuery({ id: null, tab: null })}>返回列表</Button>} />
        <Card pad><ErrorState error={detail.error} onRetry={detail.reload} /></Card>
      </div>
    );
  }

  const intentCounts = detail.data?.intent_counts || {};
  const stepTotal = detail.data?.step_total;
  const countOf = (...values) => {
    for (const v of values) {
      const n = Number(v);
      if (v !== undefined && v !== null && v !== '' && Number.isFinite(n)) return n;
    }
    return null;
  };
  const intentTotal = Object.values(intentCounts)
    .reduce((sum, v) => sum + (Number(v) || 0), 0);
  const tabBadges = {
    intents: intentTotal || null,
    facts: countOf(detail.data?.fact_total, detail.data?.facts_total,
      detail.data?.counts?.facts, task?.fact_count),
    assets: countOf(detail.data?.asset_total, detail.data?.assets_total,
      detail.data?.counts?.assets, task?.asset_count),
    findings: countOf(detail.data?.finding_total, detail.data?.findings_total,
      detail.data?.vulnerability_total, detail.data?.counts?.findings,
      task?.finding_count),
    evidence: countOf(stepTotal, detail.data?.evidence_total,
      detail.data?.counts?.evidence),
    acceptance: task?.review_count > 0
      ? `待核对 ${formatNumber(task.review_count)}` : null,
    overview: task?.question ? '待答复' : null
  };
  const tabsWithBadges = TABS.map(t => ({
    ...t,
    label: tabBadges[t.key] !== null && tabBadges[t.key] !== undefined ? (
      <span style={{ display: 'inline-flex', gap: 6, alignItems: 'center' }}>
        {t.label}
        <span style={{
          padding: '0 7px', borderRadius: 'var(--radius-pill)',
          background: 'var(--brand-soft)', color: 'var(--brand)',
          fontSize: 'var(--fs-xs)', lineHeight: '18px',
          fontVariantNumeric: 'tabular-nums'
        }}>
          {typeof tabBadges[t.key] === 'number'
            ? formatNumber(tabBadges[t.key]) : tabBadges[t.key]}
        </span>
      </span>
    ) : t.label
  }));

  return (
    <div>
      <PageHeader
        title={task?.name || '未命名测评'}
        description={task?.objective || '深度测评工作台'}
        actions={(
          <>
            <Button icon="chevronLeft"
              onClick={() => patchQuery({ id: null, assessment_id: null, tab: null })}>
              返回列表
            </Button>
            <Button icon="refresh" loading={detail.loading} onClick={detail.reload}>刷新</Button>
            {canWrite && canExecute && ['draft', 'pending', 'paused', 'blocked', 'failed'].includes(task?.status) ? (
              <Button variant="primary" icon="play" loading={busy === 'start'}
                disabled={!discipline.valid}
                title={!discipline.valid
                  ? '授权范围未确认：先在概览「目标与范围」补齐并勾选确认'
                  : undefined}
                onClick={() => control('start')}>开始</Button>
            ) : null}
            {canWrite && task?.status === 'running' ? (
              <Button icon="pause" loading={busy === 'pause'}
                onClick={() => control('pause')}>暂停</Button>
            ) : null}
            {canWrite && isActive ? (
              <Button variant="danger" icon="stop" loading={busy === 'cancel'}
                onClick={() => control('cancel')}>停止</Button>
            ) : null}
            {canWrite && canExecute && ['cancelled', 'stopped_no_yield', 'completed'].includes(task?.status) ? (
              <Button icon="play" loading={busy === 'continue-stopped'}
                onClick={() => control('continue-stopped')}>继续测评</Button>
            ) : null}
            {canWrite && (task?.status === 'waiting_input' || task?.question) ? (
              <Button variant="primary"
                onClick={() => { setMessageMode('answer'); setMessageText(''); }}>
                答复问题
              </Button>
            ) : null}
            {(canWrite || canDelete) ? (
              <Menu label="更多操作" icon="dots" items={[
                ...(canWrite ? [
                  {
                    key: 'guidance', label: '补充方向',
                    onClick: () => { setMessageMode('guidance'); setMessageText(''); }
                  },
                  {
                    key: 'runtime', label: '运行配置', icon: 'settings',
                    onClick: () => setRuntimeOpen(true)
                  },
                  {
                    key: 'reopen', label: '重开/追加目标',
                    onClick: () => setReopenOpen(true)
                  }
                ] : []),
                ...(canWrite && canDelete ? [{ separator: true }] : []),
                ...(canDelete ? [{
                  key: 'delete', label: '删除测评', icon: 'trash', danger: true,
                  onClick: () => setDeleteOpen(true)
                }] : [])
              ]} />
            ) : null}
          </>
        )} />

      <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', marginBottom: 14, alignItems: 'center' }}>
        <AssessmentStatusTag status={task?.status} />
        <AuthorizationTag discipline={discipline} />
        {task?.archived ? <Tag>已归档</Tag> : null}
        {task?.review_count > 0 ? <Tag tone="warning">待核对 {formatNumber(task.review_count)}</Tag> : null}
        <span className="muted small">
          修订号 {displayValue(task?.revision)} · 角色 {displayValue(task?.role)}
          {' '}· 模型 {displayValue(task?.model)} · 并发 {displayValue(task?.concurrency)}
          {' '}· Token {formatNumber(task?.tokens_used)}
          {stepTotal !== undefined ? ` · 步骤 ${formatNumber(stepTotal)}` : ''}
          {' '}· <span title={formatTime(task?.updated_at, { seconds: true })}>
            更新于 {formatRelative(task?.updated_at)}
          </span>
        </span>
        {Object.keys(intentCounts).length ? (
          <span className="muted small">
            意图：{Object.entries(intentCounts)
              .map(([k, v]) => `${STATUS_LABELS[k] || '未知状态'} ${formatNumber(v)}`).join(' / ')}
          </span>
        ) : null}
      </div>
      {detail.data?.stall ? (
        <div style={{ marginBottom: 12 }}>
          <Alert tone="warning">进展停滞提示：{formatStall(detail.data.stall)}</Alert>
        </div>
      ) : null}
      {task?.question ? (
        <div style={{ marginBottom: 12 }}>
          <Alert tone="warning"
            action={canWrite ? (
              <Button size="sm" variant="primary"
                onClick={() => { setMessageMode('answer'); setMessageText(''); }}>
                答复
              </Button>
            ) : null}>
            测评等待答复：{String(task.question)}
          </Alert>
        </div>
      ) : null}
      {!canExecute && canWrite ? (
        <div style={{ marginBottom: 12 }}>
          <Alert tone="info">当前账号无智能体执行权限（agent:execute），开始/继续按钮已隐藏。</Alert>
        </div>
      ) : null}

      <div style={{
        position: 'sticky', top: 'var(--topbar-h, 54px)', zIndex: 'var(--z-sticky, 20)',
        background: 'var(--bg)', padding: '8px 0 4px', margin: '0 -4px',
        overflowX: 'auto'
      }}>
        <Tabs ariaLabel="深度测评详情页签" tabs={tabsWithBadges} value={tab}
          onChange={key => patchQuery({ tab: key })} />
        <p className="faint small" style={{ margin: '2px 4px 0' }}>
          页签计数仅在详情接口返回对应总数时显示；无计数不代表为空。
          {isActive ? '测评运行中，详情每 5 秒自动刷新。' : ''}
        </p>
      </div>
      <div style={{ marginTop: 16 }}>
        {tab === 'overview' ? (
          <OverviewTab id={id} task={task} detail={detail.data}
            canWrite={canWrite} onChanged={detail.reload} control={control}
            onGuidance={() => { setMessageMode('guidance'); setMessageText(''); }} />
        ) : tab === 'intents' ? (
          <IntentsTab id={id} task={task} canWrite={canWrite}
            onChanged={detail.reload} initialStepId={query.step_id} />
        ) : tab === 'facts' ? (
          <FactsTab id={id} initialFactId={query.fact_id} />
        ) : tab === 'assets' ? (
          <AssetsTab id={id} task={task} canWrite={canWrite}
            observation={query.observation} />
        ) : tab === 'graph' ? (
          <GraphTab id={id} initialFactId={query.fact_id} />
        ) : tab === 'findings' ? (
          <FindingsTab id={id} canWrite={canWrite} />
        ) : tab === 'acceptance' ? (
          <AcceptanceTab id={id} canWrite={canWrite} task={task}
            onChanged={detail.reload} control={control}
            initialCriterion={query.criterion} />
        ) : tab === 'evidence' ? (
          <EvidenceTab id={id} initialStepId={query.step_id} />
        ) : (
          <ReportTab id={id} task={task} />
        )}
      </div>

      <Drawer open={Boolean(messageMode)}
        title={messageMode === 'answer' ? '答复测评问题' : '补充探索方向'}
        onClose={() => setMessageMode('')}
        footer={(
          <>
            <Button onClick={() => setMessageMode('')}>取消</Button>
            <Button variant="primary" loading={busy === 'message'}
              disabled={!messageText.trim()} onClick={submitMessage}>提交</Button>
          </>
        )}>
        {messageMode === 'answer' && task?.question ? (
          <Alert tone="info">{String(task.question)}</Alert>
        ) : null}
        <Field label={messageMode === 'answer' ? '答复内容' : '补充方向'} required>
          <Textarea rows={5} value={messageText} autoFocus
            placeholder={messageMode === 'answer'
              ? '输入答复，测评将据此继续' : '例如：优先探索支付回调与越权问题'}
            onChange={e => setMessageText(e.target.value)} />
        </Field>
      </Drawer>

      <RuntimeConfigDrawer open={runtimeOpen} id={id} task={task}
        onClose={() => setRuntimeOpen(false)}
        onSaved={() => { setRuntimeOpen(false); detail.reload(); }} />
      <ReopenDrawer open={reopenOpen} id={id} task={task}
        onClose={() => setReopenOpen(false)}
        onSaved={() => { setReopenOpen(false); detail.reload(); }} />
      <Confirm open={deleteOpen} title="删除测评" danger confirmLabel="删除"
        message={`确定删除测评「${task?.name || '未命名测评'}」吗？不可恢复。`}
        loading={busy === 'delete'} onConfirm={doDelete}
        onCancel={() => setDeleteOpen(false)} />
    </div>
  );
}

/* ================= 概览 ================= */
function OverviewTab({ id, task, detail, canWrite, onChanged, onGuidance, control }) {
  const ledger = useLoad(() => api.get(`/deep-assessments/${id}/ledger`), [id]);
  const coverage = useLoad(() => api.get(`/deep-assessments/${id}/coverage`), [id]);
  const events = useLoad(
    () => api.get(`/deep-assessments/${id}/events`, { latest: 'true' }), [id]);
  const eventRows = listOf(events.data, 'events', 'items');
  const steps = listOf(task, 'steps');

  const discipline = disciplineFromAssessment(task);
  const disciplineTexts = [task?.objective || '', task?.scope || ''];
  return (
    <div className="grid" style={{ alignContent: 'start' }}>
      <ScopeDisciplinePanel discipline={discipline} canWrite={canWrite}
        status={task?.status} texts={disciplineTexts}
        onSave={async payload => {
          const result = await control('scope-discipline', {
            authorized_targets: payload.authorizedTargets,
            authorizer: payload.authorizer,
            authorization_confirmed: payload.authorizationConfirmed,
            acceptance_items: payload.acceptanceItems,
            time_budget_minutes: payload.timeBudgetMinutes,
            cost_budget_cents: payload.costBudgetCents,
            cost_currency: payload.costCurrency
          });
          if (!result) throw new Error('保存目标与范围失败');
        }}
        onComplete={async () => {
          const result = await control('complete');
          if (!result) throw new Error('标记完成失败');
        }} />
      <div className="grid grid-2" style={{ alignItems: 'start' }}>
        <Card title="测评信息" pad
          extra={canWrite ? (
            <Button size="sm" onClick={onGuidance}>补充方向</Button>
          ) : null}>
          <dl className="kv">
            {[
              ['目标', task?.objective], ['范围', task?.scope],
              ['验收条件', task?.criteria], ['所属项目', task?.project_id],
              ['角色', task?.role], ['模型渠道', task?.model],
              ['语言', task?.language === 'en-US' ? 'English'
                : task?.language === 'zh-CN' ? '简体中文'
                  : task?.language ? '未知语言' : task?.language],
              ['并发', task?.concurrency],
              ['能力策略', { shadow: '影子模式', enforce: '强制执行', off: '关闭' }[task?.capability_policy]
                || (task?.capability_policy ? '未知策略' : task?.capability_policy)],
              ['噪声档位', { quiet: '低噪声', normal: '常规', aggressive: '高强度' }[task?.noise_profile]
                || (task?.noise_profile ? '未知档位' : task?.noise_profile)],
              ['代理模式', { inherit: '跟随全局', direct: '直连', fixed: '固定代理', pool: '代理池' }[task?.proxy_mode]
                || (task?.proxy_mode ? '未知模式' : task?.proxy_mode)],
              ['创建时间', formatTime(task?.created_at)],
              ['更新时间', formatTime(task?.updated_at)]
            ].map(([label, value]) => (
              <div key={label} style={{ display: 'contents' }}>
                <dt>{label}</dt>
                <dd style={{ whiteSpace: 'pre-wrap', overflowWrap: 'anywhere' }}>
                  {displayValue(value)}
                </dd>
              </div>
            ))}
          </dl>
          {task?.summary ? (
            <>
              <h4 style={{ margin: '16px 0 8px' }}>阶段摘要</h4>
              <MarkdownView source={task.summary} />
            </>
          ) : null}
          {task?.project_id ? (
            <Button size="sm" style={{ marginTop: 10 }}
              onClick={() => navigate('projects', { id: task.project_id })}>
              查看所属项目 →
            </Button>
          ) : null}
        </Card>

        <div className="grid" style={{ alignContent: 'start' }}>
          <Card title="规划账本" pad
            extra={<Button size="sm" icon="refresh" loading={ledger.loading}
              onClick={ledger.reload}>刷新</Button>}>
            <PanelState loading={ledger.loading} error={ledger.error}
              empty={!ledger.data} onRetry={ledger.reload}
              emptyTitle="暂无规划账本" emptyDescription="规划器账本将在测评运行后生成。">
              <JsonView value={ledger.data} maxHeight={300} />
            </PanelState>
          </Card>
          <Card title="覆盖账本" pad
            extra={<Button size="sm" icon="refresh" loading={coverage.loading}
              onClick={coverage.reload}>刷新</Button>}>
            <PanelState loading={coverage.loading} error={coverage.error}
              empty={!coverage.data} onRetry={coverage.reload}
              emptyTitle="暂无覆盖数据" emptyDescription="覆盖统计将在产生探索记录后生成。">
              <JsonView value={coverage.data} maxHeight={300} />
            </PanelState>
          </Card>
        </div>
      </div>

      <QuestionCard id={id} />
      <CredentialsCard id={id} canWrite={canWrite} />

      <Card title="最近事件" pad
        extra={<Button size="sm" icon="refresh" loading={events.loading}
          onClick={events.reload}>刷新</Button>}>
        <PanelState loading={events.loading} error={events.error}
          empty={!eventRows.length} onRetry={events.reload}
          emptyTitle="暂无事件" emptyDescription="测评运行事件会出现在这里。">
          <Table sortable={false} rows={eventRows} rowKey={(row, i) => row.id || i}
            columns={[
              {
                key: 'type', label: '事件', width: 200, ellipsis: true,
                title: row => row.type || row.event_type || row.kind || '',
                render: row => {
                  const raw = row.type || row.event_type || row.kind;
                  return STATUS_LABELS[raw] || enumLabel(raw);
                }
              },
              {
                key: 'message', label: '说明', ellipsis: true,
                title: row => row.message || row.title || row.summary || titleOf(row, ''),
                render: row => row.message || row.title || row.summary || titleOf(row, '—')
              },
              {
                key: 'created_at', label: '时间', width: 160,
                render: row => (
                  <span title={formatTime(row.created_at || row.at || row.time,
                    { seconds: true })}>
                    {formatTime(row.created_at || row.at || row.time)}
                  </span>
                )
              }
            ]} />
        </PanelState>
        {steps.length ? (
          <p className="muted small">详情内嵌步骤 {formatNumber(steps.length)} 条，完整列表见「探索意图」页签。</p>
        ) : null}
        {detail?.intent_counts ? null : null}
      </Card>
    </div>
  );
}

/** 向测评提问：POST /question {question, history}。 */
function QuestionCard({ id }) {
  const toast = useToast();
  const [question, setQuestion] = useState('');
  const [history, setHistory] = useState([]);
  const [asking, setAsking] = useState(false);
  const ask = async () => {
    if (!question.trim()) return;
    setAsking(true);
    try {
      const payload = await api.post(`/deep-assessments/${id}/question`, {
        question: question.trim(),
        history: history.map(h => ({ role: h.role, content: h.content }))
      });
      const answer = typeof payload === 'string' ? payload
        : payload?.answer || payload?.content || payload?.message
          || JSON.stringify(payload);
      setHistory(prev => [...prev,
        { role: 'user', content: question.trim() },
        { role: 'assistant', content: String(answer) }]);
      setQuestion('');
    } catch (err) {
      toast.error(errorMessage(err, '提问失败'));
    } finally {
      setAsking(false);
    }
  };
  return (
    <Card title="向测评提问" pad>
      {history.length ? history.map((item, i) => (
        <div key={i} style={{ margin: '10px 0', minWidth: 0 }}>
          <div className="muted small">{item.role === 'user' ? '我' : '测评答复'}</div>
          {item.role === 'user'
            ? <div style={{ whiteSpace: 'pre-wrap' }}>{item.content}</div>
            : <MarkdownView source={item.content} />}
        </div>
      )) : (
        <p className="muted small" style={{ marginTop: 0 }}>
          基于已沉淀的事实与证据提问，例如「目前确认了哪些高危问题？」
        </p>
      )}
      <Textarea rows={2} value={question} placeholder="输入问题…"
        onChange={e => setQuestion(e.target.value)}
        onKeyDown={e => {
          if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); ask(); }
        }} />
      <div style={{ marginTop: 8, textAlign: 'right' }}>
        <Button variant="primary" icon="send" loading={asking}
          disabled={!question.trim()} onClick={ask}>提问</Button>
      </div>
    </Card>
  );
}

/** 任务凭据 CRUD（revision 乐观锁，密文留空保留）。 */
function CredentialsCard({ id, canWrite }) {
  const toast = useToast();
  const [editing, setEditing] = useState(null);
  const [form, setForm] = useState({
    label: '', role_tag: '', auth_kind: 'password',
    username: '', target_scope: '', secret: ''
  });
  const [saving, setSaving] = useState(false);
  const [deleteTarget, setDeleteTarget] = useState(null);
  const { data, loading, error, reload } = useLoad(
    () => api.get(`/deep-assessments/${id}/credentials`), [id]);
  const rows = listOf(data, 'credentials', 'items');
  const set = (key, value) => setForm(prev => ({ ...prev, [key]: value }));

  const openForm = row => {
    setEditing(row || {});
    setForm({
      label: row?.label || '', role_tag: row?.role_tag || '',
      auth_kind: row?.auth_kind || 'password', username: row?.username || '',
      target_scope: row?.target_scope || '', secret: ''
    });
  };
  const [credErrors, setCredErrors] = useState({});
  const save = async () => {
    const nextErrors = {};
    if (!form.label.trim()) nextErrors.label = '请填写凭据名称';
    if (!editing?.id && !form.secret) nextErrors.secret = '请填写密码或令牌内容';
    setCredErrors(nextErrors);
    const firstKey = ['label', 'secret'].find(k => nextErrors[k]);
    if (firstKey) {
      toast.error('请修正标红的字段后再保存');
      document.getElementById(`deep-cred-${firstKey}`)?.focus();
      return;
    }
    setSaving(true);
    const payload = {
      label: form.label.trim(), role_tag: form.role_tag.trim(),
      auth_kind: form.auth_kind, username: form.username.trim(),
      target_scope: form.target_scope.trim(), secret: form.secret
    };
    try {
      if (editing?.id) {
        await api.put(
          `/deep-assessments/${id}/credentials/${encodeURIComponent(editing.id)}`,
          { ...payload, revision: editing.revision });
      } else {
        await api.post(`/deep-assessments/${id}/credentials`, payload);
      }
      toast.success('已保存凭据');
      setEditing(null);
      reload();
    } catch (err) {
      toast.error(isRevisionConflict(err)
        ? '版本冲突：凭据已被修改，已刷新列表'
        : errorMessage(err, '保存凭据失败'));
      if (isRevisionConflict(err)) { setEditing(null); reload(); }
    } finally {
      setSaving(false);
    }
  };
  const doDelete = async () => {
    try {
      await api.del(
        `/deep-assessments/${id}/credentials/${encodeURIComponent(deleteTarget.id)}`);
      toast.success('已删除凭据');
      setDeleteTarget(null);
      reload();
    } catch (err) {
      toast.error(errorMessage(err, '删除凭据失败'));
    }
  };

  return (
    <Card title="任务凭据" pad
      extra={canWrite ? (
        <Button size="sm" icon="plus" onClick={() => openForm(null)}>添加凭据</Button>
      ) : null}>
      <PanelState loading={loading} error={error} empty={!rows.length} onRetry={reload}
        emptyTitle="暂无任务凭据"
        emptyDescription="为测评提供测试账号或令牌后，智能体可在范围内使用。"
        emptyAction={canWrite ? (
          <Button size="sm" variant="primary" icon="plus"
            onClick={() => openForm(null)}>添加凭据</Button>
        ) : null}>
        <Table sortable={false} rows={rows} rowKey={row => row.id || row.label}
          columns={[
            {
              key: 'label', label: '名称', ellipsis: true,
              title: row => row.label || titleOf(row),
              render: row => row.label || titleOf(row)
            },
            {
              key: 'auth_kind', label: '认证方式', width: 120,
              render: row => enumLabel(row.auth_kind)
            },
            {
              key: 'username', label: '账号', width: 160, ellipsis: true,
              title: row => row.username || '', render: row => displayValue(row.username)
            },
            {
              key: 'target_scope', label: '适用目标', ellipsis: true,
              title: row => row.target_scope || '',
              render: row => displayValue(row.target_scope)
            },
            {
              key: 'secret_hint', label: '密文提示', width: 130, ellipsis: true,
              title: row => row.secret_hint || '',
              render: row => displayValue(row.secret_hint)
            }
          ]}
          actions={row => canWrite ? (
            <>
              <Button variant="text" size="sm" onClick={() => openForm(row)}>编辑</Button>
              <Button variant="text" size="sm" className="danger"
                onClick={() => setDeleteTarget(row)}>删除</Button>
            </>
          ) : null} />
      </PanelState>
      <Drawer open={Boolean(editing)} title={editing?.id ? '编辑凭据' : '添加凭据'}
        onClose={() => setEditing(null)}
        footer={(
          <>
            <Button onClick={() => setEditing(null)}>取消</Button>
            <Button variant="primary" loading={saving} onClick={save}>保存</Button>
          </>
        )}>
        <Field label="凭据名称" required error={credErrors.label} htmlFor="deep-cred-label">
          <Input id="deep-cred-label" value={form.label} invalid={Boolean(credErrors.label)}
            onChange={e => { set('label', e.target.value); setCredErrors(prev => ({ ...prev, label: undefined })); }} />
        </Field>
        <Field label="角色标识（选填）">
          <Input value={form.role_tag} placeholder="例如：admin / low-priv"
            onChange={e => set('role_tag', e.target.value)} />
        </Field>
        <Field label="认证方式">
          <Select value={form.auth_kind}
            options={[{ value: 'password', label: '账号密码' },
              { value: 'bearer', label: 'Bearer 令牌' },
              { value: 'cookie', label: 'Cookie' },
              { value: 'header', label: '自定义 Header' },
              { value: 'api_key', label: 'API Key' }]}
            onChange={e => set('auth_kind', e.target.value)} />
        </Field>
        <Field label="账号名 / Header 名（选填）">
          <Input value={form.username} onChange={e => set('username', e.target.value)} />
        </Field>
        <Field label="适用目标或登录入口（选填）">
          <Input value={form.target_scope}
            onChange={e => set('target_scope', e.target.value)} />
        </Field>
        <Field label={editing?.id ? '密码 / Token（留空保留原密文）' : '密码 / Token'}
          required={!editing?.id} error={credErrors.secret} htmlFor="deep-cred-secret">
          <Input id="deep-cred-secret" type="password" autoComplete="new-password"
            value={form.secret} invalid={Boolean(credErrors.secret)}
            onChange={e => { set('secret', e.target.value); setCredErrors(prev => ({ ...prev, secret: undefined })); }} />
        </Field>
      </Drawer>
      <Confirm open={Boolean(deleteTarget)} title="删除凭据" danger confirmLabel="删除"
        message={`确定删除凭据「${deleteTarget?.label || ''}」吗？`}
        onConfirm={doDelete} onCancel={() => setDeleteTarget(null)} />
    </Card>
  );
}

/* ================= 运行配置 / 重开 ================= */
function RuntimeConfigDrawer({ open, id, task, onClose, onSaved }) {
  const toast = useToast();
  const [form, setForm] = useState({});
  const [saving, setSaving] = useState(false);
  const options = useLoad(
    () => (open ? api.get('/deep-assessments/options') : Promise.resolve(null)), [open]);
  useEffect(() => {
    if (open && task) {
      setForm({
        concurrency: task.concurrency ?? 2, model: task.model || '',
        fallback_models: (task.fallback_models || []).join(', '),
        capability_policy: task.capability_policy || 'shadow',
        noise_profile: task.noise_profile || '', language: task.language || 'zh-CN',
        no_yield_minutes: task.no_yield_minutes ?? 0,
        no_yield_min_severity: task.no_yield_min_severity || 'medium',
        proxy_mode: task.proxy_mode || 'inherit'
      });
    }
  }, [open, task]);
  const set = (key, value) => setForm(prev => ({ ...prev, [key]: value }));

  const save = async () => {
    if (!Number.isInteger(Number(form.concurrency)) || Number(form.concurrency) < 1
      || Number(form.concurrency) > 16 || String(form.concurrency ?? '').trim() === '') {
      toast.error('并发数须为 1–16 的整数，不会自动改成默认值'); // BUG-26
      return;
    }
    setSaving(true);
    try {
      await api.post(`/deep-assessments/${id}/control/runtime-config`, {
        revision: task?.revision,
        concurrency: Number(form.concurrency),
        model: form.model || '',
        fallback_models: String(form.fallback_models || '')
          .split(/[\s,，]+/).map(s => s.trim()).filter(Boolean),
        capability_policy: form.capability_policy,
        noise_profile: form.noise_profile,
        language: form.language,
        no_yield_minutes: Math.max(0, Number(form.no_yield_minutes) || 0),
        no_yield_min_severity: form.no_yield_min_severity,
        proxy_mode: form.proxy_mode,
        proxy_policy: task?.proxy_policy
      });
      toast.success('运行配置已更新');
      onSaved?.();
    } catch (err) {
      toast.error(isRevisionConflict(err)
        ? '版本冲突：测评已被修改，请关闭后刷新再试'
        : errorMessage(err, '更新运行配置失败'));
    } finally {
      setSaving(false);
    }
  };

  return (
    <Drawer open={open} title="运行配置" onClose={onClose}
      footer={(
        <>
          <Button onClick={onClose}>取消</Button>
          <Button variant="primary" loading={saving} onClick={save}>保存并热更新</Button>
        </>
      )}>
      <div className="form-grid">
        <Field label="并发数">
          <Input type="number" min="1" max="16" value={form.concurrency ?? ''}
            onChange={e => set('concurrency', e.target.value)} />
        </Field>
        <Field label="模型渠道">
          <Select value={form.model || ''}
            options={[{ value: '', label: '默认渠道' },
              ...optionsOf(options.data, 'models')]}
            onChange={e => set('model', e.target.value)} />
        </Field>
      </div>
      <Field label="备用模型渠道（逗号分隔）">
        <Input value={form.fallback_models || ''}
          onChange={e => set('fallback_models', e.target.value)} />
      </Field>
      <div className="form-grid">
        <Field label="能力策略">
          <Select value={form.capability_policy || 'shadow'}
            options={[{ value: 'shadow', label: '影子模式' },
              { value: 'enforce', label: '强制执行' }, { value: 'off', label: '关闭' }]}
            onChange={e => set('capability_policy', e.target.value)} />
        </Field>
        <Field label="噪声档位">
          <Select value={form.noise_profile || ''}
            options={[{ value: '', label: '默认' }, { value: 'quiet', label: '低噪声' },
              { value: 'normal', label: '常规' }, { value: 'aggressive', label: '高强度' }]}
            onChange={e => set('noise_profile', e.target.value)} />
        </Field>
        <Field label="输出语言">
          <Select value={form.language || 'zh-CN'}
            options={[{ value: 'zh-CN', label: '简体中文' },
              { value: 'en-US', label: 'English' }]}
            onChange={e => set('language', e.target.value)} />
        </Field>
        <Field label="代理模式">
          <Select value={form.proxy_mode || 'inherit'}
            options={[{ value: 'inherit', label: '跟随全局' },
              { value: 'direct', label: '直连' }, { value: 'fixed', label: '固定代理' },
              { value: 'pool', label: '代理池' }]}
            onChange={e => set('proxy_mode', e.target.value)} />
        </Field>
        <Field label="无成果止损（分钟）">
          <Input type="number" min="0" value={form.no_yield_minutes ?? ''}
            onChange={e => set('no_yield_minutes', e.target.value)} />
        </Field>
        <Field label="止损最低严重度">
          <Select value={form.no_yield_min_severity || 'medium'}
            options={[{ value: 'low', label: '低危' }, { value: 'medium', label: '中危' },
              { value: 'high', label: '高危' }, { value: 'critical', label: '严重' }]}
            onChange={e => set('no_yield_min_severity', e.target.value)} />
        </Field>
      </div>
      <p className="muted small">保存携带 revision 做乐观锁；代理策略沿用现有配置。</p>
    </Drawer>
  );
}

function ReopenDrawer({ open, id, task, onClose, onSaved }) {
  const toast = useToast();
  const [form, setForm] = useState({
    append_objective: '', append_criteria: '', message: '',
    new_step: false, auto_start: true
  });
  const [saving, setSaving] = useState(false);
  const set = (key, value) => setForm(prev => ({ ...prev, [key]: value }));
  const save = async () => {
    setSaving(true);
    try {
      await api.post(`/deep-assessments/${id}/control/reopen`, {
        revision: task?.revision,
        append_objective: form.append_objective.trim(),
        append_criteria: form.append_criteria.trim(),
        message: form.message.trim(),
        new_step: form.new_step,
        auto_start: form.auto_start
      });
      toast.success('已重开测评');
      onSaved?.();
    } catch (err) {
      toast.error(isRevisionConflict(err)
        ? '版本冲突：测评已被修改，请关闭后刷新再试'
        : errorMessage(err, '重开测评失败'));
    } finally {
      setSaving(false);
    }
  };
  return (
    <Drawer open={open} title="重开 / 追加目标" onClose={onClose}
      footer={(
        <>
          <Button onClick={onClose}>取消</Button>
          <Button variant="primary" loading={saving} onClick={save}>重开测评</Button>
        </>
      )}>
      <Field label="追加目标">
        <Textarea rows={3} value={form.append_objective}
          onChange={e => set('append_objective', e.target.value)} />
      </Field>
      <Field label="追加验收条件">
        <Textarea rows={2} value={form.append_criteria}
          onChange={e => set('append_criteria', e.target.value)} />
      </Field>
      <Field label="附带消息">
        <Textarea rows={2} value={form.message}
          onChange={e => set('message', e.target.value)} />
      </Field>
      <div style={{ display: 'grid', gap: 8 }}>
        <Checkbox checked={form.new_step} label="作为新步骤加入"
          onChange={v => set('new_step', v)} />
        <Checkbox checked={form.auto_start} label="重开后自动开始"
          onChange={v => set('auto_start', v)} />
      </div>
    </Drawer>
  );
}
