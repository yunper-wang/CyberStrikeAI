import { useState } from 'react';
import { api, errorMessage } from '../../lib/http.js';
import { navigate } from '../../lib/router.js';
import { useAuth } from '../../lib/auth.jsx';
import { formatNumber, formatTime } from '../../lib/format.js';
import {
  capabilityBasisLabel, chainStages, evidenceRoleLabel,
  executionBasisLabel, intentBasisLabel, lineageGaps, reviewVerdictLabel
} from '../../lib/methodology.js';
import {
  REVIEW_VERDICTS, validateReview, verdictMeta
} from '../projects/evidence-graph.js';
import {
  Alert, Button, Drawer, ErrorState, Field, JsonView, Select, SkeletonRows,
  StatusTag, Tag, Textarea, useToast
} from '../../components/ui.jsx';
import { listOf, shortId, useResource } from './shared.jsx';

/**
 * 漏洞血缘与证据绑定（增强第三批）：
 * - 来源线索：会话 / 项目 / 深度测评来源 / 项目事实 / 资产，只展示真实关联，
 *   查不到明示无记录；
 * - 工具执行：证据直连执行与同会话执行分开标注，不冒充因果；
 * - 证据绑定：已绑定 operation_evidence 可查看请求/响应（需 monitor:read）
 *   并可解除绑定；同会话/同项目候选证据可新增绑定；未绑定明示未绑定，
 *   并注明流量留痕覆盖边界，不假装全留痕。
 */

const enc = encodeURIComponent;
const ROLE_OPTIONS = [
  { value: 'proof', label: '证明' },
  { value: 'baseline', label: '基线' },
  { value: 'verification', label: '复测' },
  { value: 'supporting', label: '辅助' }
];

function Section({ title, children }) {
  return (
    <div style={{ marginTop: 18 }}>
      <h4 style={{ marginBottom: 8 }}>{title}</h4>
      {children}
    </div>
  );
}

function NoRecord({ text }) {
  return <p className="faint small" style={{ margin: '4px 0' }}>{text}</p>;
}

function EvidenceRow({ record, canWrite, canViewBody, onUnbind, busy }) {
  const toast = useToast();
  const [detail, setDetail] = useState(null);
  const [loadingDetail, setLoadingDetail] = useState(false);
  const toggleDetail = async () => {
    if (detail) { setDetail(null); return; }
    setLoadingDetail(true);
    try {
      setDetail(await api.get(`/evidence/${enc(record.id)}`));
    } catch (err) {
      toast.error(errorMessage(err, '加载证据详情失败'));
    } finally {
      setLoadingDetail(false);
    }
  };
  return (
    <div style={{ borderBottom: '1px solid var(--hairline-2)', padding: '9px 2px' }}>
      <div style={{ display: 'flex', gap: 8, alignItems: 'baseline', flexWrap: 'wrap' }}>
        <Tag tone="brand">{evidenceRoleLabel(record.role)}</Tag>
        <span className="mono small" title={record.url}>
          {record.method || '—'} {record.url || '（无 URL）'}
        </span>
        {record.status ? <Tag tone={record.status >= 400 ? 'warning' : 'success'} dot>
          HTTP {record.status}
        </Tag> : null}
        {record.truncated ? <Tag tone="warning">已截断</Tag> : null}
        <span style={{ flex: 1 }} />
        {canViewBody ? (
          <Button variant="text" size="sm" loading={loadingDetail} onClick={toggleDetail}>
            {detail ? '收起请求/响应' : '查看请求/响应'}
          </Button>
        ) : null}
        <Button variant="text" size="sm"
          onClick={() => navigate('mcp', { tab: 'evidence', vulnerability: record.vulnId })}>
          证据页打开
        </Button>
        {canWrite ? (
          <Button variant="text" size="sm" loading={busy === `unbind:${record.id}`}
            onClick={() => onUnbind(record)}>解除绑定</Button>
        ) : null}
      </div>
      <p className="faint small" style={{ margin: '4px 0 0' }}>
        {formatTime(record.created_at)} · 来源 {record.source || '—'}
        {record.note ? ` · 备注：${record.note}` : ''}
        {record.execution_id ? ` · 执行 ${shortId(record.execution_id, 12)}` : ''}
      </p>
      {detail?.record ? (
        <div style={{ marginTop: 10 }}>
          <p className="muted small" style={{ margin: '0 0 6px' }}>请求头</p>
          <JsonView value={detail.record.payload?.request_headers || {}} maxHeight={180} />
          {detail.request_text ? (
            <pre className="json-view" style={{ maxHeight: 220, marginTop: 8 }}>
              {detail.request_text}
            </pre>
          ) : <NoRecord text="无请求正文记录" />}
          <p className="muted small" style={{ margin: '12px 0 6px' }}>响应头</p>
          <JsonView value={detail.record.payload?.response_headers || {}} maxHeight={180} />
          {detail.response_text ? (
            <pre className="json-view" style={{ maxHeight: 220, marginTop: 8 }}>
              {detail.response_text}
            </pre>
          ) : <NoRecord text="无响应正文记录" />}
        </div>
      ) : null}
    </div>
  );
}

