import { useState } from 'react';
import { api, downloadFile, errorMessage } from '../../lib/http.js';
import { useAuth } from '../../lib/auth.jsx';
import { formatNumber, formatTime } from '../../lib/format.js';
import {
  Alert, Button, Card, Drawer, Field, Input, JsonView, Pagination,
  SearchInput, Select, Stat, Table, Tag, Toolbar, useToast
} from '../../components/ui.jsx';
import { PermissionGate, SectionState, useLoader } from './helpers.jsx';

/** 审计日志分区：筛选 / 汇总 / 列表 / 详情 / 导出。 */

const CATEGORY_ACTIONS = {
  auth: ['login', 'logout', 'change_password'],
  config: ['apply', 'update'],
  c2: ['listener_create', 'listener_delete', 'listener_start', 'listener_stop',
    'session_delete', 'task_create', 'task_cancel', 'task_delete'],
  webshell: ['connection_create', 'connection_delete'],
  knowledge: ['item_delete', 'index_build', 'index_rebuild_full'],
  conversation: ['create', 'delete', 'delete_turn'],
  vulnerability: ['create', 'update', 'delete'],
  external_mcp: ['upsert', 'delete'],
  task: ['create_queue', 'start_queue', 'delete_queue', 'pause_queue',
    'rerun_queue', 'delete_batch_task'],
  tool: ['execution_delete', 'execution_delete_batch'],
  file: ['upload', 'delete'],
  hitl: ['decision', 'audit_strategy_update'],
  role: ['create', 'update', 'delete'],
  skill: ['create', 'update', 'delete'],
  agent: ['markdown_create', 'markdown_update', 'markdown_delete']
};
const CATEGORY_LABELS = {
  auth: '认证', config: '配置', c2: 'C2', webshell: 'WebShell',
  knowledge: '知识库', conversation: '会话', vulnerability: '漏洞',
  external_mcp: '外部 MCP', task: '任务', tool: '工具', file: '文件',
  hitl: '人工审批', role: '角色', skill: '技能', agent: '智能体'
};
const ACTION_LABELS = {
  login: '登录', logout: '登出', change_password: '修改密码',
  apply: '应用配置', update: '更新配置',
  listener_create: '创建监听器', listener_delete: '删除监听器',
  listener_start: '启动监听器', listener_stop: '停止监听器',
  session_delete: '删除会话', task_create: '创建任务', task_cancel: '取消任务',
  task_delete: '删除任务', connection_create: '创建连接', connection_delete: '删除连接',
  item_delete: '删除知识项', index_build: '构建索引', index_rebuild_full: '全量重建索引',
  create: '创建', delete: '删除', delete_turn: '删除轮次',
  upsert: '保存', create_queue: '创建队列', start_queue: '启动队列',
  delete_queue: '删除队列', pause_queue: '暂停队列', rerun_queue: '重跑队列',
  delete_batch_task: '删除批量任务', execution_delete: '删除执行记录',
  execution_delete_batch: '批量删除执行记录', upload: '上传',
  decision: '审批决策', audit_strategy_update: '更新审计策略',
  markdown_create: '创建智能体', markdown_update: '更新智能体',
  markdown_delete: '删除智能体'
};

function actionLabel(action) {
  return ACTION_LABELS[action] || action || '—';
}

