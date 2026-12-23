import { useState } from 'react';
import { api, errorMessage } from '../../lib/http.js';
import { useAuth } from '../../lib/auth.jsx';
import { formatBytes, formatNumber, formatTime } from '../../lib/format.js';
import {
  Alert, Button, Card, Confirm, Empty, Field, Input, JsonView,
  SearchInput, Select, Stat, Switch, Table, Tag, Toolbar, useToast
} from '../../components/ui.jsx';
import { PermissionGate, SectionState, focusFirstInvalid, numOr0, useDirtyGuard, useLoader } from './helpers.jsx';
import { THEME_OPTIONS, useTheme } from '../../lib/theme.js';

/** Token 用量 / 存储清理 / 机器人告警 / 外观分区。 */

/* ================= Token 用量 ================= */

function usageRows(rows) {
  return Array.isArray(rows) ? rows : [];
}

export function TokenUsageSection() {
  const { hasPermission } = useAuth();
  const canDashboard = hasPermission('dashboard:read');
  const canChat = hasPermission('chat:read');
  const [mode, setMode] = useState(canDashboard ? 'overall' : 'conversation');
  const [days, setDays] = useState('7');
  const [projectId, setProjectId] = useState('');
  const [appliedProjectId, setAppliedProjectId] = useState('');
  const [convDays, setConvDays] = useState('365');
  const [convQuery, setConvQuery] = useState('');
  const [options, setOptions] = useState([]);
  const [selected, setSelected] = useState(null);
  const [picking, setPicking] = useState(false);
  const [pickError, setPickError] = useState(null);

  const overall = useLoader(
    () => api.get('/usage/tokens',
      { days: days || undefined, limit: 20, project_id: appliedProjectId || undefined }),
    [mode, days, appliedProjectId, canDashboard],
    { skip: !canDashboard || mode !== 'overall' }
  );
  const conversation = useLoader(
    () => api.get(`/conversations/${encodeURIComponent(selected.id)}/token-usage`,
      { days: convDays || undefined, limit: 20 }),
    [selected?.id, convDays, canChat],
    { skip: !canChat || !selected }
  );

  if (!canDashboard && !canChat) {
    return <PermissionGate permission="dashboard:read 或 chat:read" label="查看 Token 用量" />;
  }

  const resource = mode === 'overall' ? overall : conversation;
  const data = mode === 'overall' ? overall.data : conversation.data;
  const summary = data?.summary || {};
  const today = data?.today || {};
  const byDay = usageRows(data?.byDay);
  const byModel = usageRows(data?.byModel);
  const recent = usageRows(data?.recent);

  const pick = async () => {
    setPicking(true); setPickError(null);
    try {
      const payload = await api.get('/conversations', { search: convQuery.trim(), limit: 50 });
      setOptions(Array.isArray(payload) ? payload
        : payload?.conversations || payload?.items || payload?.list || []);
    } catch (err) { setPickError(err); }
    finally { setPicking(false); }
  };

  const breakdownColumns = first => {
    const preferred = ['date', 'day', 'model', 'totalTokens', 'promptTokens',
      'completionTokens', 'cachedTokens', 'reasoningTokens', 'modelCalls'];
    const keys = preferred.filter(k => k in (first || {}));
    if (!keys.length) keys.push(...Object.keys(first || {}).slice(0, 6));
    const labels = {
      date: '日期', day: '日期', model: '模型', totalTokens: '总 Token',
      promptTokens: '输入 Token', completionTokens: '输出 Token',
      cachedTokens: '缓存读取', reasoningTokens: '推理 Token', modelCalls: '调用次数'
    };
    return keys.map(key => ({
      key, label: labels[key] || key, align: key === 'model' ? 'left' : 'right',
      ellipsis: key === 'model',
      render: row => (typeof row[key] === 'number' ? formatNumber(row[key]) : String(row[key] ?? '—'))
    }));
  };

  return (
    <Card title="Token 用量" pad>
      <Toolbar>
        {canDashboard ? (
          <Button size="sm" variant={mode === 'overall' ? 'primary' : undefined}
            aria-pressed={mode === 'overall'}
            onClick={() => setMode('overall')}>全局用量</Button>
        ) : null}
        {canChat ? (
          <Button size="sm" variant={mode === 'conversation' ? 'primary' : undefined}
            aria-pressed={mode === 'conversation'}
            onClick={() => setMode('conversation')}>按会话查看</Button>
        ) : null}
        {mode === 'overall' ? (
          <>
            <Select value={days} style={{ width: 140 }} aria-label="统计天数"
              onChange={e => setDays(e.target.value)}
              options={[1, 7, 30, 90, 365].map(n => ({ value: String(n), label: `最近 ${n} 天` }))} />
            <SearchInput value={projectId} onChange={setProjectId}
              placeholder="项目 ID（可选），回车筛选" ariaLabel="项目 ID 筛选"
              onSubmit={v => setAppliedProjectId(v.trim())} />
            <Button size="sm" onClick={() => setAppliedProjectId(projectId.trim())}>应用项目筛选</Button>
          </>
        ) : (
          <Select value={convDays} style={{ width: 150 }} aria-label="会话统计天数"
            onChange={e => setConvDays(e.target.value)}
            options={[7, 30, 90, 365].map(n => ({ value: String(n), label: `最近 ${n} 天` }))} />
        )}
      </Toolbar>

      {mode === 'conversation' ? (
        <div style={{ marginBottom: 16 }}>
          <Toolbar>
            <SearchInput value={convQuery} onChange={setConvQuery} placeholder="搜索会话"
              ariaLabel="搜索会话" onSubmit={() => pick()} />
            <Button size="sm" loading={picking} onClick={pick}>查找会话</Button>
            {selected ? <Tag tone="info">已选：{selected.title || selected.id}</Tag> : null}
          </Toolbar>
          {pickError ? <Alert tone="error">{errorMessage(pickError)}</Alert> : null}
          {options.length ? (
            <Table
              columns={[
                { key: 'title', label: '会话', ellipsis: true,
                  render: row => row.title || row.name || '未命名会话' },
                { key: 'id', label: 'ID', ellipsis: true, render: row => <span className="mono">{row.id}</span> },
                { key: 'updated', label: '更新时间', width: 170,
                  render: row => formatTime(row.updatedAt || row.updated_at) }
              ]}
              rows={options} rowKey={row => row.id}
              actions={row => (
                <Button size="sm" variant={selected?.id === row.id ? 'primary' : undefined}
                  onClick={() => setSelected(row)}>
                  {selected?.id === row.id ? '已选' : '选择'}
                </Button>
              )}
              emptyTitle="无会话" />
          ) : null}
          {!selected ? <Empty title="请先选择会话" description="搜索后点击选择，再查看该会话的 Token 用量。" /> : null}
        </div>
      ) : null}

      {mode === 'overall' || selected ? (
        <SectionState resource={resource}>
          {data ? (
            <div>
              <div className="stats-grid">
                <Stat label="总 Token" value={formatNumber(summary.totalTokens)} />
                <Stat label="输入 Token" value={formatNumber(summary.promptTokens)} />
                <Stat label="输出 Token" value={formatNumber(summary.completionTokens)} />
                <Stat label="缓存读取" value={formatNumber(summary.cachedTokens)} />
                <Stat label="缓存写入" value={formatNumber(summary.cacheWriteTokens)} />
                <Stat label="推理 Token" value={formatNumber(summary.reasoningTokens)} />
                <Stat label="模型调用" value={formatNumber(summary.modelCalls)} />
                <Stat label="今日 Token" value={formatNumber(today.totalTokens)}
                  hint={`${formatNumber(today.modelCalls)} 次调用`} />
              </div>

              <div className="pgb-subsec"><h4>按日用量</h4></div>
              <Table columns={breakdownColumns(byDay[0])} rows={byDay}
                rowKey={row => row.date || row.day || JSON.stringify(row)}
                emptyTitle="无按日数据" />

              <div className="pgb-subsec"><h4>按模型用量</h4></div>
              <Table columns={breakdownColumns(byModel[0])} rows={byModel}
                rowKey={row => row.model || JSON.stringify(row)}
                emptyTitle="无按模型数据" />

              <div className="pgb-subsec"><h4>最近调用</h4></div>
              <Table
                columns={[
                  { key: 'time', label: '时间', width: 170, render: row => formatTime(row.createdAt) },
                  { key: 'model', label: '模型', ellipsis: true },
                  { key: 'source', label: '来源', ellipsis: true },
                  { key: 'orch', label: '编排', ellipsis: true, render: row => row.orchestration || '—' },
                  { key: 'prompt', label: '输入', align: 'right',
                    render: row => formatNumber(row.promptTokens) },
                  { key: 'completion', label: '输出', align: 'right',
                    render: row => formatNumber(row.completionTokens) },
                  { key: 'total', label: '合计', align: 'right',
                    render: row => formatNumber(row.totalTokens) },
                  { key: 'conv', label: '会话', ellipsis: true,
                    render: row => <span className="mono">{row.conversationId || '—'}</span> }
                ]}
                rows={recent} rowKey={row => row.id || JSON.stringify(row)}
                emptyTitle="无最近调用" />
            </div>
          ) : null}
        </SectionState>
      ) : null}
    </Card>
  );
}

