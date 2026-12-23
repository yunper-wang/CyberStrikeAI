import { useState } from 'react';
import { api, errorMessage } from '../../lib/http.js';
import { formatNumber, formatTime } from '../../lib/format.js';
import {
  Alert, Button, Card, Drawer, Empty, ErrorState, Field, Input, Select,
  SkeletonRows, Stat, Tag, Textarea, useToast
} from '../../components/ui.jsx';
import { useResource } from './shared.jsx';
import {
  AUTHOR_KINDS, PERSPECTIVES, POC_MODES, POC_VERDICTS, ROUTE_TESTED,
  RUN_STATUSES, VERDICT_DECISIONS, authorKindLabel, budgetStatusMeta,
  candidateStatusMeta, decisionMeta, formatCents, perspectiveLabel,
  pocVerdictMeta, routeCoverage, routeTestedMeta, runStatusMeta,
  validateMarkerForm, validatePocForm, validateReviewForm, verdictGateMessage
} from './engagement-lab.js';

/**
 * 评审与对照（项目详情页签，增强第二轮第三批）：
 * - 源码扫描候选正反方评审与裁决（智能体/技能引用现有体系，
 *   未真实运行如实标待运行，待运行不能支撑裁决）；
 * - PoC 对照运行（修复前后/有无漏洞，对照组与实验组判定）；
 * - 应用路由图谱（资产/工具候选导入、人工补充、已测标记、关联发现）；
 * - 流量标记头（工具层出站注入，范围拦截，标记不含密钥）；
 * - 花费预估与预算（真实用量×价格表，未定价如实标注，超预算提醒/阻断）。
 */
const enc = encodeURIComponent;
const base = projectId => `/projects/${enc(projectId)}/engagement-lab`;

export default function EngagementLabPanel({ projectId, canWrite }) {
  const toast = useToast();
  const overview = useResource(
    () => api.get(`/projects/${enc(projectId)}/engagement-lab`), [projectId]);
  const agents = useResource(
    () => api.get('/multi-agent/markdown-agents').catch(() => ({ agents: [] })), []);
  const skills = useResource(
    () => api.get('/skills', { limit: 100 }).catch(() => ({ skills: [] })), []);
  const data = overview.data;
  const [drawer, setDrawer] = useState(null);
  const [busy, setBusy] = useState('');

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

  if (overview.loading && !data) {
    return <Card pad><SkeletonRows rows={8} /></Card>;
  }
  if (overview.error && !data) {
    return (
      <Card>
        <ErrorState error={overview.error} onRetry={() => overview.reload()}
          title="评审与对照数据加载失败" />
        <p className="muted small">
          后端重建后该接口才可用；加载失败不代表无候选/路由，此处不伪造数据。
        </p>
      </Card>
    );
  }

  const counts = data?.counts || {};
  const routes = data?.routes || [];
  const coverage = routeCoverage(routes);
  const cost = data?.cost || {};
  const budgetMeta = budgetStatusMeta(cost.status);

  return (
    <div className="pg-engage">
      <style>{`.pg-engage section.card{margin-bottom:22px}
.pg-engage .rowline{display:flex;gap:8px;align-items:baseline;flex-wrap:wrap;padding:8px 2px;border-bottom:1px solid var(--hairline-2)}
.pg-engage .grow{flex:1;min-width:220px}
.pg-engage .subline{margin:4px 0 0;display:block}
.pg-engage .cols{display:grid;grid-template-columns:1fr 1fr;gap:14px}
@media (max-width:760px){.pg-engage .cols{grid-template-columns:1fr}}`}</style>

      <div className="grid grid-stats" style={{ marginBottom: 16 }}>
        <Stat label="源码候选" icon="search"
          value={formatNumber(counts.candidate_count ?? 0)}
          sub={`已裁决 ${formatNumber(counts.decided_count ?? 0)} · 待运行评审 ${formatNumber(counts.pending_run_count ?? 0)} 条`} />
        <Stat label="PoC 对照" icon="checklist"
          value={formatNumber(counts.poc_count ?? 0)}
          sub="对照组与实验组齐全才下判定" />
        <Stat label="路由覆盖" icon="globe"
          value={coverage.percent === null ? '—' : `${coverage.percent}%`}
          sub={`${coverage.covered}/${Math.max(coverage.total - coverage.notApplicable, 0)} 已测 · 未测 ${coverage.untested} · 关联发现 ${formatNumber(counts.route_finding_count ?? 0)}`} />
        <Stat label="花费估算" icon="database"
          value={formatCents(cost.estimated_cents, cost.budget?.currency)}
          tone={cost.status === 'over' ? 'error' : undefined}
          sub={`${budgetMeta.label}${cost.unpriced_models?.length ? ` · 未定价 ${cost.unpriced_models.join('、')}` : ''}`} />
      </div>
      {data?.note ? <Alert tone="info">{data.note}</Alert> : null}
      {cost.status === 'over' ? (
        <Alert tone="error">
          项目花费估算已超预算（{formatCents(cost.estimated_cents, cost.budget?.currency)}
          {' / '}上限 {formatCents(cost.budget?.budget_cents, cost.budget?.currency)}）。
          {cost.budget?.enforcement === 'block'
            ? '当前口径为阻断：新启动任务队列/深度测评将被拦截。'
            : '当前口径为仅提醒，不阻断启动。'}
        </Alert>
      ) : null}

      <CandidateSection canWrite={canWrite} candidates={data?.candidates || []}
        busy={busy} act={act} projectId={projectId}
        onNew={() => setDrawer({ kind: 'candidate' })}
        onEdit={candidate => setDrawer({ kind: 'candidate', candidate })}
        onReview={(candidate, perspective) =>
          setDrawer({ kind: 'review', candidate, perspective })}
        onVerdict={candidate => setDrawer({ kind: 'verdict', candidate })} />

      <PocSection canWrite={canWrite} items={data?.poc_comparisons || []}
        busy={busy} act={act} projectId={projectId}
        onNew={() => setDrawer({ kind: 'poc' })}
        onEdit={poc => setDrawer({ kind: 'poc', poc })} />

      <RouteSection canWrite={canWrite} routes={routes}
        candidates={data?.route_candidates || {}}
        busy={busy} act={act} projectId={projectId}
        onNew={() => setDrawer({ kind: 'route' })}
        onMark={route => setDrawer({ kind: 'route', route })}
        onFinding={route => setDrawer({ kind: 'finding', route })} />

      <MarkerSection canWrite={canWrite} marker={data?.marker || {}}
        onEdit={() => setDrawer({ kind: 'marker' })} />

      <CostSection canWrite={canWrite} cost={cost}
        busy={busy} act={act} projectId={projectId}
        onBudget={() => setDrawer({ kind: 'budget' })}
        onPrice={model => setDrawer({ kind: 'price', model })} />

      {drawer?.kind === 'candidate' ? (
        <CandidateDrawer projectId={projectId} candidate={drawer.candidate}
          act={act} onClose={() => setDrawer(null)} />
      ) : null}
      {drawer?.kind === 'review' ? (
        <ReviewDrawer projectId={projectId} candidate={drawer.candidate}
          perspective={drawer.perspective}
          agents={agents.data?.agents || []} skills={skills.data?.skills || []}
          act={act} onClose={() => setDrawer(null)} />
      ) : null}
      {drawer?.kind === 'verdict' ? (
        <VerdictDrawer projectId={projectId} candidate={drawer.candidate}
          act={act} onClose={() => setDrawer(null)} />
      ) : null}
      {drawer?.kind === 'poc' ? (
        <PocDrawer projectId={projectId} poc={drawer.poc}
          vulnerabilities={data?.vulnerabilities || []}
          act={act} onClose={() => setDrawer(null)} />
      ) : null}
      {drawer?.kind === 'route' ? (
        <RouteDrawer projectId={projectId} route={drawer.route}
          act={act} onClose={() => setDrawer(null)} />
      ) : null}
      {drawer?.kind === 'finding' ? (
        <FindingDrawer projectId={projectId} route={drawer.route}
          vulnerabilities={data?.vulnerabilities || []}
          act={act} onClose={() => setDrawer(null)} />
      ) : null}
      {drawer?.kind === 'marker' ? (
        <MarkerDrawer projectId={projectId} marker={data?.marker || {}}
          act={act} onClose={() => setDrawer(null)} />
      ) : null}
      {drawer?.kind === 'budget' ? (
        <BudgetDrawer projectId={projectId} budget={cost.budget || {}}
          act={act} onClose={() => setDrawer(null)} />
      ) : null}
      {drawer?.kind === 'price' ? (
        <PriceDrawer projectId={projectId} model={drawer.model}
          prices={cost.prices || []} act={act} onClose={() => setDrawer(null)} />
      ) : null}
    </div>
  );
}