export function AuditSection() {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const canRead = hasPermission('audit:read');
  const [filters, setFilters] = useState({
    category: '', action: '', result: '', q: '', since: '', until: ''
  });
  const [applied, setApplied] = useState(filters);
  const [page, setPage] = useState(1);
  const [pageSize, setPageSize] = useState(20);
  const [detail, setDetail] = useState(null);
  const [detailLoading, setDetailLoading] = useState(false);
  const [exporting, setExporting] = useState('');
  const [error, setError] = useState(null);

  const query = {
    category: applied.category || undefined,
    action: applied.action || undefined,
    result: applied.result || undefined,
    q: applied.q.trim() || undefined,
    since: applied.since ? new Date(applied.since).toISOString() : undefined,
    until: applied.until ? new Date(applied.until).toISOString() : undefined
  };
  const meta = useLoader(() => api.get('/audit/meta'), [canRead], { skip: !canRead });
  const summary = useLoader(() => api.get('/audit/summary', query),
    [canRead, JSON.stringify(query)], { skip: !canRead });
  const logs = useLoader(
    () => api.get('/audit/logs', { ...query, page, page_size: pageSize }),
    [canRead, JSON.stringify(query), page, pageSize], { skip: !canRead });

  if (!canRead) return <PermissionGate permission="audit:read" label="查看审计日志" />;

  const rows = Array.isArray(logs.data?.logs) ? logs.data.logs
    : Array.isArray(logs.data?.items) ? logs.data.items
      : Array.isArray(logs.data) ? logs.data : [];
  const total = logs.data?.total ?? rows.length;
  const sum = summary.data || {};

  const rangeBad = Boolean(filters.since && filters.until && filters.since > filters.until);
  const applyFilters = () => {
    if (rangeBad) { setError(new Error('开始时间不能晚于结束时间。')); return; }
    setError(null);
    setApplied(filters); setPage(1);
  };
  const resetFilters = () => {
    const empty = { category: '', action: '', result: '', q: '', since: '', until: '' };
    setFilters(empty); setApplied(empty); setPage(1);
  };

  const openDetail = async row => {
    setDetail(row); setDetailLoading(true); setError(null);
    try {
      const payload = await api.get(`/audit/logs/${encodeURIComponent(row.id)}`);
      setDetail(payload?.log || payload || row);
    } catch (err) { setError(err); }
    finally { setDetailLoading(false); }
  };

  const exportLogs = async format => {
    setExporting(format); setError(null);
    const date = new Date().toISOString().slice(0, 10);
    try {
      await downloadFile('/audit/logs/export', {
        query: { ...query, ...(format === 'csv' ? { format: 'csv' } : {}) },
        filename: `audit-logs-${date}.${format}`
      });
      toast.success(`审计日志 ${format.toUpperCase()} 导出已开始`);
    } catch (err) { setError(err); }
    finally { setExporting(''); }
  };

  return (
    <div>
      {error ? <Alert tone="error">{errorMessage(error)}</Alert> : null}
      <SectionState resource={meta}>
        <Alert tone={meta.data?.enabled ? 'info' : 'warning'}>
          审计日志{meta.data?.enabled ? '已启用' : '未启用'}
          {meta.data?.retention_days ? `，保留 ${meta.data.retention_days} 天` : ''}。
        </Alert>
      </SectionState>

      <SectionState resource={summary}>
        <div className="stats-grid">
          <Stat label="日志总数" value={formatNumber(sum.total)} />
          <Stat label="成功" value={formatNumber(Math.max(0, (sum.total || 0) - (sum.failures || 0)))} />
          <Stat label="失败" value={formatNumber(sum.failures)} />
          <Stat label="最近 7 天" value={formatNumber(sum.recent_7d)} />
        </div>
      </SectionState>

      <Card title="审计日志" pad>
        <div className="form-grid">
          <Field label="类别">
            <Select value={filters.category} placeholder="全部类别"
              options={Object.keys(CATEGORY_ACTIONS).map(key => ({
                value: key, label: CATEGORY_LABELS[key] || key
              }))}
              onChange={e => setFilters(f => ({ ...f, category: e.target.value, action: '' }))} />
          </Field>
          <Field label="动作">
            <Select value={filters.action} placeholder="全部动作"
              disabled={!filters.category}
              options={(CATEGORY_ACTIONS[filters.category] || []).map(action => ({
                value: action, label: actionLabel(action)
              }))}
              onChange={e => setFilters(f => ({ ...f, action: e.target.value }))} />
          </Field>
          <Field label="结果">
            <Select value={filters.result} placeholder="全部结果"
              options={[{ value: 'success', label: '成功' }, { value: 'failure', label: '失败' }]}
              onChange={e => setFilters(f => ({ ...f, result: e.target.value }))} />
          </Field>
          <Field label="关键词">
            <SearchInput value={filters.q} placeholder="消息 / 操作者 / 资源"
              ariaLabel="审计日志关键词"
              onChange={v => setFilters(f => ({ ...f, q: v }))}
              onSubmit={() => applyFilters()} />
          </Field>
          <Field label="开始时间" error={rangeBad ? '开始时间不能晚于结束时间。' : undefined}>
            <Input type="datetime-local" value={filters.since} invalid={rangeBad}
              onChange={e => setFilters(f => ({ ...f, since: e.target.value }))} />
          </Field>
          <Field label="结束时间" error={rangeBad ? '结束时间不能早于开始时间。' : undefined}>
            <Input type="datetime-local" value={filters.until} invalid={rangeBad}
              onChange={e => setFilters(f => ({ ...f, until: e.target.value }))} />
          </Field>
        </div>
        <Toolbar>
          <Button variant="primary" size="sm" onClick={applyFilters}>查询</Button>
          <Button size="sm" onClick={resetFilters}>重置</Button>
          <Button size="sm" icon="download" loading={exporting === 'json'}
            disabled={Boolean(exporting)} onClick={() => exportLogs('json')}>
            导出 JSON
          </Button>
          <Button size="sm" icon="download" loading={exporting === 'csv'}
            disabled={Boolean(exporting)} onClick={() => exportLogs('csv')}>
            导出 CSV
          </Button>
        </Toolbar>

        <SectionState resource={logs}>
          <Table
            columns={[
              { key: 'time', label: '时间', width: 170, render: row => formatTime(row.createdAt) },
              { key: 'category', label: '类别', width: 110,
                render: row => CATEGORY_LABELS[row.category] || row.category || '—' },
              { key: 'action', label: '动作', width: 150, render: row => actionLabel(row.action) },
              { key: 'result', label: '结果', width: 90,
                render: row => (row.result === 'success'
                  ? <Tag tone="success" dot>成功</Tag>
                  : row.result === 'failure' ? <Tag tone="danger" dot>失败</Tag>
                    : <Tag>{row.result || '—'}</Tag>) },
              { key: 'message', label: '消息', ellipsis: true },
              { key: 'actor', label: '操作者', ellipsis: true },
              { key: 'ip', label: '客户端 IP', width: 140,
                render: row => <span className="mono">{row.clientIp || '—'}</span> }
            ]}
            rows={rows} rowKey={row => row.id} actionsWidth={84}
            actions={row => <Button size="sm" onClick={() => openDetail(row)}>详情</Button>}
            emptyTitle="无审计日志"
            emptyDescription="调整筛选条件后再查询。" />
          <Pagination page={page} pageSize={pageSize} total={total}
            onPage={setPage} onPageSize={size => { setPageSize(size); setPage(1); }} />
        </SectionState>
      </Card>

      <Drawer open={Boolean(detail)} onClose={() => setDetail(null)}
        title="审计日志详情" width={640}>
        {detail ? (
          <div>
            {detailLoading ? <p className="muted small">正在加载完整详情…</p> : null}
            <div className="form-grid">
              {[
                ['时间', formatTime(detail.createdAt)],
                ['类别', CATEGORY_LABELS[detail.category] || detail.category || '—'],
                ['动作', actionLabel(detail.action)],
                ['结果', detail.result === 'success' ? '成功'
                  : detail.result === 'failure' ? '失败' : detail.result || '—'],
                ['级别', detail.level || '—'],
                ['操作者', detail.actor || '—'],
                ['客户端 IP', detail.clientIp || '—'],
                ['资源类型', detail.resourceType || '—'],
                ['资源 ID', detail.resourceId || '—'],
                ['资源可用', detail.resourceAvailable === undefined
                  ? '—' : detail.resourceAvailable ? '是' : '否'],
                ['会话提示', detail.sessionHint || '—'],
                ['User-Agent', detail.userAgent || '—']
              ].map(([label, value]) => (
                <Field key={label} label={label}>
                  <div style={{ overflowWrap: 'anywhere' }}>{value}</div>
                </Field>
              ))}
            </div>
            <Field label="消息"><div style={{ overflowWrap: 'anywhere' }}>{detail.message || '—'}</div></Field>
            <JsonView value={detail} maxHeight={320} />
          </div>
        ) : null}
      </Drawer>
    </div>
  );
}