function CandidateRow({ record, canWrite, onBind, busy }) {
  const [role, setRole] = useState(record.supporting_only ? 'supporting' : 'proof');
  const options = ROLE_OPTIONS.map(option => ({
    ...option,
    disabled: Boolean(record.supporting_only && option.value !== 'supporting')
  }));
  return (
    <div style={{
      display: 'flex', gap: 8, alignItems: 'center', flexWrap: 'wrap',
      borderBottom: '1px solid var(--hairline-2)', padding: '8px 2px'
    }}>
      <span className="mono small" style={{ minWidth: 0 }} title={record.url}>
        {record.method || '—'} {record.url || '（无 URL）'}
      </span>
      {record.status ? <Tag dot>HTTP {record.status}</Tag> : null}
      <span className="faint small">{formatTime(record.created_at)}</span>
      <span style={{ flex: 1 }} />
      {canWrite ? (
        <>
          <Select value={role} options={options} aria-label="证据角色"
            style={{ width: 120, flex: 'none' }}
            onChange={e => setRole(e.target.value)} />
          <Button size="sm" loading={busy === `bind:${record.id}`}
            disabled={!record.bindable}
            title={record.bindable ? undefined : '归档漏洞只读，不能新增绑定'}
            onClick={() => onBind(record, role)}>绑定到本漏洞</Button>
        </>
      ) : null}
    </div>
  );
}

