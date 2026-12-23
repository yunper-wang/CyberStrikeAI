import { useMemo, useState } from 'react';
import { api, errorMessage } from '../../lib/http.js';
import { formatNumber, formatTime } from '../../lib/format.js';
import {
  Alert, Button, Card, Checkbox, Drawer, Empty, ErrorState, Field, Input,
  SearchInput, Select, SkeletonRows, Stat, Tag, Textarea, useToast
} from '../../components/ui.jsx';
import { useResource } from './shared.jsx';
import {
  ACCEPT_MODES, ACTION_LABELS, ORDER_STATUSES, PRIORITIES, SOURCE_KINDS,
  acceptModeLabel, allowedActions, filterOrders, groupByStatus, lineageSteps,
  budgetText, parseDispatchers, priorityMeta, sourceKindLabel, statusMeta,
  validateOrderForm, validatePolicyForm
} from './work-orders.js';

/**
 * 挖洞工单（项目详情页签，编排模式借鉴）：
 * - 意图/逻辑用例/事实/漏洞/任务/深度测评转工单，状态机
 *   待批准→待执行→执行中→待复核→完成（可拒绝），非法流转后端拒绝；
 * - Router 分派 worker 角色/智能体，开始执行登记独立会话；
 * - 派任务授权名单 + accept 模式（仅记录/需批准/自动执行），
 *   主动建议恒待批准，不自动攻击真实目标；
 * - 看板按状态列，筛选状态/角色/来源，批量批准/拒绝，详情血缘。
 * 工单为新增编排入口，不复活任何旧入口名。
 */
const enc = encodeURIComponent;

