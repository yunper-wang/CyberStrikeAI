import { useMemo, useState } from 'react';
import { api, errorMessage } from '../../lib/http.js';
import { useAuth } from '../../lib/auth.jsx';
import { navigate, useQuery } from '../../lib/router.js';
import { formatNumber, formatRelative, formatTime } from '../../lib/format.js';
import {
  Alert, Button, Card, Confirm, Drawer, ErrorState, Field, Input, PageHeader,
  SearchInput, Select, SkeletonRows, Stat, Table, Tabs, Tag, Textarea,
  Toolbar, useToast
} from '../../components/ui.jsx';
import { listOf, useResource } from './shared.jsx';
import { ConversationsPanel, FactsPanel, SettingsPanel } from './panels.jsx';
import FactGraph from './graph.jsx';
import BusinessLogicPanel from './business-logic.jsx';
import EvidenceGraphPanel from './evidence-graph.jsx';
import EngagementLabPanel from './engagement-lab.jsx';
import WorkOrdersPanel from './work-orders.jsx';
import AttackTreePanel from './attack-tree.jsx';

/**
 * 项目管理：列表（新建/编辑/归档/删除 + 摘要指标）与详情
 * （概览指标 + 事实黑板/攻击路径/业务逻辑/证据图/评审与对照/关联对话/设置页签，含范围与凭据）。
 * 深链接：?id=<项目>&tab=facts|graph|business-logic|evidence-graph|engagement-lab|work-orders|attack-tree|conversations|settings
 */

const enc = encodeURIComponent;
const DETAIL_TABS = [
  { key: 'facts', label: '事实黑板' },
  { key: 'graph', label: '攻击路径' },
  { key: 'business-logic', label: '业务逻辑' },
  { key: 'evidence-graph', label: '证据图' },
  { key: 'engagement-lab', label: '评审与对照' },
  { key: 'work-orders', label: '挖洞工单' },
  { key: 'attack-tree', label: '攻击任务树' },
  { key: 'conversations', label: '关联对话' },
  { key: 'settings', label: '设置' }
];

function ProjectForm({ project, onClose, onSaved }) {
  const toast = useToast();
  const editing = Boolean(project?.id);
  const [name, setName] = useState(project?.name || '');
  const [description, setDescription] = useState(project?.description || '');
  const [saving, setSaving] = useState(false);
  const [nameError, setNameError] = useState('');
  const [confirmClose, setConfirmClose] = useState(false);
  const dirty = name !== (project?.name || '')
    || description !== (project?.description || '');
  const requestClose = () => {
    if (saving) return;
    if (dirty) setConfirmClose(true);
    else onClose();
  };

  const submit = async () => {
    if (!name.trim()) {
      setNameError('请输入项目名称');
      toast.error('请修正标红的字段后再保存');
      document.getElementById('project-name')?.focus();
      return;
    }
    setNameError('');
    setSaving(true);
    try {
      const body = { name: name.trim(), description: description.slice(0, 4000) };
      const saved = editing
        ? await api.put(`/projects/${enc(project.id)}`, body)
        : await api.post('/projects', body);
      toast.success(editing ? '项目已保存' : '项目已创建');
      onSaved(saved);
    } catch (err) {
      toast.error(errorMessage(err, '保存项目失败'));
    } finally {
      setSaving(false);
    }
  };

  return (
    <Drawer open title={editing ? '编辑项目' : '新建项目'} onClose={requestClose}
      footer={(
        <>
          <Button onClick={requestClose} disabled={saving}>取消</Button>
          <Button variant="primary" loading={saving} onClick={submit}>
            {editing ? '保存修改' : '创建项目'}
          </Button>
        </>
      )}>
      <p className="muted small" style={{ marginTop: 0 }}>
        {editing ? '修改项目名称与描述' : '创建后可绑定对话，跨会话共享事实黑板'}
      </p>
      <Field label="项目名称" required error={nameError} htmlFor="project-name"
        hint={`${formatNumber(name.length)} / 120 字，超出将截断`}>
        <Input id="project-name" value={name} maxLength={120}
          placeholder="例如：某客户 Web 渗透" invalid={Boolean(nameError)}
          onChange={e => { setName(e.target.value); setNameError(''); }} />
      </Field>
      <Field label="项目描述"
        hint={`仅供团队成员查阅，Agent 不会读取；需让 Agent 知晓的内容请写入事实黑板（${formatNumber(description.length)} / 4,000 字，超出将截断）`}>
        <Textarea rows={4} value={description} maxLength={4000}
          placeholder="客户/任务备注、协作说明…"
          onChange={e => setDescription(e.target.value)} />
      </Field>
      <Confirm open={confirmClose} title="放弃未保存的修改？" danger
        confirmLabel="放弃修改"
        message="项目表单有未保存的修改，关闭后将丢失。确定放弃吗？"
        onConfirm={() => { setConfirmClose(false); onClose(); }}
        onCancel={() => setConfirmClose(false)} />
    </Drawer>
  );
}