export default function LineagePanel({ vulnId, canWrite, onChanged }) {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const canViewBody = hasPermission('monitor:read');
  const [busy, setBusy] = useState('');
  const [reviewOpen, setReviewOpen] = useState(false);
  const lineage = useResource(
    () => api.get(`/vulnerabilities/${enc(vulnId)}/lineage`), [vulnId]);
  const data = lineage.data?.vulnerability?.id === vulnId ? lineage.data : null;

  const bind = async (record, role) => {
    setBusy(`bind:${record.id}`);
    try {
      await api.post(`/evidence/${enc(record.id)}/bind`, {
        vulnerability_id: vulnId, role, note: ''
      });
      toast.success('证据已绑定到本漏洞');
      await lineage.reload(true);
    } catch (err) {
      toast.error(errorMessage(err, '绑定失败'));
    } finally {
      setBusy('');
    }
  };
  const unbind = async record => {
    setBusy(`unbind:${record.id}`);
    try {
      await api.del(`/evidence/${enc(record.id)}/bind`, {
        query: { vulnerability_id: vulnId, role: record.role }
      });
      toast.success('已解除绑定（证据记录本身未删除）');
      await lineage.reload(true);
    } catch (err) {
      toast.error(errorMessage(err, '解除绑定失败'));
    } finally {
      setBusy('');
    }
  };

  if (lineage.error && !data) {
    return (
      <Section title="血缘与证据绑定">
        <ErrorState error={lineage.error} title="血缘加载失败"
          onRetry={() => lineage.reload()} />
        <p className="muted small">
          后端重建后血缘接口才可用；加载失败不代表无关联，此处不伪造血缘。
        </p>
      </Section>
    );
  }
  if (!data) {
    return (
      <Section title="血缘与证据绑定">
        <SkeletonRows rows={4} />
      </Section>
    );
  }

  const bound = listOf(data, 'bound_evidence');
  const candidates = listOf(data, 'candidate_evidence');
  const executions = listOf(data, 'tool_executions');
  const chainNodes = listOf(data, 'attack_chain_nodes');
  const facts = listOf(data, 'related_facts');
  const assets = listOf(data, 'assets');
  const gaps = lineageGaps(data);
  const binding = data.evidence_binding || {};
  const intents = listOf(data, 'intents');
  const logicCases = listOf(data, 'logic_cases');
  const capabilities = listOf(data, 'capabilities');
  const reviews = listOf(data, 'independent_reviews');
  const reports = listOf(data, 'reports');
  const stages = chainStages(data);

  return (
    <section aria-label="血缘与证据绑定" style={{
      marginTop: 22, paddingTop: 16, borderTop: '1px solid var(--hairline-2)'
    }}>
      <div style={{ display: 'flex', gap: 8, alignItems: 'center', flexWrap: 'wrap' }}>
        <h4 style={{ margin: 0 }}>血缘与证据绑定</h4>
        <span style={{ flex: 1 }} />
        <Button size="sm" variant="text" icon="refresh" loading={lineage.loading}
          onClick={() => lineage.reload()}>刷新血缘</Button>
      </div>
      {gaps.length ? (
        <p className="muted small" style={{ margin: '8px 0 0' }} role="status">
          血缘缺口：{gaps.join('；')}。以下只展示查到的真实关联。
        </p>
      ) : null}
      <div aria-label="发现血缘全链" style={{
        display: 'flex', gap: 6, alignItems: 'center', flexWrap: 'wrap',
        marginTop: 12
      }}>
        {stages.map((stage, i) => (
          <span key={stage.key} style={{ display: 'inline-flex', gap: 6, alignItems: 'center' }}>
            {i > 0 ? <span className="faint" aria-hidden="true">→</span> : null}
            <Tag tone={stage.found ? 'success' : 'warning'} dot>
              {stage.label}{stage.found ? ` ${formatNumber(stage.count)}` : ' 无记录'}
            </Tag>
          </span>
        ))}
      </div>

      <Section title="来源线索">
        {data.conversation ? (
          <p className="small" style={{ margin: '4px 0' }}>
            来源会话：
            <button type="button" className="btn btn-text btn-sm"
              onClick={() => navigate('chat', { conversation: data.conversation.id })}>
              {data.conversation.title || '打开对话'}
            </button>
            <span className="faint small"> {formatTime(data.conversation.created_at)}</span>
          </p>
        ) : <NoRecord text="来源会话：无记录" />}
        {data.project ? (
          <p className="small" style={{ margin: '4px 0' }}>
            所属项目：
            <button type="button" className="btn btn-text btn-sm"
              onClick={() => navigate('projects', { id: data.project.id })}>
              {data.project.name || '打开项目'}
            </button>
          </p>
        ) : <NoRecord text="所属项目：无记录" />}
        {data.assessment_source ? (
          <p className="small" style={{ margin: '4px 0' }}>
            深度测评来源：
            <button type="button" className="btn btn-text btn-sm"
              onClick={() => navigate('deep-assessments', {
                id: data.assessment_source.assessment_id, tab: 'findings'
              })}>
              {data.assessment_source.assessment_name || '打开测评'}
            </button>
            {data.assessment_source.step_title
              ? <span className="muted small"> · 步骤 {data.assessment_source.step_title}</span>
              : null}
          </p>
        ) : <NoRecord text="深度测评来源：无记录" />}
        {facts.length ? facts.map(fact => (
          <p key={fact.id} className="small" style={{ margin: '4px 0' }}>
            项目事实 <span className="mono">{fact.fact_key}</span>：{fact.summary || '—'}
          </p>
        )) : <NoRecord text="关联项目事实：无记录" />}
        {assets.length ? assets.map(asset => (
          <p key={asset.id} className="small" style={{ margin: '4px 0' }}>
            关联资产：
            <button type="button" className="btn btn-text btn-sm"
              onClick={() => navigate('assets', { tab: 'library', id: asset.id })}>
              {asset.host || asset.domain || asset.ip || '打开资产'}
              {asset.port ? `:${asset.port}` : ''}
            </button>
          </p>
        )) : <NoRecord text="关联资产：无记录" />}
      </Section>

      <Section title={`工具执行（${formatNumber(executions.length)}）`}>
        {executions.length ? executions.slice(0, 20).map(exec => (
          <div key={exec.id} style={{
            display: 'flex', gap: 8, alignItems: 'baseline', flexWrap: 'wrap',
            borderBottom: '1px solid var(--hairline-2)', padding: '7px 2px'
          }}>
            <Tag tone={exec.basis === 'evidence_execution' ? 'brand' : 'neutral'}>
              {executionBasisLabel(exec.basis)}
            </Tag>
            <span className="mono small">{exec.tool_name || '未命名工具'}</span>
            {exec.status ? <StatusTag status={exec.status} /> : null}
            <span className="faint small">{formatTime(exec.start_time)}</span>
            <span style={{ flex: 1 }} />
            <Button variant="text" size="sm"
              onClick={() => navigate('mcp', { tab: 'monitor', id: exec.id })}>
              查看执行
            </Button>
          </div>
        )) : <NoRecord text="工具执行：无记录（未查到证据直连或同会话执行）" />}
        {executions.length > 20 ? (
          <p className="faint small">仅展示前 20 条，共 {formatNumber(executions.length)} 条。</p>
        ) : null}
      </Section>

      <Section title={`攻击链节点（${formatNumber(chainNodes.length)}）`}>
        {chainNodes.length ? chainNodes.map(node => (
          <p key={node.id} className="small" style={{ margin: '4px 0' }}>
            <Tag>{node.node_type || '节点'}</Tag>{' '}
            {node.label || node.id}
            {node.conversation_id ? (
              <button type="button" className="btn btn-text btn-sm"
                onClick={() => navigate('chat', { conversation: node.conversation_id })}>
                打开攻击链会话
              </button>
            ) : null}
          </p>
        )) : <NoRecord text="攻击链节点：无记录（尚未生成攻击链或节点已过期）" />}
      </Section>

      <Section title={`流量/工具执行证据绑定（已绑定 ${formatNumber(bound.length)}）`}>
        {bound.length ? bound.map(record => (
          <EvidenceRow key={`${record.id}-${record.role}`}
            record={{ ...record, vulnId }} canWrite={canWrite}
            canViewBody={canViewBody} onUnbind={unbind} busy={busy} />
        )) : (
          <Alert tone="warning">
            未绑定：本漏洞尚未绑定任何请求/响应或工具执行证据记录。
            {binding.has_inline_request_response
              ? '漏洞上填有手工请求/响应证据（见上方证据块），但那不等于流量留痕绑定。'
              : '漏洞上也未填写手工请求/响应证据。'}
          </Alert>
        )}
        <p className="muted small" style={{ margin: '10px 0 0' }}>
          {binding.boundary
            || '流量留痕仅覆盖经平台记录的请求响应，未绑定的流量不会自动留痕。'}
        </p>
        {!canViewBody && bound.length ? (
          <p className="faint small">
            当前账号无 monitor:read 权限，不能在此查看请求/响应正文，可在证据页按权限查看。
          </p>
        ) : null}
        {candidates.length ? (
          <>
            <h5 style={{ margin: '16px 0 6px' }}>
              可绑定候选（同会话/同项目未绑定证据，{formatNumber(candidates.length)}）
            </h5>
            {candidates.map(record => (
              <CandidateRow key={record.id} record={record} canWrite={canWrite}
                onBind={bind} busy={busy} />
            ))}
          </>
        ) : (
          <NoRecord text="可绑定候选：无记录（同会话/同项目暂无未绑定的 HTTP 证据）" />
        )}
      </Section>

      <Section title={`意图 / 逻辑用例（${formatNumber(intents.length + logicCases.length)}）`}>
        {intents.length ? intents.map((intent, i) => (
          <p key={`intent-${i}`} className="small" style={{ margin: '4px 0' }}>
            <Tag tone="info">{intentBasisLabel(intent.basis)}</Tag>{' '}
            {intent.title || intent.step_id || '未命名意图'}
            {intent.status ? <span className="muted small"> · {intent.status}</span> : null}
            {intent.assessment_id ? (
              <button type="button" className="btn btn-text btn-sm"
                onClick={() => navigate('deep-assessments', {
                  id: intent.assessment_id, tab: 'findings'
                })}>
                打开测评
              </button>
            ) : null}
          </p>
        )) : null}
        {logicCases.length ? logicCases.map(item => (
          <p key={item.id} className="small" style={{ margin: '4px 0' }}>
            <Tag>{intentBasisLabel(item.basis)}</Tag> {item.title}
            <span className="muted small">
              {' '}· {item.scenario || ''} · 结论 {item.conclusion || 'pending'}
              {item.target_ref ? ` · ${item.target_ref}` : ''}
            </span>
          </p>
        )) : null}
        {!intents.length && !logicCases.length ? (
          <NoRecord text="意图/用例：无记录（未查到测评步骤或关联逻辑用例）" />
        ) : null}
      </Section>

      <Section title={`能力（${formatNumber(capabilities.length)}）`}>
        {capabilities.length ? capabilities.map(cap => (
          <p key={cap.id} className="small" style={{ margin: '4px 0' }}>
            <Tag tone="info">{capabilityBasisLabel(cap.basis)}</Tag>{' '}
            {cap.name}
            <span className="muted small">
              {' '}· {cap.kind} · {cap.status} · v{cap.version}
              {cap.fact_key ? ` · 事实 ${cap.fact_key}` : ''}
            </span>
          </p>
        )) : <NoRecord text="能力：无记录（无测评前提引用/证据引用/关联事实能力）" />}
        {data.project?.id ? (
          <Button size="sm" variant="text"
            onClick={() => navigate('projects', {
              id: data.project.id, tab: 'evidence-graph'
            })}>
            打开项目证据图
          </Button>
        ) : null}
      </Section>

      <Section title={`独立复核（${formatNumber(reviews.length)}）`}>
        {reviews.length ? reviews.map(review => (
          <div key={review.id} style={{
            borderBottom: '1px solid var(--hairline-2)', padding: '8px 2px'
          }}>
            <Tag tone={verdictMeta(review.verdict).tone} dot>
              {reviewVerdictLabel(review.verdict)}
            </Tag>
            <span className="muted small">
              {' '}验证状态 → {review.verification_status_after || '—'}
              {review.evidence_level_after ? ` · ${review.evidence_level_after}` : ''}
              {review.reviewer ? ` · ${review.reviewer}` : ''}
              {' '}· {formatTime(review.created_at)}
            </span>
            <p className="muted small" style={{ margin: '4px 0 0' }}>
              基线 <span className="mono">{review.baseline_fact_key || '—'}</span>
              {' '}· 负对照 <span className="mono">
                {review.negative_control_fact_key || '—'}
              </span>
              {review.method ? ` · 方法：${review.method}` : ''}
            </p>
            <p className="small" style={{ margin: '4px 0 0' }}>{review.note}</p>
          </div>
        )) : <NoRecord text="独立复核：无记录（尚未带基线+负对照复核）" />}
        {canWrite && data.project?.id ? (
          <Button size="sm" style={{ marginTop: 10 }}
            onClick={() => setReviewOpen(true)}>
            发起独立复核
          </Button>
        ) : canWrite ? (
          <p className="faint small" style={{ marginTop: 8 }}>
            本漏洞无所属项目，独立复核需在项目证据图中带基线/负对照事实进行。
          </p>
        ) : null}
      </Section>

      <Section title={`报告（${formatNumber(reports.length)}）`}>
        {reports.length ? reports.map(report => (
          <p key={report.id} className="small" style={{ margin: '4px 0' }}>
            {report.title || report.id}
            <span className="muted small">
              {' '}· 报告版本 {formatNumber(report.report_version || 0)}
              {' '}· {report.has_report_markdown ? '已有报告正文' : '尚无报告正文'}
              {report.updated_at ? ` · ${formatTime(report.updated_at)}` : ''}
            </span>
          </p>
        )) : (
          <NoRecord text="报告：无记录（无归并报告正文；漏洞详情底部可按需导出 Word/Markdown，那不等于已有报告记录）" />
        )}
      </Section>
      {reviewOpen && data.project?.id ? (
        <ReviewDrawer vulnId={vulnId} projectId={data.project.id}
          onClose={() => setReviewOpen(false)}
          onSaved={async () => {
            setReviewOpen(false);
            await lineage.reload(true);
            onChanged?.();
          }} />
      ) : null}
    </section>
  );
}