/* ================= 存储清理 ================= */

export function StorageSection() {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const canRead = hasPermission('storage:read');
  const canCleanup = hasPermission('storage:write');
  const canConfig = hasPermission('config:write');
  const meta = useLoader(() => api.get('/storage/meta'), [canRead], { skip: !canRead });
  const status = useLoader(() => api.get('/storage/status'), [canRead], { skip: !canRead });
  const [policyDraft, setPolicyDraft] = useState({});
  const [categoryDraft, setCategoryDraft] = useState({});
  const [busy, setBusy] = useState('');
  const [error, setError] = useState(null);
  const [report, setReport] = useState(null);
  const [reportStale, setReportStale] = useState(false);
  const [confirmCleanup, setConfirmCleanup] = useState(false);
  const [touched, setTouched] = useState(false);
  useDirtyGuard(Object.keys(policyDraft).length > 0 || Object.keys(categoryDraft).length > 0,
    '存储清理策略');

  if (!canRead) return <PermissionGate permission="storage:read" label="查看存储状态" />;
  const locked = !canConfig || Boolean(busy);
  const policy = { ...(meta.data || {}), ...policyDraft };
  const categories = Array.isArray(meta.data?.categories) ? meta.data.categories : [];
  const categoryValue = category => ({
    enabled: category.enabled !== false,
    retention_days: category.retention_days ?? 30,
    ...(categoryDraft[category.key] || {})
  });
  const totals = status.data?.totals || {};
  const fs = status.data?.filesystem || {};
  const statusCategories = Array.isArray(status.data?.categories) ? status.data.categories : [];

  const refresh = async () => {
    setBusy('refresh'); setError(null);
    try { status.setData(await api.get('/storage/status', { refresh: 1 })); }
    catch (err) { setError(err); }
    finally { setBusy(''); }
  };

  const savePolicy = async () => {
    setTouched(true);
    const numbers = {};
    for (const [key, label] of [
      ['interval_minutes', '自动清理间隔'], ['orphan_grace_days', '孤儿宽限天数'],
      ['active_grace_hours', '活跃宽限小时']
    ]) {
      const n = numOr0(policy[key]);
      if (n === null) {
        setError(new Error(`${label}请输入非负整数。`)); focusFirstInvalid(); return;
      }
      numbers[key] = n;
    }
    const categoryPayload = {};
    for (const category of categories) {
      const value = categoryValue(category);
      const retention = numOr0(value.retention_days);
      if (retention === null) {
        setError(new Error(`类别 ${category.label || category.key} 的保留天数须为非负整数。`));
        focusFirstInvalid();
        return;
      }
      categoryPayload[category.key] = { enabled: Boolean(value.enabled), retention_days: retention };
    }
    setBusy('save'); setError(null);
    try {
      await api.put('/config', { storage: {
        auto_clean: Boolean(policy.auto_clean), ...numbers, categories: categoryPayload
      } });
      setPolicyDraft({}); setCategoryDraft({});
      await meta.reload();
      toast.success('存储清理策略已保存');
    } catch (err) { setError(err); }
    finally { setBusy(''); }
  };

  const cleanup = async dryRun => {
    setBusy(dryRun ? 'preview' : 'cleanup'); setError(null); setReport(null);
    setReportStale(false);
    try {
      setReport(await api.post('/storage/cleanup',
        dryRun ? { dry_run: true } : { dry_run: false, confirm: true }));
      if (!dryRun) {
        toast.success('存储清理已执行');
        await status.reload();
      }
    } catch (err) { setError(err); }
    finally { setBusy(''); }
  };

  return (
    <div>
      {error ? <Alert tone="error">{errorMessage(error)}</Alert> : null}
      <SectionState resource={status}>
        <Card title="存储状态" pad
          extra={(
            <Button size="sm" icon="refresh" loading={busy === 'refresh'} onClick={refresh}>
              重新扫描
            </Button>
          )}>
          <div className="stats-grid">
            <Stat label="总占用" value={formatBytes(totals.bytes)} />
            <Stat label="文件/对象数" value={formatNumber(totals.units)} />
            <Stat label="可回收" value={formatBytes(totals.reclaimable_bytes)} />
            <Stat label="可回收数量" value={formatNumber(totals.reclaimable_units)} />
            <Stat label="磁盘可用" value={formatBytes(fs.available)} />
            <Stat label="磁盘已用" value={formatBytes(fs.used_bytes)} />
            <Stat label="Inode 总量" value={formatNumber(fs.inodes_total)} />
            <Stat label="Inode 可用" value={formatNumber(fs.inodes_free)} />
          </div>
          {status.data?.scanned_at ? (
            <p className="muted small">扫描时间：{formatTime(status.data.scanned_at)}</p>
          ) : null}
          <Table
            columns={[
              { key: 'label', label: '类别', ellipsis: true,
                render: row => row.label || row.name || row.key },
              { key: 'root', label: '目录', ellipsis: true,
                render: row => <span className="mono">{row.root || row.path || '—'}</span> },
              { key: 'bytes', label: '占用', align: 'right',
                render: row => formatBytes(row.bytes ?? row.total_bytes ?? row.size) },
              { key: 'units', label: '数量', align: 'right',
                render: row => formatNumber(row.units ?? row.count ?? row.files) },
              { key: 'reclaimable', label: '可回收', align: 'right',
                render: row => formatBytes(row.reclaimable_bytes) },
              { key: 'state', label: '状态', width: 100,
                render: row => (row.missing
                  ? <Tag tone="warning">目录不存在</Tag> : <Tag tone="success">正常</Tag>) }
            ]}
            rows={statusCategories} rowKey={row => row.key || JSON.stringify(row)}
            emptyTitle="无存储类别" />
          {status.data ? <JsonView value={status.data} maxHeight={240} /> : null}
        </Card>
      </SectionState>

      <SectionState resource={meta}>
        <Card title="自动清理策略" pad>
          <Field label="启用自动清理">
            <Switch checked={Boolean(policy.auto_clean)} disabled={locked}
              ariaLabel="启用自动清理"
              label={policy.auto_clean ? '已启用' : '已停用'}
              onChange={v => setPolicyDraft(d => ({ ...d, auto_clean: v }))} />
          </Field>
          <div className="form-grid">
            {[['interval_minutes', '自动清理间隔（分钟）'],
              ['orphan_grace_days', '孤儿文件宽限（天）'],
              ['active_grace_hours', '活跃文件宽限（小时）']].map(([key, label]) => (
              <Field key={key} label={label}
                error={touched && numOr0(policy[key]) === null ? '请输入非负整数。' : undefined}>
                <Input type="number" min="0" step="1" value={policy[key] ?? ''} disabled={locked}
                  invalid={Boolean(touched && numOr0(policy[key]) === null)}
                  onBlur={() => setTouched(true)}
                  onChange={e => {
                    if (report) setReportStale(true);
                    setPolicyDraft(d => ({ ...d, [key]: e.target.value }));
                  }} />
              </Field>
            ))}
          </div>
          <Table
            columns={[
              { key: 'label', label: '清理类别', ellipsis: true,
                render: row => row.label || row.key },
              { key: 'enabled', label: '启用', width: 110,
                render: row => (
                  <Switch checked={categoryValue(row).enabled} disabled={locked}
                    ariaLabel={`启用清理类别 ${row.label || row.key}`}
                    onChange={v => {
                      if (report) setReportStale(true);
                      setCategoryDraft(d => ({
                        ...d, [row.key]: { ...categoryValue(row), enabled: v }
                      }));
                    }} />
                ) },
              { key: 'retention', label: '保留天数', width: 160,
                render: row => (
                  <Input type="number" min="0" step="1" disabled={locked}
                    aria-label={`${row.label || row.key} 保留天数`}
                    invalid={Boolean(touched && numOr0(categoryValue(row).retention_days) === null)}
                    value={categoryValue(row).retention_days}
                    onBlur={() => setTouched(true)}
                    onChange={e => {
                      if (report) setReportStale(true);
                      setCategoryDraft(d => ({
                        ...d, [row.key]: { ...categoryValue(row), retention_days: e.target.value }
                      }));
                    }} />
                ) }
            ]}
            rows={categories} rowKey={row => row.key}
            emptyTitle="无清理类别" />
          <Toolbar>
            <Button variant="primary" loading={busy === 'save'} disabled={locked} onClick={savePolicy}>
              保存清理策略
            </Button>
            {!canConfig ? <span className="muted small">保存策略需要 config:write 权限。</span> : null}
          </Toolbar>
        </Card>
      </SectionState>

      <Card title="立即清理" pad>
        <p className="muted small">
          先预览将要删除的内容，确认无误后再执行。执行清理不可撤销。
        </p>
        <Toolbar>
          <Button loading={busy === 'preview'} disabled={!canCleanup || Boolean(busy)}
            onClick={() => cleanup(true)}>预览可清理内容</Button>
          <Button variant="danger" disabled={!canCleanup || Boolean(busy)}
            onClick={() => setConfirmCleanup(true)}>执行清理</Button>
          {!canCleanup ? <span className="muted small">需要 storage:write 权限。</span> : null}
        </Toolbar>
        {report && reportStale ? (
          <Alert tone="warning">清理策略已修改，下方预览/执行结果可能已过期，请重新预览。</Alert>
        ) : null}
        {report ? (
          <div style={{ marginTop: 14, ...(reportStale ? { opacity: .55 } : {}) }}>
            <Alert tone={report.dry_run ? 'info' : 'success'}>
              {report.dry_run ? '预览完成，未删除任何内容。' : '清理执行完成。'}
              {report.reclaimable_bytes !== undefined
                ? ` 可回收 ${formatBytes(report.reclaimable_bytes)}。` : ''}
              {report.deleted_bytes !== undefined
                ? ` 已释放 ${formatBytes(report.deleted_bytes)}。` : ''}
            </Alert>
            <JsonView value={report} maxHeight={280} />
          </div>
        ) : null}
      </Card>

      <Confirm open={confirmCleanup} onCancel={() => setConfirmCleanup(false)}
        title="执行存储清理"
        message="将按当前策略删除过期内容，不可撤销。建议先预览可清理内容。"
        confirmLabel="执行清理" danger loading={busy === 'cleanup'}
        onConfirm={async () => { await cleanup(false); setConfirmCleanup(false); }} />
    </div>
  );
}