function DrawerShell({ title, onClose, onSubmit, submitLabel, saving, children, wide }) {
  return (
    <Drawer open wide={wide} title={title} onClose={onClose} footer={(
      <>
        <Button onClick={onClose} disabled={saving}>取消</Button>
        <Button variant="primary" loading={saving} onClick={onSubmit}>{submitLabel}</Button>
      </>
    )}>
      {children}
    </Drawer>
  );
}

/* ---------------- 源码候选与正反方评审 ---------------- */

function CandidateSection({ canWrite, candidates, busy, act, projectId, onNew, onEdit, onReview, onVerdict }) {
  return (
    <Card title="源码扫描候选 · 正反方评审" extra={canWrite ? (
      <Button size="sm" variant="primary" icon="plus" onClick={onNew}>登记候选</Button>
    ) : null}>
      <div className="card-pad" style={{ paddingTop: 6 }}>
        <p className="muted small" style={{ marginTop: 0 }}>
          候选发现须正方（支持成立）与反方（质疑误报）双视角评审后裁决；
          智能体/技能评审引用现有体系，未真实运行模型的记录标「待运行」，
          待运行不能支撑裁决。
        </p>
        {!candidates.length ? (
          <Empty title="暂无源码候选"
            description="登记扫描候选（位置、类别、来源），再补正反方评审与裁决。"
            action={canWrite ? (
              <Button size="sm" variant="primary" icon="plus" onClick={onNew}>登记候选</Button>
            ) : null} />
        ) : candidates.map(candidate => {
          const status = candidateStatusMeta(candidate.status);
          const gate = verdictGateMessage(candidate);
          return (
            <div key={candidate.id} className="rowline">
              <Tag tone={status.tone} dot>{status.label}</Tag>
              {candidate.severity_hint ? <Tag tone="warning">{candidate.severity_hint}</Tag> : null}
              <span className="grow">
                <strong>{candidate.title}</strong>
                <span className="muted small subline">
                  {candidate.location}
                  {candidate.category ? ` · ${candidate.category}` : ''}
                  {` · 来源 ${candidate.source_kind}${candidate.source_ref ? `/${candidate.source_ref}` : ''}`}
                </span>
                {candidate.description ? (
                  <span className="muted small subline">{candidate.description}</span>
                ) : null}
                {(candidate.reviews || []).map(review => {
                  const run = runStatusMeta(review.run_status);
                  return (
                    <span key={review.id} className="small subline">
                      <Tag tone={review.perspective === 'advocate' ? 'info' : 'warning'}>
                        {perspectiveLabel(review.perspective)}
                      </Tag>{' '}
                      <Tag tone={run.tone}>{run.label}</Tag>{' '}
                      {authorKindLabel(review.author_kind)}
                      {review.author_ref ? `/${review.author_ref}` : ''}
                      {review.model_name ? ` · 模型 ${review.model_name}` : ''}
                      {review.argument ? `：${review.argument}` : '（尚无论据）'}
                      {review.evidence_ref ? (
                        <span className="muted"> · 证据 {review.evidence_ref}</span>
                      ) : null}
                    </span>
                  );
                })}
                {candidate.verdict ? (
                  <span className="small subline">
                    <Tag tone={decisionMeta(candidate.verdict.decision).tone}>
                      裁决：{decisionMeta(candidate.verdict.decision).label}
                    </Tag>{' '}
                    {candidate.verdict.rationale}
                    <span className="muted"> · {candidate.verdict.decided_by}</span>
                  </span>
                ) : gate ? (
                  <span className="muted small subline">{gate}</span>
                ) : null}
              </span>
              {canWrite ? (
                <span style={{ display: 'flex', gap: 4, flexWrap: 'wrap' }}>
                  <Button size="sm" onClick={() => onReview(candidate, 'advocate')}>正方评审</Button>
                  <Button size="sm" onClick={() => onReview(candidate, 'skeptic')}>反方评审</Button>
                  <Button size="sm" variant="primary" disabled={Boolean(gate)}
                    title={gate || undefined}
                    onClick={() => onVerdict(candidate)}>裁决</Button>
                  <Button size="sm" variant="text" onClick={() => onEdit(candidate)}>编辑</Button>
                  <Button size="sm" variant="text" className="danger"
                    loading={busy === `cand-del-${candidate.id}`}
                    onClick={() => act(`cand-del-${candidate.id}`,
                      () => api.del(`/projects/${enc(projectId)}/engagement-lab/candidates/${enc(candidate.id)}`),
                      '候选已删除')}>删除</Button>
                </span>
              ) : null}
            </div>
          );
        })}
      </div>
    </Card>
  );
}

