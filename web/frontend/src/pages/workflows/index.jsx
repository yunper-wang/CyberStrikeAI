import { useMemo, useState } from 'react';
import { api, downloadFile, errorMessage } from '../../lib/http.js';
import { useAuth } from '../../lib/auth.jsx';
import { useQuery } from '../../lib/router.js';
import { formatNumber, formatTime } from '../../lib/format.js';
import {
  Alert, Button, Card, Confirm, Drawer, Empty, ErrorState, JsonView,
  PageHeader, SearchInput, Select, SkeletonRows, Stat, Table, Tabs, Tag,
  Toolbar, useToast
} from '../../components/ui.jsx';
import { graphSummary, listOf, nodeTypeLabel, useResource } from './shared.jsx';
import WorkflowForm, { AiDraftDrawer, PackageImportDrawer } from './form.jsx';
import WorkflowRuns from './runs.jsx';

/**
 * 工作流管理：列表/详情/新建编辑（结构化 + JSON）/AI 草稿/包导入导出/删除；
 * 运行页签为待审批运行与回放审批（无发起运行端点，见 runs.jsx 说明）。
 * 深链接：?tab=list|runs&id=<工作流>&run=<运行>
 */
const enc = encodeURIComponent;

export default function WorkflowsPage() {
  const [query, patch] = useQuery();
  const tab = query.tab === 'runs' ? 'runs' : 'list';
  return (
    <div className="pg-workflows">
      <style>{`.pg-workflows .toolbar{row-gap:8px}.pg-workflows .toolbar .select,.pg-workflows .toolbar>.input{border-radius:var(--radius-pill);min-height:34px;padding-left:14px}.pg-workflows .toolbar .select{padding-right:28px;min-width:132px}.pg-workflows .toolbar .search-input{flex:0 1 320px}.pg-workflows .toolbar .search-input .input{border-radius:var(--radius-pill);min-height:34px}.pg-workflows .toolbar .btn:not(.btn-primary):not(.btn-danger):not(.btn-text){border-color:transparent;background:var(--surface-2)}.pg-workflows .toolbar .btn:not(.btn-primary):not(.btn-danger):not(.btn-text):hover:not(:disabled){background:var(--surface-hover)}.pg-workflows .grid-stats{padding-bottom:18px;border-bottom:1px solid var(--hairline-2);margin-bottom:22px!important}.pg-workflows .stat-value,.pg-workflows .table td{font-variant-numeric:tabular-nums}.pg-workflows .card-head{padding-bottom:10px}.pg-workflows h4{font-size:14px}.pg-workflows .kv{row-gap:10px}.pg-workflows .tabs{margin-bottom:20px}.pg-workflows details>summary{padding:4px 0}.pg-workflows details>summary:hover{color:var(--brand)}.pg-workflows .table .input,.pg-workflows .table .select{min-height:32px;border-radius:8px}.pg-workflows .sheet-body .toolbar .select{min-width:0}`}</style>
      <PageHeader title="工作流"
        description="以节点图编排工具、Agent 与人工审批；运行由对话或角色绑定触发，在此观测与审批。" />
      <Tabs ariaLabel="工作流页签"
        tabs={[{ key: 'list', label: '工作流' }, { key: 'runs', label: '运行与审批' }]}
        value={tab}
        onChange={key => patch({ tab: key === 'list' ? null : key })} />
      <div style={{ marginTop: 16 }}>
        {tab === 'runs'
          ? <WorkflowRuns runId={(query.run || '').trim()} patch={patch} />
          : <WorkflowList query={query} patch={patch} />}
      </div>
    </div>
  );
}