export default function ProjectsPage() {
  const [query, patch] = useQuery();
  const projectId = (query.id || '').trim();
  return (
    <div className="pg-projects">
      <style>{`.pg-projects .toolbar{row-gap:8px}.pg-projects .toolbar .select,.pg-projects .toolbar>.input{border-radius:var(--radius-pill);min-height:34px;padding-left:14px}.pg-projects .toolbar .select{padding-right:28px;min-width:132px}.pg-projects .toolbar .search-input{flex:0 1 320px}.pg-projects .toolbar .search-input .input{border-radius:var(--radius-pill);min-height:34px}.pg-projects .toolbar .btn:not(.btn-primary):not(.btn-danger):not(.btn-text){border-color:transparent;background:var(--surface-2)}.pg-projects .toolbar .btn:not(.btn-primary):not(.btn-danger):not(.btn-text):hover:not(:disabled){background:var(--surface-hover)}.pg-projects .grid-stats{padding-bottom:18px;border-bottom:1px solid var(--hairline-2);margin-bottom:22px!important}.pg-projects .stat-value,.pg-projects .table td{font-variant-numeric:tabular-nums}.pg-projects .card-head{padding-bottom:10px}.pg-projects h4{font-size:14px}.pg-projects .kv{row-gap:10px}.pg-projects .tabs{margin-bottom:20px}.pg-projects details>summary{padding:4px 0}.pg-projects details>summary:hover{color:var(--brand)}.pg-projects .table .input,.pg-projects .table .select{min-height:32px;border-radius:8px}.pg-projects .sheet-body .toolbar .select{min-width:0}`}</style>
      {projectId
        ? <ProjectDetail projectId={projectId} query={query} patch={patch} />
        : <ProjectList patch={patch} />}
    </div>
  );
}

function useProjectDeletion(onDeleted) {
  const toast = useToast();
  const [target, setTarget] = useState(null);
  const [loading, setLoading] = useState(false);
  const confirm = async () => {
    if (!target) return;
    setLoading(true);
    try {
      const result = await api.del(`/projects/${enc(target.id)}`);
      if (result?.cleanup_pending) toast.warning('项目记录已删除，服务器将自动重试文件清理。');
      else toast.success('项目已永久删除');
      const id = target.id;
      setTarget(null);
      onDeleted?.(id);
    } catch (err) {
      toast.error(errorMessage(err, '删除项目失败'));
    } finally {
      setLoading(false);
    }
  };
  const node = (
    <Confirm open={Boolean(target)} title="删除项目" danger confirmLabel="永久删除"
      message={`永久删除「${target?.name || target?.id || ''}」及其全部会话、漏洞、深度测评、资产、项目记忆和服务器文件？此操作无法撤销。`}
      loading={loading} onConfirm={confirm} onCancel={() => setTarget(null)} />
  );
  return { askDelete: setTarget, node };
}