function CandidateDrawer({ projectId, candidate, act, onClose }) {
  const toast = useToast();
  const [form, setForm] = useState({
    title: candidate?.title || '', location: candidate?.location || '',
    category: candidate?.category || '', severity_hint: candidate?.severity_hint || '',
    description: candidate?.description || '',
    source_kind: candidate?.source_kind || 'manual',
    source_ref: candidate?.source_ref || ''
  });
  const [saving, setSaving] = useState(false);
  const set = (key, value) => setForm(f => ({ ...f, [key]: value }));
  const submit = async () => {
    if (!form.title.trim() || !form.location.trim()) {
      toast.error('标题与位置（文件:行）必填');
      return;
    }
    if (form.source_kind !== 'manual' && !form.source_ref.trim()) {
      toast.error('智能体/技能/工具来源必须填写来源引用');
      return;
    }
    setSaving(true);
    const result = await act('candidate-save', () => (candidate
      ? api.put(`/projects/${enc(projectId)}/engagement-lab/candidates/${enc(candidate.id)}`, form)
      : api.post(`/projects/${enc(projectId)}/engagement-lab/candidates`, form)),
    candidate ? '候选已保存' : '候选已登记');
    setSaving(false);
    if (result) onClose();
  };
  return (
    <DrawerShell title={candidate ? '编辑候选' : '登记源码候选'} onClose={onClose}
      onSubmit={submit} submitLabel="保存" saving={saving}>
      <Field label="标题" required>
        <Input value={form.title} maxLength={200} onChange={e => set('title', e.target.value)}
          placeholder="例如：订单查询未校验归属" />
      </Field>
      <Field label="位置" required hint="文件:行或模块路径">
        <Input value={form.location} maxLength={500}
          onChange={e => set('location', e.target.value)} placeholder="src/orders.rs:42" />
      </Field>
      <div className="cols">
        <Field label="类别">
          <Input value={form.category} maxLength={100}
            onChange={e => set('category', e.target.value)} placeholder="idor / sqli / xss…" />
        </Field>
        <Field label="严重度提示">
          <Input value={form.severity_hint} maxLength={50}
            onChange={e => set('severity_hint', e.target.value)} placeholder="high" />
        </Field>
      </div>
      <Field label="描述">
        <Textarea rows={3} value={form.description} maxLength={4000}
          onChange={e => set('description', e.target.value)} />
      </Field>
      <div className="cols">
        <Field label="来源">
          <Select value={form.source_kind} onChange={e => set('source_kind', e.target.value)}
            options={[
              { value: 'manual', label: '人工' }, { value: 'agent', label: '智能体' },
              { value: 'skill', label: '技能' }, { value: 'tool', label: '扫描工具' }
            ]} />
        </Field>
        <Field label="来源引用" hint="智能体/技能/工具名称或 id">
          <Input value={form.source_ref} maxLength={200}
            onChange={e => set('source_ref', e.target.value)} />
        </Field>
      </div>
    </DrawerShell>
  );
}

function ReviewDrawer({ projectId, candidate, perspective, agents, skills, act, onClose }) {
  const toast = useToast();
  const [form, setForm] = useState({
    perspective, author_kind: 'human', author_ref: '',
    stance: perspective === 'advocate' ? 'supports' : 'refutes',
    argument: '', evidence_ref: '', run_status: 'manual', model_name: ''
  });
  const [saving, setSaving] = useState(false);
  const set = (key, value) => setForm(f => ({ ...f, [key]: value }));
  const setKind = kind => setForm(f => ({
    ...f, author_kind: kind, author_ref: '',
    run_status: kind === 'human' ? 'manual' : 'pending_run'
  }));
  const submit = async () => {
    const problem = validateReviewForm(form);
    if (problem) { toast.error(problem); return; }
    setSaving(true);
    const result = await act('review-save', () => api.post(
      `/projects/${enc(projectId)}/engagement-lab/candidates/${enc(candidate.id)}/reviews`, form),
    form.run_status === 'pending_run' ? '已登记为待运行（未跑模型）' : '评审已记录');
    setSaving(false);
    if (result) onClose();
  };
  const refOptions = form.author_kind === 'agent'
    ? agents.map(a => ({ value: a.id || a.name, label: a.name || a.id }))
    : form.author_kind === 'skill'
      ? skills.map(s => ({ value: s.id || s.name, label: s.name || s.id }))
      : [];
  return (
    <DrawerShell title={`${perspectiveLabel(perspective)}评审：${candidate.title}`}
      onClose={onClose} onSubmit={submit} submitLabel="记录评审" saving={saving} wide>
      <p className="muted small" style={{ marginTop: 0 }}>
        未真实运行模型时请选择「待运行」，系统如实标注且不能支撑裁决；
        标「已运行」必须填写实际模型与论据。
      </p>
      <div className="cols">
        <Field label="视角" required>
          <Select value={form.perspective} onChange={e => set('perspective', e.target.value)}
            options={PERSPECTIVES} />
        </Field>
        <Field label="立场">
          <Select value={form.stance} onChange={e => set('stance', e.target.value)}
            options={[
              { value: 'supports', label: '支持成立' },
              { value: 'refutes', label: '质疑/反驳' },
              { value: 'uncertain', label: '不确定' }
            ]} />
        </Field>
      </div>
      <div className="cols">
        <Field label="作者类型" required>
          <Select value={form.author_kind} onChange={e => setKind(e.target.value)}
            options={AUTHOR_KINDS} />
        </Field>
        <Field label="运行状态" required>
          <Select value={form.run_status} onChange={e => set('run_status', e.target.value)}
            options={RUN_STATUSES.map(s => ({ value: s.value, label: s.label }))} />
        </Field>
      </div>
      {form.author_kind !== 'human' ? (
        <Field label={form.author_kind === 'agent' ? '智能体（现有体系）' : '技能（现有体系）'}
          required hint={refOptions.length ? '后端会核验引用真实存在' : '列表为空：请先在智能体/技能页创建'}>
          <Select value={form.author_ref} placeholder="请选择"
            onChange={e => set('author_ref', e.target.value)} options={refOptions} />
        </Field>
      ) : null}
      {form.run_status === 'completed' && form.author_kind !== 'human' ? (
        <Field label="实际运行模型" required>
          <Input value={form.model_name} maxLength={200}
            onChange={e => set('model_name', e.target.value)} placeholder="模型名" />
        </Field>
      ) : null}
      <Field label="论据" required={form.run_status !== 'pending_run'}
        hint={form.run_status === 'pending_run' ? '待运行可留空，运行后补记新评审' : undefined}>
        <Textarea rows={4} value={form.argument} maxLength={8000}
          onChange={e => set('argument', e.target.value)}
          placeholder={perspective === 'advocate'
            ? '为何成立：可达路径、缺失校验、影响…'
            : '为何可能是误报：上游校验、不可达、已有防护…'} />
      </Field>
      <Field label="证据引用">
        <Input value={form.evidence_ref} maxLength={1000}
          onChange={e => set('evidence_ref', e.target.value)}
          placeholder="事实 key / 证据 id / 代码位置" />
      </Field>
    </DrawerShell>
  );
}