export default function WorkOrdersPanel({ projectId, canWrite }) {
  const toast = useToast();
  const overview = useResource(
    () => api.get(`/projects/${enc(projectId)}/work-orders`), [projectId]);
  const agents = useResource(
    () => api.get('/multi-agent/markdown-agents').catch(() => ({ agents: [] })), []);
  const data = overview.data;
  const [drawer, setDrawer] = useState(null);
  const [busy, setBusy] = useState('');
  const [filters, setFilters] = useState({
    status: '', worker_role: '', source_kind: '', keyword: '', proactive_only: false
  });
  const [selected, setSelected] = useState([]);
  const [bulkNote, setBulkNote] = useState('');

  const act = async (key, fn, success) => {
    setBusy(key);
    try {
      const result = await fn();
      await overview.reload(true);
      if (success) toast.success(success);
      return result;
    } catch (err) {
      toast.error(errorMessage(err));
      return null;
    } finally {
      setBusy('');
    }
  };

  const orders = useMemo(
    () => filterOrders(data?.orders || [], filters), [data, filters]);
  const groups = useMemo(() => groupByStatus(orders), [orders]);

  if (overview.loading && !data) {
    return <Card pad><SkeletonRows rows={8} /></Card>;
  }
  if (overview.error && !data) {
    return (
      <Card>
        <ErrorState error={overview.error} onRetry={() => overview.reload()}
          title="挖洞工单数据加载失败" />
        <p className="muted small">
          后端重建后该接口才可用；加载失败不代表无工单，此处不伪造数据。
        </p>
      </Card>
    );
  }

  const counts = data?.counts || {};
  const policy = data?.policy || {};
  const roles = data?.worker_roles || [];
  const roleLabel = value => roles.find(r => r.value === value)?.label || value || '通用';
  const toggleSelect = id => setSelected(prev =>
    prev.includes(id) ? prev.filter(x => x !== id) : [...prev, id]);

  const bulk = async action => {
    if (!selected.length) {
      toast.error('请先勾选待批准工单');
      return;
    }
    if (action === 'reject' && !bulkNote.trim()) {
      toast.error('批量拒绝必须填写理由');
      return;
    }
    const result = await act(`bulk-${action}`, () => api.post(
      `/projects/${enc(projectId)}/work-orders/bulk`,
      { order_ids: selected, action, note: bulkNote.trim() }));
    if (result?.bulk) {
      const { succeeded = [], failed = [] } = result.bulk;
      if (failed.length) {
        toast.error(`批量${action === 'approve' ? '批准' : '拒绝'}：成功 ${succeeded.length}，失败 ${failed.length}（${failed[0]?.error || '见工单状态'}）`);
      } else {
        toast.success(`批量${action === 'approve' ? '批准' : '拒绝'}成功 ${succeeded.length} 张`);
      }
      setSelected([]);
      setBulkNote('');
    }
  };

  const suggestions = async () => {
    const result = await act('suggestions', () => api.post(
      `/projects/${enc(projectId)}/work-orders/suggestions`, {}));
    if (result?.suggestions) {
      toast.success(`主动建议生成 ${result.suggestions.created} 张待批准工单（已存在跳过 ${result.suggestions.skipped_existing}），不自动执行`);
    }
  };

  return (
    <div className="pg-workorders">
      <style>{`.pg-workorders section.card{margin-bottom:22px}
.pg-workorders .board{display:grid;grid-template-columns:repeat(6,minmax(190px,1fr));gap:12px;overflow-x:auto;padding-bottom:6px}
.pg-workorders .board-col{min-width:190px}
.pg-workorders .board-head{display:flex;align-items:center;gap:8px;padding:6px 2px 10px;border-bottom:1px solid var(--hairline-2);margin-bottom:10px}
.pg-workorders .ticket{padding:10px 12px;border:1px solid var(--hairline-2);border-radius:12px;margin-bottom:10px;background:var(--surface)}
.pg-workorders .ticket:hover{border-color:var(--hairline)}
.pg-workorders .ticket-title{font-weight:600;line-height:1.45;cursor:pointer}
.pg-workorders .ticket-title:hover{color:var(--brand)}
.pg-workorders .meta{display:flex;gap:6px;flex-wrap:wrap;margin-top:8px}
.pg-workorders .subline{margin:4px 0 0;display:block}
.pg-workorders .toolbar-row{display:flex;gap:8px;flex-wrap:wrap;align-items:center;margin-bottom:14px}
.pg-workorders .toolbar-row .select,.pg-workorders .toolbar-row .input{border-radius:var(--radius-pill);min-height:34px}
.pg-workorders .toolbar-row .select{width:auto;min-width:132px;flex:0 1 auto}
.pg-workorders .toolbar-row .search-input{flex:0 1 280px}
.pg-workorders .grow{flex:1;min-width:200px}
.pg-workorders .kv-row{display:flex;gap:10px;padding:7px 0;border-bottom:1px solid var(--hairline-2)}
.pg-workorders .kv-key{min-width:96px;color:var(--muted)}
@media (max-width:1100px){.pg-workorders .board{grid-template-columns:repeat(3,minmax(190px,1fr))}}
@media (max-width:640px){.pg-workorders .board{grid-template-columns:1fr}}`}</style>

      <div className="grid grid-stats" style={{ marginBottom: 16 }}>
        <Stat label="待批准" icon="checklist"
          value={formatNumber(counts.pending_approval ?? 0)}
          sub={`主动建议恒待批准 · accept：${acceptModeLabel(policy.accept_mode)}`} />
        <Stat label="待执行 / 执行中" icon="play"
          value={`${formatNumber(counts.ready ?? 0)} / ${formatNumber(counts.running ?? 0)}`}
          sub="开始执行登记独立 worker 会话" />
        <Stat label="待复核" icon="search"
          value={formatNumber(counts.pending_review ?? 0)}
          sub="结果摘要齐全才提交复核" />
        <Stat label="完成 / 拒绝" icon="check"
          value={`${formatNumber(counts.completed ?? 0)} / ${formatNumber(counts.rejected ?? 0)}`}
          sub={policy.dispatchers?.length
            ? `派单名单 ${policy.dispatchers.length} 人`
            : '派单名单未配置（沿用项目写权限）'} />
      </div>
      {data?.note ? <Alert tone="info">{data.note}</Alert> : null}

      <Card title="工单看板" extra={canWrite ? (
        <span style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
          <Button loading={busy === 'suggestions'} onClick={suggestions}>
            生成主动建议
          </Button>
          <Button onClick={() => setDrawer({ kind: 'policy' })}>授权分级</Button>
          <Button variant="primary" onClick={() => setDrawer({ kind: 'create' })}>
            新建工单
          </Button>
        </span>
      ) : null}>
        <div className="toolbar-row" role="search" aria-label="工单筛选">
          <Select aria-label="按状态筛选" value={filters.status}
            options={[{ value: '', label: '全部状态' },
              ...ORDER_STATUSES.map(s => ({ value: s.value, label: s.label }))]}
            onChange={e => setFilters(f => ({ ...f, status: e.target.value }))} />
          <Select aria-label="按 worker 角色筛选" value={filters.worker_role}
            options={[{ value: '', label: '全部角色' },
              ...roles.map(r => ({ value: r.value, label: r.label }))]}
            onChange={e => setFilters(f => ({ ...f, worker_role: e.target.value }))} />
          <Select aria-label="按来源筛选" value={filters.source_kind}
            options={[{ value: '', label: '全部来源' },
              ...SOURCE_KINDS.map(s => ({ value: s.value, label: s.label }))]}
            onChange={e => setFilters(f => ({ ...f, source_kind: e.target.value }))} />
          <SearchInput aria-label="搜索工单" placeholder="搜索标题/意图/来源"
            value={filters.keyword}
            onChange={value => setFilters(f => ({ ...f, keyword: value }))} />
          <Checkbox label="仅主动建议" checked={filters.proactive_only}
            onChange={checked => setFilters(f => ({ ...f, proactive_only: checked }))} />
        </div>

        {canWrite ? (
          <div className="toolbar-row" aria-label="批量操作">
            <span className="muted small">已选 {selected.length} 张待批准工单</span>
            <Input aria-label="批量拒绝理由" placeholder="批量拒绝理由（批准可空）"
              value={bulkNote} onChange={e => setBulkNote(e.target.value)}
              style={{ flex: '0 1 280px' }} />
            <Button loading={busy === 'bulk-approve'} onClick={() => bulk('approve')}>
              批量批准
            </Button>
            <Button loading={busy === 'bulk-reject'} onClick={() => bulk('reject')}>
              批量拒绝
            </Button>
          </div>
        ) : null}

        {!orders.length ? (
          <Empty title="暂无符合筛选的工单"
            description="可新建工单，或生成主动建议（矛盾校准/待验证用例/未测阶段，仅建议待批准）。" />
        ) : (
          <div className="board">
            {ORDER_STATUSES.map(status => (
              <div className="board-col" key={status.value}
                aria-label={`${status.label}列`}>
                <div className="board-head">
                  <Tag tone={status.tone}>{status.label}</Tag>
                  <span className="muted small">{groups[status.value].length} 张</span>
                </div>
                {groups[status.value].map(order => (
                  <article className="ticket" key={order.id}>
                    {canWrite && order.status === 'pending_approval' ? (
                      <Checkbox ariaLabel={`选择工单 ${order.title}`}
                        checked={selected.includes(order.id)}
                        onChange={() => toggleSelect(order.id)} />
                    ) : null}
                    <div className="ticket-title" role="button" tabIndex={0}
                      onClick={() => setDrawer({ kind: 'detail', orderId: order.id })}
                      onKeyDown={e => {
                        if (e.key === 'Enter') setDrawer({ kind: 'detail', orderId: order.id });
                      }}>
                      {order.title}
                    </div>
                    {order.intent ? (
                      <span className="muted small subline">
                        {order.intent.length > 90 ? `${order.intent.slice(0, 90)}…` : order.intent}
                      </span>
                    ) : null}
                    <div className="meta">
                      <Tag tone={priorityMeta(order.priority).tone}>
                        {priorityMeta(order.priority).label}
                      </Tag>
                      <Tag tone="neutral">{roleLabel(order.worker_role)}</Tag>
                      <Tag tone={order.proactive ? 'warning' : 'neutral'}>
                        {order.proactive ? '主动建议' : sourceKindLabel(order.source_kind)}
                      </Tag>
                    </div>
                    <span className="muted small subline">
                      {order.source_label ? `来源：${order.source_label} · ` : ''}
                      {order.created_by} · {formatTime(order.created_at)}
                    </span>
                    <div style={{ marginTop: 8 }}>
                      <Button size="sm"
                        onClick={() => setDrawer({ kind: 'detail', orderId: order.id })}>
                        详情
                      </Button>
                    </div>
                  </article>
                ))}
                {!groups[status.value].length ? (
                  <p className="muted small">无工单</p>
                ) : null}
              </div>
            ))}
          </div>
        )}
      </Card>

      {drawer?.kind === 'create' ? (
        <CreateDrawer projectId={projectId} data={data} roles={roles}
          agents={agents.data?.agents || []} busy={busy} act={act}
          onClose={() => setDrawer(null)} />
      ) : null}
      {drawer?.kind === 'policy' ? (
        <PolicyDrawer projectId={projectId} policy={policy} busy={busy} act={act}
          onClose={() => setDrawer(null)} />
      ) : null}
      {drawer?.kind === 'detail' ? (
        <DetailDrawer projectId={projectId} canWrite={canWrite}
          order={(data?.orders || []).find(o => o.id === drawer.orderId)}
          roles={roles} roleLabel={roleLabel}
          agents={agents.data?.agents || []} busy={busy} act={act}
          onClose={() => setDrawer(null)} />
      ) : null}
    </div>
  );
}

