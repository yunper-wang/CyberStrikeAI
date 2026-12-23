import { useMemo, useState } from 'react';
import { api, errorMessage } from '../../lib/http.js';
import { useAuth } from '../../lib/auth.jsx';
import { navigate, useQuery } from '../../lib/router.js';
import { formatDuration, formatNumber, formatTime } from '../../lib/format.js';
import {
  Alert, Button, Card, Confirm, Drawer, ErrorState, Field, Input, PageHeader,
  SearchInput, Select, Stat, Switch, Table, Tabs, Tag, Textarea, Toolbar,
  useToast
} from '../../components/ui.jsx';
import {
  AGENT_MODE_OPTIONS, CRON_PATTERN, HITL_POLICY_OPTIONS, ProgressBar,
  QUEUE_STATUS, QueueStatusTag, SCHEDULE_MODE_OPTIONS, agentModeLabel,
  listOf, useResource
} from './shared.jsx';
import QueueDetail from './detail.jsx';
import { AuthorizationTag, ScopeDisciplineFields } from '../../components/ScopeDiscipline.jsx';
import {
  disciplineFromQueue, payloadFromForm, validateDisciplineForm
} from '../../lib/scope-discipline.js';

/**
 * 任务管理：批量任务队列（列表/新建/启动/暂停/重跑/删除，进度按子任务
 * 真实状态计算）+ 实时任务（agent-loop 轮询，可取消）。
 * 深链接：?tab=queues|live&id=<队列>
 */

const enc = encodeURIComponent;

export default function TasksPage() {
  const [query, patch] = useQuery();
  const tab = query.tab === 'live' ? 'live' : 'queues';
  return (
    <div className="pg-tasks">
      <style>{`.pg-tasks .toolbar{row-gap:8px}.pg-tasks .toolbar .select,.pg-tasks .toolbar>.input{border-radius:var(--radius-pill);min-height:34px;padding-left:14px}.pg-tasks .toolbar .select{padding-right:28px;min-width:132px}.pg-tasks .toolbar .search-input{flex:0 1 320px}.pg-tasks .toolbar .search-input .input{border-radius:var(--radius-pill);min-height:34px}.pg-tasks .toolbar .btn:not(.btn-primary):not(.btn-danger):not(.btn-text){border-color:transparent;background:var(--surface-2)}.pg-tasks .toolbar .btn:not(.btn-primary):not(.btn-danger):not(.btn-text):hover:not(:disabled){background:var(--surface-hover)}.pg-tasks .grid-stats{padding-bottom:18px;border-bottom:1px solid var(--hairline-2);margin-bottom:22px!important}.pg-tasks .stat-value,.pg-tasks .table td{font-variant-numeric:tabular-nums}.pg-tasks .card-head{padding-bottom:10px}.pg-tasks h4{font-size:14px}.pg-tasks .kv{row-gap:10px}.pg-tasks .tabs{margin-bottom:20px}.pg-tasks details>summary{padding:4px 0}.pg-tasks details>summary:hover{color:var(--brand)}.pg-tasks .progress{height:5px}.pg-tasks .table .input,.pg-tasks .table .select{min-height:32px;border-radius:8px}.pg-tasks .sheet-body .toolbar .select{min-width:0}`}</style>
      <PageHeader title="任务管理"
        description="批量任务队列按并发调度子任务；实时任务展示正在运行的 Agent 循环。" />
      <Tabs ariaLabel="任务管理页签"
        tabs={[
          { key: 'queues', label: '批量任务队列' },
          { key: 'live', label: '实时任务' }
        ]}
        value={tab}
        onChange={key => patch({ tab: key === 'queues' ? null : key })}
      />
      <div style={{ marginTop: 16 }}>
        {tab === 'live' ? <LiveTasks /> : <QueueList query={query} patch={patch} />}
      </div>
    </div>
  );
}