function VerdictDrawer({ projectId, candidate, act, onClose }) {
  const toast = useToast();
  const [decision, setDecision] = useState('needs_more');
  const [rationale, setRationale] = useState('');
  const [saving, setSaving] = useState(false);
  const submit = async () => {
    if (!rationale.trim()) { toast.error('裁决必须填写理由'); return; }
    setSaving(true);
    const result = await act('verdict-save', () => api.post(
      `/projects/${enc(projectId)}/engagement-lab/candidates/${enc(candidate.id)}/verdict`,
      { decision, rationale }), '裁决已记录');
    setSaving(false);
    if (result) onClose();
  };
  return (
    <DrawerShell title={`裁决：${candidate.title}`} onClose={onClose}
      onSubmit={submit} submitLabel="提交裁决" saving={saving}>
      <Field label="裁决结论" required>
        <Select value={decision} onChange={e => setDecision(e.target.value)}
          options={VERDICT_DECISIONS.map(d => ({ value: d.value, label: d.label }))} />
      </Field>
      <Field label="裁决理由" required hint="如何权衡正反方论据">
        <Textarea rows={4} value={rationale} maxLength={4000}
          onChange={e => setRationale(e.target.value)} />
      </Field>
    </DrawerShell>
  );
}

/* ---------------- PoC 对照运行 ---------------- */

function PocSection({ canWrite, items, busy, act, projectId, onNew, onEdit }) {
  return (
    <Card title="PoC 对照运行" extra={canWrite ? (
      <Button size="sm" variant="primary" icon="plus" onClick={onNew}>新建对照</Button>
    ) : null}>
      <div className="card-pad" style={{ paddingTop: 6 }}>
        <p className="muted small" style={{ marginTop: 0 }}>
          修复前后 / 有无漏洞对照：对照组与实验组分别记录结果与证据，
          两组齐全并写判定说明后才能下判定。
        </p>
        {!items.length ? (
          <Empty title="暂无对照记录"
            description="为修复验证或漏洞复现建对照，记录两组差异再判定。"
            action={canWrite ? (
              <Button size="sm" variant="primary" icon="plus" onClick={onNew}>新建对照</Button>
            ) : null} />
        ) : items.map(item => {
          const verdict = pocVerdictMeta(item.verdict);
          return (
            <div key={item.id} className="rowline">
              <Tag tone={verdict.tone} dot>{verdict.label}</Tag>
              <span className="grow">
                <strong>{item.title}</strong>
                <span className="muted small">
                  {' · '}{item.mode === 'with_without' ? '有无漏洞对照' : '修复前后对照'}
                </span>
                <span className="small subline">
                  对照组（{item.control_label}）：{item.control_result || '未记录'}
                  {item.control_evidence_ref ? (
                    <span className="muted"> · 证据 {item.control_evidence_ref}</span>) : null}
                </span>
                <span className="small subline">
                  实验组（{item.experiment_label}）：{item.experiment_result || '未记录'}
                  {item.experiment_evidence_ref ? (
                    <span className="muted"> · 证据 {item.experiment_evidence_ref}</span>) : null}
                </span>
                {item.verdict_note ? (
                  <span className="muted small subline">判定说明：{item.verdict_note}</span>
                ) : null}
              </span>
              {canWrite ? (
                <span style={{ display: 'flex', gap: 4 }}>
                  <Button size="sm" variant="text" onClick={() => onEdit(item)}>编辑</Button>
                  <Button size="sm" variant="text" className="danger"
                    loading={busy === `poc-del-${item.id}`}
                    onClick={() => act(`poc-del-${item.id}`,
                      () => api.del(`/projects/${enc(projectId)}/engagement-lab/poc-comparisons/${enc(item.id)}`),
                      '对照记录已删除')}>删除</Button>
                </span>
              ) : null}
            </div>
          );
        })}
      </div>
    </Card>
  );
}