function ProjectList({ patch }) {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const canWrite = hasPermission('project:write');
  const canDelete = hasPermission('project:delete');
  const [keyword, setKeyword] = useState('');
  const [statusFilter, setStatusFilter] = useState('active');
  const [formTarget, setFormTarget] = useState(undefined);
  const [confirm, setConfirm] = useState(null);
  const [confirmLoading, setConfirmLoading] = useState(false);

  const list = useResource(() => api.get('/projects', { limit: 500 }), []);
  const summary = useResource(
    () => api.get('/projects/dashboard-summary', { fact_limit: 6 }), []);
  const projects = listOf(list.data, 'projects');
  // 删除后摘要（最近事实/统计）必须同步刷新，否则已删项目事实残留显示
  const deletion = useProjectDeletion(() => { list.reload(true); summary.reload(true); });

  const filtered = useMemo(() => {
    const q = keyword.trim().toLowerCase();
    return projects
      .filter(p => statusFilter === 'all' || (p.status || 'active') === statusFilter)
      .filter(p => !q || [p.name, p.description, p.id]
        .some(v => String(v || '').toLowerCase().includes(q)))
      .sort((a, b) => Number(Boolean(b.pinned)) - Number(Boolean(a.pinned)));
  }, [projects, keyword, statusFilter]);

  const totals = summary.data?.totals || {};
  const activeCount = totals.active_projects
    ?? projects.filter(p => (p.status || 'active') === 'active').length;
  const archivedCount = projects.filter(p => (p.status || 'active') === 'archived').length;
  const recentFacts = Array.isArray(summary.data?.recent_facts) ? summary.data.recent_facts : [];

  const toggleArchive = record => {
    const archived = (record.status || 'active') === 'archived';
    setConfirm({
      title: archived ? '恢复项目' : '归档项目',
      confirmLabel: archived ? '恢复为进行中' : '归档',
      message: archived
        ? `确定把项目「${record.name}」恢复为进行中吗？`
        : `确定归档项目「${record.name}」吗？归档后默认不出现在进行中列表。`,
      run: async () => {
        await api.put(`/projects/${enc(record.id)}`, { status: archived ? 'active' : 'archived' });
        toast.success(archived ? '项目已恢复' : '项目已归档');
        list.reload(true);
        summary.reload(true);
      }
    });
  };

  return (
    <div>
      <PageHeader title="项目管理"
        description="按项目沉淀事实黑板、攻击路径与关联对话，跨会话共享上下文。"
        actions={canWrite ? (
          <Button variant="primary" icon="plus" onClick={() => setFormTarget(null)}>新建项目</Button>
        ) : null} />

      {summary.error ? (
        <Alert tone="error">项目摘要加载失败：{errorMessage(summary.error)}（下方统计可能不完整）
          <Button size="sm" onClick={() => summary.reload()}>重试</Button></Alert>
      ) : null}
      <div className="grid grid-stats" style={{ marginBottom: 16 }}>
        <Stat label="进行中项目" icon="briefcase" value={formatNumber(activeCount)} />
        <Stat label="已归档项目" icon="inbox" value={formatNumber(archivedCount)} />
        <Stat label="事实总数" icon="database"
          value={totals.total_facts !== undefined ? formatNumber(totals.total_facts) : '—'} />
        <Stat label="项目总数" icon="grid" value={formatNumber(projects.length)} />
      </div>

      <Card>
        <div>
          <Toolbar>
            <SearchInput value={keyword} placeholder="搜索项目名称、描述…"
              onChange={setKeyword} />
            <Select value={statusFilter} aria-label="项目状态"
              options={[
                { value: 'active', label: '进行中' },
                { value: 'archived', label: '已归档' },
                { value: 'all', label: '全部状态' }
              ]}
              onChange={e => setStatusFilter(e.target.value)} />
            {(keyword || statusFilter !== 'active') ? (
              <Button size="sm" variant="text"
                onClick={() => { setKeyword(''); setStatusFilter('active'); }}>
                清除筛选
              </Button>
            ) : null}
            <Toolbar.Spacer />
            <span className="muted small">共 {formatNumber(filtered.length)} 个项目</span>
            <Button icon="refresh" loading={list.loading || summary.loading}
              onClick={() => { list.reload(); summary.reload(); }}>刷新</Button>
          </Toolbar>
        </div>
        {list.error && !list.loading ? (
          <ErrorState error={list.error} onRetry={() => list.reload()} />
        ) : (
          <Table
            columns={[
              {
                key: 'name', label: '项目名称', ellipsis: true,
                title: r => `${r.name || ''}${r.description ? ` · ${r.description}` : ''}`,
                sortValue: r => r.name || '',
                render: r => (
                  <span>
                    <strong title={r.name}>{r.name || '—'}</strong>
                    {r.pinned ? <> <Tag tone="info">置顶</Tag></> : null}
                    {r.description ? (
                      <div className="muted small ellipsis" title={r.description}>
                        {r.description}
                      </div>
                    ) : null}
                  </span>
                )
              },
              {
                key: 'status', label: '状态', width: 110,
                render: r => (r.status || 'active') === 'archived'
                  ? <Tag tone="neutral" dot>已归档</Tag>
                  : <Tag tone="info" dot>进行中</Tag>
              },
              {
                key: 'updated_at', label: '更新时间', width: 170,
                render: r => (
                  <span title={formatTime(r.updated_at, { seconds: true })}>
                    {formatRelative(r.updated_at)}
                  </span>
                )
              }
            ]}
            rows={filtered} rowKey={r => r.id} loading={list.loading}
            emptyTitle={(keyword || statusFilter !== 'active')
              ? '没有符合条件的结果' : '暂无项目'}
            emptyDescription={(keyword || statusFilter !== 'active')
              ? '当前搜索/状态筛选下没有项目。'
              : canWrite ? '新建项目后可绑定对话并沉淀事实黑板。' : undefined}
            emptyAction={(keyword || statusFilter !== 'active') ? (
              <Button size="sm"
                onClick={() => { setKeyword(''); setStatusFilter('active'); }}>
                清除筛选
              </Button>
            ) : canWrite ? (
              <Button size="sm" variant="primary" icon="plus"
                onClick={() => setFormTarget(null)}>新建项目</Button>
            ) : null}
            onRowClick={r => patch({ id: r.id, tab: null })}
            actions={r => (
              <>
                <Button variant="text" size="sm"
                  onClick={() => patch({ id: r.id, tab: null })}>进入</Button>
                {canWrite ? (
                  <Button variant="text" size="sm" onClick={() => setFormTarget(r)}>编辑</Button>
                ) : null}
                {canWrite ? (
                  <Button variant="text" size="sm" onClick={() => toggleArchive(r)}>
                    {(r.status || 'active') === 'archived' ? '恢复' : '归档'}
                  </Button>
                ) : null}
                {canDelete ? (
                  <Button variant="text" size="sm" className="danger"
                    onClick={() => deletion.askDelete(r)}>删除</Button>
                ) : null}
              </>
            )}
          />
        )}
      </Card>

      {recentFacts.length ? (
        <Card title="最近事实" style={{ marginTop: 30 }}
          extra={<span className="muted small">仅显示最近 {formatNumber(recentFacts.length)} 条，完整列表见项目事实黑板</span>}>
          <div className="card-pad" style={{ paddingTop: 8, paddingBottom: 8 }}>
            {recentFacts.map((fact, i) => (
              <div key={fact.id || fact.fact_key || i} style={{
                display: 'flex', gap: 12, alignItems: 'baseline',
                padding: '8px 0',
                borderBottom: i < recentFacts.length - 1 ? '1px solid var(--hairline-2)' : 'none'
              }}>
                <span className="mono small ellipsis"
                  style={{ flex: '0 0 260px', minWidth: 0 }} title={fact.fact_key}>
                  {fact.fact_key || '—'}
                </span>
                <span className="muted small ellipsis"
                  style={{ flex: 1, minWidth: 0 }} title={fact.summary}>
                  {fact.summary || '—'}
                </span>
                <span className="faint small" style={{ flex: '0 0 110px', textAlign: 'right' }}
                  title={formatTime(fact.updated_at, { seconds: true })}>
                  {formatRelative(fact.updated_at)}
                </span>
              </div>
            ))}
          </div>
        </Card>
      ) : null}

      {formTarget !== undefined ? (
        <ProjectForm project={formTarget}
          onClose={() => setFormTarget(undefined)}
          onSaved={() => { setFormTarget(undefined); list.reload(true); summary.reload(true); }} />
      ) : null}
      <Confirm open={Boolean(confirm)} title={confirm?.title} message={confirm?.message}
        confirmLabel={confirm?.confirmLabel} loading={confirmLoading}
        onConfirm={async () => {
          setConfirmLoading(true);
          try { await confirm.run(); setConfirm(null); }
          catch (err) { toast.error(errorMessage(err)); }
          finally { setConfirmLoading(false); }
        }}
        onCancel={() => setConfirm(null)} />
      {deletion.node}
    </div>
  );
}

