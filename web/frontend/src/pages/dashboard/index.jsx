import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { api, errorMessage, isKnowledgeDisabledError } from '../../lib/http.js';
import { navigate } from '../../lib/router.js';
import { useAuth } from '../../lib/auth.jsx';
import {
  formatNumber, formatPercent, formatRelative, formatShare, formatTime,
  severityMeta, sharePercent, statusMeta
} from '../../lib/format.js';
import {
  Alert, Button, Card, Empty, PageHeader, SeverityTag, SkeletonRows, StatusTag, Switch
} from '../../components/ui.jsx';
import { Icon } from '../../components/icons.jsx';
import MethodologyCoverage from '../../components/MethodologyCoverage.jsx';

/**
 * 仪表盘：只读聚合（契约盘点 §5 dashboard，17 个端点）。
 * 每分区独立请求、独立错误态：单端点失败只让该卡显示「暂不可用」，
 * 不拖垮整页；顶部汇总不可用分区数。60 秒自动刷新可关。
 */
const SEVERITIES = ['critical', 'high', 'medium', 'low', 'info'];
const SECTIONS = [
  ['agentTasks', () => api.get('/agent-loop/tasks')],
  ['vulnStats', () => api.get('/vulnerabilities/stats')],
  ['openVulnStats', () => api.get('/vulnerabilities/stats', { status: 'open' })],
  ['vulnList', () => api.get('/vulnerabilities', { limit: 8, page: 1 })],
  ['batchQueues', () => api.get('/batch-tasks', { status: 'running', limit: 1 })],
  ['monitorStats', () => api.get('/monitor/stats', { top: 8 })],
  ['tokenUsage', () => api.get('/usage/tokens', { days: 7, limit: 20 })],
  ['hitlPending', () => api.get('/hitl/pending', { pageSize: 1 })],
  ['projectSummary', () => api.get('/projects/dashboard-summary', { fact_limit: 8 })],
  ['knowledgeStats', () => api.get('/knowledge/stats')],
  ['skillsStats', () => api.get('/skills/stats')],
  ['roles', () => api.get('/roles')],
  ['agents', () => api.get('/multi-agent/markdown-agents')],
  ['externalMcp', () => api.get('/external-mcp/stats')],
  ['webshell', () => api.get('/webshell/connections')],
  ['c2Listeners', () => api.get('/c2/listeners')],
  ['c2Sessions', () => api.get('/c2/sessions', { limit: 200 })],
  ['toolsConfig', () => api.get('/config/tools', { page: 1, page_size: 1, include_external: false })]
];

function asCount(value) {
  if (value === null || value === undefined || value === '') return null;
  const n = Number(value);
  return Number.isFinite(n) ? n : null;
}
function showCount(value) {
  const n = asCount(value);
  return n === null ? '—' : formatNumber(n);
}
function listOf(payload, ...keys) {
  if (Array.isArray(payload)) return payload;
  for (const key of keys) if (Array.isArray(payload?.[key])) return payload[key];
  return null;
}
function countOf(payload, ...keys) {
  const list = listOf(payload, ...keys);
  return list ? list.length : null;
}
function severityCount(stats, key) {
  if (!stats) return null;
  const counts = stats.by_severity || stats.bySeverity || {};
  return asCount(counts[key] ?? 0);
}

function SectionState({ section, emptyTitle, emptyDescription, onRetry, children }) {
  if (!section || section.status === 'loading') return <SkeletonRows rows={4} />;
  if (section.status === 'error') {
    return <Empty icon="alert" title="该分区暂不可用"
      description={`数据加载失败：${section.error}。其余分区不受影响。`}
      action={onRetry ? (
        <Button size="sm" icon="refresh" onClick={onRetry}>重试该分区</Button>
      ) : null} />;
  }
  if (children === null) return <Empty title={emptyTitle || '暂无数据'} description={emptyDescription} />;
  return children;
}

function Kpi({ label, value, sub, scope, icon, tone, onClick, loading, error }) {
  return (
    <button type="button" className="stat" onClick={onClick} aria-label={`${label}，点击查看详情`}>
      <span className="stat-label">{icon ? <Icon name={icon} size={15} /> : null}{label}</span>
      <span className="stat-value" style={tone ? { color: `var(--${tone})` } : undefined}>
        {loading ? '…' : error ? '暂不可用' : value}
      </span>
      <span className="stat-sub">{loading ? '正在刷新…' : error ? '数据加载失败，点击查看或用上方重试' : sub || ''}</span>
      {scope ? <span className="stat-scope">{scope}</span> : null}
    </button>
  );
}