function PocDrawer({ projectId, poc, vulnerabilities, act, onClose }) {
  const toast = useToast();
  const [form, setForm] = useState({
    title: poc?.title || '', mode: poc?.mode || 'before_after',
    vulnerability_id: poc?.vulnerability_id || '',
    control_label: poc?.control_label || '', experiment_label: poc?.experiment_label || '',
    control_result: poc?.control_result || '', experiment_result: poc?.experiment_result || '',
    control_evidence_ref: poc?.control_evidence_ref || '',
    experiment_evidence_ref: poc?.experiment_evidence_ref || '',
    verdict: poc?.verdict || 'pending', verdict_note: poc?.verdict_note || ''
  });
  const [saving, setSaving] = useState(false);
  const set = (key, value) => setForm(f => ({ ...f, [key]: value }));
  const submit = async () => {
    const problem = validatePocForm(form);
    if (problem) { toast.error(problem); return; }
    setSaving(true);
    const result = await act('poc-save', () => (poc
      ? api.put(`/projects/${enc(projectId)}/engagement-lab/poc-comparisons/${enc(poc.id)}`, form)
      : api.post(`/projects/${enc(projectId)}/engagement-lab/poc-comparisons`, form)),
    '对照记录已保存');
    setSaving(false);
    if (result) onClose();
  };
  return (
    <DrawerShell title={poc ? '编辑对照' : '新建 PoC 对照'} onClose={onClose}
      onSubmit={submit} submitLabel="保存" saving={saving} wide>
      <Field label="标题" required>
        <Input value={form.title} maxLength={200}
          onChange={e => set('title', e.target.value)} placeholder="例如：订单越权修复对照" />
      </Field>
      <div className="cols">
        <Field label="对照模式" required>
          <Select value={form.mode} onChange={e => set('mode', e.target.value)}
            options={POC_MODES} />
        </Field>
        <Field label="关联漏洞">
          <Select value={form.vulnerability_id} placeholder="不关联"
            onChange={e => set('vulnerability_id', e.target.value)}
            options={vulnerabilities.map(v => ({
              value: v.id, label: `${v.title}（${v.severity}）`
            }))} />
        </Field>
      </div>
      <div className="cols">
        <Field label="对照组标签">
          <Input value={form.control_label} maxLength={100}
            onChange={e => set('control_label', e.target.value)}
            placeholder={form.mode === 'with_without' ? '无漏洞对照' : '修复前'} />
        </Field>
        <Field label="实验组标签">
          <Input value={form.experiment_label} maxLength={100}
            onChange={e => set('experiment_label', e.target.value)}
            placeholder={form.mode === 'with_without' ? '有漏洞实验' : '修复后'} />
        </Field>
      </div>
      <Field label="对照组结果">
        <Textarea rows={3} value={form.control_result} maxLength={8000}
          onChange={e => set('control_result', e.target.value)}
          placeholder="请求/响应要点、状态码、数据差异…" />
      </Field>
      <Field label="对照组证据引用">
        <Input value={form.control_evidence_ref} maxLength={1000}
          onChange={e => set('control_evidence_ref', e.target.value)}
          placeholder="证据 id / 事实 key" />
      </Field>
      <Field label="实验组结果">
        <Textarea rows={3} value={form.experiment_result} maxLength={8000}
          onChange={e => set('experiment_result', e.target.value)} />
      </Field>
      <Field label="实验组证据引用">
        <Input value={form.experiment_evidence_ref} maxLength={1000}
          onChange={e => set('experiment_evidence_ref', e.target.value)} />
      </Field>
      <div className="cols">
        <Field label="判定" required>
          <Select value={form.verdict} onChange={e => set('verdict', e.target.value)}
            options={POC_VERDICTS.map(v => ({ value: v.value, label: v.label }))} />
        </Field>
      </div>
      <Field label="判定说明" hint="两组差异如何支撑结论">
        <Textarea rows={3} value={form.verdict_note} maxLength={4000}
          onChange={e => set('verdict_note', e.target.value)} />
      </Field>
    </DrawerShell>
  );
}

/* ---------------- 应用路由图谱 ---------------- */

function RouteSection({ canWrite, routes, candidates, busy, act, projectId, onNew, onMark, onFinding }) {
  const assetCandidates = candidates.asset_endpoints || [];
  const toolCandidates = candidates.tool_paths || [];
  const known = new Set(routes.map(r => `${r.method} ${r.path}`));
  const importable = [
    ...assetCandidates.map(c => ({
      method: c.method || 'GET', path: c.path, title: c.title || '',
      source: 'asset', source_ref: c.id, asset_id: c.asset_id
    })),
    ...toolCandidates.map(c => ({
      method: 'GET', path: c.path, title: '', source: 'tool', source_ref: c.execution_id
    }))
  ].filter(c => c.path && !known.has(`${c.method} ${c.path}`));
  const coverage = routeCoverage(routes);
  return (
    <Card title="应用路由图谱" extra={canWrite ? (
      <span style={{ display: 'flex', gap: 6 }}>
        {importable.length ? (
          <Button size="sm" loading={busy === 'route-import'}
            onClick={() => act('route-import', () => api.post(
              `/projects/${enc(projectId)}/engagement-lab/routes/import`,
              { routes: importable.slice(0, 200) }),
            `已导入 ${Math.min(importable.length, 200)} 条候选路由（未测）`)}>
            导入候选（{importable.length}）
          </Button>
        ) : null}
        <Button size="sm" variant="primary" icon="plus" onClick={onNew}>人工补充路由</Button>
      </span>
    ) : null}>
      <div className="card-pad" style={{ paddingTop: 6 }}>
        <p className="muted small" style={{ marginTop: 0 }}>
          页面/API 路由来自资产端点、工具执行记录与人工补充；候选导入后
          才计入图谱且初始为未测。覆盖 {coverage.covered}/
          {Math.max(coverage.total - coverage.notApplicable, 0)}
          {coverage.percent !== null ? `（${coverage.percent}%）` : ''}
          ，不适用从分母剔除。
        </p>
        {!routes.length ? (
          <Empty title="暂无路由"
            description={importable.length
              ? `有 ${importable.length} 条候选（资产/工具记录），导入确认后进入图谱。`
              : '从资产/工具记录导入候选，或人工补充页面与 API 路由。'}
            action={canWrite ? (
              <Button size="sm" variant="primary" icon="plus" onClick={onNew}>人工补充路由</Button>
            ) : null} />
        ) : routes.map(route => {
          const tested = routeTestedMeta(route.tested_status);
          return (
            <div key={route.id} className="rowline">
              <Tag tone={route.kind === 'api' ? 'info' : 'neutral'}>
                {route.kind === 'api' ? 'API' : '页面'}
              </Tag>
              <Tag tone={tested.tone} dot>{tested.label}</Tag>
              <span className="grow">
                <strong className="mono">{route.method} {route.path}</strong>
                {route.title ? <span className="muted small"> · {route.title}</span> : null}
                <span className="muted small subline">
                  来源 {route.source === 'asset' ? '资产端点'
                    : route.source === 'tool' ? '工具记录' : '人工补充'}
                  {route.tested_by ? ` · 标记 ${route.tested_by} ${formatTime(route.tested_at)}` : ''}
                  {route.tested_note ? ` · ${route.tested_note}` : ''}
                </span>
                {(route.findings || []).map(finding => (
                  <span key={finding.id} className="small subline">
                    <Tag tone="error">发现</Tag>{' '}
                    {finding.vulnerability_title || finding.vulnerability_id}
                    {finding.severity ? `（${finding.severity}）` : ''}
                    {finding.note ? <span className="muted"> · {finding.note}</span> : null}
                    {canWrite ? (
                      <Button size="sm" variant="text" className="danger"
                        loading={busy === `finding-del-${finding.id}`}
                        onClick={() => act(`finding-del-${finding.id}`,
                          () => api.del(`/projects/${enc(projectId)}/engagement-lab/route-findings/${enc(finding.id)}`),
                          '关联已移除')}>移除关联</Button>
                    ) : null}
                  </span>
                ))}
              </span>
              {canWrite ? (
                <span style={{ display: 'flex', gap: 4, flexWrap: 'wrap' }}>
                  <Button size="sm" onClick={() => onMark(route)}>已测标记</Button>
                  <Button size="sm" onClick={() => onFinding(route)}>关联发现</Button>
                  <Button size="sm" variant="text" className="danger"
                    loading={busy === `route-del-${route.id}`}
                    onClick={() => act(`route-del-${route.id}`,
                      () => api.del(`/projects/${enc(projectId)}/engagement-lab/routes/${enc(route.id)}`),
                      '路由已删除')}>删除</Button>
                </span>
              ) : null}
            </div>
          );
        })}
      </div>
    </Card>
  );
}