function ReviewDrawer({ vulnId, projectId, onClose, onSaved }) {
  const toast = useToast();
  const graph = useResource(
    () => api.get(`/projects/${enc(projectId)}/evidence-graph`), [projectId]);
  const facts = graph.data?.facts || [];
  const [form, setForm] = useState({
    vulnerability_id: vulnId, verdict: 'verified',
    baseline_fact_id: '', negative_control_fact_id: '', method: '', note: ''
  });
  const [saving, setSaving] = useState(false);
  const update = patch => setForm(prev => ({ ...prev, ...patch }));
  const factOptions = facts.map(f => ({
    value: f.id,
    label: `${f.fact_key}${f.related_vulnerability_id === vulnId
      ? '（原始发现，不可自证）' : ''}`
  }));
  const submit = async () => {
    const error = validateReview(form, facts);
    if (error) { toast.error(error); return; }
    setSaving(true);
    try {
      await api.post(`/projects/${enc(projectId)}/evidence-graph/reviews`, form);
      toast.success(
        `独立复核已记录：${verdictMeta(form.verdict).label} → ${verdictMeta(form.verdict).mapsTo}`);
      await onSaved();
    } catch (err) {
      toast.error(errorMessage(err, '提交独立复核失败'));
    } finally {
      setSaving(false);
    }
  };
  return (
    <Drawer open wide title="独立复核（负对照强制）" onClose={onClose}
      footer={(
        <>
          <Button onClick={onClose} disabled={saving}>取消</Button>
          <Button variant="primary" loading={saving} onClick={submit}>
            提交复核结论
          </Button>
        </>
      )}>
      <Alert tone="warning">
        基线与负对照事实必填且互不相同；原始发现不能自证，
        后端会拒绝关联本漏洞的事实作引用。
      </Alert>
      {graph.error && !graph.data ? (
        <ErrorState error={graph.error} onRetry={() => graph.reload()}
          title="项目事实加载失败" />
      ) : graph.loading && !graph.data ? (
        <SkeletonRows rows={5} />
      ) : (
        <>
          <Field label="复核结论" required
            hint={`将打通漏洞验证状态：${verdictMeta(form.verdict).mapsTo}`}>
            <Select value={form.verdict} aria-label="复核结论"
              options={REVIEW_VERDICTS.map(v => ({ value: v.value, label: v.label }))}
              onChange={e => update({ verdict: e.target.value })} />
          </Field>
          <div className="form-grid">
            <Field label="基线事实" required hint="正常/预期行为的对照事实">
              <Select options={factOptions} value={form.baseline_fact_id}
                aria-label="基线事实" placeholder="选择基线事实"
                onChange={e => update({ baseline_fact_id: e.target.value })} />
            </Field>
            <Field label="负对照事实" required hint="不应触发问题的对照事实">
              <Select options={factOptions} value={form.negative_control_fact_id}
                aria-label="负对照事实" placeholder="选择负对照事实"
                onChange={e => update({ negative_control_fact_id: e.target.value })} />
            </Field>
          </div>
          <Field label="复核方法">
            <Textarea rows={2} value={form.method}
              placeholder="例如：普通用户会话重放，未登录作负对照，自身订单作基线"
              onChange={e => update({ method: e.target.value })} />
          </Field>
          <Field label="复核说明" required>
            <Textarea rows={4} value={form.note}
              placeholder="基线/负对照/目标三者的实际结果与结论依据"
              onChange={e => update({ note: e.target.value })} />
          </Field>
        </>
      )}
    </Drawer>
  );
}