function ProjectDetail({ projectId, query, patch }) {
  const { hasPermission } = useAuth();
  const canWrite = hasPermission('project:write');
  const canDelete = hasPermission('project:delete');
  const tab = DETAIL_TABS.some(t => t.key === query.tab) ? query.tab : 'facts';

  const project = useResource(
    () => api.get(`/projects/${enc(projectId)}`), [projectId]);
  const stats = useResource(
    () => api.get(`/projects/${enc(projectId)}/stats`), [projectId]);
  const current = project.data?.project || project.data;
  const deletion = useProjectDeletion(() => patch({ id: null, tab: null }));
  const refreshAll = () => { project.reload(true); stats.reload(true); };

  if (project.error && !project.loading) {
    return (
      <div>
        <PageHeader title="项目详情" actions={(
          <Button icon="chevronLeft" onClick={() => patch({ id: null, tab: null })}>返回项目列表</Button>
        )} />
        <Card><ErrorState error={project.error} onRetry={() => project.reload()} /></Card>
      </div>
    );
  }

  const archived = current?.status === 'archived';
  return (
    <div>
      <PageHeader
        title={current?.name || '项目详情'}
        description={current?.description || undefined}
        actions={(
          <>
            <Button icon="chevronLeft" onClick={() => patch({ id: null, tab: null })}>返回列表</Button>
            <Button onClick={() => navigate('assets', { tab: 'library', project_id: projectId })}>
              项目资产
            </Button>
            <Button onClick={() => navigate('vulnerabilities', { project_id: projectId })}>
              项目漏洞
            </Button>
            <Button icon="refresh" loading={project.loading || stats.loading} onClick={refreshAll}>
              刷新
            </Button>
          </>
        )}>
        <div style={{ display: 'flex', gap: 8, marginTop: 8, flexWrap: 'wrap' }}>
          {archived ? <Tag tone="neutral" dot>已归档</Tag> : <Tag tone="info" dot>进行中</Tag>}
          {current?.pinned ? <Tag tone="info">置顶</Tag> : null}
          <span className="mono faint small">{projectId}</span>
        </div>
      </PageHeader>

      {stats.error ? (
        <Alert tone="error">项目统计加载失败：{errorMessage(stats.error)}（下方数字可能不完整）
          <Button size="sm" onClick={() => stats.reload()}>重试</Button></Alert>
      ) : null}
      <div className="grid grid-stats" style={{ marginBottom: 16 }}>
        <Stat label="事实" icon="database"
          value={stats.data?.fact_count !== undefined ? formatNumber(stats.data.fact_count) : '—'} />
        <Stat label="漏洞" icon="bug"
          value={stats.data?.vuln_count !== undefined ? formatNumber(stats.data.vuln_count) : '—'} />
        <Stat label="关联对话" icon="chat"
          value={stats.data?.conversation_count !== undefined ? formatNumber(stats.data.conversation_count) : '—'} />
        <Stat label="待补全事实" icon="alert"
          value={stats.data?.sparse_fact_count !== undefined ? formatNumber(stats.data.sparse_fact_count) : '—'}
          tone={(stats.data?.sparse_fact_count || 0) > 0 ? 'warning' : undefined}
          sub={(stats.data?.sparse_fact_count || 0) > 0 ? '在事实黑板勾选「仅待补全」查看' : ''} />
      </div>

      <Tabs ariaLabel="项目详情页签" tabs={DETAIL_TABS} value={tab} onChange={key => patch({ tab: key })} />
      <div style={{ marginTop: 16 }}>
        {tab === 'facts' ? (
          <FactsPanel projectId={projectId} canWrite={canWrite} canDelete={canDelete}
            onChanged={refreshAll} />
        ) : tab === 'graph' ? (
          <FactGraph projectId={projectId} />
        ) : tab === 'business-logic' ? (
          <BusinessLogicPanel projectId={projectId} canWrite={canWrite} />
        ) : tab === 'evidence-graph' ? (
          <EvidenceGraphPanel projectId={projectId} canWrite={canWrite} />
        ) : tab === 'engagement-lab' ? (
          <EngagementLabPanel projectId={projectId} canWrite={canWrite} />
        ) : tab === 'work-orders' ? (
          <WorkOrdersPanel projectId={projectId} canWrite={canWrite} />
        ) : tab === 'attack-tree' ? (
          <AttackTreePanel projectId={projectId} canWrite={canWrite} />
        ) : tab === 'conversations' ? (
          <ConversationsPanel projectId={projectId} canWrite={canWrite} onChanged={refreshAll} />
        ) : current ? (
          <SettingsPanel project={current} canWrite={canWrite} canDelete={canDelete}
            onChanged={refreshAll} onDelete={p => deletion.askDelete(p)} />
        ) : (
          <Card pad><SkeletonRows rows={5} /></Card>
        )}
      </div>
      {deletion.node}
    </div>
  );
}