function RouteDrawer({ projectId, route, act, onClose }) {
  const toast = useToast();
  const [form, setForm] = useState({
    method: route?.method || 'GET', path: route?.path || '',
    kind: route?.kind || '', title: route?.title || '',
    tested_status: route?.tested_status || 'untested',
    tested_note: route?.tested_note || '', source: 'manual'
  });
  const [saving, setSaving] = useState(false);
  const set = (key, value) => setForm(f => ({ ...f, [key]: value }));
  const submit = async () => {
    if (!form.path.trim().startsWith('/')) {
      toast.error('路由路径必须以 / 开头');
      return;
    }
    if (['not_applicable', 'finding'].includes(form.tested_status)
      && !form.tested_note.trim()) {
      toast.error('标不适用/发现问题必须填写说明');
      return;
    }
    setSaving(true);
    const result = await act('route-save', () => (route
      ? api.put(`/projects/${enc(projectId)}/engagement-lab/routes/${enc(route.id)}`, form)
      : api.post(`/projects/${enc(projectId)}/engagement-lab/routes`, form)),
    route ? '路由标记已保存' : '路由已补充');
    setSaving(false);
    if (result) onClose();
  };
  return (
    <DrawerShell title={route ? `路由标记：${route.method} ${route.path}` : '人工补充路由'}
      onClose={onClose} onSubmit={submit} submitLabel="保存" saving={saving}>
      <div className="cols">
        <Field label="方法" required>
          <Select value={form.method} onChange={e => set('method', e.target.value)}
            options={['GET', 'POST', 'PUT', 'PATCH', 'DELETE', 'HEAD', 'OPTIONS']
              .map(m => ({ value: m, label: m }))} />
        </Field>
        <Field label="种类">
          <Select value={form.kind} placeholder="按路径推断（/api 为 API）"
            onChange={e => set('kind', e.target.value)}
            options={[{ value: 'page', label: '页面' }, { value: 'api', label: 'API' }]} />
        </Field>
      </div>
      <Field label="路径" required>
        <Input value={form.path} maxLength={512}
          onChange={e => set('path', e.target.value)} placeholder="/api/orders" />
      </Field>
      <Field label="标题">
        <Input value={form.title} maxLength={200}
          onChange={e => set('title', e.target.value)} />
      </Field>
      <Field label="已测标记" required>
        <Select value={form.tested_status}
          onChange={e => set('tested_status', e.target.value)}
          options={ROUTE_TESTED.map(s => ({ value: s.value, label: s.label }))} />
      </Field>
      <Field label="标记说明" hint="不适用/发现问题必填">
        <Textarea rows={3} value={form.tested_note} maxLength={1000}
          onChange={e => set('tested_note', e.target.value)} />
      </Field>
    </DrawerShell>
  );
}

function FindingDrawer({ projectId, route, vulnerabilities, act, onClose }) {
  const toast = useToast();
  const [vulnerabilityId, setVulnerabilityId] = useState('');
  const [note, setNote] = useState('');
  const [saving, setSaving] = useState(false);
  const submit = async () => {
    if (!vulnerabilityId) { toast.error('请选择要关联的发现（漏洞）'); return; }
    setSaving(true);
    const result = await act('finding-save', () => api.post(
      `/projects/${enc(projectId)}/engagement-lab/routes/${enc(route.id)}/findings`,
      { vulnerability_id: vulnerabilityId, note }), '发现已关联，路由标记为发现问题');
    setSaving(false);
    if (result) onClose();
  };
  return (
    <DrawerShell title={`关联发现：${route.method} ${route.path}`} onClose={onClose}
      onSubmit={submit} submitLabel="关联" saving={saving}>
      <Field label="发现（漏洞）" required
        hint={vulnerabilities.length ? undefined : '本项目暂无漏洞记录'}>
        <Select value={vulnerabilityId} placeholder="请选择"
          onChange={e => setVulnerabilityId(e.target.value)}
          options={vulnerabilities.map(v => ({
            value: v.id, label: `${v.title}（${v.severity}）`
          }))} />
      </Field>
      <Field label="说明">
        <Textarea rows={3} value={note} maxLength={1000}
          onChange={e => setNote(e.target.value)} />
      </Field>
    </DrawerShell>
  );
}

/* ---------------- 流量标记头 ---------------- */