/* ================= 机器人告警 ================= */

const SEVERITY_OPTIONS = [
  { value: 'critical', label: '严重及以上' }, { value: 'high', label: '高危及以上' },
  { value: 'medium', label: '中危及以上' }, { value: 'low', label: '低危及以上' },
  { value: 'info', label: '全部（含提示）' }
];

export function AlertsSection() {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const canVuln = hasPermission('vulnerability:read');
  const bindings = useLoader(() => api.get('/auth/robot-bindings'));
  const subscription = useLoader(
    () => api.get('/vulnerability-alerts/subscription'), [canVuln], { skip: !canVuln });
  const [codes, setCodes] = useState({});
  const [busy, setBusy] = useState('');
  const [error, setError] = useState(null);
  const [unbindTarget, setUnbindTarget] = useState(null);
  const rows = Array.isArray(bindings.data?.bindings) ? bindings.data.bindings : [];
  const sub = subscription.data?.subscription || {};
  const subDraft = subscription.data?._draft;
  const subValue = { enabled: Boolean(sub.enabled), min_severity: sub.min_severity || 'high', ...subDraft };

  const generate = async purpose => {
    setBusy(purpose); setError(null);
    try {
      const payload = purpose === 'alerts'
        ? await api.post('/auth/robot-binding-code', undefined, { query: { purpose: 'alerts' } })
        : await api.post('/auth/robot-binding-code');
      setCodes(prev => ({ ...prev, [purpose]: payload }));
    } catch (err) { setError(err); }
    finally { setBusy(''); }
  };

  const saveSubscription = async patch => {
    setBusy('subscription'); setError(null);
    try {
      const saved = await api.put('/vulnerability-alerts/subscription',
        { enabled: subValue.enabled, min_severity: subValue.min_severity, ...patch });
      subscription.setData({
        ...subscription.data,
        subscription: saved?.subscription || saved
      });
      toast.success('告警订阅已保存');
    } catch (err) { setError(err); }
    finally { setBusy(''); }
  };

  const codeBlock = (purpose, title, hint) => (
    <Card title={title} pad className="pgb-flex-card" style={{ flex: '1 1 280px' }}>
      <p className="muted small">{hint}</p>
      <Button loading={busy === purpose} disabled={Boolean(busy)} onClick={() => generate(purpose)}>
        生成绑定码
      </Button>
      {codes[purpose]?.code ? (
        <div style={{ marginTop: 12 }}>
          <div className="mono" style={{ fontSize: 20, letterSpacing: 2 }}>{codes[purpose].code}</div>
          <p className="muted small">
            {codes[purpose].expires_at
              ? `有效期至 ${formatTime(codes[purpose].expires_at)}。` : ''}
            在机器人中发送该绑定码完成绑定。
          </p>
          <Button size="sm" icon="copy" onClick={async () => {
            try {
              await navigator.clipboard.writeText(codes[purpose].code);
              toast.success('绑定码已复制');
            } catch { toast.error('复制失败，请手动复制'); }
          }}>复制绑定码</Button>
        </div>
      ) : null}
    </Card>
  );

  return (
    <div>
      {error ? <Alert tone="error">{errorMessage(error)}</Alert> : null}
      <div style={{ display: 'flex', gap: 24, flexWrap: 'wrap' }}>
        {codeBlock('full', '完整机器人绑定', '绑定后可在机器人中发起任务并接收通知。')}
        {codeBlock('alerts', '仅告警绑定', '绑定后仅接收漏洞告警，不可发起任务。')}
      </div>

      <Card title="已绑定机器人" pad className="pgb-sec"
        extra={(
          <Button size="sm" icon="refresh" onClick={bindings.reload}>刷新</Button>
        )}>
        <SectionState resource={bindings}>
          {rows.length ? (
            <Table
              columns={[
                { key: 'platform', label: '平台', render: row => row.platform || '机器人' },
                { key: 'hint', label: '账号提示', ellipsis: true,
                  render: row => row.external_user_hint || '—' },
                { key: 'scope', label: '范围', width: 120,
                  render: row => (row.alerts_only
                    ? <Tag tone="warning">仅告警</Tag> : <Tag tone="info">完整绑定</Tag>) }
              ]}
              rows={rows} rowKey={row => row.id}
              actions={row => (
                <Button size="sm" variant="ghost-danger" onClick={() => setUnbindTarget(row)}>
                  解绑
                </Button>
              )}
              emptyTitle="暂无绑定" />
          ) : (
            <Empty title="暂无已绑定机器人" description="生成绑定码后在机器人中发送即可完成绑定。" />
          )}
        </SectionState>
      </Card>

      {canVuln ? (
        <SectionState resource={subscription}>
          <Card title="漏洞告警订阅" pad>
            <Field label="启用漏洞告警">
              <Switch checked={subValue.enabled} disabled={busy === 'subscription'}
                ariaLabel="启用漏洞告警"
                label={subValue.enabled ? '已启用' : '已停用'}
                onChange={v => saveSubscription({ enabled: v })} />
            </Field>
            <Field label="最低告警等级">
              <Select value={subValue.min_severity} style={{ maxWidth: 280 }}
                disabled={busy === 'subscription'}
                options={SEVERITY_OPTIONS}
                onChange={e => saveSubscription({ min_severity: e.target.value })} />
            </Field>
            <Alert tone={subscription.data?.delivery_ready ? 'success' : 'warning'}>
              {subscription.data?.delivery_ready
                ? '告警通道已就绪，新漏洞将按等级推送。'
                : '告警通道未就绪：请先完成机器人绑定，并确认订阅已启用。'}
            </Alert>
          </Card>
        </SectionState>
      ) : (
        <PermissionGate permission="vulnerability:read" label="管理漏洞告警订阅" />
      )}

      <Confirm open={Boolean(unbindTarget)} onCancel={() => setUnbindTarget(null)}
        title="解绑机器人"
        message={`确定解绑 ${unbindTarget?.platform || '该机器人'}`
          + `${unbindTarget?.external_user_hint ? `（${unbindTarget.external_user_hint}）` : ''}？`}
        confirmLabel="解绑" danger loading={busy === 'unbind'}
        onConfirm={async () => {
          setBusy('unbind');
          try {
            await api.del(`/auth/robot-bindings/${encodeURIComponent(unbindTarget.id)}`);
            toast.success('已解绑');
            setUnbindTarget(null);
            await bindings.reload();
          } catch (err) { setError(err); }
          finally { setBusy(''); }
        }} />
    </div>
  );
}