function QueueList({ query, patch }) {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const canWrite = hasPermission('tasks:write');
  const canDelete = hasPermission('tasks:delete');
  const [page, setPage] = useState(1);
  const [pageSize, setPageSize] = useState(10);
  const [statusFilter, setStatusFilter] = useState('all');
  const [keyword, setKeyword] = useState('');
  const [appliedKeyword, setAppliedKeyword] = useState('');
  const [createOpen, setCreateOpen] = useState(false);
  const [selectedIds, setSelectedIds] = useState([]);
  const [bulkBusy, setBulkBusy] = useState(false);
  const [confirm, setConfirm] = useState(null);
  const [confirmLoading, setConfirmLoading] = useState(false);
  const detailId = (query.id || '').trim();

  const overview = useResource(
    () => api.get('/batch-tasks', { limit: 100, page: 1 }), []);
  const list = useResource(
    () => api.get('/batch-tasks', {
      limit: pageSize, page,
      status: statusFilter === 'all' ? undefined : statusFilter,
      keyword: appliedKeyword || undefined
    }),
    [page, pageSize, statusFilter, appliedKeyword]
  );
  const queues = listOf(list.data, 'queues');
  const total = Number(list.data?.total ?? queues.length);
  const overviewQueues = listOf(overview.data, 'queues');
  const anyRunning = overviewQueues.some(q => q.status === 'running')
    || queues.some(q => q.status === 'running');

  const clearSelection = () => setSelectedIds([]);
  const changePage = next => { clearSelection(); setPage(next); };
  const reloadAll = () => { list.reload(true); overview.reload(true); };
  const runConfirm = async () => {
    if (!confirm) return;
    setConfirmLoading(true);
    try {
      await confirm.run();
      setConfirm(null);
    } catch (err) {
      toast.error(errorMessage(err));
    } finally {
      setConfirmLoading(false);
    }
  };
  const act = async (fn, successText) => {
    try {
      await fn();
      toast.success(successText);
      reloadAll();
    } catch (err) {
      toast.error(errorMessage(err));
    }
  };

  const selectedQueues = queues.filter(q => selectedIds.includes(q.id));
  const bulkAct = async (action, label) => {
    const targets = selectedQueues.filter(q =>
      action === 'start' ? q.status !== 'running'
        : action === 'pause' ? q.status === 'running' : true);
    if (!targets.length) {
      toast.warning(`所选队列中没有可${label}的队列`);
      return;
    }
    setBulkBusy(true);
    let ok = 0;
    const failed = [];
    for (const q of targets) {
      try {
        if (action === 'delete') await api.del(`/batch-tasks/${enc(q.id)}`);
        else if (action === 'start') await api.post(`/batch-tasks/${enc(q.id)}/start`);
        else await api.post(`/batch-tasks/${enc(q.id)}/pause`);
        ok += 1;
      } catch (err) {
        failed.push(`${q.title || q.id}：${errorMessage(err)}`);
      }
    }
    setBulkBusy(false);
    setSelectedIds([]);
    reloadAll();
    if (failed.length) {
      toast.warning(`${label}完成 ${ok} 个，失败 ${formatNumber(failed.length)} 个：${failed[0]}`);
    } else {
      toast.success(`已${label} ${ok} 个队列`);
    }
  };

  const counts = useMemo(() => {
    const by = status => overviewQueues.filter(q => q.status === status).length;
    return {
      total: overviewQueues.length, running: by('running'),
      pending: by('pending'), paused: by('paused'), completed: by('completed')
    };
  }, [overviewQueues]);

  return (
    <div>
      <div className="grid grid-stats" style={{ marginBottom: 16 }}>
        <Stat label="队列总数" icon="checklist" value={formatNumber(counts.total)} />
        <Stat label="运行中" icon="play" value={formatNumber(counts.running)}
          tone={counts.running ? 'info' : undefined} />
        <Stat label="待处理" icon="clock" value={formatNumber(counts.pending)} />
        <Stat label="已暂停" icon="pause" value={formatNumber(counts.paused)} />
        <Stat label="已完成" icon="check" value={formatNumber(counts.completed)}
          tone={counts.completed ? 'success' : undefined} />
      </div>

      <Card title="队列列表" extra={canWrite ? (
        <Button variant="primary" size="sm" icon="plus" onClick={() => setCreateOpen(true)}>
          新建任务
        </Button>
      ) : null}>
        <div>
          <Toolbar>
            <SearchInput value={keyword} placeholder="搜索队列标题…"
              onChange={setKeyword}
              onSubmit={v => { setAppliedKeyword(v.trim()); setPage(1); clearSelection(); }} />
            <Button icon="search"
              onClick={() => { setAppliedKeyword(keyword.trim()); setPage(1); clearSelection(); }}>搜索</Button>
            <Select value={statusFilter} aria-label="队列状态"
              options={[
                { value: 'all', label: '全部状态' },
                ...Object.entries(QUEUE_STATUS)
                  .map(([value, [label]]) => ({ value, label }))
              ]}
              onChange={e => { setStatusFilter(e.target.value); setPage(1); clearSelection(); }} />
            {(appliedKeyword || statusFilter !== 'all') ? (
              <Button size="sm" variant="text" onClick={() => {
                setKeyword(''); setAppliedKeyword(''); setStatusFilter('all');
                setPage(1); clearSelection();
              }}>清除筛选</Button>
            ) : null}
            <Toolbar.Spacer />
            <span className="muted small" role="status">
              {appliedKeyword ? `关键词「${appliedKeyword}」· ` : ''}
              {statusFilter !== 'all' ? `状态 ${QUEUE_STATUS[statusFilter]?.[0] || statusFilter} · ` : ''}
              共 {formatNumber(total)} 个队列{anyRunning ? ' · 有队列运行中' : ''}
              {(canWrite || canDelete) ? ' · 勾选行可批量操作' : ''}
            </span>
            <Button icon="refresh" loading={list.loading}
              onClick={() => { list.reload(); overview.reload(true); }}>刷新</Button>
          </Toolbar>
          {overview.error ? (
            <Alert tone="error">任务概览加载失败：{errorMessage(overview.error)}（运行状态可能不完整）
              <Button size="sm" onClick={() => overview.reload()}>重试</Button></Alert>
          ) : null}
          {selectedIds.length ? (
            <div role="toolbar" aria-label="批量操作" style={{
              display: 'flex', gap: 8, flexWrap: 'wrap', alignItems: 'center',
              padding: '9px 14px', margin: '4px 0 10px',
              borderRadius: 'var(--radius-pill)',
              background: 'var(--brand-soft)', fontSize: 'var(--fs-sm)'
            }}>
              <strong className="small">
                已选 {formatNumber(selectedIds.length)} 项（仅本页，翻页/筛选将清除选择）
              </strong>
              {canWrite ? (
                <Button size="sm" icon="play" loading={bulkBusy}
                  onClick={() => bulkAct('start', '启动')}>批量启动</Button>
              ) : null}
              {canWrite ? (
                <Button size="sm" icon="pause" loading={bulkBusy}
                  onClick={() => bulkAct('pause', '暂停')}>批量暂停</Button>
              ) : null}
              {canDelete ? (
                <Button size="sm" variant="danger" icon="trash" loading={bulkBusy}
                  onClick={() => setConfirm({
                    title: '批量删除队列', confirmLabel: '批量删除', danger: true,
                    message: `确定删除所选 ${formatNumber(selectedIds.length)} 个队列及其全部子任务吗？此操作不可恢复。`,
                    run: () => bulkAct('delete', '删除')
                  })}>批量删除</Button>
              ) : null}
              <span style={{ flex: 1 }} />
              <Button size="sm" variant="text" icon="x" onClick={clearSelection}>
                清除选择
              </Button>
            </div>
          ) : null}
        </div>
        {list.error && !list.loading ? (
          <ErrorState error={list.error} onRetry={() => list.reload()} />
        ) : (
          <Table id="tasks-queues" tableTools stickyFirstColumn sortable={false}
            columns={[
              {
                key: 'title', label: '队列标题', ellipsis: true,
                title: r => r.title || '未命名队列',
                render: r => (
                  <span>
                    <strong>{r.title || '未命名队列'}</strong>
                    <div className="muted small ellipsis"
                      title={[r.role ? `角色 ${r.role}` : '',
                        r.projectId ? `项目 ${r.projectId}` : ''].filter(Boolean).join(' · ')}>
                      {[r.role ? `角色 ${r.role}` : '',
                        r.projectId ? `项目 ${r.projectId}` : ''].filter(Boolean).join(' · ') || ' '}
                    </div>
                  </span>
                )
              },
              {
                key: 'status', label: '状态', width: 150,
                render: r => (
                  <span style={{ display: 'inline-flex', gap: 6, flexWrap: 'wrap' }}>
                    <QueueStatusTag queue={r} />
                    <AuthorizationTag discipline={disciplineFromQueue(r)} />
                  </span>
                )
              },
              {
                key: 'progress', label: '进度', width: 230, sortable: false,
                render: r => <ProgressBar queue={r} />
              },
              {
                key: 'agentMode', label: '代理模式', width: 170,
                render: r => agentModeLabel(r.agentMode)
              },
              {
                key: 'scheduleMode', label: '调度', width: 190, ellipsis: true,
                title: r => (r.scheduleMode === 'cron'
                  ? `Cron · ${r.cronExpr || ''}${r.nextRunAt ? ` · 下次 ${formatTime(r.nextRunAt)}` : ''}`
                  : '手工执行'),
                render: r => r.scheduleMode === 'cron'
                  ? (
                    <span>
                      <span className="mono small">Cron · {r.cronExpr || ''}</span>
                      {r.scheduleEnabled === false
                        ? <span className="muted small"> · 已暂停</span> : null}
                      {r.nextRunAt
                        ? <div className="muted small">下次 {formatTime(r.nextRunAt)}</div>
                        : null}
                    </span>
                  )
                  : '手工执行'
              },
              {
                key: 'createdAt', label: '创建时间', width: 150,
                render: r => (
                  <span title={formatTime(r.createdAt, { seconds: true })}>
                    {formatTime(r.createdAt)}
                  </span>
                )
              }
            ]}
            rows={queues} rowKey={r => r.id} loading={list.loading}
            selection={(canWrite || canDelete) ? {
              selected: new Set(selectedIds),
              onToggle: (row, checked) => setSelectedIds(prev => checked
                ? [...new Set([...prev, row.id])]
                : prev.filter(id => id !== row.id)),
              onToggleAll: checked => setSelectedIds(prev => checked
                ? [...new Set([...prev, ...queues.map(q => q.id)])]
                : prev.filter(id => !queues.some(q => q.id === id)))
            } : undefined}
            emptyTitle={(appliedKeyword || statusFilter !== 'all')
              ? '没有符合条件的结果' : '暂无任务队列'}
            emptyDescription={(appliedKeyword || statusFilter !== 'all')
              ? '当前搜索/状态筛选下没有队列。'
              : '新建批量任务后，可按并发逐条执行子任务并跟踪真实进度。'}
            emptyAction={(appliedKeyword || statusFilter !== 'all') ? (
              <Button size="sm" onClick={() => {
                setKeyword(''); setAppliedKeyword(''); setStatusFilter('all');
                setPage(1); clearSelection();
              }}>清除筛选</Button>
            ) : canWrite ? (
              <Button size="sm" variant="primary" icon="plus"
                onClick={() => setCreateOpen(true)}>新建任务</Button>
            ) : null}
            onRowClick={r => patch({ id: r.id })}
            pagination={{
              page, pageSize, total,
              onPage: changePage,
              onPageSize: size => { setPageSize(size); setPage(1); clearSelection(); }
            }}
            actions={r => (
              <>
                <Button variant="text" size="sm" onClick={() => patch({ id: r.id })}>
                  详情
                </Button>
                {canWrite && r.status !== 'running' ? (
                  <Button variant="text" size="sm" onClick={() => act(
                    () => api.post(`/batch-tasks/${enc(r.id)}/start`), '队列已启动')}>
                    启动
                  </Button>
                ) : null}
                {canWrite && r.status === 'running' ? (
                  <Button variant="text" size="sm" onClick={() => setConfirm({
                    title: '暂停队列', confirmLabel: '暂停',
                    message: `确定暂停队列「${r.title || r.id}」吗？`,
                    run: async () => {
                      await api.post(`/batch-tasks/${enc(r.id)}/pause`);
                      toast.success('队列已暂停');
                      reloadAll();
                    }
                  })}>暂停</Button>
                ) : null}
                {canWrite ? (
                  <Button variant="text" size="sm" onClick={() => setConfirm({
                    title: '重跑队列', confirmLabel: '重跑一轮',
                    message: '确定要重跑一轮吗？所有子任务将被重置为待执行状态并重新开始执行。',
                    run: async () => {
                      await api.post(`/batch-tasks/${enc(r.id)}/rerun`);
                      toast.success('队列已重跑');
                      reloadAll();
                    }
                  })}>重跑</Button>
                ) : null}
                {canDelete ? (
                  <Button variant="text" size="sm" className="danger" onClick={() => setConfirm({
                    title: '删除队列', confirmLabel: '删除队列', danger: true,
                    message: `确定删除队列「${r.title || r.id}」及其全部子任务吗？此操作不可恢复。`,
                    run: async () => {
                      await api.del(`/batch-tasks/${enc(r.id)}`);
                      toast.success('队列已删除');
                      if (detailId === r.id) patch({ id: null });
                      reloadAll();
                    }
                  })}>删除</Button>
                ) : null}
              </>
            )}
          />
        )}
      </Card>

      {createOpen ? (
        <QueueForm onClose={() => setCreateOpen(false)}
          onCreated={created => {
            setCreateOpen(false);
            reloadAll();
            const id = created?.queue?.id || created?.id;
            if (id) patch({ id });
          }} />
      ) : null}
      {detailId ? (
        <QueueDetail queueId={detailId} canWrite={canWrite} canDelete={canDelete}
          onClose={() => patch({ id: null })} onChanged={reloadAll} />
      ) : null}
      <Confirm open={Boolean(confirm)} title={confirm?.title} message={confirm?.message}
        danger={confirm?.danger} confirmLabel={confirm?.confirmLabel}
        loading={confirmLoading} onConfirm={runConfirm} onCancel={() => setConfirm(null)} />
    </div>
  );
}

