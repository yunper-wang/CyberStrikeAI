import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { api, downloadFile, errorMessage } from '../../lib/http.js';
import { useAuth } from '../../lib/auth.jsx';
import { useQuery } from '../../lib/router.js';
import { formatBytes, formatDuration, formatNumber, formatPercent, formatTime } from '../../lib/format.js';
import {
  Alert, Button, Card, Checkbox, Confirm, Drawer, Empty, ErrorState, Field,
  Input, JsonView, PageHeader, Pagination, SearchInput, Select, SkeletonRows, Stat,
  Switch, Table, Tabs, Tag, Textarea, Toolbar, useToast
} from '../../components/ui.jsx';
import '../pages-b.css';

/**
 * MCP 合并页：状态监控（调用统计 / 趋势 / 执行记录）+ MCP 管理
 * （外部 MCP 服务 + 工具清单启停）+ 证据与诊断（monitor:read）。
 * 深链接 ?tab=monitor|management|evidence，monitor 内 ?id= 执行详情，
 * evidence 内 ?conversation=&vulnerability=&assessment=&execution=。
 * 成功率口径全页一致：成功 /（总调用 − 安全拦截），拦截既非成功也非失败。
 */

function useLoader(loader, deps, { skip = false } = {}) {
  const [state, setState] = useState({ data: null, loading: !skip, error: null });
  const seq = useRef(0);
  const load = useCallback(async () => {
    if (skip) { setState({ data: null, loading: false, error: null }); return; }
    const id = ++seq.current;
    setState(s => ({ ...s, loading: true }));
    try {
      const data = await loader();
      if (id === seq.current) setState({ data, loading: false, error: null });
    } catch (error) {
      if (id === seq.current) setState(s => ({ ...s, loading: false, error }));
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, deps);
  useEffect(() => { load(); }, [load]);
  return { ...state, reload: load };
}

const toolDisplayName = name => String(name || '').replace(/::/g, '__');

/** 成功率：分母排除安全拦截（全页统一口径）。 */
function successRateOf({ totalCalls, successCalls, blockedCalls }) {
  const denominator = (Number(totalCalls) || 0) - (Number(blockedCalls) || 0);
  if (denominator <= 0) return null;
  return (Number(successCalls) || 0) / denominator;
}

export default function McpPage() {
  const { hasPermission } = useAuth();
  const [query, patch] = useQuery();
  const [toolsDirty, setToolsDirty] = useState(false);
  const [pendingTab, setPendingTab] = useState(null);
  const tabs = [
    { key: 'monitor', label: '状态监控' },
    { key: 'management', label: 'MCP 管理' },
    ...(hasPermission('monitor:read') ? [{ key: 'evidence', label: '证据与诊断' }] : [])
  ];
  const tab = tabs.some(t => t.key === query.tab) ? query.tab : 'monitor';
  const requestTab = key => {
    if (key !== tab && toolsDirty) { setPendingTab(key); return; }
    patch({ tab: key });
  };
  return (
    <div className="pgb pgb-mcp">
      <PageHeader title="MCP" description="监控工具调用，管理外部 MCP 服务与工具开关，查看证据记录。" />
      <Tabs tabs={tabs} value={tab} onChange={requestTab} />
      {tab === 'monitor' ? <Monitor query={query} patch={patch} />
        : tab === 'management' ? <Management onToolsDirtyChange={setToolsDirty} />
          : <Evidence query={query} />}
      <Confirm open={Boolean(pendingTab)} danger title="放弃未保存的工具开关修改？"
        message="工具清单有未保存的启停修改，切换页签将丢失这些修改。确定切换吗？"
        confirmLabel="放弃修改并切换"
        onCancel={() => setPendingTab(null)}
        onConfirm={() => {
          setToolsDirty(false);
          patch({ tab: pendingTab });
          setPendingTab(null);
        }} />
    </div>
  );
}

/* ================= 状态监控 ================= */

const EXEC_STATUS = {
  pending: ['等待中', 'warning'], queued: ['排队中', 'warning'],
  running: ['执行中', 'info'], completed: ['已完成', 'success'],
  failed: ['失败', 'danger'], blocked: ['已拦截', 'warning'],
  hard_timeout: ['执行超时', 'danger'], cancelled: ['已终止', 'neutral'],
  orphaned: ['孤儿任务', 'neutral']
};
const execTag = status => {
  const [label, tone] = EXEC_STATUS[String(status || '').toLowerCase()] || [status || '—', 'neutral'];
  return <Tag tone={tone} dot>{label}</Tag>;
};
const durationMsOf = exec => {
  const raw = Number(exec?.duration);
  // 后端 duration 即 duration_ms（毫秒），此前误按纳秒除 1e6 导致恒显 0 毫秒。
  if (Number.isFinite(raw) && raw > 0) return raw;
  const start = exec?.startTime ? new Date(exec.startTime).getTime() : NaN;
  const end = exec?.endTime ? new Date(exec.endTime).getTime() : NaN;
  return Number.isFinite(start) && Number.isFinite(end) && end >= start ? end - start : null;
};

function Monitor({ query, patch }) {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const canWrite = hasPermission('monitor:write') || hasPermission('mcp:write');
  const canDelete = hasPermission('monitor:delete');
  const [page, setPage] = useState(1);
  const [pageSize, setPageSize] = useState(20);
  const [status, setStatus] = useState('all');
  const [toolInput, setToolInput] = useState('');
  const [appliedTool, setAppliedTool] = useState('');
  const [range, setRange] = useState('24h');
  const [selected, setSelected] = useState(new Set());
  const [confirm, setConfirm] = useState(null);
  const [cancelTarget, setCancelTarget] = useState(null);
  const [cancelNote, setCancelNote] = useState('');
  const [busy, setBusy] = useState('');

  const list = useLoader(() => api.get('/monitor', {
    page, page_size: pageSize,
    status: status === 'all' ? undefined : status,
    tool: appliedTool || undefined
  }), [page, pageSize, status, appliedTool]);
  const stats = useLoader(() => api.get('/monitor/stats', { top: 12 }), []);
  const timeline = useLoader(() => api.get('/monitor/calls-timeline', { range }), [range]);

  const reloadAll = useCallback(() => {
    list.reload(); stats.reload(); timeline.reload();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [list.reload, stats.reload, timeline.reload]);

  const summary = stats.data?.summary || list.data?.summary || null;
  const topTools = stats.data?.topTools || list.data?.topTools || [];
  const executions = Array.isArray(list.data?.executions) ? list.data.executions : [];
  const total = Number(list.data?.total || 0);
  const retentionDays = Number(list.data?.retentionDays || 0);
  const rate = summary ? successRateOf(summary) : null;
  const durations = executions.map(durationMsOf).filter(v => v !== null);
  const avgMs = durations.length ? durations.reduce((a, b) => a + b, 0) / durations.length : null;

  const askBatchDelete = async () => {
    const ids = [...selected];
    let hint = '';
    try {
      const result = await api.post('/monitor/executions/names', { ids });
      const names = [...new Set(Object.values(result || {})
        .map(item => toolDisplayName(item?.toolName)).filter(Boolean))];
      if (names.length) hint = `涉及工具：${names.slice(0, 3).join('、')}${names.length > 3 ? ' 等' : ''}。`;
    } catch { /* 名称仅作提示，失败不阻断删除 */ }
    setConfirm({
      title: `批量删除 ${ids.length} 条执行记录`,
      message: `${hint}此操作不可恢复。`,
      run: async () => {
        await api.del('/monitor/executions', { body: { ids } });
        setSelected(new Set());
        toast.success(`已删除 ${ids.length} 条执行记录`);
        reloadAll();
      }
    });
  };

  const submitCancel = async () => {
    setBusy('cancel');
    try {
      await api.post(`/monitor/execution/${encodeURIComponent(cancelTarget.id)}/cancel`,
        { note: cancelNote.trim() });
      toast.success('已发送终止请求');
      setCancelTarget(null);
      reloadAll();
    } catch (err) { toast.error(errorMessage(err, '终止失败')); }
    finally { setBusy(''); }
  };

  return (
    <div>
      {retentionDays > 0 ? (
        <p className="muted small" style={{ marginBottom: 12 }}>
          执行记录保留 {retentionDays} 天，失败与安全拦截调用单独标记。
        </p>
      ) : null}
      <div className="grid grid-stats">
        <Stat label="调用次数" icon="bolt"
          value={summary ? formatNumber(summary.totalCalls ?? 0) : '—'}
          sub="全部工具累计，含安全拦截" />
        <Stat label="成功率" icon="target"
          value={rate === null ? '—' : formatPercent(rate, { ratio: true })}
          sub={summary
            ? `成功 ${formatNumber(summary.successCalls ?? 0)} / 失败 ${formatNumber(summary.failedCalls ?? 0)}（分母不含拦截）`
            : ''}
          tone={rate === null ? undefined : rate >= 0.95 ? 'success' : rate >= 0.8 ? 'warning' : 'danger'} />
        <Stat label="平均耗时（本页）" icon="clock"
          value={avgMs === null ? '—' : formatDuration(avgMs)}
          sub={durations.length ? `按当前页 ${durations.length} 条计时记录` : '当前页无计时记录'} />
        <Stat label="失败数" icon="alert"
          value={summary ? formatNumber(summary.failedCalls ?? 0) : '—'}
          sub={summary
            ? `安全拦截 ${formatNumber(summary.blockedCalls ?? 0)} · 最近调用 ${summary.lastCallTime ? formatTime(summary.lastCallTime) : '—'}`
            : ''}
          tone={summary && summary.failedCalls > 0 ? 'danger' : undefined} />
      </div>
      {stats.error ? <Alert tone="warning">调用统计加载失败，执行记录列表不受影响。</Alert> : null}

      <div className="grid grid-2" style={{ alignItems: 'start' }}>
        <Card title="调用趋势" extra={(
          <Select value={range} aria-label="趋势时间范围" onChange={e => setRange(e.target.value)}
            options={[
              { value: '24h', label: '24 小时' }, { value: '7d', label: '7 天' },
              { value: '30d', label: '30 天' }
            ]} />
        )}>
          <Timeline data={timeline.data} loading={timeline.loading} error={timeline.error}
            range={range} onRetry={timeline.reload} />
        </Card>
        <Card title="工具调用排行">
          {stats.error && !stats.loading ? <ErrorState error={stats.error} onRetry={stats.reload} /> : (
            <Table
              columns={[
                { key: 'toolName', label: '工具', ellipsis: true, render: row => (
                  <Button variant="text" size="sm" title="按此工具筛选执行记录"
                    onClick={() => { setToolInput(toolDisplayName(row.toolName)); setAppliedTool(toolDisplayName(row.toolName)); setPage(1); }}>
                    {toolDisplayName(row.toolName) || '未知工具'}
                  </Button>
                ) },
                { key: 'totalCalls', label: '调用', width: 80, render: row => formatNumber(row.totalCalls || 0) },
                { key: 'successCalls', label: '成功', width: 80, render: row => (
                  <span style={row.successCalls ? { color: 'var(--success)' } : undefined}>
                    {formatNumber(row.successCalls || 0)}
                  </span>) },
                { key: 'failedCalls', label: '失败', width: 80, render: row => (
                  <span style={row.failedCalls ? { color: 'var(--danger)', fontWeight: 600 } : undefined}>
                    {formatNumber(row.failedCalls || 0)}
                  </span>) },
                { key: 'blockedCalls', label: '拦截', width: 80, render: row => (
                  <span style={row.blockedCalls ? { color: 'var(--warning)', fontWeight: 600 } : undefined}>
                    {formatNumber(row.blockedCalls || 0)}
                  </span>) },
                { key: 'rate', label: '成功率', width: 90, render: row => {
                  const r = successRateOf(row);
                  if (r === null) return '—';
                  return (
                    <Tag tone={r >= 0.95 ? 'success' : r >= 0.8 ? 'warning' : 'danger'}>
                      {formatPercent(r, { ratio: true })}
                    </Tag>
                  );
                } }
              ]}
              rows={topTools} rowKey={row => row.toolName} loading={stats.loading}
              emptyTitle="暂无调用数据" emptyDescription="调用 MCP 工具后，这里会出现排行。"
            />
          )}
        </Card>
      </div>

      <Card title={`执行记录（${total}）`} className="pgb-sec" extra={(
        <Toolbar>
          {canDelete && selected.size > 0 ? (
            <Button variant="danger" icon="trash" onClick={askBatchDelete}>
              批量删除（{selected.size}）
            </Button>
          ) : null}
          <Button icon="refresh" loading={list.loading} onClick={reloadAll}>刷新</Button>
        </Toolbar>
      )}>
        <div>
          <Toolbar>
            <SearchInput value={toolInput} placeholder="输入工具名称…" ariaLabel="按工具名称筛选"
              onChange={setToolInput}
              onSubmit={v => { setAppliedTool(v.trim()); setPage(1); setSelected(new Set()); }} />
            <Button icon="search"
              onClick={() => { setAppliedTool(toolInput.trim()); setPage(1); setSelected(new Set()); }}>筛选</Button>
            <Select value={status} aria-label="按执行状态筛选"
              onChange={e => { setStatus(e.target.value); setPage(1); setSelected(new Set()); }}
              options={[
                { value: 'all', label: '全部状态' },
                ...Object.entries(EXEC_STATUS).map(([value, [label]]) => ({ value, label }))
              ]} />
          </Toolbar>
        </div>
        {list.error && !list.loading ? <ErrorState error={list.error} onRetry={list.reload} /> : (
          <Table
            columns={[
              { key: 'toolName', label: '工具', ellipsis: true,
                render: row => toolDisplayName(row.toolName) || '未知工具' },
              { key: 'status', label: '状态', width: 120, render: row => execTag(row.status) },
              { key: 'startTime', label: '开始时间', width: 170, render: row => formatTime(row.startTime) },
              { key: 'duration', label: '耗时', width: 110,
                render: row => { const ms = durationMsOf(row); return ms === null ? '—' : formatDuration(ms); } }
            ]}
            rows={executions} rowKey={row => row.id} loading={list.loading}
            emptyTitle="暂无执行记录" emptyDescription="工具被调用后，执行记录会出现在这里。"
            selection={canDelete ? {
              selected,
              onToggle: (row, checked) => setSelected(prev => {
                const next = new Set(prev);
                if (checked) next.add(row.id); else next.delete(row.id);
                return next;
              }),
              onToggleAll: checked => setSelected(checked ? new Set(executions.map(r => r.id)) : new Set())
            } : undefined}
            actions={row => (
              <>
                <Button variant="text" size="sm" onClick={() => patch({ id: row.id })}>详情</Button>
                {String(row.status).toLowerCase() === 'running' ? (
                  <Button variant="text" size="sm" disabled={!canWrite}
                    onClick={() => { setCancelTarget(row); setCancelNote(''); }}>终止</Button>
                ) : null}
                {canDelete ? (
                  <Button variant="text" size="sm" className="danger" onClick={() => setConfirm({
                    title: '删除执行记录',
                    message: `确定删除「${toolDisplayName(row.toolName) || '未知工具'}」的这条执行记录吗？此操作不可恢复。`,
                    run: async () => {
                      await api.del(`/monitor/execution/${encodeURIComponent(row.id)}`);
                      toast.success('执行记录已删除');
                      reloadAll();
                    }
                  })}>删除</Button>
                ) : null}
              </>
            )}
            pagination={{ page, pageSize, total, onPage: setPage,
              onPageSize: size => { setPageSize(size); setPage(1); } }}
          />
        )}
      </Card>

      <ExecutionDetail executionId={query.id || ''} canWrite={canWrite}
        onClose={() => patch({ id: null })}
        onCancel={exec => { setCancelTarget(exec); setCancelNote(''); }} />

      <Drawer open={Boolean(cancelTarget)} title="终止执行" onClose={() => setCancelTarget(null)}
        footer={(
          <>
            <Button onClick={() => setCancelTarget(null)} disabled={busy === 'cancel'}>取消</Button>
            <Button variant="danger" loading={busy === 'cancel'} onClick={submitCancel}>确认终止</Button>
          </>
        )}>
        <p>确定终止「{toolDisplayName(cancelTarget?.toolName) || '未知工具'}」的本次执行吗？</p>
        <Field label="终止说明（可选）">
          <Textarea rows={3} value={cancelNote} placeholder="例如：命令执行时间过长，先终止。"
            onChange={e => setCancelNote(e.target.value)} />
        </Field>
      </Drawer>

      <Confirm open={Boolean(confirm)} danger title={confirm?.title} message={confirm?.message}
        confirmLabel="删除" loading={busy === 'confirm'}
        onCancel={() => setConfirm(null)}
        onConfirm={async () => {
          setBusy('confirm');
          try { await confirm.run(); setConfirm(null); }
          catch (err) { toast.error(errorMessage(err, '删除失败')); }
          finally { setBusy(''); }
        }} />
    </div>
  );
}

function Timeline({ data, loading, error, range, onRetry }) {
  if (error && !loading) return <ErrorState error={error} onRetry={onRetry} />;
  if (loading && !data) return <SkeletonRows rows={5} />;
  const points = Array.isArray(data?.points) ? data.points : [];
  const summary = data?.summary || {};
  const max = points.reduce((acc, p) => Math.max(acc, Number(p.total) || 0), 0);
  const totalCalls = Number(summary.totalCalls) || 0;
  if (!points.length || totalCalls === 0 || max === 0) {
    return <Empty title="该时段暂无调用" description="调用 MCP 工具后此处会出现趋势。" icon="graph" />;
  }
  const tickStep = Math.max(1, Math.ceil(points.length / 8));
  const bucketLabel = t => {
    const d = new Date(t);
    if (Number.isNaN(d.getTime())) return String(t || '');
    return range === '24h'
      ? `${String(d.getHours()).padStart(2, '0')}:00`
      : `${d.getMonth() + 1}/${d.getDate()}`;
  };
  return (
    <div className="pgb-chart">
      <Toolbar>
        <span className="small">总调用 <strong>{formatNumber(totalCalls)}</strong></span>
        <span className="small">单时段峰值 <strong>{formatNumber(summary.peak || max)}</strong></span>
        <Toolbar.Spacer />
        <span className="small muted">失败与拦截单独着色</span>
      </Toolbar>
      <div role="img" aria-label="调用趋势图"
        style={{ display: 'flex', alignItems: 'flex-end', gap: 2, height: 140, marginTop: 12 }}>
        {points.map((point, i) => {
          const total = Number(point.total) || 0;
          const failed = Number(point.failed) || 0;
          const blocked = Number(point.blocked) || 0;
          const height = total > 0 ? Math.max(3, (total / max) * 100) : 0;
          const failedShare = total > 0 ? (failed / total) * 100 : 0;
          const blockedShare = total > 0 ? (blocked / total) * 100 : 0;
          return (
            <div key={point.t || i} title={`${bucketLabel(point.t)} · 总调用 ${total} · 失败 ${failed} · 拦截 ${blocked}`}
              style={{ flex: 1, display: 'flex', flexDirection: 'column', justifyContent: 'flex-end', height: '100%', minWidth: 2 }}>
              <div className="pgb-bar" style={{
                height: `${height}%`,
                display: 'flex', flexDirection: 'column', justifyContent: 'flex-end'
              }}>
                {blockedShare > 0 ? <div style={{ height: `${blockedShare}%`, background: 'var(--warning)' }} /> : null}
                {failedShare > 0 ? <div style={{ height: `${failedShare}%`, background: 'var(--danger)' }} /> : null}
              </div>
            </div>
          );
        })}
      </div>
      <div style={{ display: 'flex', gap: 2, marginTop: 6 }}>
        {points.map((point, i) => (
          <span key={point.t || i} className="faint" style={{ flex: 1, fontSize: 11, textAlign: 'center', minWidth: 2 }}>
            {i % tickStep === 0 ? bucketLabel(point.t) : ''}
          </span>
        ))}
      </div>
    </div>
  );
}

function ExecutionDetail({ executionId, canWrite, onClose, onCancel }) {
  const detail = useLoader(
    () => api.get(`/monitor/execution/${encodeURIComponent(executionId)}`),
    [executionId], { skip: !executionId }
  );
  const exec = executionId ? detail.data : null;
  const running = exec ? String(exec.status).toLowerCase() === 'running' : false;
  return (
    <Drawer open={Boolean(executionId)} wide title="执行详情" onClose={onClose}
      footer={exec ? (
        <>
          {running ? (
            <Button variant="danger" disabled={!canWrite} onClick={() => onCancel(exec)}>终止执行</Button>
          ) : null}
          <Button onClick={onClose}>关闭</Button>
        </>
      ) : null}>
      {!exec && detail.loading ? <SkeletonRows rows={8} /> : detail.error ? (
        <ErrorState error={detail.error} onRetry={detail.reload} />
      ) : exec ? (
        <div>
          <dl className="kv">
            <dt>工具</dt><dd><strong>{toolDisplayName(exec.toolName) || '—'}</strong></dd>
            <dt>状态</dt><dd>{execTag(exec.status)}</dd>
            <dt>记录 ID</dt><dd className="mono">{exec.id}</dd>
            <dt>开始时间</dt><dd>{formatTime(exec.startTime)}</dd>
            <dt>结束时间</dt><dd>{exec.endTime ? formatTime(exec.endTime) : '—'}</dd>
            <dt>耗时</dt><dd>{(() => { const ms = durationMsOf(exec); return ms === null ? '—' : formatDuration(ms); })()}</dd>
            <dt>关联会话</dt><dd className="mono">{exec.conversationId || '—'}</dd>
            <dt>结果</dt><dd>{exec.result
              ? (exec.result.isError ? '执行错误' : exec.result.blocked ? '已被安全拦截' : '执行成功')
              : '尚无结果'}</dd>
          </dl>
          {exec.error ? <Alert tone="error">{String(exec.error)}</Alert> : null}
          <h4 style={{ margin: '18px 0 8px' }}>入参</h4>
          <JsonView value={exec.arguments ?? {}} />
          <h4 style={{ margin: '18px 0 8px' }}>出参</h4>
          {exec.result ? <JsonView value={exec.result} />
            : <p className="muted">{running ? '尚无返回，工具可能仍在执行。' : '暂无响应数据。'}</p>}
          {exec.partialOutput ? (
            <>
              <h4 style={{ margin: '18px 0 8px' }}>
                部分输出{exec.partialOutputBytes ? `（${formatBytes(exec.partialOutputBytes)}）` : ''}
              </h4>
              <pre className="json-view">{exec.partialOutput}</pre>
            </>
          ) : null}
        </div>
      ) : null}
    </Drawer>
  );
}

/* ================= MCP 管理 ================= */

const CONNECTION_META = {
  connected: ['已连接', 'success'], connecting: ['连接中', 'info'],
  disconnected: ['未连接', 'warning'], disabled: ['已停用', 'neutral'],
  error: ['连接失败', 'danger']
};
const transportOf = config => String(
  config?.type || config?.transport || (config?.command ? 'stdio' : 'http')).toLowerCase();

function Management({ onToolsDirtyChange }) {
  const { hasPermission } = useAuth();
  const canWriteExternal = hasPermission('mcp:write');
  const canWriteTools = hasPermission('config:write');
  const [refreshKey, setRefreshKey] = useState(0);
  const stats = useLoader(() => api.get('/external-mcp/stats'), [refreshKey]);
  const data = stats.data || {};
  const bump = () => setRefreshKey(k => k + 1);

  return (
    <div>
      <div className="grid grid-stats">
        <Stat label="外部 MCP 总数" icon="server" value={stats.error ? '—' : formatNumber(data.total ?? 0)} />
        <Stat label="已启用" icon="check" value={stats.error ? '—' : formatNumber(data.enabled ?? 0)} tone="success" />
        <Stat label="已连接" icon="bolt" value={stats.error ? '—' : formatNumber(data.connected ?? 0)}
          tone={data.connected > 0 ? 'success' : undefined} />
        <Stat label="已停用" icon="pause" value={stats.error ? '—' : formatNumber(data.disabled ?? 0)} />
      </div>
      {stats.error ? <Alert tone="warning">外部 MCP 统计加载失败，下方列表不受影响。</Alert> : null}
      <ExternalMcp canWrite={canWriteExternal} refreshKey={refreshKey} onChanged={bump} />
      <div className="pgb-sec">
        <ToolsPanel canWrite={canWriteTools} refreshKey={refreshKey}
          onDirtyChange={onToolsDirtyChange} />
      </div>
    </div>
  );
}

function validateConfigMap(raw, editingName) {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return '配置必须是 JSON 对象。';
  const names = Object.keys(raw);
  if (!names.length) return '至少需要一个 MCP 配置。';
  if (editingName && !raw[editingName]) return `编辑模式下 JSON 必须包含配置名称「${editingName}」。`;
  for (const name of names) {
    if (!name.trim()) return '配置名称不能为空。';
    const config = raw[name];
    if (!config || typeof config !== 'object' || Array.isArray(config)) {
      return `「${name}」的配置必须是对象。`;
    }
    const transport = config.type || config.transport
      || (config.command ? 'stdio' : config.url ? 'http' : '');
    if (!transport) return `「${name}」需要指定 command（stdio）或 url + type（http/sse）。`;
    if (transport === 'stdio' && !config.command) return `「${name}」的 stdio 模式需要 command。`;
    if ((transport === 'http' || transport === 'sse') && !config.url) {
      return `「${name}」的 ${transport} 模式需要 url。`;
    }
  }
  return '';
}

function ExternalMcp({ canWrite, refreshKey, onChanged }) {
  const toast = useToast();
  const list = useLoader(() => api.get('/external-mcp'), [refreshKey]);
  const [busy, setBusy] = useState('');
  const [editor, setEditor] = useState(null); // {name|null, json, error}
  const [saving, setSaving] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(null);
  const [confirmStop, setConfirmStop] = useState(null);

  const servers = useMemo(() => {
    const raw = list.data?.servers || {};
    const entries = Array.isArray(raw)
      ? raw.map(s => [s.name || s.id, s])
      : Object.entries(raw);
    return entries.filter(([name]) => name).sort(([a], [b]) => String(a).localeCompare(String(b)));
  }, [list.data]);

  // 连接状态轮询（页面可见时每 8 秒）
  useEffect(() => {
    const timer = setInterval(() => { if (!document.hidden) list.reload(); }, 8000);
    return () => clearInterval(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [list.reload]);

  const openEdit = async name => {
    setEditor({ name, json: '', error: '', loading: true });
    try {
      const payload = await api.get(`/external-mcp/${encodeURIComponent(name)}`);
      const config = { ...(payload?.config || {}) };
      delete config.tool_count;
      delete config.external_mcp_enable;
      setEditor({ name, json: JSON.stringify({ [name]: config }, null, 2), error: '' });
    } catch (err) {
      setEditor(null);
      toast.error(errorMessage(err, '获取外部 MCP 配置失败'));
    }
  };

  const toggle = async (name, status) => {
    const action = status === 'connected' ? 'stop' : 'start';
    setBusy(name);
    try {
      await api.post(`/external-mcp/${encodeURIComponent(name)}/${action}`, {});
      toast.success(action === 'start' ? '已提交启动请求，正在后台连接' : '外部 MCP 已停止');
      list.reload();
      onChanged?.();
    } catch (err) { toast.error(errorMessage(err, '操作失败')); }
    finally { setBusy(''); }
  };

  const submit = async () => {
    const text = editor.json.trim();
    if (!text) { setEditor(e => ({ ...e, error: 'JSON 不能为空。' })); return; }
    let parsed;
    try { parsed = JSON.parse(text); }
    catch (err) { setEditor(e => ({ ...e, error: `JSON 格式错误：${err.message}` })); return; }
    const validation = validateConfigMap(parsed, editor.name);
    if (validation) { setEditor(e => ({ ...e, error: validation })); return; }
    setSaving(true);
    try {
      const targets = editor.name ? [editor.name] : Object.keys(parsed);
      for (const name of targets) {
        const config = { ...parsed[name] };
        delete config.external_mcp_enable;
        // eslint-disable-next-line no-await-in-loop
        await api.put(`/external-mcp/${encodeURIComponent(name)}`, { config });
      }
      toast.success('外部 MCP 配置已保存');
      setEditor(null);
      list.reload();
      onChanged?.();
    } catch (err) {
      setEditor(e => ({ ...e, error: `保存失败：${errorMessage(err)}` }));
    } finally { setSaving(false); }
  };

  return (
    <Card title="外部 MCP 服务" extra={(
      <Toolbar>
        <Button icon="refresh" loading={list.loading} onClick={list.reload}>刷新</Button>
        <Button variant="primary" icon="plus" disabled={!canWrite}
          onClick={() => setEditor({ name: null, json: '', error: '' })}>添加外部 MCP</Button>
      </Toolbar>
    )}>
      {!canWrite ? <p className="muted small" style={{ marginBottom: 10 }}>当前账号无 mcp:write 权限，只能查看。</p> : null}
      {list.error && !list.loading ? <ErrorState error={list.error} onRetry={list.reload} /> : (
        <Table
          columns={[
            { key: 'name', label: '服务', render: ([name, server]) => {
              const config = server?.config || server || {};
              const transport = transportOf(config);
              return (
                <span>
                  <strong>{name}</strong> <Tag>{transport}</Tag>
                  {server?.tool_count !== undefined || config.tool_count !== undefined
                    ? <> <Tag tone="info">{server?.tool_count ?? config.tool_count} 个工具</Tag></> : null}
                  <span className="muted small ellipsis" style={{ display: 'block', maxWidth: 520 }}
                    title={config.description || (transport === 'stdio' ? config.command : config.url) || undefined}>
                    {config.description || (transport === 'stdio' ? config.command : config.url) || '—'}
                    {Number(config.timeout) > 0 ? ` · 超时 ${config.timeout} 秒` : ''}
                  </span>
                  {server?.error ? (
                    <span className="small mono" style={{ display: 'block', color: 'var(--danger)' }}>{server.error}</span>
                  ) : null}
                </span>
              );
            } },
            { key: 'status', label: '连接状态', width: 130, render: ([, server]) => {
              const status = String(server?.status || 'disconnected').toLowerCase();
              const [label, tone] = CONNECTION_META[status] || [status, 'neutral'];
              return <Tag tone={tone} dot>{label}</Tag>;
            } }
          ]}
          rows={servers} rowKey={([name]) => name} loading={list.loading}
          emptyTitle="暂无外部 MCP 服务"
          emptyDescription="添加外部 MCP 后，其工具会出现在对话与工具清单中。"
          actions={([name, server]) => {
            const status = String(server?.status || 'disconnected').toLowerCase();
            const connected = status === 'connected';
            return (
              <>
                <Button variant="text" size="sm"
                  disabled={!canWrite || busy === name || status === 'connecting'}
                  loading={busy === name}
                  onClick={() => (connected ? setConfirmStop(name) : toggle(name, status))}>
                  {status === 'connecting' ? '连接中…' : connected ? '停止' : '启动'}
                </Button>
                <Button variant="text" size="sm" disabled={!canWrite} onClick={() => openEdit(name)}>编辑</Button>
                <Button variant="text" size="sm" className="danger" disabled={!canWrite}
                  onClick={() => setConfirmDelete(name)}>删除</Button>
              </>
            );
          }}
        />
      )}

      <Drawer open={Boolean(editor)} wide
        title={editor?.name ? `编辑外部 MCP · ${editor.name}` : '添加外部 MCP'}
        onClose={() => setEditor(null)}
        footer={(
          <>
            <Button onClick={() => setEditor(null)} disabled={saving}>取消</Button>
            <Button variant="primary" loading={saving} disabled={editor?.loading} onClick={submit}>保存</Button>
          </>
        )}>
        {editor ? (
          <>
            <p className="muted small">
              {editor.name
                ? '修改后保存将写入 config.yaml 并重新连接该服务。'
                : '支持一次粘贴多个 MCP：{"名称": {...}}，保存后逐个写入 config.yaml。'}
            </p>
            {editor.loading ? <SkeletonRows rows={6} /> : (
              <Field label="配置 JSON" required error={editor.error || undefined}
                hint="stdio 需 command；http/sse 需 type 与 url。环境变量可用 ${VAR} 占位。">
                <Textarea code rows={16} value={editor.json} invalid={Boolean(editor.error)}
                  placeholder={'{"my-http-server": {"type": "http", "url": "https://mcp.example.com/mcp"}}'}
                  onChange={e => setEditor(s => ({ ...s, json: e.target.value, error: '' }))} />
              </Field>
            )}
            <Button size="sm" onClick={() => setEditor(s => ({
              ...s,
              json: JSON.stringify({
                'my-stdio-server': { command: 'python3', args: ['${HOME}/mcp-servers/main.py'], timeout: 300 },
                'my-http-server': { type: 'http', url: 'https://mcp.example.com/mcp', headers: { Authorization: 'Bearer ${MCP_TOKEN}' } }
              }, null, 2)
            }))}>填入示例</Button>
          </>
        ) : null}
      </Drawer>

      <Confirm open={Boolean(confirmStop)} danger title="停止外部 MCP"
        message={`确定停止外部 MCP「${confirmStop || ''}」吗？停止后其工具将不可用，正在进行的调用可能中断。`}
        confirmLabel="停止" loading={Boolean(confirmStop && busy === confirmStop)}
        onCancel={() => setConfirmStop(null)}
        onConfirm={async () => {
          const name = confirmStop;
          await toggle(name, 'connected');
          setConfirmStop(null);
        }} />
      <Confirm open={Boolean(confirmDelete)} danger title="删除外部 MCP"
        message={`确定删除外部 MCP「${confirmDelete || ''}」吗？删除后该 MCP 的工具将从对话中移除。`}
        confirmLabel="删除" loading={busy === 'delete'}
        onCancel={() => setConfirmDelete(null)}
        onConfirm={async () => {
          setBusy('delete');
          try {
            await api.del(`/external-mcp/${encodeURIComponent(confirmDelete)}`);
            toast.success('已删除');
            setConfirmDelete(null);
            list.reload();
            onChanged?.();
          } catch (err) { toast.error(errorMessage(err, '删除失败')); }
          finally { setBusy(''); }
        }} />
    </Card>
  );
}

/** 工具清单 + 启停草稿，保存走 PUT /config {tools} + POST /config/apply。 */
export function ToolsPanel({ canWrite, refreshKey = 0, title = '工具清单', onDirtyChange }) {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const canRead = hasPermission('config:read') || hasPermission('mcp:read');
  const [page, setPage] = useState(1);
  const [pageSize, setPageSize] = useState(20);
  const [keyword, setKeyword] = useState('');
  const [applied, setApplied] = useState('');
  const [filter, setFilter] = useState('all');
  const [drafts, setDrafts] = useState({}); // key -> {name,enabled,is_external,external_mcp}
  const [saving, setSaving] = useState(false);
  const [schemaTool, setSchemaTool] = useState(null);
  const [confirmAllOff, setConfirmAllOff] = useState(false);

  const list = useLoader(
    () => (canRead
      ? api.get('/config/tools', {
        page, page_size: pageSize, search: applied || undefined,
        tool_filter: filter === 'all' ? undefined : filter, include_external: 'true'
      })
      : Promise.resolve(null)),
    [canRead, page, pageSize, applied, filter, refreshKey]
  );
  const rows = (Array.isArray(list.data?.tools) ? list.data.tools : []).map(tool => {
    const key = tool.external_mcp ? `${tool.external_mcp}::${tool.name}` : tool.name;
    const draft = drafts[key];
    return { ...tool, _key: key, enabled: draft ? draft.enabled : Boolean(tool.enabled), _dirty: Boolean(draft) };
  });
  const total = Number(list.data?.total || 0);
  const dirtyCount = Object.keys(drafts).length;
  useEffect(() => { onDirtyChange?.(dirtyCount > 0); }, [dirtyCount, onDirtyChange]);
  useEffect(() => () => onDirtyChange?.(false), [onDirtyChange]);

  const setEnabled = (tool, enabled) => setDrafts(prev => {
    const next = { ...prev };
    const serverEnabled = Boolean(tool.serverEnabled ?? tool.enabled);
    // tool.enabled 已被草稿覆盖，需与服务端原值比较：用 list 原始行判断
    const raw = (list.data?.tools || []).find(t => (
      (t.external_mcp ? `${t.external_mcp}::${t.name}` : t.name) === tool._key));
    const original = raw ? Boolean(raw.enabled) : serverEnabled;
    if (enabled === original) delete next[tool._key];
    else {
      next[tool._key] = {
        name: tool.name, enabled,
        is_external: Boolean(tool.is_external),
        external_mcp: tool.external_mcp || undefined
      };
    }
    return next;
  });
  const toggleMany = enabled => rows.forEach(tool => setEnabled(tool, enabled));

  const save = async () => {
    setSaving(true);
    try {
      await api.put('/config', { tools: Object.values(drafts) });
      await api.post('/config/apply', {});
      toast.success('工具配置已保存并应用');
      setDrafts({});
      list.reload();
    } catch (err) { toast.error(errorMessage(err, '保存工具配置失败')); }
    finally { setSaving(false); }
  };

  if (!canRead) {
    return (
      <Card title={title} pad>
        <Alert tone="warning">当前账号无 config:read / mcp:read 权限，无法查看工具清单。</Alert>
      </Card>
    );
  }

  return (
    <Card title={title} extra={(
      <Toolbar>
        <span className="muted small">
          共 {total} 个 · 已启用 {list.data?.total_enabled ?? '—'} 个
          {dirtyCount ? ` · ${dirtyCount} 项未保存` : ''}
        </span>
        {dirtyCount ? <Button size="sm" disabled={saving} onClick={() => setDrafts({})}>撤销修改</Button> : null}
        <Button size="sm" variant="primary" loading={saving}
          disabled={!canWrite || !dirtyCount} onClick={save}>保存工具开关</Button>
      </Toolbar>
    )}>
      <div>
        <Toolbar>
          <SearchInput value={keyword} placeholder="搜索工具…" ariaLabel="搜索工具"
            onChange={setKeyword}
            onSubmit={v => { setApplied(v.trim()); setPage(1); }} />
          <Button icon="search" onClick={() => { setApplied(keyword.trim()); setPage(1); }}>搜索</Button>
          <Select value={filter} aria-label="按启用状态筛选"
            onChange={e => { setFilter(e.target.value); setPage(1); }}
            options={[
              { value: 'all', label: '全部' }, { value: 'on', label: '已启用' },
              { value: 'off', label: '已停用' }
            ]} />
          <Toolbar.Spacer />
          <Button size="sm" disabled={!canWrite || !rows.length} onClick={() => toggleMany(true)}>本页全开</Button>
          <Button size="sm" disabled={!canWrite || !rows.length}
            onClick={() => setConfirmAllOff(true)}>本页全关</Button>
        </Toolbar>
        {!canWrite ? <p className="muted small">当前账号无 config:write 权限，工具开关为只读。</p> : null}
      </div>
      {list.error && !list.loading ? <ErrorState error={list.error} onRetry={list.reload} /> : (
        <Table
          columns={[
            { key: 'name', label: '工具', ellipsis: true, render: row => (
              <span>
                <strong className="mono">{toolDisplayName(row._key)}</strong>
                {row._dirty ? <> <Tag tone="warning">未保存</Tag></> : null}
                <span className="muted small ellipsis" title={row.description || undefined}
                  style={{ display: 'block', maxWidth: 560 }}>{row.description || ''}</span>
              </span>
            ) },
            { key: 'is_external', label: '来源', width: 150, render: row => (
              row.is_external
                ? <Tag tone="info">MCP · {row.external_mcp}</Tag>
                : <Tag>内置</Tag>
            ) },
            { key: 'enabled', label: '启用', width: 110, render: row => (
              <Switch checked={row.enabled} disabled={!canWrite || saving}
                ariaLabel={`${row.enabled ? '停用' : '启用'}工具 ${toolDisplayName(row._key)}`}
                onChange={v => setEnabled(row, v)} />
            ) }
          ]}
          rows={rows} rowKey={row => row._key} loading={list.loading}
          emptyTitle="没有匹配的工具" emptyDescription="换个关键词或状态筛选试试。"
          actions={row => (
            <Button variant="text" size="sm" onClick={() => setSchemaTool(row)}>参数定义</Button>
          )}
          pagination={{ page, pageSize, total, onPage: setPage,
            onPageSize: size => { setPageSize(size); setPage(1); } }}
        />
      )}
      <Confirm open={confirmAllOff} danger title="本页工具全部停用"
        message={`将本页 ${rows.length} 个工具全部标记为停用（保存后生效）。确定继续吗？`}
        confirmLabel="本页全关"
        onCancel={() => setConfirmAllOff(false)}
        onConfirm={() => { toggleMany(false); setConfirmAllOff(false); }} />
      <ToolSchemaDrawer tool={schemaTool} onClose={() => setSchemaTool(null)} />
    </Card>
  );
}

function ToolSchemaDrawer({ tool, onClose }) {
  const detail = useLoader(
    () => api.get(`/config/tools/${encodeURIComponent(tool.name)}/schema`,
      { external_mcp: tool.external_mcp || undefined }),
    [tool?.name, tool?.external_mcp], { skip: !tool }
  );
  const schema = detail.data?.input_schema || null;
  const props = schema && typeof schema === 'object' ? (schema.properties || {}) : {};
  const required = Array.isArray(schema?.required) ? schema.required : [];
  return (
    <Drawer open={Boolean(tool)} wide title={tool ? `参数定义 · ${tool.name}` : '参数定义'} onClose={onClose}>
      {detail.loading && !detail.data ? <SkeletonRows rows={6} /> : detail.error ? (
        <ErrorState error={detail.error} onRetry={detail.reload} />
      ) : schema ? (
        <div>
          {Object.keys(props).length ? (
            <Table
              columns={[
                { key: 'name', label: '参数', render: row => (
                  <span className="mono">{row.name}{required.includes(row.name) ? ' *' : ''}</span>
                ) },
                { key: 'type', label: '类型', width: 120, render: row => row.spec?.type || '—' },
                { key: 'description', label: '说明', render: row => row.spec?.description || '—' }
              ]}
              rows={Object.entries(props).map(([name, spec]) => ({ name, spec }))}
              rowKey={row => row.name} emptyTitle="无参数" />
          ) : <p className="muted">该工具无输入参数。</p>}
          <h4 style={{ margin: '18px 0 8px' }}>JSON Schema</h4>
          <JsonView value={schema} />
        </div>
      ) : <Empty title="暂无参数定义" description="后端未返回该工具的输入 Schema。" />}
    </Drawer>
  );
}

/* ================= 证据与诊断 ================= */

const CAPTURE_LABELS = {
  direct_http: '直连抓包', tool_stdout_bridge: '工具输出解析',
  external_import: '外部插件导入', web_fetch: '公开网页抓取',
  agent_provider_hook: 'Agent 原生回调', go_http_transport: 'Go HTTP 传输',
  pi_provider_hook: 'Agent 原生回调', pi_native_provider: 'Agent 原生回调'
};
const EVIDENCE_ROLES = [
  ['baseline', '基线'], ['proof', '证明'], ['verification', '复测'], ['supporting', '辅助']
];

function Evidence({ query }) {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const conversationId = query.conversation || '';
  const vulnerabilityId = query.vulnerability || '';
  const assessmentId = query.assessment || '';
  const executionId = query.execution || '';
  const [kind, setKind] = useState('http');
  const [offset, setOffset] = useState(0);
  const [selected, setSelected] = useState(null);
  const [draft, setDraft] = useState(null);
  const [busy, setBusy] = useState('');
  const [bindForm, setBindForm] = useState({ vulnerability_id: vulnerabilityId, role: 'proof', note: '' });
  const [touched, setTouched] = useState(false);
  const [confirmSend, setConfirmSend] = useState(false);

  useEffect(() => { setOffset(0); }, [conversationId, vulnerabilityId, assessmentId, executionId, kind]);
  useEffect(() => { setBindForm(f => ({ ...f, vulnerability_id: vulnerabilityId })); }, [vulnerabilityId]);

  const list = useLoader(() => (
    kind === 'review' && conversationId
      ? api.get('/evidence/review', { conversation_id: conversationId, limit: 150 })
      : api.get('/evidence', {
        kind,
        conversation_id: conversationId || undefined,
        vulnerability_id: vulnerabilityId || undefined,
        assessment_id: assessmentId || undefined,
        execution_id: executionId || undefined,
        offset, limit: 30
      })
  ), [kind, conversationId, vulnerabilityId, assessmentId, executionId, offset]);

  const openDetail = async id => {
    setBusy(`open:${id}`);
    try {
      const detail = await api.get(`/evidence/${encodeURIComponent(id)}`);
      setSelected(detail);
      setBindForm(f => ({
        ...f,
        role: detail?.record?.source === 'web_fetch' ? 'supporting' : 'proof',
        note: ''
      }));
    } catch (err) { toast.error(errorMessage(err, '加载证据详情失败')); }
    finally { setBusy(''); }
  };

  const startReplay = () => {
    const record = selected.record;
    const headers = Object.fromEntries(
      Object.entries(record.payload?.request_headers || {})
        .filter(([, v]) => !String(Array.isArray(v) ? v.join('') : v).includes('[REDACTED]'))
        .map(([k, v]) => [k, Array.isArray(v) ? v.join(', ') : String(v)])
    );
    setDraft({
      url: record.url || '', method: record.method || 'GET',
      headers: JSON.stringify(headers, null, 2), body: selected.request_text || '',
      timeout_seconds: 30, insecure: false,
      conversation_id: record.conversation_id, project_id: record.project_id,
      replay_of: record.id
    });
    setSelected(null);
  };

  const urlError = draft && !String(draft.url || '').trim() ? 'URL 为必填项。'
    : draft && !/^https?:\/\//i.test(String(draft.url).trim())
      ? 'URL 须以 http:// 或 https:// 开头。' : '';
  const headersError = (() => {
    if (!draft) return '';
    try {
      const v = JSON.parse(draft.headers || '{}');
      return !v || typeof v !== 'object' || Array.isArray(v)
        ? '请求头必须是 JSON 对象。' : '';
    } catch { return '请求头不是合法 JSON。'; }
  })();
  const timeoutError = draft
    && (!Number.isInteger(Number(draft.timeout_seconds))
      || Number(draft.timeout_seconds) < 1 || Number(draft.timeout_seconds) > 120
      || draft.timeout_seconds === '')
    ? '超时须为 1–120 的整数秒。' : '';

  const requestSend = () => {
    setTouched(true);
    if (urlError || headersError || timeoutError) {
      requestAnimationFrame(() =>
        document.querySelector('[aria-invalid="true"]')?.focus?.());
      return;
    }
    if (['DELETE', 'PUT', 'PATCH', 'POST'].includes(draft.method)) {
      setConfirmSend(true);
      return;
    }
    sendRequest();
  };

  const sendRequest = async () => {
    setBusy('send');
    try {
      const raw = JSON.parse(draft.headers || '{}');
      const headers = {};
      for (const [k, v] of Object.entries(raw)) headers[k] = Array.isArray(v) ? v : [String(v)];
      const payload = {
        url: draft.url, method: draft.method, headers, body: draft.body || '',
        ...(draft.timeout_seconds ? { timeout_seconds: Number(draft.timeout_seconds) } : {}),
        ...(draft.insecure ? { insecure: true } : {}),
        ...(draft.conversation_id ? { conversation_id: draft.conversation_id } : {}),
        ...(draft.project_id ? { project_id: draft.project_id } : {}),
        ...(draft.replay_of ? { replay_of: draft.replay_of } : {})
      };
      const response = await api.post('/evidence/request', payload);
      toast.success(`HTTP ${response.status} · ${response.duration_ms} ms`);
      setDraft(null);
      await list.reload();
      if (response.evidence_id) openDetail(response.evidence_id);
    } catch (err) { toast.error(errorMessage(err, '请求发送失败')); }
    finally { setBusy(''); }
  };

  const bind = async () => {
    setTouched(true);
    if (!bindForm.vulnerability_id.trim()) {
      requestAnimationFrame(() =>
        document.querySelector('[aria-invalid="true"]')?.focus?.());
      return;
    }
    setBusy('bind');
    try {
      await api.post(`/evidence/${encodeURIComponent(selected.record.id)}/bind`, {
        vulnerability_id: bindForm.vulnerability_id.trim(),
        role: bindForm.role, note: bindForm.note
      });
      toast.success('证据已绑定到漏洞');
      list.reload();
    } catch (err) { toast.error(errorMessage(err, '绑定失败')); }
    finally { setBusy(''); }
  };

  const items = Array.isArray(list.data?.items) ? list.data.items : [];
  const events = Array.isArray(list.data?.events) ? list.data.events : [];
  const reviewSummary = list.data?.summary;
  const filters = [
    conversationId && `会话 ${conversationId}`, vulnerabilityId && `漏洞 ${vulnerabilityId}`,
    assessmentId && `测评 ${assessmentId}`, executionId && `执行 ${executionId}`
  ].filter(Boolean);

  return (
    <div>
      <Card title="证据与诊断" extra={(
        <Toolbar>
          <Button icon="refresh" loading={list.loading} onClick={list.reload}>刷新</Button>
          {hasPermission('agent:execute') ? (
            <Button variant="primary" icon="send" onClick={() => setDraft({
              url: '', method: 'GET', headers: '{}', body: '', timeout_seconds: 30,
              insecure: false, conversation_id: conversationId || undefined
            })}>发送 HTTP 请求</Button>
          ) : null}
        </Toolbar>
      )}>
        <div>
          <Toolbar>
            <Select value={kind} aria-label="证据类型" onChange={e => setKind(e.target.value)}
              options={[
                { value: 'http', label: 'HTTP 证据' },
                { value: 'llm', label: '模型诊断' },
                ...(conversationId ? [{ value: 'review', label: '会话复盘时间线' }] : [])
              ]} />
            {filters.length ? <span className="muted small">筛选：{filters.join(' · ')}</span> : null}
          </Toolbar>
        </div>
        {kind === 'review' && conversationId && reviewSummary ? (
          <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', marginBottom: 12 }}>
            <Tag tone={reviewSummary.all_stopped ? 'success' : 'warning'}>
              {reviewSummary.all_stopped ? '任务已全部停止' : '仍有任务运行'}
            </Tag>
            <Tag>工具执行 {reviewSummary.tool_executions || 0} · 拦截 {reviewSummary.blocked_tools || 0} · 失败 {reviewSummary.failed_tools || 0}</Tag>
            <Tag>人工审批 {reviewSummary.hitl_total || 0} · 待处理 {reviewSummary.hitl_pending || 0} · 已拒绝 {reviewSummary.hitl_rejected || 0}</Tag>
            <Tag tone="success">HTTP 证据 {reviewSummary.http_evidence_count || 0}</Tag>
            <Tag tone="danger">漏洞 {reviewSummary.vulnerabilities_count || 0}</Tag>
          </div>
        ) : null}
        {list.error && !list.loading ? <ErrorState error={list.error} onRetry={list.reload} />
          : kind === 'review' && conversationId ? (
            <Table
              columns={[
                { key: 'category', label: '类别', width: 140, render: row => row.category || '—' },
                { key: 'title', label: '事件', ellipsis: true, render: row => row.title || '—' },
                { key: 'status', label: '状态', width: 130, render: row => {
                  const st = String(row.status || '').toLowerCase();
                  const tone = ['completed', 'success', 'verified', 'ok'].includes(st) ? 'success'
                    : ['failed', 'error', 'needs_attention'].includes(st) ? 'danger'
                      : ['running', 'pending'].includes(st) ? 'warning' : 'neutral';
                  return row.status ? <Tag tone={tone} dot>{row.status}</Tag> : '—';
                } },
                { key: 'summary', label: '摘要', ellipsis: true, render: row => row.summary || '—' },
                { key: 'timestamp', label: '时间', width: 170, render: row => formatTime(row.timestamp) }
              ]}
              rows={events} rowKey={(row, i) => row.id || i} loading={list.loading}
              emptyTitle="暂无复盘事件" emptyDescription="该会话暂无可复盘的事件记录。" />
          ) : (
            <>
              <Table
                columns={[
                  { key: 'source', label: '来源 / 采集方式', width: 230, render: row => (
                    <span>
                      {CAPTURE_LABELS[row.provenance?.capture_mode] || CAPTURE_LABELS[row.source] || row.source || '—'}
                      {row.provenance?.capture_mode && CAPTURE_LABELS[row.source]
                        ? <span className="muted small" style={{ display: 'block' }}>{row.source}</span> : null}
                    </span>
                  ) },
                  { key: 'url', label: '目标', ellipsis: true,
                    render: row => (row.url ? `${row.method || ''} ${row.url}`.trim() : row.title || '—') },
                  { key: 'status', label: '状态', width: 110, render: row => {
                    const code = Number(row.status);
                    if (!Number.isFinite(code) || row.status == null) return row.status ?? '—';
                    const tone = code >= 200 && code < 300 ? 'success'
                      : code >= 300 && code < 400 ? 'info'
                        : code >= 400 && code < 500 ? 'warning' : 'danger';
                    return <Tag tone={tone} dot>{code}</Tag>;
                  } },
                  { key: 'duration_ms', label: '耗时', width: 110,
                    render: row => (row.duration_ms != null ? formatDuration(row.duration_ms) : '—') },
                  { key: 'created_at', label: '时间', width: 170, render: row => formatTime(row.created_at) }
                ]}
                rows={items} rowKey={row => row.id} loading={list.loading}
                emptyTitle="暂无证据记录" emptyDescription="HTTP 请求与模型诊断证据会出现在这里。"
                actions={row => (
                  <Button variant="text" size="sm" loading={busy === `open:${row.id}`}
                    onClick={() => openDetail(row.id)}>详情</Button>
                )}
              />
              <Pagination page={Math.floor(offset / 30) + 1} pageSize={30}
                total={Number(list.data?.total ?? items.length)}
                onPage={next => setOffset((next - 1) * 30)}
                showSizeChanger={false} />
            </>
          )}
      </Card>

      <Drawer open={Boolean(selected)} wide title="证据详情" onClose={() => setSelected(null)}>
        {selected?.record ? (
          <div>
            <dl className="kv">
              <dt>记录 ID</dt><dd className="mono">{selected.record.id}</dd>
              <dt>来源</dt><dd>{CAPTURE_LABELS[selected.record.provenance?.capture_mode]
                || CAPTURE_LABELS[selected.record.source] || selected.record.source || '—'}</dd>
              <dt>目标</dt><dd className="mono">{selected.record.url || '—'}</dd>
              <dt>SHA-256</dt><dd className="mono">{selected.record.sha256 || '—'}</dd>
              {selected.record.provenance?.transforms?.length ? (
                <><dt>采集与脱敏标记</dt><dd>{selected.record.provenance.transforms.join('、')}</dd></>
              ) : null}
              {selected.record.provenance?.note ? (
                <><dt>来源备注</dt><dd>{selected.record.provenance.note}</dd></>
              ) : null}
            </dl>
            {selected.record.truncated ? <Alert tone="warning">该证据内容已被截断保存。</Alert> : null}
            <Toolbar>
              <Button icon="download" onClick={async () => {
                try {
                  await downloadFile(`/evidence/${encodeURIComponent(selected.record.id)}/export`);
                  toast.success('导出完成');
                } catch (err) { toast.error(errorMessage(err, '导出失败')); }
              }}>导出脱敏记录</Button>
              {selected.record.kind === 'http' && hasPermission('agent:execute') ? (
                <Button icon="send" onClick={startReplay}>重发此请求</Button>
              ) : null}
            </Toolbar>
            <h4 style={{ margin: '18px 0 8px' }}>请求</h4>
            <JsonView value={selected.record.payload?.request_headers || {}} />
            {selected.request_text ? <pre className="json-view" style={{ marginTop: 8 }}>{selected.request_text}</pre> : null}
            <h4 style={{ margin: '18px 0 8px' }}>响应</h4>
            <JsonView value={selected.record.payload?.response_headers || {}} />
            {selected.response_text ? <pre className="json-view" style={{ marginTop: 8 }}>{selected.response_text}</pre> : null}
            {!selected.request_text && !selected.response_text ? (
              <>
                <h4 style={{ margin: '18px 0 8px' }}>原始数据</h4>
                <JsonView value={selected} />
              </>
            ) : null}

            {selected.record.kind === 'http' && hasPermission('vulnerability:write') ? (
              <div style={{ marginTop: 22 }}>
                <h4 style={{ marginBottom: 8 }}>绑定到漏洞</h4>
                <div className="form-grid">
                  <Field label="漏洞 ID" required
                    error={touched && !bindForm.vulnerability_id.trim()
                      ? '漏洞 ID 为必填项。' : undefined}>
                    <Input value={bindForm.vulnerability_id}
                      invalid={Boolean(touched && !bindForm.vulnerability_id.trim())}
                      onBlur={() => setTouched(true)}
                      onChange={e => setBindForm(f => ({ ...f, vulnerability_id: e.target.value }))} />
                  </Field>
                  <Field label="证据角色">
                    <Select value={bindForm.role}
                      onChange={e => setBindForm(f => ({ ...f, role: e.target.value }))}
                      options={EVIDENCE_ROLES.map(([value, label]) => ({
                        value, label,
                        disabled: value === 'baseline' && selected.record.source === 'web_fetch'
                      }))} />
                  </Field>
                </div>
                <Field label="备注">
                  <Input value={bindForm.note}
                    onChange={e => setBindForm(f => ({ ...f, note: e.target.value }))} />
                </Field>
                <Button variant="primary" loading={busy === 'bind'} onClick={bind}>绑定证据</Button>
              </div>
            ) : null}
          </div>
        ) : null}
      </Drawer>

      <Drawer open={Boolean(draft)} wide title={draft?.replay_of ? '重发 HTTP 请求' : '发送 HTTP 请求'}
        onClose={() => setDraft(null)}
        footer={(
          <>
            <Button onClick={() => setDraft(null)} disabled={busy === 'send'}>取消</Button>
            <Button variant={draft?.method === 'DELETE' ? 'danger' : 'primary'} icon="send"
              loading={busy === 'send'}
              disabled={!draft?.url} onClick={requestSend}>
              {draft?.method === 'DELETE' ? '发送 DELETE 请求' : '发送一次'}
            </Button>
          </>
        )}>
        {draft ? (
          <>
            <div className="form-grid">
              <Field label="方法">
                <Select value={draft.method}
                  onChange={e => setDraft(d => ({ ...d, method: e.target.value }))}
                  options={['GET', 'HEAD', 'POST', 'PUT', 'PATCH', 'DELETE', 'OPTIONS']} />
              </Field>
              <Field label="超时（秒，1–120）"
                error={touched ? timeoutError || undefined : undefined}>
                <Input type="number" min="1" max="120" step="1" value={draft.timeout_seconds}
                  invalid={Boolean(touched && timeoutError)}
                  onBlur={() => setTouched(true)}
                  onChange={e => setDraft(d => ({ ...d, timeout_seconds: e.target.value }))} />
              </Field>
            </div>
            <Field label="URL" required error={touched ? urlError || undefined : undefined}>
              <Input value={draft.url} placeholder="https://example.com/path"
                invalid={Boolean(touched && urlError)} onBlur={() => setTouched(true)}
                onChange={e => setDraft(d => ({ ...d, url: e.target.value }))} />
            </Field>
            <Field label="请求头（JSON）"
              error={touched ? headersError || undefined : undefined}>
              <Textarea code rows={5} value={draft.headers}
                invalid={Boolean(touched && headersError)}
                onBlur={() => setTouched(true)}
                onChange={e => setDraft(d => ({ ...d, headers: e.target.value }))} />
            </Field>
            <Field label="请求体">
              <Textarea code rows={8} value={draft.body}
                onChange={e => setDraft(d => ({ ...d, body: e.target.value }))} />
            </Field>
            <Field label="TLS">
              <Switch checked={draft.insecure} label="允许自签名证书或旧版 TLS"
                onChange={v => setDraft(d => ({ ...d, insecure: v }))} />
            </Field>
            {draft.replay_of ? (
              <p className="muted small">重发自证据 {draft.replay_of}，脱敏的请求头已自动剔除。</p>
            ) : null}
          </>
        ) : null}
      </Drawer>
      <Confirm open={confirmSend} danger={draft?.method === 'DELETE'}
        title={`确认发送 ${draft?.method || ''} 请求`}
        message={`将向 ${draft?.url || ''} 发送真实 ${draft?.method || ''} 请求，写操作会真实生效。确定发送吗？`}
        confirmLabel="确认发送" loading={busy === 'send'}
        onCancel={() => setConfirmSend(false)}
        onConfirm={async () => { setConfirmSend(false); await sendRequest(); }} />
    </div>
  );
}