function RowLine({ title, meta, extra, onClick }) {
  const body = (
    <>
      <span className="row-line-body">
        <span className="row-line-title" title={title} style={{ display: 'block' }}>{title}</span>
        {meta ? <span className="row-line-meta" title={meta} style={{ display: 'block' }}>{meta}</span> : null}
      </span>
      {extra}
    </>
  );
  return onClick ? (
    <button type="button" className="row-line" onClick={onClick}>{body}</button>
  ) : <div className="row-line">{body}</div>;
}

export default function DashboardPage() {
  const { hasPermission } = useAuth();
  const [sections, setSections] = useState({});
  const [refreshing, setRefreshing] = useState(false);
  const [autoRefresh, setAutoRefresh] = useState(true);
  const [updatedAt, setUpdatedAt] = useState(null);
  const [, setNextRefreshAt] = useState(null);
  const seqRef = useRef(0);

  const load = useCallback(async () => {
    const seq = ++seqRef.current;
    setRefreshing(true);
    setSections(prev => {
      const next = { ...prev };
      for (const [key] of SECTIONS) {
        if (!next[key] || next[key].status === 'error') next[key] = { status: 'loading' };
      }
      return next;
    });
    let anyOk = false; // BUG-18 全失败不更新「最近更新」
    await Promise.all(SECTIONS.map(async ([key, fetcher]) => {
      try {
        const data = await fetcher();
        anyOk = true;
        if (seq === seqRef.current) {
          // 知识库未启用是配置状态，不是加载失败：不计入失败分区
          const disabled = key === 'knowledgeStats' && data?.enabled === false;
          setSections(prev => ({ ...prev, [key]: disabled ? { status: 'disabled' } : { status: 'ok', data } }));
        }
      } catch (err) {
        if (seq === seqRef.current) {
          const disabled = key === 'knowledgeStats' && isKnowledgeDisabledError(err);
          setSections(prev => ({
            ...prev,
            [key]: disabled ? { status: 'disabled' } : { status: 'error', error: errorMessage(err, '请求失败') }
          }));
        }
      }
    }));
    if (seq === seqRef.current) {
      setRefreshing(false);
      if (anyOk) setUpdatedAt(new Date().toISOString());
    }
  }, []);

  const loadSection = useCallback(async key => {
    const entry = SECTIONS.find(([k]) => k === key);
    if (!entry) return;
    const seq = ++seqRef.current; // BUG-18 与全量刷新共享 seq，旧结果不覆盖重试
    setSections(prev => ({ ...prev, [key]: { status: 'loading' } }));
    try {
      const data = await entry[1]();
      if (seq !== seqRef.current) return;
      const disabled = key === 'knowledgeStats' && data?.enabled === false;
      setSections(prev => ({ ...prev, [key]: disabled ? { status: 'disabled' } : { status: 'ok', data } }));
      setUpdatedAt(new Date().toISOString());
    } catch (err) {
      if (seq !== seqRef.current) return;
      const disabled = key === 'knowledgeStats' && isKnowledgeDisabledError(err);
      setSections(prev => ({
        ...prev,
        [key]: disabled ? { status: 'disabled' } : { status: 'error', error: errorMessage(err, '请求失败') }
      }));
    }
  }, []);

  useEffect(() => { load(); }, [load]);
  useEffect(() => {
    if (!autoRefresh) { setNextRefreshAt(null); return undefined; }
    setNextRefreshAt(Date.now() + 60000);
    const timer = setInterval(() => {
      if (document.hidden) return; // BUG-24 后台不轮询
      setNextRefreshAt(Date.now() + 60000);
      load();
    }, 60000);
    // BUG-44: 回前台立即校准，不等下一个 60 秒周期。
    const onVisible = () => { if (!document.hidden) load(); };
    document.addEventListener('visibilitychange', onVisible);
    return () => {
      clearInterval(timer);
      document.removeEventListener('visibilitychange', onVisible);
    };
  }, [autoRefresh, load]);

  const data = useCallback(
    key => (sections[key]?.status === 'ok' ? sections[key].data : null), [sections]);
  const isLoading = key => !sections[key] || sections[key].status === 'loading';
  const isError = key => sections[key]?.status === 'error'; // BUG-43 错误态与真空值区分
  const failedCount = SECTIONS.filter(([key]) => sections[key]?.status === 'error').length;
  const allFailed = failedCount === SECTIONS.length;

  const monitorSummary = data('monitorStats')?.summary || {};
  const successCalls = asCount(monitorSummary.successCalls);
  const failedCalls = asCount(monitorSummary.failedCalls);
  const effectiveCalls = successCalls === null || failedCalls === null ? null : successCalls + failedCalls;
  const successRate = effectiveCalls > 0 ? successCalls / effectiveCalls : null;
  const critical = severityCount(data('vulnStats'), 'critical');
  const pendingHigh = severityCount(data('openVulnStats'), 'high');
  // 待验证计数（增强第一批）：stats.by_verification_status.pending，
  // 旧后端无此字段时为 null，不展示、不伪造。
  const pendingVerification = asCount(
    data('vulnStats')?.pending_verification
    ?? data('vulnStats')?.by_verification_status?.pending);

  const alerts = useMemo(() => {
    const list = [];
    if (critical > 0) list.push({ id: 'critical', tone: 'danger', count: critical, headline: '严重漏洞待处理', dot: 'var(--sev-critical)', text: `严重漏洞 ${showCount(critical)} 个`, detail: '全部状态口径，点击查看待处理严重漏洞', go: () => navigate('vulnerabilities', { severity: 'critical', status: 'open' }) });
    if (pendingHigh > 0) list.push({ id: 'high', tone: 'warning', count: pendingHigh, headline: '待处理高危漏洞', dot: 'var(--sev-high)', text: `待处理高危漏洞 ${showCount(pendingHigh)} 个`, detail: '状态为待处理的高危漏洞', go: () => navigate('vulnerabilities', { severity: 'high', status: 'open' }) });
    if (pendingVerification > 0) list.push({ id: 'pending-verification', tone: 'warning', count: pendingVerification, headline: '待验证漏洞', dot: 'var(--warning)', text: `待验证漏洞 ${showCount(pendingVerification)} 个`, detail: '尚未复现确认，点击进入漏洞页按待验证筛选', go: () => navigate('vulnerabilities', { verification_status: 'pending' }) });
    const pending = asCount(data('hitlPending')?.total);
    if (pending > 0) list.push({ id: 'hitl', tone: 'warning', count: pending, headline: '人工审核待审批', dot: 'var(--warning)', text: `人工审核待审批 ${showCount(pending)} 条`, detail: '工具调用等待人工决定', go: () => navigate('security', { tab: 'hitl' }) });
    if (failedCalls > 0) list.push({ id: 'failed', tone: 'warning', count: failedCalls, headline: '工具调用失败', dot: 'var(--warning)', text: `工具调用失败 ${showCount(failedCalls)} 次`, detail: '监控接口累计口径', go: () => navigate('mcp', { tab: 'monitor' }) });
    const mcpTotal = asCount(data('externalMcp')?.total);
    const mcpConnected = asCount(data('externalMcp')?.connected);
    if (mcpTotal !== null && mcpConnected !== null && mcpTotal > mcpConnected) {
      list.push({ id: 'mcp', tone: 'info', count: mcpTotal - mcpConnected, headline: '外部 MCP 未连接', dot: 'var(--info)', text: `外部 MCP 有 ${showCount(mcpTotal - mcpConnected)} 个未连接`, detail: `已连接 ${showCount(mcpConnected)} / ${showCount(mcpTotal)}`, go: () => navigate('mcp', { tab: 'management' }) });
    }
    return list;
  }, [data, critical, pendingHigh, pendingVerification, failedCalls]);

  const capabilities = [
    { id: 'tools', section: 'toolsConfig', label: '可用工具', value: data('toolsConfig')?.total, go: () => navigate('mcp', { tab: 'management' }) },
    sections.knowledgeStats?.status === 'disabled'
      ? { id: 'knowledge', label: '知识条目', valueText: '未启用', go: () => navigate('settings', { section: 'knowledge' }) }
      : { id: 'knowledge', label: '知识条目', value: data('knowledgeStats')?.total_items ?? data('knowledgeStats')?.total, go: () => navigate('knowledge', { tab: 'management' }) },
    { id: 'skills', section: 'skillsStats', label: '技能', value: data('skillsStats')?.total_skills, go: () => navigate('skills', { tab: 'management' }) },
    { id: 'roles', section: 'roles', label: '角色', value: countOf(data('roles'), 'roles'), go: () => navigate('roles-management') },
    { id: 'agents', section: 'agents', label: '智能体', value: countOf(data('agents'), 'agents'), go: () => navigate('agents', { tab: 'catalog' }) },
    { id: 'webshell', section: 'webshell', label: 'WebShell 连接', value: countOf(data('webshell'), 'connections'), go: () => navigate('webshell') },
    { id: 'listeners', section: 'c2Listeners', label: 'C2 监听器', value: countOf(data('c2Listeners'), 'listeners'), go: () => navigate('c2', { tab: 'listeners' }) },
    { id: 'sessions', section: 'c2Sessions', label: 'C2 会话', value: countOf(data('c2Sessions'), 'sessions', 'items'), go: () => navigate('c2', { tab: 'sessions' }) }
  ];

  const vulnStats = data('vulnStats');
  const severityRows = SEVERITIES.map(key => ({ key, label: severityMeta(key).label, count: severityCount(vulnStats, key) }));
  const severityTotal = Math.max(asCount(vulnStats?.total) ?? 0, severityRows.reduce((s, r) => s + (r.count || 0), 0));
  const byStatus = vulnStats?.by_status || {};
  const statusRows = [['open', '待处理'], ['confirmed', '已确认'], ['fixed', '已修复'], ['ignored', '已忽略'], ['closed', '已关闭']]
    .filter(([key]) => byStatus[key] !== undefined);
  const recentVulns = listOf(data('vulnList'), 'vulnerabilities', 'items');
  const projectSummary = data('projectSummary');
  const projects = listOf(projectSummary, 'projects');
  const facts = listOf(projectSummary, 'recent_facts', 'facts');
  const totalsSource = projectSummary?.totals || projectSummary || {};
  const toolRows = (listOf(data('monitorStats'), 'topTools', 'top_tools') || []).slice(0, 8).map(tool => ({
    name: tool.name || tool.toolName || '未命名工具',
    count: asCount(tool.count ?? tool.calls ?? tool.totalCalls)
  }));
  const toolMax = Math.max(...toolRows.map(t => t.count || 0), 1);

  return (
    <div className="dash" aria-busy={refreshing}>
      <PageHeader title="仪表盘"
        description={updatedAt
          ? `最近更新：${formatTime(updatedAt)} · ${refreshing ? '正在刷新…' : autoRefresh ? '自动刷新已开启（每 60 秒）' : '自动刷新已暂停'}`
          : '正在加载各分区数据…'}
        actions={(
          <>
            <Switch checked={autoRefresh} onChange={setAutoRefresh} label="60 秒自动刷新" />
            <Button icon="refresh" loading={refreshing} onClick={load}>刷新</Button>
            <Button variant="primary" icon="chat" onClick={() => navigate('chat')}>开始对话</Button>
          </>
        )} />

      {!hasPermission('dashboard:read') ? (
        <Alert tone="warning">当前账号未开通仪表盘读取权限（dashboard:read），以下分区可能为空或加载失败。</Alert>
      ) : null}
      {failedCount > 0 ? (
        <Alert tone={allFailed ? 'error' : 'warning'}
          action={<Button size="sm" icon="refresh" onClick={load}>重试</Button>}>
          {allFailed ? '全部数据分区加载失败，请检查网络或服务状态。'
            : `有 ${failedCount} 个数据分区加载失败，其余分区正常展示。`}
        </Alert>
      ) : null}

      <section className="dash-section" aria-label="需要关注">
        <div className="dash-sec-head">
          <h2>需要关注</h2>
          <span className="hint">按严重度排序 · 点击直达处置页</span>
        </div>
        {alerts.length === 0
          && ['vulnStats', 'openVulnStats', 'hitlPending', 'monitorStats', 'externalMcp']
            .some(key => isLoading(key)) ? (
            <div className="attn-empty" role="status" aria-busy="true">
              <SkeletonRows rows={2} />
              <span className="muted small">正在汇总需要关注的事项…</span>
            </div>
          ) : alerts.length > 0 ? alerts.map(item => (
          <button key={item.id} type="button" className="attn-row" onClick={item.go}
            aria-label={`${item.text}，去处理`}>
            <span className="attn-num" style={{ color: item.dot }}>{showCount(item.count)}</span>
            <span className="attn-dot" style={{ background: item.dot }} aria-hidden="true" />
            <span className="attn-body">
              <b>{item.headline}</b>
              {item.detail ? <span>{item.detail}</span> : null}
            </span>
            <span className="attn-go" aria-hidden="true">去处理 <Icon name="arrowRight" size={14} /></span>
          </button>
        )) : (
          <p className="attn-empty" role="status">
            {failedCount > 0
              ? '暂未发现需要关注的事项；但有分区加载失败，结论可能不完整。'
              : '暂无需要关注的事项：无严重/待处理高危/待验证漏洞、无待审批、无工具失败记录。'}
          </p>
        )}
      </section>

      <div className="dash-kpis">
        <Kpi label="运行中任务" icon="checklist" loading={isLoading('agentTasks')} error={isError('agentTasks')}
          value={showCount(countOf(data('agentTasks'), 'tasks'))}
          sub={`批量队列运行中 ${showCount(data('batchQueues')?.total)} 个`}
          scope="当前快照 · Agent 任务列表口径"
          onClick={() => navigate('tasks')} />
        <Kpi label="漏洞总数" icon="shield" loading={isLoading('vulnStats')} error={isError('vulnStats')}
          value={showCount(vulnStats?.total)} tone={critical > 0 ? 'danger' : undefined}
          sub={pendingVerification === null
            ? `待处理高危 ${showCount(pendingHigh)} 个`
            : `待验证 ${showCount(pendingVerification)} 个 · 待处理高危 ${showCount(pendingHigh)} 个`}
          scope="全部状态累计 · 非时间窗"
          onClick={() => navigate('vulnerabilities',
            pendingVerification > 0 ? { verification_status: 'pending' } : undefined)} />
        <Kpi label="工具调用" icon="terminal" loading={isLoading('monitorStats')} error={isError('monitorStats')}
          value={showCount(monitorSummary.totalCalls)}
          sub={`涉及 ${showCount(monitorSummary.toolCount)} 个工具`}
          scope="监控接口累计口径"
          onClick={() => navigate('mcp', { tab: 'monitor' })} />
        <Kpi label="执行成功率" icon="check" loading={isLoading('monitorStats')} error={isError('monitorStats')}
          value={successRate === null ? '—' : formatPercent(successRate, { ratio: true })}
          tone={successRate !== null && successRate < 0.8 ? 'warning' : undefined}
          sub={effectiveCalls === null ? '暂无调用结果数据' : effectiveCalls === 0 ? '暂无工具调用' : `失败 ${showCount(failedCalls)} 次`}
          scope="成功 ÷（成功 + 失败）"
          onClick={() => navigate('mcp', { tab: 'monitor' })} />
        <Kpi label="Token 用量（7 天）" icon="bolt" loading={isLoading('tokenUsage')} error={isError('tokenUsage')}
          value={showCount(data('tokenUsage')?.summary?.totalTokens)}
          sub={`模型调用 ${showCount(data('tokenUsage')?.summary?.modelCalls ?? data('tokenUsage')?.summary?.calls)} 次`}
          scope="时间窗：近 7 天"
          onClick={() => navigate('settings', { section: 'token-usage' })} />
      </div>
      <p className="dash-note">
        说明：当前接口只提供当前值/累计值，无时间序列，故不展示趋势线与环比变化，避免误读。
      </p>

      <div className="dash-lower">
        <div className="dash-col">
          <Card title="漏洞严重度分布"
            extra={<Button variant="text" size="sm" onClick={() => navigate('vulnerabilities', { status: 'open' })}>查看待处理 <Icon name="arrowRight" size={13} /></Button>}>
            <SectionState section={sections.vulnStats} onRetry={() => loadSection('vulnStats')} emptyTitle="暂无漏洞统计"
              emptyDescription="产生漏洞记录后，这里会展示严重度分布。">
              {vulnStats && severityTotal === 0
                ? <Empty title="暂无漏洞" description="当前没有漏洞记录，分布为空。" />
                : vulnStats ? (
                  <div>
                    <div className="sev-stack" role="img"
                      aria-label={`严重度分布：${severityRows.map(r => `${r.label} ${showCount(r.count)} 个`).join('，')}`}>
                      {severityRows.filter(r => (r.count || 0) > 0).map(row => (
                        <span key={row.key} title={`${row.label} ${showCount(row.count)} 个`}
                          style={{ width: `max(4px, ${severityTotal ? (row.count / severityTotal) * 100 : 0}%)`, background: `var(--sev-${row.key})` }} />
                      ))}
                    </div>
                    {severityRows.map(row => {
                      const percent = sharePercent(row.count, severityTotal);
                      const percentText = formatShare(row.count, severityTotal);
                      return (
                        <button key={row.key} type="button" className="dist-row"
                          title={`查看${row.label}待处理漏洞`}
                          aria-label={`${row.label} ${showCount(row.count)} 个，占 ${percentText}，查看待处理`}
                          onClick={() => navigate('vulnerabilities', { severity: row.key, status: 'open' })}>
                          <span className="dist-name">
                            <i style={{ background: `var(--sev-${row.key})` }} aria-hidden="true" />
                            {row.label}
                          </span>
                          <span className="dist-track" aria-hidden="true">
                            <span className="dist-fill"
                              style={{ display: 'block', width: percent ? `max(4px, ${percent}%)` : 0, background: `var(--sev-${row.key})` }} />
                          </span>
                          <span className="dist-val"><b>{showCount(row.count)}</b> · {percentText}</span>
                        </button>
                      );
                    })}
                    <p className="meta" style={{ marginTop: 8 }}>
                      共 {showCount(severityTotal)} 个 · 点击行查看待处理
                    </p>
                    {statusRows.length > 0 ? (
                      <div className="state-chips">
                        {statusRows.map(([key, label]) => (
                          <span key={key} className="state-chip">{label} <b>{showCount(byStatus[key])}</b></span>
                        ))}
                      </div>
                    ) : null}
                  </div>
                ) : null}
            </SectionState>
          </Card>

          <Card title="能力与运行态">
            <div className="cap-grid">
              {capabilities.map(item => (
                <button key={item.id} type="button" className="cap-row" onClick={item.go}>
                  <span className="cap-label">{item.label}</span>
                  <span className="cap-value">{item.valueText || (item.section && isError(item.section) ? '暂不可用' : refreshing && item.value === undefined ? '…' : showCount(item.value))}</span>
                </button>
              ))}
            </div>
            <p className="muted small" style={{ margin: '12px 0 0' }}>
              外部 MCP 已连接 {showCount(data('externalMcp')?.connected)} / {showCount(data('externalMcp')?.total)}；
              技能调用成功 {showCount(data('skillsStats')?.total_success)} / {showCount(data('skillsStats')?.total_calls)} 次。
            </p>
          </Card>
        </div>

        <div className="dash-col">
          <Card title="最近漏洞"
            extra={<Button variant="text" size="sm" onClick={() => navigate('vulnerabilities')}>查看全部 <Icon name="arrowRight" size={13} /></Button>}>
            <SectionState section={sections.vulnList} onRetry={() => loadSection('vulnList')} emptyTitle="暂无漏洞记录"
              emptyDescription="新发现的漏洞会出现在这里。">
              {recentVulns?.length ? (
                <div>
                  {recentVulns.map(item => (
                    <button key={item.id} type="button" className="row-line"
                      onClick={() => navigate('vulnerabilities', { id: item.id })}>
                      <SeverityTag severity={item.severity} />
                      <span className="row-line-body">
                        <span className="row-line-title" style={{ display: 'block' }}
                          title={item.title || item.name || '未命名漏洞'}>
                          {item.title || item.name || '未命名漏洞'}
                        </span>
                        <span className="row-line-meta mono" style={{ display: 'block' }}>
                          {item.host || item.target || '—'}
                        </span>
                      </span>
                      <span className="row-line-side">
                        {item.status ? (
                          <span className="row-line-state"
                            style={{ color: `var(--${statusMeta(item.status).tone})` }}>
                            {statusMeta(item.status).label}
                          </span>
                        ) : null}
                        <span className="row-line-time" style={{ display: 'block' }}>
                          {formatRelative(item.created_at)}
                        </span>
                      </span>
                    </button>
                  ))}
                </div>
              ) : null}
            </SectionState>
          </Card>

          <Card title="项目概览"
            extra={<Button variant="text" size="sm" onClick={() => navigate('projects')}>全部项目 <Icon name="arrowRight" size={13} /></Button>}>
            <SectionState section={sections.projectSummary} onRetry={() => loadSection('projectSummary')} emptyTitle="暂无项目"
              emptyDescription="创建项目后，这里会展示项目与事实概览。">
              {projectSummary ? (
                <div>
                  <div className="proj-totals">
                    {[
                      ['进行中项目', totalsSource.active_projects ?? totalsSource.activeProjects],
                      ['事实总数', totalsSource.total_facts ?? totalsSource.totalFacts],
                      ['近期事实', facts?.length]
                    ].map(([label, value]) => (
                      <div key={label}>
                        <div className="pt-value">{showCount(value)}</div>
                        <div className="pt-label">{label}</div>
                      </div>
                    ))}
                  </div>
                  {projects?.length ? projects.slice(0, 6).map(project => (
                    <RowLine key={project.id} title={project.name || '未命名项目'}
                      meta={`${statusMeta(project.status).label} · 更新于 ${formatRelative(project.updated_at)}`}
                      extra={project.status ? <StatusTag status={project.status} /> : null}
                      onClick={() => navigate('projects', { id: project.id })} />
                  )) : <Empty title="暂无项目记录" description="项目摘要未返回项目列表。" />}
                </div>
              ) : null}
            </SectionState>
          </Card>

          <Card title="工具调用 Top"
            extra={<Button variant="text" size="sm" onClick={() => navigate('mcp', { tab: 'monitor' })}>调用监控 <Icon name="arrowRight" size={13} /></Button>}>
            <SectionState section={sections.monitorStats} onRetry={() => loadSection('monitorStats')} emptyTitle="暂无工具调用"
              emptyDescription="智能体调用工具后，这里会展示调用排行。">
              {toolRows.length ? (
                <div>
                  {toolRows.map((tool, index) => (
                    <div key={`${tool.name}-${index}`} className="tool-top-row">
                      <span className="tool-top-rank">{index + 1}</span>
                      <span style={{ minWidth: 0 }}>
                        <span className="tool-top-name" title={tool.name}>{tool.name}</span>
                        <span className="progress" style={{ display: 'block', marginTop: 5, height: 4 }}>
                          <div style={{ width: tool.count ? `max(4px, ${((tool.count || 0) / toolMax) * 100}%)` : 0 }} />
                        </span>
                      </span>
                      <span className="muted small">{showCount(tool.count)} 次</span>
                    </div>
                  ))}
                </div>
              ) : null}
            </SectionState>
          </Card>
        </div>
      </div>

      {hasPermission('vulnerability:read') ? (
        <section className="dash-section" aria-label="方法论覆盖">
          <MethodologyCoverage canWrite={hasPermission('vulnerability:write')} />
        </section>
      ) : null}

      <section className="dash-section" style={{ borderTop: '1px solid var(--hairline-2)', paddingTop: 'var(--sp-6)' }}>
        <Card title="活动流 · 近期事实" extra={<span className="muted small">项目事实沉淀 · 非实时事件流</span>}>
          <SectionState section={sections.projectSummary} onRetry={() => loadSection('projectSummary')} emptyTitle="暂无近期事实"
            emptyDescription="项目中沉淀的事实会出现在这里。">
            {facts?.length ? (
              <div>
                {facts.map((fact, index) => (
                  <RowLine key={fact.id || fact.fact_key || fact.key || index}
                    title={fact.title || fact.summary || fact.fact_key || fact.key || fact.subject || '事实'}
                    meta={[fact.project_name || fact.projectName || fact.value || '—',
                      fact.created_at || fact.updated_at ? formatRelative(fact.created_at || fact.updated_at) : '']
                      .filter(Boolean).join(' · ')}
                    extra={(
                      <span style={{ display: 'inline-flex', gap: 8, alignItems: 'center' }}>
                        {fact.status ? <StatusTag status={fact.status} /> : null}
                        {fact.project_id ? (
                          <Button variant="text" size="sm" onClick={() => navigate('projects', { id: fact.project_id })}>
                            查看项目 <Icon name="arrowRight" size={13} />
                          </Button>
                        ) : null}
                      </span>
                    )} />
                ))}
              </div>
            ) : null}
          </SectionState>
        </Card>
      </section>
    </div>
  );
}