function MarkerSection({ canWrite, marker, onEdit }) {
  return (
    <Card title="流量标记头（engagement）" extra={canWrite ? (
      <Button size="sm" variant="primary" onClick={onEdit}>配置标记</Button>
    ) : null}>
      <div className="card-pad" style={{ paddingTop: 6 }}>
        <p className="muted small" style={{ marginTop: 0 }}>
          启用后，后端 HTTP 工具（http_request / web_fetch）出站请求自动带
          标记头，便于目标侧日志识别授权测试流量；目标不在项目授权范围
          内时拦截发送，标记不发往范围外。标记值是可公开标识，不含密钥。
        </p>
        <div className="rowline">
          <Tag tone={marker.enabled ? 'success' : 'neutral'} dot>
            {marker.enabled ? '已启用' : '未启用'}
          </Tag>
          <span className="grow">
            <span className="mono">{marker.header_name || 'X-CyberStrike-Engagement'}</span>
            {marker.marker_value ? (
              <span className="mono muted small">: {marker.marker_value}</span>
            ) : <span className="muted small">（保存时自动生成）</span>}
            {marker.note ? (
              <span className="muted small subline">{marker.note}</span>) : null}
            {marker.updated_by ? (
              <span className="muted small subline">
                {marker.updated_by} · {formatTime(marker.updated_at)}
              </span>) : null}
          </span>
        </div>
      </div>
    </Card>
  );
}

function MarkerDrawer({ projectId, marker, act, onClose }) {
  const toast = useToast();
  const [form, setForm] = useState({
    enabled: Boolean(marker.enabled),
    header_name: marker.header_name || 'X-CyberStrike-Engagement',
    marker_value: marker.marker_value || '', note: marker.note || '',
    regenerate: false
  });
  const [saving, setSaving] = useState(false);
  const set = (key, value) => setForm(f => ({ ...f, [key]: value }));
  const submit = async () => {
    const problem = validateMarkerForm(form);
    if (problem) { toast.error(problem); return; }
    setSaving(true);
    const result = await act('marker-save', () => api.put(
      `/projects/${enc(projectId)}/engagement-lab/marker`, form), '标记配置已保存');
    setSaving(false);
    if (result) onClose();
  };
  return (
    <DrawerShell title="配置流量标记头" onClose={onClose}
      onSubmit={submit} submitLabel="保存" saving={saving}>
      <Field label="启用状态">
        <Select value={form.enabled ? 'on' : 'off'}
          onChange={e => set('enabled', e.target.value === 'on')}
          options={[
            { value: 'on', label: '启用（出站注入 + 范围拦截）' },
            { value: 'off', label: '停用' }
          ]} />
      </Field>
      <Field label="标记头名" hint="不得覆盖 Authorization/Cookie 等敏感头">
        <Input value={form.header_name} maxLength={64}
          onChange={e => set('header_name', e.target.value)} />
      </Field>
      <Field label="标记值" hint="留空自动生成；只允许字母数字与 - _ .，不得含密钥">
        <Input value={form.marker_value} maxLength={64}
          onChange={e => set('marker_value', e.target.value)}
          placeholder="csai-engagement-…" />
      </Field>
      <Field label="重新生成">
        <Select value={form.regenerate ? 'yes' : 'no'}
          onChange={e => set('regenerate', e.target.value === 'yes')}
          options={[
            { value: 'no', label: '保留当前标记值' },
            { value: 'yes', label: '重新生成（旧值失效）' }
          ]} />
      </Field>
      <Field label="备注">
        <Textarea rows={2} value={form.note} maxLength={500}
          onChange={e => set('note', e.target.value)}
          placeholder="例如：已与客户 SOC 约定按此标记过滤" />
      </Field>
    </DrawerShell>
  );
}

/* ---------------- 花费预估与预算 ---------------- */

function CostSection({ canWrite, cost, busy, act, projectId, onBudget, onPrice }) {
  const budget = cost.budget || {};
  const meta = budgetStatusMeta(cost.status);
  const existing = cost.existing_budgets || {};
  return (
    <Card title="花费预估与预算" extra={canWrite ? (
      <span style={{ display: 'flex', gap: 6 }}>
        <Button size="sm" onClick={() => onPrice('')}>配置价格</Button>
        <Button size="sm" variant="primary" onClick={onBudget}>项目预算</Button>
      </span>
    ) : null}>
      <div className="card-pad" style={{ paddingTop: 6 }}>
        <p className="muted small" style={{ marginTop: 0 }}>
          {cost.note || '花费为真实 token 用量 × 配置价格表的估算，不是账单。'}
        </p>
        <div className="rowline">
          <Tag tone={meta.tone} dot>{meta.label}</Tag>
          <span className="grow">
            估算 <strong>{formatCents(cost.estimated_cents, budget.currency)}</strong>
            {budget.budget_cents > 0 ? (
              <span className="muted small">
                {' / '}上限 {formatCents(budget.budget_cents, budget.currency)}
                {` · ${budget.warn_percent}% 提醒 · 超预算${budget.enforcement === 'block' ? '阻断新启动' : '仅提醒'}`}
              </span>
            ) : <span className="muted small"> · 未设项目预算</span>}
            {cost.unpriced_models?.length ? (
              <span className="small subline">
                未定价模型（不计入估算，估算为下限）：{cost.unpriced_models.join('、')}
                {` · ${formatNumber(cost.unpriced_tokens ?? 0)} token`}
              </span>
            ) : null}
          </span>
        </div>
        {(cost.by_model || []).map(row => (
          <div key={row.model} className="rowline">
            <Tag tone={row.priced ? 'success' : 'warning'}>
              {row.priced ? '已定价' : '未定价'}
            </Tag>
            <span className="grow">
              <strong className="mono">{row.model}</strong>
              <span className="muted small">
                {` · 输入 ${formatNumber(row.prompt_tokens)} / 输出 ${formatNumber(row.completion_tokens)} token`}
                {` · ${formatNumber(row.model_calls)} 次调用`}
              </span>
              <span className="small subline">
                {row.priced
                  ? `估算 ${formatCents(row.estimated_cents, row.currency || budget.currency)}`
                  : '无价格源，未估算'}
              </span>
            </span>
            {canWrite ? (
              <Button size="sm" variant="text" onClick={() => onPrice(row.model)}>
                {row.priced ? '改价格' : '定价'}
              </Button>
            ) : null}
          </div>
        ))}
        {!(cost.by_model || []).length ? (
          <Empty title="暂无 token 用量"
            description="本项目尚无模型用量记录，花费估算为 0 不是已花费证明。" />
        ) : null}
        {(existing.queues || []).length || (existing.assessments || []).length ? (
          <p className="muted small">
            既有预算（与项目预算并列）：
            {(existing.queues || []).map(q =>
              ` 任务队列「${q.title || q.id}」${formatCents(q.cost_budget_cents, q.cost_currency || budget.currency)}`).join('；')}
            {(existing.assessments || []).map(a =>
              ` 深度测评「${a.name || a.id}」${formatCents(a.cost_budget_cents, a.cost_currency || budget.currency)}`).join('；')}
          </p>
        ) : null}
        {(cost.prices || []).length ? (
          <p className="muted small">
            价格表：{(cost.prices || []).map(p =>
              `${p.model} 输入 ${p.input_cents_per_million} / 输出 ${p.output_cents_per_million} 分每百万 token`).join('；')}
            {canWrite ? (cost.prices || []).map(p => (
              <Button key={p.model} size="sm" variant="text" className="danger"
                loading={busy === `price-del-${p.model}`}
                onClick={() => act(`price-del-${p.model}`, () => api.post(
                  `/projects/${enc(projectId)}/engagement-lab/model-prices/delete`,
                  { model: p.model }), `已删除 ${p.model} 价格（恢复未定价）`)}>
                删除 {p.model} 价格
              </Button>
            )) : null}
          </p>
        ) : null}
      </div>
    </Card>
  );
}