function CreateDrawer({ projectId, data, roles, agents, busy, act, onClose }) {
  const toast = useToast();
  const candidates = data?.source_candidates || {};
  const [form, setForm] = useState({
    title: '', intent: '', source_kind: 'manual', source_ref: '',
    priority: 'normal', worker_role: '', agent_ref: '', target_ref: '',
    acceptance: '', estimated_minutes: 0, estimated_cost_cents: 0,
    estimated_rounds: 0, estimated_tokens: 0
  });
  const set = (key, value) => setForm(f => ({ ...f, [key]: value }));

  const sourceOptions = useMemo(() => {
    const map = {
      logic_case: (candidates.logic_cases || []).map(c => ({
        value: c.id, label: `逻辑用例：${c.title}`, title: c.title, target: c.target_ref
      })),
      fact: (candidates.facts || []).map(c => ({
        value: c.id, label: `事实：${c.summary || c.fact_key}`, title: c.summary
      })),
      vulnerability: (candidates.vulnerabilities || []).map(c => ({
        value: c.id, label: `漏洞：${c.title}`, title: c.title
      })),
      task_queue: (candidates.task_queues || []).map(c => ({
        value: c.id, label: `任务队列：${c.title || c.id}`, title: c.title
      })),
      deep_assessment: (candidates.deep_assessments || []).map(c => ({
        value: c.id, label: `深度测评：${c.name}`, title: c.name
      }))
    };
    return map[form.source_kind] || [];
  }, [candidates, form.source_kind]);

  const submit = async () => {
    const error = validateOrderForm(form);
    if (error) {
      toast.error(error);
      return;
    }
    const result = await act('create', () => api.post(
      `/projects/${enc(projectId)}/work-orders`,
      {
        ...form,
        estimated_minutes: Number(form.estimated_minutes || 0),
        estimated_cost_cents: Number(form.estimated_cost_cents || 0),
        estimated_rounds: Number(form.estimated_rounds || 0),
        estimated_tokens: Number(form.estimated_tokens || 0)
      }), '工单已创建');
    if (result) onClose();
  };

  return (
    <Drawer open title="新建挖洞工单" onClose={onClose} footer={(
      <>
        <Button onClick={onClose}>取消</Button>
        <Button variant="primary" loading={busy === 'create'} onClick={submit}>
          创建工单
        </Button>
      </>
    )}>
      <p className="muted small" style={{ marginTop: 0 }}>
        意图先工单化再分派；来源引用须为本项目真实记录。范围外目标、超预算、
        名单外派单会被后端拒绝并说明。accept 模式决定创建后待批准还是自动转待执行。
      </p>
      <Field label="来源" hint="选择现有用例/事实/漏洞/任务转工单，或手工意图">
        <Select value={form.source_kind}
          options={SOURCE_KINDS.filter(s => s.value !== 'proactive'
            && s.value !== 'methodology_stage' && s.value !== 'calibration')}
          onChange={e => setForm(f => ({ ...f, source_kind: e.target.value, source_ref: '' }))} />
      </Field>
      {sourceOptions.length ? (
        <Field label="来源记录">
          <Select value={form.source_ref} placeholder="选择来源记录（可选）"
            options={sourceOptions}
            onChange={e => {
              const picked = sourceOptions.find(o => o.value === e.target.value);
              setForm(f => ({
                ...f,
                source_ref: e.target.value,
                title: f.title || (picked?.title ? `跟进：${picked.title}` : ''),
                target_ref: f.target_ref || picked?.target || ''
              }));
            }} />
        </Field>
      ) : null}
      <Field label="工单标题" required>
        <Input value={form.title} maxLength={200} placeholder="例如：验证订单接口越权"
          onChange={e => set('title', e.target.value)} />
      </Field>
      <Field label="挖洞意图" hint="假设、要验证什么、预期安全行为">
        <Textarea rows={4} value={form.intent} maxLength={4000}
          placeholder="改 id 是否可读他人订单；预期返回 403"
          onChange={e => set('intent', e.target.value)} />
      </Field>
      <Field label="目标引用" hint="须在项目授权范围内，范围外会被拒绝">
        <Input value={form.target_ref} maxLength={500}
          placeholder="https://授权目标/api/orders"
          onChange={e => set('target_ref', e.target.value)} />
      </Field>
      <Field label="验收标准" hint="完成时须回填什么证据/结果">
        <Textarea rows={2} value={form.acceptance} maxLength={2000}
          placeholder="回填实际结果、负对照与证据引用"
          onChange={e => set('acceptance', e.target.value)} />
      </Field>
      <Field label="优先级">
        <Select value={form.priority} options={PRIORITIES}
          onChange={e => set('priority', e.target.value)} />
      </Field>
      <Field label="worker 角色" hint="留空由 Router 按来源/关键词建议">
        <Select value={form.worker_role} placeholder="Router 自动建议"
          options={roles.map(r => ({ value: r.value, label: r.label }))}
          onChange={e => set('worker_role', e.target.value)} />
      </Field>
      <Field label="worker 智能体（可选）" hint="须存在于现有智能体体系">
        <Select value={form.agent_ref} placeholder="不指定智能体"
          options={agents.map(a => ({
            value: a.id || a.name, label: a.name || a.id
          }))}
          onChange={e => set('agent_ref', e.target.value)} />
      </Field>
      <Field label="预估时间（分钟）" hint="0 表示未预估；超策略上限会被拒绝">
        <Input type="number" min="0" value={form.estimated_minutes}
          onChange={e => set('estimated_minutes', e.target.value)} />
      </Field>
      <Field label="预估花费（分）" hint="0 表示未预估；超策略上限会被拒绝">
        <Input type="number" min="0" value={form.estimated_cost_cents}
          onChange={e => set('estimated_cost_cents', e.target.value)} />
      </Field>
      <Field label="预估轮次" hint="四维预算：轮次/token/时长/花费任一超限拒绝">
        <Input type="number" min="0" value={form.estimated_rounds}
          onChange={e => set('estimated_rounds', e.target.value)} />
      </Field>
      <Field label="预估 token">
        <Input type="number" min="0" value={form.estimated_tokens}
          onChange={e => set('estimated_tokens', e.target.value)} />
      </Field>
    </Drawer>
  );
}