/* ================= 外观 ================= */

const LANG_KEY = 'csai_lang';
const LANGUAGES = [
  { value: 'zh-CN', label: '简体中文' }, { value: 'en-US', label: 'English' },
  { value: 'ru-RU', label: 'Русский' }, { value: 'ar-SA', label: 'العربية' }
];

function applyLanguage(lang) {
  // BUG-31 无语言包时不翻转 RTL 镜像中文界面；只存偏好并广播
  const valid = LANGUAGES.some(l => l.value === lang) ? lang : 'zh-CN';
  try { localStorage.setItem(LANG_KEY, valid); } catch { /* ignore */ }
  document.documentElement.lang = valid;
  document.dir = 'ltr';
  window.dispatchEvent(new CustomEvent('csai:languagechange', { detail: { lang: valid } }));
  return valid;
}

export function AppearanceSection() {
  const { preference: theme, setPreference: setTheme } = useTheme();
  const [lang, setLang] = useState(() => {
    try {
      const stored = localStorage.getItem(LANG_KEY) || 'zh-CN';
      return LANGUAGES.some(l => l.value === stored) ? stored : 'zh-CN'; // BUG-31 旧值校验
    } catch { return 'zh-CN'; }
  });

  return (
    <Card title="外观" pad>
      <div className="form-grid">
        <Field label="主题" hint="跟随系统时按系统深浅色自动切换，偏好保存在本机浏览器。">
          <Select value={theme}
            options={THEME_OPTIONS}
            onChange={e => setTheme(e.target.value)} />
        </Field>
        <Field label="界面语言" hint="语言包未接入前界面仍为简体中文，偏好保存在本机浏览器。">
          <Select value={lang} options={LANGUAGES}
            onChange={e => setLang(applyLanguage(e.target.value))} />
        </Field>
      </div>
      <Alert tone="info">
        当前重写界面文案为简体中文；语言偏好会保存并广播 languagechange 事件，
        供后续多语言包接入。主题偏好会写入页面标记，深色配色由设计系统令牌统一覆盖。
      </Alert>
      <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
        <Tag>主题：{{ system: '跟随系统', light: '浅色', dark: '深色' }[theme]}</Tag>
        <Tag>语言：{LANGUAGES.find(l => l.value === lang)?.label || lang}</Tag>
        <Tag>偏好保存在本机浏览器</Tag>
      </div>
    </Card>
  );
}