/* ---------- 新建队列 ---------- */
function QueueForm({ onClose, onCreated }) {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const [form, setForm] = useState({
    title: '', tasksText: '', role: '', projectId: '', collectionId: '',
    agentMode: 'single', hitlPolicy: '', scheduleMode: 'manual',
    cronExpr: '', concurrency: 1, executeNow: false,
    discipline: {
      targetsText: '', authorizer: '', confirmed: false,
      acceptanceItems: [{ id: 'a1', text: '', achieved: false, evidenceNote: '' }],
      timeBudgetMinutes: 0, costBudgetYuan: 0
    }
  });
  const [saving, setSaving] = useState(false);
  const [errors, setErrors] = useState({});
  const [confirmClose, setConfirmClose] = useState(false);
  const initialForm = {
    title: '', tasksText: '', role: '', projectId: '', collectionId: '',
    agentMode: 'single', hitlPolicy: '', scheduleMode: 'manual',
    cronExpr: '', concurrency: 1, executeNow: false,
    discipline: {
      targetsText: '', authorizer: '', confirmed: false,
      acceptanceItems: [{ id: 'a1', text: '', achieved: false, evidenceNote: '' }],
      timeBudgetMinutes: 0, costBudgetYuan: 0
    }
  };
  const dirty = JSON.stringify(form) !== JSON.stringify(initialForm);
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

  const rolesRes = useResource(
    () => api.get('/roles').catch(() => ({ roles: [] })), [],
    { skip: !hasPermission('roles:read') });
  const roleOptions = useMemo(() => {
    const names = new Set(['']);
    for (const role of listOf(rolesRes.data, 'roles')) {
      const key = role?.name || role;
      if (key) names.add(key);
    }
    return [...names].map(value => ({ value, label: value || '默认角色' }));
  }, [rolesRes.data]);

  const projectsRes = useResource(
    () => api.get('/projects', { limit: 500 }).catch(() => ({ projects: [] })), [],
    { skip: !hasPermission('project:read') });
  const projects = listOf(projectsRes.data, 'projects');

  const collectionsRes = useResource(
    () => api.get('/assets/collections', { project_id: form.projectId })
      .catch(() => ({ collections: [] })),
    [form.projectId],
    { skip: !form.projectId || !hasPermission('asset:read') });
  const collections = listOf(collectionsRes.data, 'collections');

  const submit = async () => {
    const tasks = form.tasksText.split('\n').map(line => line.trim()).filter(Boolean);
    const nextErrors = {};
    if (!tasks.length) nextErrors.tasksText = '没有有效的任务，请每行填写一条子任务';
    if (form.scheduleMode === 'cron') {
      if (!form.cronExpr.trim()) nextErrors.cronExpr = '请选择 Cron 调度后填写 Cron 表达式';
      else if (!CRON_PATTERN.test(form.cronExpr.trim())) {
        nextErrors.cronExpr = 'Cron 表达式格式错误，需要 5 段（分 时 日 月 周）';
      }
    }
    const rawConcurrency = Number(form.concurrency);
    if (!Number.isFinite(rawConcurrency) || rawConcurrency < 1 || rawConcurrency > 8) {
      nextErrors.concurrency = '并发数需在 1–8 之间，已按范围钳制，请确认';
      update({ concurrency: Math.min(8, Math.max(1, rawConcurrency || 1)) });
    }
    const disciplineCheck = validateDisciplineForm(form.discipline, tasks);
    if (Object.keys(disciplineCheck.errors).length) {
      nextErrors.discipline = disciplineCheck.errors;
    }
    if (!form.discipline.confirmed) {
      nextErrors.discipline = {
        ...(nextErrors.discipline || {}),
        confirmed: '请勾选授权确认后再创建'
      };
    }
    setErrors(nextErrors);
    const firstKey = ['tasksText', 'cronExpr', 'concurrency'].find(k => nextErrors[k]);
    if (firstKey || nextErrors.discipline) {
      // BUG-R10: 范围外拦截在创建按钮处直接报具体目标，并滚到表单内错误处。
      const outside = nextErrors.discipline?.outside;
      toast.error(outside || '请修正标红的字段后再创建');
      if (firstKey) document.getElementById(`task-${firstKey}`)?.focus();
      else if (outside) {
        requestAnimationFrame(() => {
          const el = document.getElementById('scope-outside-error');
          el?.scrollIntoView({ behavior: 'smooth', block: 'center' });
          el?.focus?.();
        });
      }
      return;
    }
    const concurrency = rawConcurrency;
    setSaving(true);
    try {
      const payload = await api.post('/batch-tasks', {
        title: form.title.trim(),
        tasks,
        role: form.role || '',
        projectId: form.projectId || '',
        collectionId: form.collectionId || '',
        agentMode: form.agentMode || 'single',
        hitlPolicy: form.hitlPolicy || '',
        scheduleMode: form.scheduleMode === 'cron' ? 'cron' : 'manual',
        cronExpr: form.scheduleMode === 'cron' ? form.cronExpr.trim() : '',
        concurrency,
        executeNow: Boolean(form.executeNow),
        ...payloadFromForm(form.discipline, disciplineCheck.targets)
      });
      toast.success('批量任务队列已创建');
      onCreated(payload);
    } catch (err) {
      toast.error(errorMessage(err, '创建批量任务队列失败'));
    } finally {
      setSaving(false);
    }
  };

  const taskCount = form.tasksText.split('\n').filter(line => line.trim()).length;

  return (
    <Drawer open wide title="新建批量任务" onClose={requestClose}
      footer={(
        <>
          <Button onClick={requestClose} disabled={saving}>取消</Button>
          <Button variant="primary" loading={saving} onClick={submit}>创建队列</Button>
        </>
      )}>
      <Field label="队列标题">
        <Input value={form.title} placeholder="例如：批量巡检登录页"
          onChange={e => update({ title: e.target.value })} />
      </Field>
      <Field label={`子任务（每行一条${taskCount ? `，共 ${formatNumber(taskCount)} 条` : ''}）`}
        required error={errors.tasksText} htmlFor="task-tasksText">
        <Textarea id="task-tasksText" rows={7} value={form.tasksText}
          invalid={Boolean(errors.tasksText)}
          placeholder={'对 https://a.example.com 做登录页安全检查\n对 https://b.example.com 做登录页安全检查'}
          onChange={e => update({ tasksText: e.target.value })} />
      </Field>
      <div className="form-grid">
        <Field label="角色">
          <Select value={form.role} options={roleOptions}
            onChange={e => update({ role: e.target.value })} />
        </Field>
        <Field label="关联项目">
          <Select value={form.projectId} placeholder="不绑定项目"
            options={projects
              .filter(p => (p.status || 'active') === 'active')
              .map(p => ({ value: p.id, label: p.name }))}
            onChange={e => update({ projectId: e.target.value, collectionId: '' })} />
        </Field>
        <Field label="资产集合" hint={form.projectId ? undefined : '选择项目后可选其资产集合'}>
          <Select value={form.collectionId} placeholder="不使用集合"
            disabled={!form.projectId}
            options={collections.map(c => ({
              value: c.id, label: c.name || c.id
            }))}
            onChange={e => update({ collectionId: e.target.value })} />
        </Field>
        <Field label="代理模式">
          <Select value={form.agentMode} options={AGENT_MODE_OPTIONS}
            onChange={e => update({ agentMode: e.target.value })} />
        </Field>
        <Field label="审批策略">
          <Select value={form.hitlPolicy} options={HITL_POLICY_OPTIONS}
            onChange={e => update({ hitlPolicy: e.target.value })} />
        </Field>
        <Field label="并发数" hint="1–8" error={errors.concurrency} htmlFor="task-concurrency">
          <Input id="task-concurrency" type="number" min={1} max={8}
            value={form.concurrency} invalid={Boolean(errors.concurrency)}
            onChange={e => update({ concurrency: e.target.value })}
            onBlur={e => {
              const n = Number(e.target.value);
              if (Number.isFinite(n) && (n < 1 || n > 8)) {
                update({ concurrency: Math.min(8, Math.max(1, n)) });
                setErrors(prev => ({ ...prev, concurrency: '并发数已钳制到 1–8 范围' }));
              }
            }} />
        </Field>
        <Field label="调度方式">
          <Select value={form.scheduleMode} options={SCHEDULE_MODE_OPTIONS}
            onChange={e => update({ scheduleMode: e.target.value })} />
        </Field>
        {form.scheduleMode === 'cron' ? (
          <Field label="Cron 表达式" required hint="5 段：分 时 日 月 周"
            error={errors.cronExpr} htmlFor="task-cronExpr">
            <Input id="task-cronExpr" value={form.cronExpr} placeholder="0 2 * * *"
              invalid={Boolean(errors.cronExpr)}
              onChange={e => update({ cronExpr: e.target.value })} />
          </Field>
        ) : null}
      </div>
      <ScopeDisciplineFields value={form.discipline} errors={errors.discipline || {}}
        idPrefix="task-scope"
        onChange={discipline => {
          update({ discipline });
          setErrors(prev => ({ ...prev, discipline: undefined }));
        }} />
      <div style={{ marginTop: 14 }}>
        <Switch checked={form.executeNow} onChange={v => update({ executeNow: v })}
          ariaLabel="创建后立即执行" label="创建后立即执行" />
      </div>
      <Confirm open={confirmClose} title="放弃未保存的修改？" danger
        confirmLabel="放弃修改"
        message="新建任务表单有未保存的修改，关闭后将丢失。确定放弃吗？"
        onConfirm={() => { setConfirmClose(false); onClose(); }}
        onCancel={() => setConfirmClose(false)} />
    </Drawer>
  );
}