function BudgetDrawer({ projectId, budget, act, onClose }) {
  const toast = useToast();
  const [form, setForm] = useState({
    budget_yuan: budget.budget_cents ? String(budget.budget_cents / 100) : '',
    currency: budget.currency || 'CNY',
    warn_percent: String(budget.warn_percent || 80),
    enforcement: budget.enforcement || 'warn'
  });
  const [saving, setSaving] = useState(false);
  const set = (key, value) => setForm(f => ({ ...f, [key]: value }));
  const submit = async () => {
    const yuan = Number(form.budget_yuan || 0);
    const warn = Number(form.warn_percent || 80);
    if (Number.isNaN(yuan) || yuan < 0) { toast.error('预算金额不合法'); return; }
    if (!(warn >= 1 && warn <= 100)) { toast.error('提醒阈值需在 1–100%'); return; }
    setSaving(true);
    const result = await act('budget-save', () => api.put(
      `/projects/${enc(projectId)}/engagement-lab/budget`, {
        budget_cents: Math.round(yuan * 100), currency: form.currency,
        warn_percent: Math.round(warn), enforcement: form.enforcement
      }), '项目预算已保存');
    setSaving(false);
    if (result) onClose();
  };
  return (
    <DrawerShell title="项目花费预算" onClose={onClose}
      onSubmit={submit} submitLabel="保存" saving={saving}>
      <p className="muted small" style={{ marginTop: 0 }}>
        与任务队列/深度测评既有花费上限并列；估算达上限时按口径提醒
        或阻断新启动（未定价用量不冒充超限）。
      </p>
      <div className="cols">
        <Field label="预算上限（元，0 为未设置）">
          <Input value={form.budget_yuan} inputMode="decimal"
            onChange={e => set('budget_yuan', e.target.value)} placeholder="500" />
        </Field>
        <Field label="币种">
          <Input value={form.currency} maxLength={10}
            onChange={e => set('currency', e.target.value)} />
        </Field>
      </div>
      <div className="cols">
        <Field label="提醒阈值（%）">
          <Input value={form.warn_percent} inputMode="numeric"
            onChange={e => set('warn_percent', e.target.value)} />
        </Field>
        <Field label="超预算口径">
          <Select value={form.enforcement} onChange={e => set('enforcement', e.target.value)}
            options={[
              { value: 'warn', label: '仅提醒' },
              { value: 'block', label: '阻断新启动（熔断）' }
            ]} />
        </Field>
      </div>
    </DrawerShell>
  );
}

function PriceDrawer({ projectId, model, prices, act, onClose }) {
  const toast = useToast();
  const existing = prices.find(p => p.model === model);
  const [form, setForm] = useState({
    model: model || '', currency: existing?.currency || 'CNY',
    input_cents_per_million: existing ? String(existing.input_cents_per_million) : '',
    output_cents_per_million: existing ? String(existing.output_cents_per_million) : '',
    note: existing?.note || ''
  });
  const [saving, setSaving] = useState(false);
  const set = (key, value) => setForm(f => ({ ...f, [key]: value }));
  const submit = async () => {
    if (!form.model.trim()) { toast.error('模型名不能为空'); return; }
    const input = Number(form.input_cents_per_million || 0);
    const output = Number(form.output_cents_per_million || 0);
    if (Number.isNaN(input) || Number.isNaN(output) || input < 0 || output < 0) {
      toast.error('价格不合法');
      return;
    }
    if (input === 0 && output === 0) {
      toast.error('输入与输出价格不能同时为 0；无价格源请保持未定价');
      return;
    }
    setSaving(true);
    const result = await act('price-save', () => api.put(
      `/projects/${enc(projectId)}/engagement-lab/model-prices`, {
        model: form.model.trim(), currency: form.currency,
        input_cents_per_million: Math.round(input),
        output_cents_per_million: Math.round(output), note: form.note
      }), '价格已保存，估算已更新');
    setSaving(false);
    if (result) onClose();
  };
  return (
    <DrawerShell title="配置模型价格" onClose={onClose}
      onSubmit={submit} submitLabel="保存价格" saving={saving}>
      <p className="muted small" style={{ marginTop: 0 }}>
        价格表全局生效（分/百万 token）。无价格源的模型保持未定价，
        系统不估算冒充。
      </p>
      <Field label="模型名" required>
        <Input value={form.model} maxLength={200}
          onChange={e => set('model', e.target.value)} />
      </Field>
      <div className="cols">
        <Field label="输入价（分/百万 token）">
          <Input value={form.input_cents_per_million} inputMode="numeric"
            onChange={e => set('input_cents_per_million', e.target.value)}
            placeholder="200" />
        </Field>
        <Field label="输出价（分/百万 token）">
          <Input value={form.output_cents_per_million} inputMode="numeric"
            onChange={e => set('output_cents_per_million', e.target.value)}
            placeholder="800" />
        </Field>
      </div>
      <div className="cols">
        <Field label="币种">
          <Input value={form.currency} maxLength={10}
            onChange={e => set('currency', e.target.value)} />
        </Field>
        <Field label="备注（价格来源）">
          <Input value={form.note} maxLength={500}
            onChange={e => set('note', e.target.value)} placeholder="供应商价目/合同" />
        </Field>
      </div>
    </DrawerShell>
  );
}