function PolicyDrawer({ projectId, policy, busy, act, onClose }) {
  const toast = useToast();
  const [form, setForm] = useState({
    accept_mode: policy.accept_mode || 'approval_required',
    dispatchers_text: (policy.dispatchers || []).join('\n'),
    max_minutes: policy.max_minutes || 0,
    max_cost_cents: policy.max_cost_cents || 0,
    max_rounds: policy.max_rounds || 0,
    max_tokens: policy.max_tokens || 0,
    separate_approver: Boolean(policy.separate_approver)
  });
  const submit = async () => {
    const error = validatePolicyForm(form);
    if (error) {
      toast.error(error);
      return;
    }
    const result = await act('policy', () => api.put(
      `/projects/${enc(projectId)}/work-orders/policy`,
      {
        accept_mode: form.accept_mode,
        dispatchers: parseDispatchers(form.dispatchers_text),
        max_minutes: Number(form.max_minutes || 0),
        max_cost_cents: Number(form.max_cost_cents || 0),
        max_rounds: Number(form.max_rounds || 0),
        max_tokens: Number(form.max_tokens || 0),
        separate_approver: Boolean(form.separate_approver)
      }), '授权分级已保存');
    if (result) onClose();
  };
  return (
    <Drawer open title="派单授权分级" onClose={onClose} footer={(
      <>
        <Button onClick={onClose}>取消</Button>
        <Button variant="primary" loading={busy === 'policy'} onClick={submit}>
          保存
        </Button>
      </>
    )}>
      <Alert tone="info">
        主动发现恒为仅记录待批准，不受 accept 模式影响；自动执行指名单内派单
        自动批准转待执行，不自动攻击真实目标。名单外派单、超范围、超预算
        一律拒绝并说明（fail-closed）。
      </Alert>
      <Field label="accept 模式">
        <Select value={form.accept_mode} options={ACCEPT_MODES}
          onChange={e => setForm(f => ({ ...f, accept_mode: e.target.value }))} />
      </Field>
      <Field label="派任务授权名单" hint="每行一个登录用户名；留空沿用项目写权限，自动执行模式必填">
        <Textarea rows={4} value={form.dispatchers_text}
          placeholder={'admin\noperator-a'}
          onChange={e => setForm(f => ({ ...f, dispatchers_text: e.target.value }))} />
      </Field>
      <Field label="单工单时间上限（分钟）" hint="0 表示未设置">
        <Input type="number" min="0" value={form.max_minutes}
          onChange={e => setForm(f => ({ ...f, max_minutes: e.target.value }))} />
      </Field>
      <Field label="单工单花费上限（分）" hint="0 表示未设置；项目花费预算 block 口径同时生效">
        <Input type="number" min="0" value={form.max_cost_cents}
          onChange={e => setForm(f => ({ ...f, max_cost_cents: e.target.value }))} />
      </Field>
      <Field label="单工单轮次上限" hint="四维预算封顶，0 表示未设置；用量超限工单暂停">
        <Input type="number" min="0" value={form.max_rounds}
          onChange={e => setForm(f => ({ ...f, max_rounds: e.target.value }))} />
      </Field>
      <Field label="单工单 token 上限" hint="0 表示未设置">
        <Input type="number" min="0" value={form.max_tokens}
          onChange={e => setForm(f => ({ ...f, max_tokens: e.target.value }))} />
      </Field>
      <Field label="禁止自批（批准人≠派单人）"
        hint="开启须名单至少 2 人；名单>=2 时即使未开启也强制分离。单人/存量无派单人记录兼容放行并明示。">
        <Checkbox label="强制分离批准人"
          checked={form.separate_approver}
          onChange={checked => setForm(f => ({ ...f, separate_approver: checked }))} />
      </Field>
      {policy.self_approval_note ? (
        <p className="muted small">{policy.self_approval_note}</p>
      ) : null}
      {policy.updated_by ? (
        <p className="muted small">
          最近更新：{policy.updated_by} · {formatTime(policy.updated_at)}
        </p>
      ) : null}
    </Drawer>
  );
}

