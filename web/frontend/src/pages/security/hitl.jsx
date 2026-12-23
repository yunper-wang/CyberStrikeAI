import { useCallback, useEffect, useRef, useState } from 'react';
import { api, errorMessage } from '../../lib/http.js';
import { navigate, patchQuery } from '../../lib/router.js';
import {
  displayValue, formatNumber, formatRelative, formatTime
} from '../../lib/format.js';
import {
  Alert, Button, Card, Confirm, Drawer, Empty, ErrorState, Field, Input,
  JsonView, SearchInput, Select, SkeletonRows, Table, Tag, Textarea,
  Toolbar, useToast
} from '../../components/ui.jsx';
import { HitlCard } from '../chat/blocks.jsx';

/**
 * 人工审核（HITL）：待审批 / 策略 / 白名单 / 日志。
 * 端点照契约盘点 /hitl 域；深链接 ?id=（日志）&conv=（会话配置）。
 */

export const HITL_MODE_LABELS = {
  off: '关闭', approval: '审批模式', review_edit: '审查编辑模式'
};
export const REVIEWER_LABELS = {
  human: '人工', audit_agent: '审计智能体', system: '系统', manual: '手动录入'
};

function listOf(payload, ...keys) {
  if (Array.isArray(payload)) return payload;
  for (const key of keys) if (Array.isArray(payload?.[key])) return payload[key];
  return [];
}