/* ---------- 实时任务（agent-loop） ---------- */
const RUN_STATUS = {
  running: ['运行中', 'info'], cancelling: ['取消中', 'warning'],
  cleaning: ['清理中', 'warning']
};

function LiveTasks() {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const canCancel = hasPermission('agent:execute');
  const [confirm, setConfirm] = useState(null);
  const [confirmLoading, setConfirmLoading] = useState(false);
  const tasksRes = useResource(
    () => api.get('/agent-loop/tasks'), [], { pollMs: 6000 });
  const rows = listOf(tasksRes.data, 'tasks');

  return (
    <Card title="实时任务（Agent Loop）"
      extra={<span className="muted small">每 6 秒自动刷新 · 共 {formatNumber(rows.length)} 个</span>}>
      {tasksRes.error && !tasksRes.loading ? (
        <ErrorState error={tasksRes.error} onRetry={() => tasksRes.reload()} />
      ) : (
        <Table
          columns={[
            {
              key: 'title', label: '任务', ellipsis: true,
              title: r => r.title || r.message || '',
              render: r => (
                <span>
                  <span title={r.title || r.message}>
                    {r.title || r.message || '未命名任务'}
                  </span>
                  <div className="faint small mono">{r.runId || '—'}</div>
                </span>
              )
            },
            {
              key: 'status', label: '状态', width: 110,
              render: r => {
                const meta = RUN_STATUS[String(r.status || '').toLowerCase()]
                  || [r.status ? '未知状态' : '—', 'info'];
                return <Tag tone={meta[1]} dot>{meta[0]}</Tag>;
              }
            },
            {
              key: 'conversationId', label: '对话 ID', width: 230, ellipsis: true,
              title: r => r.conversationId || '',
              render: r => <span className="mono small">{r.conversationId || '—'}</span>
            },
            {
              key: 'startedAt', label: '开始时间', width: 165,
              sortValue: r => r.startedAt,
              render: r => (
                <span title={formatTime(r.startedAt, { seconds: true })}>
                  {formatTime(r.startedAt)}
                </span>
              )
            },
            {
              key: 'duration', label: '执行时长', width: 110, numeric: true,
              sortValue: r => (r.startedAt ? Date.now() - new Date(r.startedAt).getTime() : 0),
              render: r => {
                const started = r.startedAt ? new Date(r.startedAt).getTime() : NaN;
                return Number.isFinite(started)
                  ? formatDuration(Math.max(0, Date.now() - started)) : '—';
              }
            }
          ]}
          rows={rows} rowKey={r => r.runId || r.conversationId || r.id}
          loading={tasksRes.loading}
          emptyTitle="暂无实时任务"
          emptyDescription="对话或批量队列触发的 Agent 循环运行时会显示在这里。"
          actions={r => (
            <>
              <Button variant="text" size="sm" disabled={!r.conversationId}
                onClick={() => navigate('chat', { conversation: r.conversationId })}>
                查看对话
              </Button>
              {canCancel && r.conversationId ? (
                <Button variant="text" size="sm" className="danger" onClick={() => setConfirm({
                  title: '取消实时任务', confirmLabel: '取消任务', danger: true,
                  message: `确定取消任务「${r.title || r.message || r.runId}」吗？`,
                  run: async () => {
                    await api.post('/agent-loop/cancel',
                      { conversationId: r.conversationId });
                    toast.success('已发送取消请求');
                    tasksRes.reload(true);
                  }
                })}>取消</Button>
              ) : null}
            </>
          )}
        />
      )}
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