function WorkflowList({ query, patch }) {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const canWrite = hasPermission('workflow:write');
  const canDelete = hasPermission('workflow:delete');
  const [keyword, setKeyword] = useState('');
  const [statusFilter, setStatusFilter] = useState('all');
  const [formState, setFormState] = useState(null);
  const [aiOpen, setAiOpen] = useState(false);
  const [importOpen, setImportOpen] = useState(false);
  const [confirm, setConfirm] = useState(null);
  const [confirmLoading, setConfirmLoading] = useState(false);
  const detailId = (query.id || '').trim();

  const listRes = useResource(() => api.get('/workflows', { includeDisabled: true }), []);
  const workflows = listOf(listRes.data, 'workflows');
  const rows = useMemo(() => {
    const needle = keyword.trim().toLowerCase();
    return workflows.filter(w => {
      if (statusFilter === 'enabled' && w.enabled === false) return false;
      if (statusFilter === 'disabled' && w.enabled !== false) return false;
      if (statusFilter === 'invalid' && !w.validation_error) return false;
      return !needle || [w.id, w.name, w.description]
        .some(v => String(v || '').toLowerCase().includes(needle));
    });
  }, [workflows, keyword, statusFilter]);
  const hasFilter = Boolean(keyword.trim()) || statusFilter !== 'all';
  const clearFilters = () => { setKeyword(''); setStatusFilter('all'); };
  const enabledCount = workflows.filter(w => w.enabled !== false).length;
  const invalidCount = workflows.filter(w => w.validation_error).length;

  const exportPackage = async record => {
    try {
      await downloadFile(`/workflows/${enc(record.id)}/package`,
        { filename: `${record.id}.csapkg.zip` });
      toast.success('工作流包已导出');
    } catch (err) {
      toast.error(errorMessage(err, '导出工作流包失败'));
    }
  };

  return (
    <div>
      <div className="grid grid-stats" style={{ marginBottom: 16 }}>
        {[
          ['all', '工作流总数', 'branch', workflows.length, undefined],
          ['enabled', '已启用', 'check', enabledCount, enabledCount ? 'success' : undefined],
          ['disabled', '已禁用', 'pause', workflows.length - enabledCount, undefined],
          ['invalid', '校验异常', 'alert', invalidCount, invalidCount ? 'danger' : undefined]
        ].map(([key, label, icon, value, tone]) => (
          <button key={key} type="button" aria-pressed={statusFilter === key}
            title={`按「${label}」筛选`}
            onClick={() => setStatusFilter(key)}
            style={{
              background: 'none', border: 0, padding: 0, font: 'inherit',
              textAlign: 'left', cursor: 'pointer',
              outline: statusFilter === key ? '2px solid var(--brand)' : 'none',
              outlineOffset: 4, borderRadius: 'var(--radius)'
            }}>
            <Stat label={label} icon={icon} value={formatNumber(value)} tone={tone} />
          </button>
        ))}
      </div>

      <Card title="工作流列表" extra={canWrite ? (
        <Toolbar>
          <Button size="sm" onClick={() => setAiOpen(true)}>AI 草稿</Button>
          <Button size="sm" icon="upload" onClick={() => setImportOpen(true)}>导入包</Button>
          <Button variant="primary" size="sm" icon="plus"
            onClick={() => setFormState({})}>新建工作流</Button>
        </Toolbar>
      ) : null}>
        <div>
          <Toolbar>
            <SearchInput value={keyword} placeholder="搜索名称 / ID / 描述…"
              onChange={setKeyword} />
            <Select value={statusFilter} aria-label="工作流状态"
              options={[
                { value: 'all', label: '全部状态' },
                { value: 'enabled', label: '已启用' },
                { value: 'disabled', label: '已禁用' },
                { value: 'invalid', label: '校验异常' }
              ]}
              onChange={e => setStatusFilter(e.target.value)} />
            {hasFilter ? (
              <Button size="sm" variant="text" onClick={clearFilters}>清除筛选</Button>
            ) : null}
            <Toolbar.Spacer />
            <Button icon="refresh" loading={listRes.loading}
              onClick={() => listRes.reload()}>刷新</Button>
          </Toolbar>
        </div>
        {listRes.error && !listRes.loading ? (
          <ErrorState error={listRes.error} onRetry={() => listRes.reload()} />
        ) : (
          <Table
            columns={[
              {
                key: 'name', label: '工作流', ellipsis: true,
                title: r => `${r.name || r.id}${r.description ? ` · ${r.description}` : ''}`,
                sortValue: r => r.name || r.id,
                render: r => {
                  const summary = graphSummary(r.graph_json || r.graph);
                  return (
                    <span>
                      <strong>{r.name || r.id}</strong>
                      <div className="muted small ellipsis"
                        title={`${r.id} · ${summary.nodes.length} 节点 / ${summary.edges.length} 连线${r.description ? ` · ${r.description}` : ''}`}>
                        <span className="mono">{r.id}</span>
                        {' '}· {summary.nodes.length} 节点 / {summary.edges.length} 连线
                        {r.description ? ` · ${r.description}` : ''}
                      </div>
                    </span>
                  );
                }
              },
              {
                key: 'enabled', label: '状态', width: 190,
                render: r => (
                  <span style={{ display: 'inline-flex', gap: 6, flexWrap: 'wrap' }}>
                    {r.enabled !== false
                      ? <Tag tone="success" dot>已启用</Tag>
                      : <Tag tone="neutral" dot>已禁用</Tag>}
                    {r.validation_error ? <Tag tone="danger">校验异常</Tag> : null}
                  </span>
                )
              },
              {
                key: 'version', label: '版本', width: 80, numeric: true,
                sortValue: r => Number(r.version) || 0,
                render: r => r.version ?? '—'
              },
              {
                key: 'updated_at', label: '更新时间', width: 165,
                sortValue: r => r.updated_at || r.created_at,
                render: r => (
                  <span title={formatTime(r.updated_at || r.created_at, { seconds: true })}>
                    {formatTime(r.updated_at || r.created_at)}
                  </span>
                )
              }
            ]}
            rows={rows} rowKey={r => r.id} loading={listRes.loading}
            emptyTitle={hasFilter ? '没有符合条件的结果' : '暂无工作流'}
            emptyDescription={hasFilter
              ? '当前搜索/状态筛选下没有工作流。'
              : '新建工作流、AI 生成草稿或导入 .csapkg.zip 包后会显示在这里。'}
            emptyAction={hasFilter
              ? <Button size="sm" onClick={clearFilters}>清除筛选</Button>
              : canWrite ? (
                <Button size="sm" variant="primary" icon="plus"
                  onClick={() => setFormState({})}>新建工作流</Button>
              ) : null}
            onRowClick={r => patch({ id: r.id })}
            actions={r => (
              <>
                <Button variant="text" size="sm" onClick={() => patch({ id: r.id })}>详情</Button>
                {canWrite ? (
                  <Button variant="text" size="sm"
                    onClick={() => setFormState({ workflow: r })}>编辑</Button>
                ) : null}
                <Button variant="text" size="sm" onClick={() => exportPackage(r)}>导出包</Button>
                {canDelete ? (
                  <Button variant="text" size="sm" className="danger" onClick={() => setConfirm({
                    title: '删除工作流', confirmLabel: '删除', danger: true,
                    message: `确定删除工作流「${r.name || r.id}」吗？此操作不可恢复。`,
                    run: async () => {
                      await api.del(`/workflows/${enc(r.id)}`);
                      toast.success('工作流已删除');
                      if (detailId === r.id) patch({ id: null });
                      listRes.reload(true);
                    }
                  })}>删除</Button>
                ) : null}
              </>
            )}
          />
        )}
      </Card>

      {detailId ? (
        <WorkflowDetail workflowId={detailId} canWrite={canWrite} canDelete={canDelete}
          onClose={() => patch({ id: null })}
          onEdit={workflow => setFormState({ workflow })}
          onExport={exportPackage}
          onDeleted={() => { patch({ id: null }); listRes.reload(true); }} />
      ) : null}
      {formState ? (
        <WorkflowForm workflow={formState.workflow} draft={formState.draft}
          onClose={() => setFormState(null)}
          onSaved={() => { setFormState(null); listRes.reload(true); }} />
      ) : null}
      {aiOpen ? (
        <AiDraftDrawer onClose={() => setAiOpen(false)}
          onApply={draft => { setAiOpen(false); setFormState({ draft }); }} />
      ) : null}
      {importOpen ? (
        <PackageImportDrawer onClose={() => setImportOpen(false)}
          onImported={() => listRes.reload(true)} />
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
    </div>
  );
}

function WorkflowDetail({ workflowId, canWrite, canDelete, onClose, onEdit, onExport, onDeleted }) {
  const toast = useToast();
  const [confirm, setConfirm] = useState(false);
  const [busy, setBusy] = useState(false);
  const detailRes = useResource(
    () => api.get(`/workflows/${enc(workflowId)}`), [workflowId]);
  const workflow = detailRes.data?.workflow || detailRes.data || null;
  const summary = useMemo(
    () => graphSummary(workflow?.graph_json || workflow?.graph), [workflow]);

  return (
    <Drawer open wide title="工作流详情" onClose={onClose}
      footer={workflow ? (
        <>
          {canDelete ? (
            <Button variant="danger" onClick={() => setConfirm(true)}>删除</Button>
          ) : null}
          <Toolbar.Spacer />
          <Button onClick={onClose}>关闭</Button>
          <Button onClick={() => onExport(workflow)}>导出包</Button>
          {canWrite ? (
            <Button variant="primary" onClick={() => onEdit(workflow)}>编辑</Button>
          ) : null}
        </>
      ) : null}>
      {detailRes.error && !detailRes.loading ? (
        <ErrorState error={detailRes.error} onRetry={() => detailRes.reload()} />
      ) : !workflow ? (
        <SkeletonRows rows={6} />
      ) : (
        <div>
          <h3 style={{ marginTop: 0 }}>{workflow.name || workflow.id}</h3>
          <dl className="kv">
            <dt>ID</dt><dd className="mono small">{workflow.id}</dd>
            <dt>状态</dt>
            <dd>{workflow.enabled !== false
              ? <Tag tone="success" dot>已启用</Tag>
              : <Tag tone="neutral" dot>已禁用</Tag>}</dd>
            <dt>版本</dt><dd>{workflow.version ?? '—'}</dd>
            <dt>描述</dt><dd>{workflow.description || '—'}</dd>
            <dt>创建时间</dt><dd>{formatTime(workflow.created_at)}</dd>
            <dt>更新时间</dt><dd>{formatTime(workflow.updated_at)}</dd>
          </dl>
          {workflow.validation_error ? (
            <div style={{ margin: '12px 0' }}>
              <Alert tone="error">校验异常：{String(workflow.validation_error)}</Alert>
            </div>
          ) : null}

          <h4 style={{ margin: '20px 0 10px' }}>节点（{summary.nodes.length}）</h4>
          {summary.nodes.length ? (
            <Table sortable={false}
              columns={[
                {
                  key: 'id', label: '节点 ID', ellipsis: true,
                  title: r => r.id,
                  render: r => <span className="mono small">{r.id}</span>
                },
                {
                  key: 'type', label: '类型', width: 110,
                  render: r => <Tag tone="info">{nodeTypeLabel(r.type)}</Tag>
                },
                {
                  key: 'label', label: '标签', ellipsis: true,
                  title: r => r.label || '', render: r => r.label || '—'
                }
              ]}
              rows={summary.nodes} rowKey={r => r.id} loading={false}
              emptyTitle="暂无节点"
            />
          ) : <Empty title="暂无节点" description="该工作流尚未定义图节点。" />}

          <h4 style={{ margin: '20px 0 10px' }}>连线（{summary.edges.length}）</h4>
          {summary.edges.length ? (
            <ul className="small" style={{ paddingLeft: 18, margin: 0 }}>
              {summary.edges.map((edge, i) => (
                <li key={edge.id || i}>
                  <span className="mono">{edge.source}</span> →{' '}
                  <span className="mono">{edge.target}</span>
                  {edge.label ? <span className="muted"> · {edge.label}</span> : null}
                </li>
              ))}
            </ul>
          ) : <p className="muted small">暂无连线。</p>}

          <h4 style={{ margin: '20px 0 10px' }}>graph 原文</h4>
          <JsonView value={summary.error
            ? (workflow.graph_json || workflow.graph)
            : { nodes: summary.nodes, edges: summary.edges }}
            maxHeight={320} />
        </div>
      )}
      <Confirm open={confirm} title="删除工作流" danger confirmLabel="删除"
        loading={busy}
        message={`确定删除工作流「${workflow?.name || workflowId}」吗？此操作不可恢复。`}
        onConfirm={async () => {
          setBusy(true);
          try {
            await api.del(`/workflows/${enc(workflowId)}`);
            toast.success('工作流已删除');
            onDeleted();
          } catch (err) {
            toast.error(errorMessage(err));
          } finally {
            setBusy(false);
            setConfirm(false);
          }
        }}
        onCancel={() => setConfirm(false)} />
    </Drawer>
  );
}