function useLoad(fetcher, deps) {
  const [state, setState] = useState({ loading: true, data: null, error: null });
  const seqRef = useRef(0);
  const fetcherRef = useRef(fetcher);
  fetcherRef.current = fetcher;
  const reload = useCallback(async (silent = false) => {
    const seq = ++seqRef.current;
    if (!silent) setState(prev => ({ ...prev, loading: true }));
    try {
      const data = await fetcherRef.current();
      if (seq === seqRef.current) setState({ loading: false, data, error: null });
      return data;
    } catch (err) {
      if (seq === seqRef.current) {
        setState(prev => ({ loading: false, data: prev.data, error: err }));
      }
      return null;
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, deps);
  useEffect(() => { reload(); }, [reload]);
  return { ...state, reload };
}

function Section({ title, extra, loading, error, empty, emptyTitle, emptyDescription, emptyAction, onRetry, children }) {
  return (
    <Card title={title} pad extra={extra}>
      {loading && empty ? <SkeletonRows rows={4} />
        : error && empty ? <ErrorState error={error} onRetry={onRetry} />
          : empty ? <Empty title={emptyTitle} description={emptyDescription} action={emptyAction} />
            : (
              <>
                {error ? (
                  <div style={{ marginBottom: 10 }}>
                    <Alert tone="warning"
                      action={<Button size="sm" icon="refresh" onClick={onRetry}>重试</Button>}>
                      刷新失败，当前展示上次数据：{errorMessage(error)}
                    </Alert>
                  </div>
                ) : null}
                {children}
              </>
            )}
    </Card>
  );
}

/* ================= 待审批 ================= */
function PendingPanel({ canWrite }) {
  const [page, setPage] = useState(1);
  const [search, setSearch] = useState('');
  const [appliedSearch, setAppliedSearch] = useState('');
  const { data, loading, error, reload } = useLoad(
    () => api.get('/hitl/pending',
      { page, pageSize: 20, q: appliedSearch || undefined }),
    [page, appliedSearch]);
  const rows = listOf(data, 'items', 'pending', 'list');
  const total = data?.total ?? rows.length;

  useEffect(() => {
    const timer = setInterval(() => { if (!document.hidden) reload(true); }, 15000); // BUG-44
    return () => clearInterval(timer);
  }, [reload]);
  const clearSearch = () => { setSearch(''); setAppliedSearch(''); setPage(1); };

  return (
    <Section title={`待审批（${formatNumber(total)}）`}
      extra={<Button size="sm" icon="refresh" loading={loading} onClick={() => reload()}>刷新</Button>}
      loading={loading} error={rows.length ? error : null} empty={false} onRetry={reload}>
      <Toolbar>
        <SearchInput value={search} placeholder="搜索工具或会话…"
          onChange={setSearch}
          onSubmit={v => { setAppliedSearch(v.trim()); setPage(1); }} />
        <Button icon="search"
          onClick={() => { setAppliedSearch(search.trim()); setPage(1); }}>搜索</Button>
        {appliedSearch ? (
          <Button size="sm" variant="text" onClick={clearSearch}>清除筛选</Button>
        ) : null}
        <Toolbar.Spacer />
        <span className="muted small">每 15 秒自动刷新</span>
      </Toolbar>
      {loading && !rows.length ? <SkeletonRows rows={4} />
        : error && !rows.length ? <ErrorState error={error} onRetry={() => reload()} />
          : !rows.length ? (
            <Empty title={appliedSearch ? '没有符合条件的结果' : '暂无待审批项'}
              description={appliedSearch
                ? '当前搜索下没有待审批项，可清除搜索后查看全部。'
                : '敏感工具调用被拦截后会出现在这里等待裁决。'}
              action={appliedSearch
                ? <Button size="sm" onClick={clearSearch}>清除筛选</Button> : null} />
          ) : null}
      {rows.map(item => (
        <div key={item.id || item.interruptId} style={{ maxWidth: 920 }}>
          {item.conversationId ? (
            <Button variant="text" size="sm"
              onClick={() => navigate('chat', { conversation: item.conversationId })}>
              查看所属会话 →
            </Button>
          ) : null}
          <HitlCard item={item} canDecide={canWrite} onDone={reload} />
        </div>
      ))}
      <Toolbar>
        <span className="muted small">共 {formatNumber(total)} 条 · 第 {formatNumber(page)} 页</span>
        <Toolbar.Spacer />
        <Button size="sm" disabled={page <= 1} onClick={() => setPage(p => p - 1)}>
          上一页
        </Button>
        <Button size="sm" disabled={page * 20 >= total}
          onClick={() => setPage(p => p + 1)}>下一页</Button>
      </Toolbar>
    </Section>
  );
}

/* ================= 策略 ================= */
function StrategyPanel({ canWrite, convId }) {
  const toast = useToast();
  const [mode, setMode] = useState('off');
  const [reviewer, setReviewer] = useState('human');
  const [timeoutSeconds, setTimeoutSeconds] = useState(0);
  const [approvalPrompt, setApprovalPrompt] = useState('');
  const [reviewPrompt, setReviewPrompt] = useState('');
  const [saving, setSaving] = useState('');
  const [convConfig, setConvConfig] = useState(null);
  const [convInput, setConvInput] = useState(convId || '');

  const config = useLoad(() => api.get('/hitl/default-config'), []);
  const strategy = useLoad(() => api.get('/hitl/audit-strategy'), []);
  const [savedStrategy, setSavedStrategy] = useState(null);
  const [savedPrompts, setSavedPrompts] = useState(null);

  useEffect(() => {
    const c = config.data?.config || config.data;
    if (!c) return;
    setMode(['off', 'approval', 'review_edit'].includes(c.mode)
      ? c.mode : (c.enabled ? 'approval' : 'off'));
    if (c.reviewer || c.defaultReviewer) {
      setReviewer((c.reviewer || c.defaultReviewer) === 'audit_agent'
        ? 'audit_agent' : 'human');
    }
    setTimeoutSeconds(Number(c.timeoutSeconds) || 0);
    setSavedStrategy({
      mode: ['off', 'approval', 'review_edit'].includes(c.mode)
        ? c.mode : (c.enabled ? 'approval' : 'off'),
      reviewer: (c.reviewer || c.defaultReviewer) === 'audit_agent'
        ? 'audit_agent' : 'human',
      timeoutSeconds: Number(c.timeoutSeconds) || 0
    });
  }, [config.data]);

  useEffect(() => {
    if (!strategy.data) return;
    setApprovalPrompt(strategy.data.auditAgentPrompt || '');
    setReviewPrompt(strategy.data.auditAgentPromptReviewEdit || '');
    setSavedPrompts({
      approval: strategy.data.auditAgentPrompt || '',
      review: strategy.data.auditAgentPromptReviewEdit || ''
    });
  }, [strategy.data]);

  const loadConvConfig = useCallback(async target => {
    if (!target) { setConvConfig(null); return; }
    try {
      const payload = await api.get(`/hitl/config/${encodeURIComponent(target)}`);
      setConvConfig(payload?.config || payload);
    } catch (err) {
      toast.error(errorMessage(err, '加载会话审核配置失败'));
      setConvConfig(null);
    }
  }, [toast]);

  useEffect(() => { if (convId) loadConvConfig(convId); }, [convId, loadConvConfig]);

  const saveDefault = async () => {
    setSaving('default');
    try {
      const payload = await api.put('/hitl/default-config', {
        mode, reviewer,
        timeoutSeconds: Math.max(0, Number(timeoutSeconds) || 0)
      });
      await api.put('/hitl/default-reviewer', { reviewer });
      if (payload?.defaultReviewer) {
        setReviewer(payload.defaultReviewer === 'audit_agent' ? 'audit_agent' : 'human');
      }
      toast.success('已保存默认审核策略');
      config.reload();
    } catch (err) {
      toast.error(errorMessage(err, '保存默认策略失败'));
    } finally {
      setSaving('');
    }
  };

  const saveStrategy = async () => {
    setSaving('strategy');
    try {
      await api.put('/hitl/audit-strategy', {
        auditAgentPrompt: approvalPrompt,
        auditAgentPromptReviewEdit: reviewPrompt
      });
      toast.success('已保存审计智能体提示词');
      strategy.reload();
    } catch (err) {
      toast.error(errorMessage(err, '保存审计策略失败'));
    } finally {
      setSaving('');
    }
  };

  const strategyDirty = Boolean(savedStrategy) && (
    savedStrategy.mode !== mode || savedStrategy.reviewer !== reviewer
    || savedStrategy.timeoutSeconds !== (Number(timeoutSeconds) || 0));
  const promptsDirty = Boolean(savedPrompts) && (
    savedPrompts.approval !== approvalPrompt || savedPrompts.review !== reviewPrompt);
  const engine = [config.data?.auditBackend || strategy.data?.auditBackend,
    config.data?.auditModel || strategy.data?.auditModel].filter(Boolean).join(' · ');

  return (
    <div className="grid" style={{ alignContent: 'start' }}>
      <Section title="默认审核策略"
        loading={config.loading} error={config.error} empty={!config.data}
        onRetry={config.reload} emptyTitle="暂无默认策略"
        emptyDescription="默认策略加载后可在此调整。">
        <div className="form-grid">
          <Field label="审核模式"
            hint={{ off: '不拦截工具调用', approval: '只裁决通过/拒绝', review_edit: '可收窄参数后放行' }[mode]}>
            <Select value={mode} disabled={!canWrite}
              options={Object.entries(HITL_MODE_LABELS)
                .map(([value, label]) => ({ value, label }))}
              onChange={e => setMode(e.target.value)} />
          </Field>
          <Field label="默认审核方">
            <Select value={reviewer} disabled={!canWrite}
              options={[{ value: 'human', label: '人工' },
                { value: 'audit_agent', label: '审计智能体' }]}
              onChange={e => setReviewer(e.target.value)} />
          </Field>
          <Field label="审核超时（秒，0 不超时）">
            <Input type="number" min="0" value={timeoutSeconds} disabled={!canWrite}
              onChange={e => setTimeoutSeconds(e.target.value)} />
          </Field>
          <Field label="审计引擎">
            <Input value={engine || '未配置'} disabled readOnly />
          </Field>
        </div>
        <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', alignItems: 'center' }}>
          <Button variant="primary" loading={saving === 'default'}
            disabled={!canWrite || !strategyDirty}
            onClick={saveDefault}>保存默认策略</Button>
          {canWrite && !strategyDirty
            ? <span className="muted small">无未保存修改</span> : null}
          {!canWrite ? <span className="muted small">无审核写入权限（hitl:write），只读展示</span> : null}
        </div>
      </Section>

      <Section title="审计智能体提示词"
        loading={strategy.loading} error={strategy.error} empty={!strategy.data}
        onRetry={strategy.reload} emptyTitle="暂无审计策略"
        emptyDescription="审计智能体提示词加载后可在此调整。">
        <Field label={`审批模式提示词${strategy.data?.auditAgentPromptCustom ? '（已自定义）' : ''}`}>
          <Textarea rows={4} value={approvalPrompt} disabled={!canWrite}
            onChange={e => setApprovalPrompt(e.target.value)} />
        </Field>
        <Field label={`审查编辑模式提示词${strategy.data?.auditAgentPromptReviewEditCustom ? '（已自定义）' : ''}`}>
          <Textarea rows={4} value={reviewPrompt} disabled={!canWrite}
            onChange={e => setReviewPrompt(e.target.value)} />
        </Field>
        <div style={{ display: 'flex', gap: 8, alignItems: 'center' }}>
          <Button variant="primary" loading={saving === 'strategy'}
            disabled={!canWrite || !promptsDirty}
            onClick={saveStrategy}>保存提示词</Button>
          {canWrite && !promptsDirty
            ? <span className="muted small">无未保存修改</span> : null}
        </div>
      </Section>

      <Card title="会话级配置查询" pad>
        <Toolbar>
          <Input value={convInput} placeholder="会话 ID" style={{ width: 280 }}
            onChange={e => setConvInput(e.target.value)} />
          <Button icon="search" disabled={!convInput.trim()}
            onClick={() => {
              patchQuery({ conv: convInput.trim() });
              loadConvConfig(convInput.trim());
            }}>查询</Button>
          {convInput ? (
            <Button onClick={() => navigate('chat', { conversation: convInput.trim() })}>
              打开会话
            </Button>
          ) : null}
        </Toolbar>
        {convConfig ? (
          <dl className="kv">
            {[
              ['模式', HITL_MODE_LABELS[convConfig.mode] || (convConfig.mode ? '未知模式' : undefined)],
              ['审核方', REVIEWER_LABELS[convConfig.reviewer] || (convConfig.reviewer ? '未知审核方' : undefined)],
              ['超时（秒）', convConfig.timeoutSeconds],
              ['敏感工具', Array.isArray(convConfig.sensitiveTools)
                ? convConfig.sensitiveTools.join('、') : convConfig.sensitiveTools],
              ['全局模式', HITL_MODE_LABELS[convConfig.defaultMode] || (convConfig.defaultMode ? '未知模式' : undefined)],
              ['全局审核方', REVIEWER_LABELS[convConfig.defaultReviewer] || (convConfig.defaultReviewer ? '未知审核方' : undefined)]
            ].map(([label, value]) => (
              <div key={label} style={{ display: 'contents' }}>
                <dt>{label}</dt><dd>{displayValue(value)}</dd>
              </div>
            ))}
          </dl>
        ) : (
          <p className="muted small" style={{ margin: 0 }}>
            输入会话 ID 查看其审核配置；会话级配置在对话页保存。
          </p>
        )}
      </Card>
    </div>
  );
}

/* ================= 白名单 ================= */
function WhitelistPanel({ canWrite }) {
  const toast = useToast();
  const [text, setText] = useState('');
  const [appendText, setAppendText] = useState('');
  const [saving, setSaving] = useState('');
  const [confirmSaveAll, setConfirmSaveAll] = useState(false);
  const { data, loading, error, reload } = useLoad(
    () => api.get('/hitl/tool-whitelist'), []);

  useEffect(() => {
    if (data) setText((data.toolWhitelist || []).join('\n'));
  }, [data]);

  const parseTokens = value => [...new Set(
    value.split(/[\s,，;；]+/).map(s => s.trim()).filter(Boolean))];

  const saveAll = async () => {
    setSaving('all');
    try {
      const tokens = parseTokens(text);
      const payload = await api.put('/hitl/tool-whitelist', { toolWhitelist: tokens });
      setText((payload?.toolWhitelist || tokens).join('\n'));
      toast.success('白名单已保存（整表替换）');
      reload();
    } catch (err) {
      toast.error(errorMessage(err, '保存白名单失败'));
    } finally {
      setSaving('');
    }
  };
  const append = async () => {
    const tokens = parseTokens(appendText);
    if (!tokens.length) return;
    setSaving('append');
    try {
      await api.post('/hitl/tool-whitelist', { sensitiveTools: tokens });
      toast.success('已合并追加到白名单');
      setAppendText('');
      reload();
    } catch (err) {
      toast.error(errorMessage(err, '追加白名单失败'));
    } finally {
      setSaving('');
    }
  };

  const merged = data?.hitlGlobalWhitelistMerged || data?.hitlGlobalToolWhitelist || [];
  return (
    <Section title="免审批工具白名单"
      loading={loading} error={error} empty={!data} onRetry={reload}
      emptyTitle="暂无白名单数据" emptyDescription="白名单加载后可在此维护。">
      <p className="muted small" style={{ marginTop: 0 }}>
        每行一个或逗号分隔；保存后写入全局白名单并立即生效。
        {data?.defaultReviewer
          ? ` 默认审核方：${REVIEWER_LABELS[data.defaultReviewer] || '未知审核方'}。`
          : ''}
      </p>
      <Field label="白名单工具（整表）">
        <Textarea code rows={8} value={text} disabled={!canWrite}
          placeholder={'例如：\nweb_search\nread_file'}
          onChange={e => setText(e.target.value)} />
      </Field>
      <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', marginBottom: 16, alignItems: 'center' }}>
        <Button variant="primary" loading={saving === 'all'}
          disabled={!canWrite || text === (data?.toolWhitelist || []).join('\n')}
          onClick={() => setConfirmSaveAll(true)}>保存白名单（整表替换）</Button>
        <span className="muted small">当前 {formatNumber(parseTokens(text).length)} 个工具</span>
        {canWrite && text === (data?.toolWhitelist || []).join('\n')
          ? <span className="muted small">无未保存修改</span> : null}
      </div>
      <Field label="合并追加（不覆盖现有）">
        <Input value={appendText} disabled={!canWrite}
          placeholder="输入要追加的工具名，逗号分隔"
          onChange={e => setAppendText(e.target.value)} />
      </Field>
      <Button loading={saving === 'append'} disabled={!canWrite || !appendText.trim()}
        onClick={append}>合并追加</Button>
      <Confirm open={confirmSaveAll} title="整表替换白名单" danger
        confirmLabel="确认替换" loading={saving === 'all'}
        message={`确定用当前 ${formatNumber(parseTokens(text).length)} 个工具整表替换免审批白名单吗？被移除的工具将恢复人工审批。`}
        onConfirm={async () => { await saveAll(); setConfirmSaveAll(false); }}
        onCancel={() => setConfirmSaveAll(false)} />
      {merged.length ? (
        <>
          <h4 style={{ margin: '18px 0 8px' }}>生效中的全局白名单（{formatNumber(merged.length)}）</h4>
          <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap' }}>
            {merged.map(tool => <Tag key={tool}>{tool}</Tag>)}
          </div>
        </>
      ) : null}
    </Section>
  );
}

/* ================= 日志 ================= */
function LogsPanel({ canWrite, initialLogId }) {
  const toast = useToast();
  const [page, setPage] = useState(1);
  const [decision, setDecision] = useState('');
  const [reviewer, setReviewer] = useState('');
  const [selected, setSelected] = useState(new Set());
  const [detail, setDetail] = useState(null);
  const [confirmClear, setConfirmClear] = useState('');
  const [busy, setBusy] = useState(false);

  const query = {};
  if (decision) query.decision = decision;
  if (reviewer) query.reviewer = reviewer;
  const { data, loading, error, reload } = useLoad(
    () => api.get('/hitl/logs', { page, pageSize: 20, ...query }),
    [page, decision, reviewer]);
  const rows = listOf(data, 'items', 'logs', 'list');
  const total = data?.total ?? rows.length;

  const openDetail = useCallback(async rowOrId => {
    const logId = typeof rowOrId === 'object' ? rowOrId.id : rowOrId;
    if (typeof rowOrId === 'object') setDetail(rowOrId);
    try {
      const payload = await api.get(`/hitl/logs/${encodeURIComponent(logId)}`);
      setDetail({ ...(typeof rowOrId === 'object' ? rowOrId : {}),
        ...(payload?.log || payload) });
    } catch (err) {
      if (typeof rowOrId !== 'object') toast.error(errorMessage(err, '加载日志详情失败'));
    }
  }, [toast]);

  useEffect(() => {
    if (initialLogId) openDetail(initialLogId);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [initialLogId]);

  const deleteLogs = async mode => {
    setBusy(true);
    try {
      if (mode === 'all') {
        await api.del('/hitl/logs', { query, body: { all: true } });
      } else {
        await api.del('/hitl/logs', { body: { ids: [...selected] } });
      }
      toast.success('已删除审核日志');
      setSelected(new Set());
      setConfirmClear('');
      reload();
    } catch (err) {
      toast.error(errorMessage(err, '删除日志失败'));
    } finally {
      setBusy(false);
    }
  };

  const decisionTag = value => {
    if (value === 'approve') return <Tag tone="success">批准</Tag>;
    if (value === 'reject') return <Tag tone="danger">拒绝</Tag>;
    return <Tag>{value ? '未知裁决' : '—'}</Tag>;
  };
  const hasLogFilter = Boolean(decision || reviewer);
  const clearLogFilters = () => {
    setDecision(''); setReviewer(''); setPage(1); setSelected(new Set());
  };

  return (
    <Section title={`审核日志（${formatNumber(total)}）`}
      extra={data?.retentionDays !== undefined ? (
        <span className="muted small">保留 {formatNumber(data.retentionDays)} 天</span>
      ) : null}
      loading={loading} error={rows.length ? error : null} empty={false} onRetry={reload}>
      <Toolbar>
        <Select value={decision} aria-label="裁决结果" style={{ width: 140 }}
          options={[{ value: '', label: '全部裁决' },
            { value: 'approve', label: '批准' }, { value: 'reject', label: '拒绝' }]}
          onChange={e => { setDecision(e.target.value); setPage(1); setSelected(new Set()); }} />
        <Select value={reviewer} aria-label="审核方" style={{ width: 160 }}
          options={[{ value: '', label: '全部审核方' },
            ...Object.entries(REVIEWER_LABELS)
              .map(([value, label]) => ({ value, label }))]}
          onChange={e => { setReviewer(e.target.value); setPage(1); setSelected(new Set()); }} />
        {hasLogFilter ? (
          <Button size="sm" variant="text" onClick={clearLogFilters}>清除筛选</Button>
        ) : null}
        <Toolbar.Spacer />
        {canWrite && selected.size ? (
          <Button variant="danger" icon="trash" onClick={() => setConfirmClear('selected')}>
            删除所选（{formatNumber(selected.size)}）
          </Button>
        ) : null}
        {canWrite ? (
          <Button variant="danger" onClick={() => setConfirmClear('all')}>
            清空当前筛选
          </Button>
        ) : null}
        <Button icon="refresh" loading={loading} onClick={() => reload()}>刷新</Button>
      </Toolbar>
      {loading && !rows.length ? <SkeletonRows rows={4} />
        : error && !rows.length ? <ErrorState error={error} onRetry={() => reload()} />
          : !rows.length ? (
            <Empty title={hasLogFilter ? '没有符合条件的结果' : '暂无审核日志'}
              description={hasLogFilter
                ? '当前裁决/审核方筛选下没有日志。' : '审批裁决记录会出现在这里。'}
              action={hasLogFilter
                ? <Button size="sm" onClick={clearLogFilters}>清除筛选</Button> : null} />
          ) : (
      <Table sortable={false} rows={rows} rowKey={row => row.id}
        columns={[
          {
            key: 'toolName', label: '工具', ellipsis: true,
            title: row => row.toolName || row.tool_name || row.tool || '',
            render: row => row.toolName || row.tool_name || row.tool || '—'
          },
          { key: 'decision', label: '裁决', width: 90, render: row => decisionTag(row.decision) },
          {
            key: 'reviewer', label: '审核方', width: 150,
            render: row => (
              <span>
                {REVIEWER_LABELS[row.reviewer] || (row.reviewer ? '未知审核方' : '—')}
                {row.auditBackend ? (
                  <span className="muted small" style={{ display: 'block' }}>
                    {[row.auditBackend, row.auditModel].filter(Boolean).join(' · ')}
                  </span>
                ) : null}
              </span>
            )
          },
          {
            key: 'mode', label: '模式', width: 120,
            render: row => HITL_MODE_LABELS[row.mode] || (row.mode ? '未知模式' : '—')
          },
          {
            key: 'comment', label: '备注', ellipsis: true,
            title: row => row.comment || row.reason || '',
            render: row => row.comment || row.reason || '—'
          },
          {
            key: 'createdAt', label: '时间', width: 160,
            render: row => (
              <span title={formatTime(row.createdAt || row.created_at, { seconds: true })}>
                {formatRelative(row.createdAt || row.created_at)}
              </span>
            )
          }
        ]}
        selection={canWrite ? {
          selected,
          onToggle: (row, checked) => setSelected(prev => {
            const next = new Set(prev);
            if (checked) next.add(row.id); else next.delete(row.id);
            return next;
          }),
          onToggleAll: checked => setSelected(
            checked ? new Set(rows.map(r => r.id)) : new Set())
        } : undefined}
        actions={row => (
          <>
            <Button variant="text" size="sm" onClick={() => openDetail(row)}>详情</Button>
            {row.conversationId ? (
              <Button variant="text" size="sm"
                onClick={() => navigate('chat', { conversation: row.conversationId })}>
                会话
              </Button>
            ) : null}
          </>
        )} />
          )}
      <Toolbar>
        <span className="muted small">共 {formatNumber(total)} 条 · 第 {formatNumber(page)} 页</span>
        <Toolbar.Spacer />
        <Button size="sm" disabled={page <= 1} onClick={() => { setPage(p => p - 1); setSelected(new Set()); }}>
          上一页
        </Button>
        <Button size="sm" disabled={page * 20 >= total}
          onClick={() => { setPage(p => p + 1); setSelected(new Set()); }}>下一页</Button>
      </Toolbar>

      <Drawer open={Boolean(detail)} wide title="审核日志详情"
        onClose={() => setDetail(null)}>
        {detail ? (
          <div style={{ minWidth: 0 }}>
            <dl className="kv">
              {[
                ['工具', detail.toolName || detail.tool_name],
                ['裁决', detail.decision === 'approve' ? '批准'
                  : detail.decision === 'reject' ? '拒绝' : detail.decision ? '未知裁决' : undefined],
                ['审核方', REVIEWER_LABELS[detail.reviewer] || (detail.reviewer ? '未知审核方' : undefined)],
                ['模式', HITL_MODE_LABELS[detail.mode] || (detail.mode ? '未知模式' : undefined)],
                ['审计引擎', [detail.auditBackend, detail.auditModel]
                  .filter(Boolean).join(' · ')],
                ['备注', detail.comment],
                ['时间', formatTime(detail.createdAt || detail.created_at, { seconds: true })]
              ].map(([label, value]) => (
                <div key={label} style={{ display: 'contents' }}>
                  <dt>{label}</dt><dd>{displayValue(value)}</dd>
                </div>
              ))}
            </dl>
            <h4 style={{ margin: '16px 0 8px' }}>原始数据</h4>
            <JsonView value={detail} maxHeight={380} />
          </div>
        ) : null}
      </Drawer>
      <Confirm open={Boolean(confirmClear)} title="删除审核日志" danger
        confirmLabel="删除" loading={busy}
        message={confirmClear === 'all'
          ? '确定清空当前筛选条件下的全部审核日志吗？此操作不可恢复。'
          : `确定删除所选 ${formatNumber(selected.size)} 条审核日志吗？此操作不可恢复。`}
        onConfirm={() => deleteLogs(confirmClear)}
        onCancel={() => setConfirmClear('')} />
    </Section>
  );
}

export default function HitlPanel({ canWrite, query }) {
  return (
    <div className="grid" style={{ alignContent: 'start' }}>
      <PendingPanel canWrite={canWrite} />
      <StrategyPanel canWrite={canWrite} convId={query.conv || ''} />
      <WhitelistPanel canWrite={canWrite} />
      <LogsPanel canWrite={canWrite} initialLogId={query.id || ''} />
    </div>
  );
}