function DetailDrawer({
  projectId, canWrite, order, roles, roleLabel, agents, busy, act, onClose
}) {
  const toast = useToast();
  const [note, setNote] = useState('');
  const [resultSummary, setResultSummary] = useState('');
  const [routeForm, setRouteForm] = useState({ worker_role: '', agent_ref: '' });
  const [usage, setUsage] = useState({
    rounds: 0, tokens: 0, minutes: 0, cost_cents: 0
  });
  if (!order) {
    return (
      <Drawer open title="工单详情" onClose={onClose}>
        <Empty title="工单不存在或已刷新" description="关闭后重新打开看板查看。" />
      </Drawer>
    );
  }
  const actions = canWrite ? allowedActions(order.status) : [];
  const transition = async action => {
    if (action === 'reject' && !note.trim()) {
      toast.error('拒绝工单必须填写理由');
      return;
    }
    if (action === 'return' && !note.trim()) {
      toast.error('退回执行必须填写复核意见');
      return;
    }
    if (action === 'submit_review' && !resultSummary.trim()) {
      toast.error('提交复核必须填写结果摘要（无结果不下结论）');
      return;
    }
    const result = await act(`transition-${action}`, () => api.post(
      `/projects/${enc(projectId)}/work-orders/${enc(order.id)}/transition`,
      { action, note: note.trim(), result_summary: resultSummary.trim() }),
    `${ACTION_LABELS[action]}成功`);
    if (result) {
      setNote('');
      setResultSummary('');
    }
  };
  const recordUsage = async () => {
    const result = await act('usage', () => api.post(
      `/projects/${enc(projectId)}/work-orders/${enc(order.id)}/usage`,
      {
        rounds: Number(usage.rounds || 0), tokens: Number(usage.tokens || 0),
        minutes: Number(usage.minutes || 0),
        cost_cents: Number(usage.cost_cents || 0)
      }), '用量已登记');
    if (result?.budget_state === 'paused_over_budget') {
      toast.error(`超限暂停：${result.budget_pause_reason}`);
    }
    if (result) setUsage({ rounds: 0, tokens: 0, minutes: 0, cost_cents: 0 });
  };
  const resumeBudget = async () => {
    await act('resume-budget', () => api.post(
      `/projects/${enc(projectId)}/work-orders/${enc(order.id)}/resume-budget`,
      { note: note.trim() }), '预算已恢复');
  };
  const route = async () => {
    const result = await act('route', () => api.post(
      `/projects/${enc(projectId)}/work-orders/${enc(order.id)}/route`,
      routeForm), 'Router 分派已更新');
    if (result) setRouteForm({ worker_role: '', agent_ref: '' });
  };

  return (
    <Drawer open wide title={order.title} onClose={onClose}
      footer={<Button onClick={onClose}>关闭</Button>}>
      <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', marginBottom: 12 }}>
        <Tag tone={statusMeta(order.status).tone}>{statusMeta(order.status).label}</Tag>
        <Tag tone={priorityMeta(order.priority).tone}>
          {priorityMeta(order.priority).label}优先级
        </Tag>
        <Tag tone="neutral">worker：{roleLabel(order.worker_role)}
          {order.agent_ref ? ` / ${order.agent_ref}` : ''}</Tag>
        {order.proactive ? <Tag tone="warning">主动建议（待批准）</Tag> : null}
      </div>

      <h4>血缘</h4>
      {lineageSteps(order).map(step => (
        <div className="kv-row" key={step.label}>
          <span className="kv-key">{step.label}</span>
          <span>{step.value}</span>
        </div>
      ))}
      <div className="kv-row">
        <span className="kv-key">意图</span><span>{order.intent || '—'}</span>
      </div>
      <div className="kv-row">
        <span className="kv-key">目标引用</span><span>{order.target_ref || '—'}</span>
      </div>
      <div className="kv-row">
        <span className="kv-key">验收标准</span><span>{order.acceptance || '—'}</span>
      </div>
      <div className="kv-row">
        <span className="kv-key">预估（四维）</span>
        <span>{budgetText({
          rounds: order.estimated_rounds, tokens: order.estimated_tokens,
          minutes: order.estimated_minutes, cost_cents: order.estimated_cost_cents
        })}</span>
      </div>
      <div className="kv-row">
        <span className="kv-key">已用（四维）</span>
        <span>{budgetText({
          rounds: order.used_rounds, tokens: order.used_tokens,
          minutes: order.used_minutes, cost_cents: order.used_cost_cents
        })}</span>
      </div>
      {order.budget_state === 'paused_over_budget' ? (
        <Alert tone="error">
          已因四维预算超限暂停：{order.budget_pause_reason}
          调高上限或拆分换路后，先恢复预算再继续（开始/提交复核已被阻断）。
        </Alert>
      ) : null}
      <div className="kv-row">
        <span className="kv-key">创建</span>
        <span>{order.created_by} · {formatTime(order.created_at)}</span>
      </div>

      <h4 style={{ marginTop: 18 }}>worker 独立会话</h4>
      {(order.sessions || []).length ? order.sessions.map(session => (
        <div key={session.id} style={{ marginBottom: 12 }}>
          <div className="kv-row">
            <span className="kv-key">会话 ID</span><span>{session.session_id}</span>
          </div>
          <div className="kv-row">
            <span className="kv-key">worker</span>
            <span>{roleLabel(session.worker_role)}
              {session.agent_ref ? ` / ${session.agent_ref}` : ''}
              {' · '}{session.started_by} · {formatTime(session.started_at)}
              {session.ended_at ? ` → ${formatTime(session.ended_at)}` : ' · 进行中'}</span>
          </div>
          <p className="muted small" style={{ whiteSpace: 'pre-wrap' }}>
            上下文摘要（仅本工单，不串话）：{'\n'}{session.context_summary}
          </p>
        </div>
      )) : <p className="muted small">无记录（尚未开始执行）</p>}

      <h4 style={{ marginTop: 18 }}>流转记录</h4>
      {(order.events || []).length ? order.events.map(event => (
        <div className="kv-row" key={event.id}>
          <span className="kv-key">{formatTime(event.created_at)}</span>
          <span>
            {event.action}
            {event.from_status && event.to_status
              ? `（${statusMeta(event.from_status).label} → ${statusMeta(event.to_status).label}）`
              : event.to_status
                ? `（→ ${statusMeta(event.to_status).label}）`
                : ''}
            {' · '}{event.actor}
            {event.note ? ` · ${event.note}` : ''}
          </span>
        </div>
      )) : <p className="muted small">无记录</p>}

      {canWrite && !['completed', 'rejected'].includes(order.status) ? (
        <>
          <h4 style={{ marginTop: 18 }}>四维预算用量登记（增量）</h4>
          <div style={{ display: 'grid', gridTemplateColumns: '1fr 1fr', gap: 10 }}>
            <Field label="轮次增量">
              <Input type="number" min="0" value={usage.rounds}
                onChange={e => setUsage(u => ({ ...u, rounds: e.target.value }))} />
            </Field>
            <Field label="token 增量">
              <Input type="number" min="0" value={usage.tokens}
                onChange={e => setUsage(u => ({ ...u, tokens: e.target.value }))} />
            </Field>
            <Field label="分钟增量">
              <Input type="number" min="0" value={usage.minutes}
                onChange={e => setUsage(u => ({ ...u, minutes: e.target.value }))} />
            </Field>
            <Field label="花费增量（分）">
              <Input type="number" min="0" value={usage.cost_cents}
                onChange={e => setUsage(u => ({ ...u, cost_cents: e.target.value }))} />
            </Field>
          </div>
          <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
            <Button loading={busy === 'usage'} onClick={recordUsage}>
              登记用量
            </Button>
            {order.budget_state === 'paused_over_budget' ? (
              <Button variant="primary" loading={busy === 'resume-budget'}
                onClick={resumeBudget}>
                恢复预算（须已调高上限）
              </Button>
            ) : null}
          </div>
          <p className="muted small">
            任一维度累计超策略上限即暂停并说明；只记账不执行工具。
          </p>
        </>
      ) : null}

      {actions.includes('route') ? (
        <>
          <h4 style={{ marginTop: 18 }}>Router 分派</h4>
          <Field label="worker 角色" hint="留空由 Router 按来源/关键词建议">
            <Select value={routeForm.worker_role} placeholder="Router 自动建议"
              options={roles.map(r => ({ value: r.value, label: r.label }))}
              onChange={e => setRouteForm(f => ({ ...f, worker_role: e.target.value }))} />
          </Field>
          <Field label="worker 智能体（可选）">
            <Select value={routeForm.agent_ref} placeholder="不指定智能体"
              options={agents.map(a => ({ value: a.id || a.name, label: a.name || a.id }))}
              onChange={e => setRouteForm(f => ({ ...f, agent_ref: e.target.value }))} />
          </Field>
          <Button loading={busy === 'route'} onClick={route}>保存分派</Button>
        </>
      ) : null}

      {actions.some(a => a !== 'route') ? (
        <>
          <h4 style={{ marginTop: 18 }}>状态流转</h4>
          {actions.includes('submit_review') ? (
            <Field label="结果摘要" required hint="实际结果、负对照与证据引用；无结果不下结论">
              <Textarea rows={3} value={resultSummary} maxLength={4000}
                placeholder="他人订单返回 403，本人订单 200，证据 ev-…"
                onChange={e => setResultSummary(e.target.value)} />
            </Field>
          ) : null}
          <Field label="流转说明"
            hint="拒绝/退回必填理由；批准/完成可填复核意见">
            <Textarea rows={2} value={note} maxLength={2000}
              onChange={e => setNote(e.target.value)} />
          </Field>
          <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
            {actions.filter(a => a !== 'route').map(action => (
              <Button key={action}
                variant={action === 'reject' ? 'danger' : 'primary'}
                loading={busy === `transition-${action}`}
                onClick={() => transition(action)}>
                {ACTION_LABELS[action]}
              </Button>
            ))}
          </div>
          <p className="muted small">
            合法路径：待批准 → 待执行 → 执行中 → 待复核 → 完成（待批准/待执行可拒绝）；
            非法流转后端拒绝。开始执行只登记独立 worker 会话，不自动攻击真实目标。
          </p>
        </>
      ) : null}
    </Drawer>
  );
}
