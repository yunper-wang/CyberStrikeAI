import { useState } from 'react';
import { api, errorMessage } from '../../lib/http.js';
import { navigate } from '../../lib/router.js';
import { formatNumber, formatTime } from '../../lib/format.js';
import {
  Alert, Button, Card, Drawer, Empty, ErrorState, Field, Input, Select,
  SkeletonRows, Stat, Table, Tag, Textarea, useToast
} from '../../components/ui.jsx';
import { ConfidenceTag, categoryLabel, useResource } from './shared.jsx';
import {
  CALIBRATION_STATUSES, CAPABILITY_KINDS, CAPABILITY_STATUSES,
  EVIDENCE_REF_KINDS, REFERENCE_KINDS, REVIEW_VERDICTS,
  calibrationMeta, capabilityKindLabel, capabilityStatusMeta,
  describeEvidenceRef, describeReference, validateCapability,
  validateReview, validateRevise, verdictMeta
} from './evidence-graph.js';

/**
 * 证据图与独立复核（项目详情页签）：
 * - 能力登记：已验证身份/角色/接口/解密链，带证据引用与版本，
 *   任务/深度测评/逻辑用例显式引用为前提；
 * - 事实版本：修订保留原因与影响范围，版本历史可查；
 * - 矛盾校准：同上下文矛盾事实自动生成待办，关闭须校准结论；
 * - 独立复核：基线+负对照必填，原始发现不能自证，
 *   结论与漏洞验证状态打通。
 */
const enc = encodeURIComponent;

export default function EvidenceGraphPanel({ projectId, canWrite }) {
  const toast = useToast();
  const overview = useResource(
    () => api.get(`/projects/${enc(projectId)}/evidence-graph`), [projectId]);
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
          title="证据图数据加载失败" />
        <p className="muted small">
          后端重建后证据图接口才可用；加载失败不代表无事实/能力，此处不伪造数据。
        </p>
      </Card>
    );
  }

  const counts = data?.counts || {};
  const facts = data?.facts || [];
  const capabilities = data?.capabilities || [];
  const calibrations = data?.calibrations || [];
  const reviews = data?.reviews || [];

  return (
    <div className="pg-evidence">
      <style>{`.pg-evidence section.card{margin-bottom:22px}
.pg-evidence .rowline{display:flex;gap:8px;align-items:baseline;flex-wrap:wrap;padding:8px 2px;border-bottom:1px solid var(--hairline-2)}
.pg-evidence .grow{flex:1;min-width:220px}
.pg-evidence .refline{margin:4px 0 0}`}</style>

      <div className="grid grid-stats" style={{ marginBottom: 16 }}>
        <Stat label="已验证能力" icon="shield"
          value={formatNumber(counts.verified_capability_count ?? 0)}
          sub={`共登记 ${formatNumber(counts.capability_count ?? 0)} 项 · 前提引用 ${formatNumber(counts.reference_count ?? 0)} 条`} />
        <Stat label="事实版本" icon="database"
          value={formatNumber(counts.version_count ?? 0)}
          sub={`${formatNumber(counts.fact_count ?? facts.length)} 条事实纳入版本管理`} />
        <Stat label="待校准矛盾" icon="alert"
          value={formatNumber(counts.open_calibrations ?? 0)}
          tone={(counts.open_calibrations || 0) > 0 ? 'warning' : undefined}
          sub={`校准待办共 ${formatNumber(counts.calibration_count ?? 0)} 条`} />
        <Stat label="独立复核" icon="checklist"
          value={formatNumber(counts.review_count ?? 0)}
          sub="基线+负对照强制，结论打通验证状态" />
      </div>
      {data?.note ? <Alert tone="info">{data.note}</Alert> : null}

      <CapabilitySection canWrite={canWrite} capabilities={capabilities}
        busy={busy} act={act} projectId={projectId}
        onNew={() => setDrawer({ kind: 'capability' })}
        onEdit={cap => setDrawer({ kind: 'capability', capability: cap })}
        onReference={cap => setDrawer({ kind: 'reference', capability: cap })} />

      <FactSection canWrite={canWrite} facts={facts}
        onVersions={fact => setDrawer({ kind: 'versions', fact })}
        onRevise={fact => setDrawer({ kind: 'revise', fact })} />

      <CalibrationSection canWrite={canWrite} calibrations={calibrations}
        busy={busy} act={act} projectId={projectId}
        onManual={() => setDrawer({ kind: 'calibration-new' })}
        onResolve={item => setDrawer({ kind: 'calibration', item })} />

      <ReviewSection canWrite={canWrite} reviews={reviews}
        vulnerabilities={data?.vulnerabilities || []}
        onNew={() => setDrawer({ kind: 'review' })} />

      {drawer?.kind === 'capability' ? (
        <CapabilityDrawer projectId={projectId} capability={drawer.capability}
          facts={facts} act={act} onClose={() => setDrawer(null)} />
      ) : null}
      {drawer?.kind === 'reference' ? (
        <ReferenceDrawer projectId={projectId} capability={drawer.capability}
          available={data?.available_refs || {}} act={act}
          onClose={() => setDrawer(null)} />
      ) : null}
      {drawer?.kind === 'versions' ? (
        <VersionsDrawer projectId={projectId} fact={drawer.fact}
          onClose={() => setDrawer(null)} />
      ) : null}
      {drawer?.kind === 'revise' ? (
        <ReviseDrawer projectId={projectId} fact={drawer.fact} act={act}
          onClose={() => setDrawer(null)} />
      ) : null}
      {drawer?.kind === 'calibration' ? (
        <CalibrationDrawer projectId={projectId} item={drawer.item} act={act}
          onClose={() => setDrawer(null)} />
      ) : null}
      {drawer?.kind === 'calibration-new' ? (
        <CalibrationNewDrawer projectId={projectId} facts={facts} act={act}
          onClose={() => setDrawer(null)} />
      ) : null}
      {drawer?.kind === 'review' ? (
        <ReviewDrawer projectId={projectId} facts={facts}
          vulnerabilities={data?.vulnerabilities || []} act={act}
          onClose={() => setDrawer(null)} />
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

/* ---------------- 能力登记 ---------------- */

function CapabilitySection({ canWrite, capabilities, busy, act, projectId, onNew, onEdit, onReference }) {
  return (
    <Card title="能力登记（已验证身份 / 角色 / 接口 / 解密链）" extra={canWrite ? (
      <Button size="sm" variant="primary" icon="plus" onClick={onNew}>登记能力</Button>
    ) : null}>
      <div className="card-pad" style={{ paddingTop: 6 }}>
        <p className="muted small" style={{ marginTop: 0 }}>
          只有带可核验证据引用（事实/证据/工具执行/漏洞）的能力才能登记为已验证；
          任务、深度测评与逻辑用例引用能力时记录引用版本，前提变更可追溯。
        </p>
        {!capabilities.length ? (
          <Empty title="暂无登记能力"
            description="把已验证的身份、角色、接口或解密链登记为能力，后续任务/测评显式引用为前提。"
            action={canWrite ? (
              <Button size="sm" variant="primary" icon="plus" onClick={onNew}>登记能力</Button>
            ) : null} />
        ) : capabilities.map(cap => (
          <div key={cap.id} className="rowline">
            <Tag tone="info">{capabilityKindLabel(cap.kind)}</Tag>
            <Tag tone={capabilityStatusMeta(cap.status).tone} dot>
              {capabilityStatusMeta(cap.status).label}
            </Tag>
            <span className="grow">
              <strong>{cap.name}</strong>
              <span className="muted small"> · v{cap.version}</span>
              {cap.description ? (
                <span className="muted small" style={{ display: 'block' }}>{cap.description}</span>
              ) : null}
              {cap.precondition ? (
                <span className="muted small" style={{ display: 'block' }}>
                  前提条件：{cap.precondition}
                </span>
              ) : null}
              {(cap.evidence_refs || []).map((ref, i) => (
                <span key={i} className="muted small refline" style={{ display: 'block' }}>
                  证据：{describeEvidenceRef(ref)}
                </span>
              ))}
              {(cap.references || []).map(ref => (
                <span key={ref.id} className="small refline" style={{ display: 'block' }}>
                  {describeReference(ref)}
                  {ref.note ? <span className="muted"> · {ref.note}</span> : null}
                  {canWrite ? (
                    <Button size="sm" variant="text" className="danger"
                      loading={busy === `ref-del-${ref.id}`}
                      onClick={() => act(`ref-del-${ref.id}`,
                        () => api.del(`/projects/${enc(projectId)}/evidence-graph/capability-references/${enc(ref.id)}`),
                        '前提引用已移除')}>
                      移除引用
                    </Button>
                  ) : null}
                </span>
              ))}
              {!(cap.references || []).length ? (
                <span className="faint small refline" style={{ display: 'block' }}>
                  尚无任务/测评/用例引用此能力为前提
                </span>
              ) : null}
            </span>
            {canWrite ? (
              <>
                <Button size="sm" variant="text" onClick={() => onReference(cap)}>
                  引用为前提
                </Button>
                <Button size="sm" variant="text" onClick={() => onEdit(cap)}>编辑</Button>
              </>
            ) : null}
          </div>
        ))}
      </div>
    </Card>
  );
}

function CapabilityDrawer({ projectId, capability, facts, act, onClose }) {
  const toast = useToast();
  const editing = Boolean(capability?.id);
  const [form, setForm] = useState({
    kind: capability?.kind || 'identity',
    name: capability?.name || '',
    description: capability?.description || '',
    status: capability?.status || 'verified',
    fact_id: capability?.fact_id || '',
    precondition: capability?.precondition || '',
    change_reason: ''
  });
  const [refs, setRefs] = useState(
    (capability?.evidence_refs || []).length
      ? capability.evidence_refs.map(r => ({ kind: r.kind, id: r.id, label: r.label || '' }))
      : [{ kind: 'fact', id: '', label: '' }]);
  const [saving, setSaving] = useState(false);
  const update = patch => setForm(prev => ({ ...prev, ...patch }));
  const factOptions = [{ value: '', label: '不关联事实' },
    ...facts.map(f => ({ value: f.id, label: `${f.fact_key}（${f.confidence}）` }))];

  const submit = async () => {
    const payload = { ...form, evidence_refs: refs.filter(r => r.id.trim()) };
    const error = validateCapability(payload)
      || (editing && !form.change_reason.trim() ? '修订能力必须填写变更原因' : '');
    if (error) { toast.error(error); return; }
    setSaving(true);
    const result = await act('capability-save', () => (editing
      ? api.put(`/projects/${enc(projectId)}/evidence-graph/capabilities/${enc(capability.id)}`, payload)
      : api.post(`/projects/${enc(projectId)}/evidence-graph/capabilities`, payload)),
    editing ? '能力已更新（版本递增）' : '能力已登记');
    setSaving(false);
    if (result) onClose();
  };

  return (
    <DrawerShell wide title={editing ? '编辑能力' : '登记能力'} onClose={onClose}
      onSubmit={submit} submitLabel={editing ? '保存（版本递增）' : '登记'} saving={saving}>
      <p className="muted small" style={{ marginTop: 0 }}>
        证据引用逐个核验存在与项目归属；已验证能力关联的事实须为已确认。
      </p>
      <div className="form-grid">
        <Field label="能力类型" required>
          <Select options={CAPABILITY_KINDS} value={form.kind} aria-label="能力类型"
            onChange={e => update({ kind: e.target.value })} />
        </Field>
        <Field label="状态" required>
          <Select options={CAPABILITY_STATUSES.map(s => ({ value: s.value, label: s.label }))}
            value={form.status} aria-label="能力状态"
            onChange={e => update({ status: e.target.value })} />
        </Field>
      </div>
      <Field label="能力名称" required>
        <Input value={form.name} placeholder="例如：普通用户会话（user-a）"
          onChange={e => update({ name: e.target.value })} />
      </Field>
      <Field label="说明">
        <Textarea rows={3} value={form.description}
          placeholder="这项能力能做什么、边界在哪"
          onChange={e => update({ description: e.target.value })} />
      </Field>
      <Field label="关联事实" hint="可选；已验证能力关联事实须为已确认（confirmed）">
        <Select options={factOptions} value={form.fact_id} aria-label="关联事实"
          onChange={e => update({ fact_id: e.target.value })} />
      </Field>
      <Field label="前提条件" hint="引用方须满足的条件，如会话未过期、目标在授权范围">
        <Textarea rows={2} value={form.precondition}
          onChange={e => update({ precondition: e.target.value })} />
      </Field>
      <h4 style={{ margin: '16px 0 8px', fontSize: 13 }}>证据引用（至少一条）</h4>
      {refs.map((ref, i) => (
        <div key={i} style={{ display: 'flex', gap: 8, marginBottom: 8, flexWrap: 'wrap' }}>
          <Select options={EVIDENCE_REF_KINDS} value={ref.kind} aria-label="证据类型"
            style={{ width: 130, flex: 'none' }}
            onChange={e => setRefs(prev => prev.map((r, j) =>
              (j === i ? { ...r, kind: e.target.value } : r)))} />
          {ref.kind === 'fact' ? (
            <Select options={factOptions.slice(1)} value={ref.id} aria-label="证据事实"
              placeholder="选择事实" style={{ flex: 1, minWidth: 200 }}
              onChange={e => setRefs(prev => prev.map((r, j) =>
                (j === i ? { ...r, id: e.target.value } : r)))} />
          ) : (
            <Input value={ref.id} placeholder="证据/执行/漏洞 ID"
              style={{ flex: 1, minWidth: 200 }} aria-label="证据引用 ID"
              onChange={e => setRefs(prev => prev.map((r, j) =>
                (j === i ? { ...r, id: e.target.value } : r)))} />
          )}
          <Button size="sm" variant="text" className="danger"
            onClick={() => setRefs(prev => prev.filter((_, j) => j !== i))}>
            删除
          </Button>
        </div>
      ))}
      <Button size="sm" icon="plus"
        onClick={() => setRefs(prev => [...prev, { kind: 'fact', id: '', label: '' }])}>
        添加证据引用
      </Button>
      <Field label="变更原因" required={editing}
        hint={editing ? '写入能力版本历史' : '可选，写入版本历史'}>
        <Textarea rows={2} value={form.change_reason}
          onChange={e => update({ change_reason: e.target.value })} />
      </Field>
    </DrawerShell>
  );
}

function ReferenceDrawer({ projectId, capability, available, act, onClose }) {
  const toast = useToast();
  const [refKind, setRefKind] = useState('task_queue');
  const [refId, setRefId] = useState('');
  const [note, setNote] = useState('');
  const [saving, setSaving] = useState(false);
  const targets = {
    task_queue: available.task_queues || [],
    deep_assessment: available.deep_assessments || [],
    logic_case: available.logic_cases || []
  }[refKind] || [];
  const submit = async () => {
    if (!refId) { toast.error('请选择引用目标（须先在本项目创建任务/测评/用例）'); return; }
    setSaving(true);
    const result = await act('reference-save', () => api.post(
      `/projects/${enc(projectId)}/evidence-graph/capabilities/${enc(capability.id)}/references`,
      { ref_kind: refKind, ref_id: refId, note }),
    '已引用为前提（记录当前能力版本）');
    setSaving(false);
    if (result) onClose();
  };
  return (
    <DrawerShell title={`引用能力为前提：${capability.name}`} onClose={onClose}
      onSubmit={submit} submitLabel="确认引用" saving={saving}>
      <p className="muted small" style={{ marginTop: 0 }}>
        引用记录能力当前版本 v{capability.version}；能力后续修订不会悄悄改变
        已引用前提的版本口径，血缘中可追溯。
      </p>
      <Field label="引用方类型" required>
        <Select options={REFERENCE_KINDS} value={refKind} aria-label="引用方类型"
          onChange={e => { setRefKind(e.target.value); setRefId(''); }} />
      </Field>
      <Field label="引用目标" required
        hint={targets.length ? undefined : '本项目暂无此类目标，请先创建任务/深度测评/逻辑用例'}>
        <Select value={refId} aria-label="引用目标" placeholder="选择目标"
          options={targets.map(t => ({
            value: t.id, label: `${t.label || t.id}${t.status ? `（${t.status}）` : ''}`
          }))}
          onChange={e => setRefId(e.target.value)} />
      </Field>
      <Field label="引用说明">
        <Textarea rows={2} value={note} placeholder="为何此任务/测评依赖该能力"
          onChange={e => setNote(e.target.value)} />
      </Field>
    </DrawerShell>
  );
}

/* ---------------- 事实版本 ---------------- */

function FactSection({ canWrite, facts, onVersions, onRevise }) {
  return (
    <Card title="事实版本与修订">
      <div className="card-pad" style={{ paddingTop: 6 }}>
        <p className="muted small" style={{ marginTop: 0 }}>
          事实每次内容变更自动落版本；在此修订须填写原因与影响范围。
          存量事实首次纳入时为 v1 基线快照，历史原因如实标注未记录。
        </p>
        <Table sortable={false} rows={facts} rowKey={r => r.id}
          emptyTitle="暂无项目事实"
          emptyDescription="先在事实黑板沉淀事实，再在此登记能力与复核。"
          columns={[
            {
              key: 'fact', label: '事实', ellipsis: true, title: r => r.fact_key,
              render: r => (
                <span>
                  <span className="mono small">{r.fact_key}</span>
                  <span className="muted small ellipsis" style={{ display: 'block' }}
                    title={r.summary}>{r.summary || '—'}</span>
                </span>
              )
            },
            {
              key: 'category', label: '分类', width: 110,
              render: r => <Tag>{categoryLabel(r.category)}</Tag>
            },
            {
              key: 'confidence', label: '置信度', width: 120,
              render: r => <ConfidenceTag value={r.confidence} />
            },
            {
              key: 'version', label: '版本', width: 130,
              render: r => (
                <span>
                  v{formatNumber(r.latest_version || 0)}
                  <span className="muted small">
                    {' '}· 共 {formatNumber(r.version_count || 0)} 版
                  </span>
                </span>
              )
            }
          ]}
          actions={r => (
            <>
              <Button size="sm" variant="text" onClick={() => onVersions(r)}>
                版本历史
              </Button>
              {canWrite ? (
                <Button size="sm" variant="text" onClick={() => onRevise(r)}>修订</Button>
              ) : null}
            </>
          )} />
      </div>
    </Card>
  );
}

function VersionsDrawer({ projectId, fact, onClose }) {
  const versions = useResource(
    () => api.get(`/projects/${enc(projectId)}/evidence-graph/facts/${enc(fact.id)}/versions`),
    [projectId, fact.id]);
  const list = versions.data?.versions || [];
  return (
    <Drawer open wide title={`版本历史：${fact.fact_key}`} onClose={onClose}
      footer={<Button onClick={onClose}>关闭</Button>}>
      {versions.error && !versions.data ? (
        <ErrorState error={versions.error} onRetry={() => versions.reload()} />
      ) : versions.loading && !versions.data ? (
        <SkeletonRows rows={5} />
      ) : !list.length ? (
        <p className="muted small">暂无版本记录。</p>
      ) : list.map(v => (
        <div key={v.id} className="rowline" style={{ display: 'block' }}>
          <div style={{ display: 'flex', gap: 8, alignItems: 'baseline', flexWrap: 'wrap' }}>
            <Tag tone="info">v{v.version}</Tag>
            <ConfidenceTag value={v.confidence} />
            <span className="faint small">{formatTime(v.created_at)}</span>
            {v.changed_by ? <span className="muted small">{v.changed_by}</span> : null}
          </div>
          <p className="small" style={{ margin: '6px 0 0' }}>{v.summary || '—'}</p>
          {v.body ? (
            <pre className="json-view" style={{ maxHeight: 180, marginTop: 8 }}>{v.body}</pre>
          ) : null}
          <p className="muted small" style={{ margin: '6px 0 0' }}>
            修订原因：{v.change_reason || '未记录'}
          </p>
          <p className="muted small" style={{ margin: '2px 0 0' }}>
            影响范围：{v.impact_scope || '未记录'}
          </p>
        </div>
      ))}
    </Drawer>
  );
}

function ReviseDrawer({ projectId, fact, act, onClose }) {
  const toast = useToast();
  const [form, setForm] = useState({
    category: fact.category || 'note',
    summary: fact.summary || '',
    body: fact.body || '',
    confidence: fact.confidence || 'tentative',
    change_reason: '',
    impact_scope: ''
  });
  const [saving, setSaving] = useState(false);
  const update = patch => setForm(prev => ({ ...prev, ...patch }));
  const submit = async () => {
    const error = validateRevise(form);
    if (error) { toast.error(error); return; }
    setSaving(true);
    const result = await act('fact-revise', () => api.post(
      `/projects/${enc(projectId)}/evidence-graph/facts/${enc(fact.id)}/revise`, form),
    '事实已修订（新版本已落，矛盾将自动生成校准待办）');
    setSaving(false);
    if (result) onClose();
  };
  return (
    <DrawerShell wide title={`修订事实：${fact.fact_key}`} onClose={onClose}
      onSubmit={submit} submitLabel="保存修订" saving={saving}>
      <div className="form-grid">
        <Field label="分类">
          <Input value={form.category}
            onChange={e => update({ category: e.target.value })} />
        </Field>
        <Field label="置信度">
          <Select value={form.confidence} aria-label="置信度"
            options={[
              { value: 'tentative', label: '待确认' },
              { value: 'confirmed', label: '已确认' },
              { value: 'deprecated', label: '已废弃' }
            ]}
            onChange={e => update({ confidence: e.target.value })} />
        </Field>
      </div>
      <Field label="摘要" required>
        <Textarea rows={2} value={form.summary}
          onChange={e => update({ summary: e.target.value })} />
      </Field>
      <Field label="正文">
        <Textarea code rows={7} value={form.body}
          onChange={e => update({ body: e.target.value })} />
      </Field>
      <Field label="修订原因" required hint="写入版本历史">
        <Textarea rows={2} value={form.change_reason}
          placeholder="例如：独立复核后确认原结论不成立"
          onChange={e => update({ change_reason: e.target.value })} />
      </Field>
      <Field label="影响范围" required hint="受影响的能力/用例/结论">
        <Textarea rows={2} value={form.impact_scope}
          placeholder="例如：影响普通用户会话能力与越权结论"
          onChange={e => update({ impact_scope: e.target.value })} />
      </Field>
    </DrawerShell>
  );
}

/* ---------------- 矛盾校准 ---------------- */

function CalibrationSection({ canWrite, calibrations, busy, act, projectId, onManual, onResolve }) {
  const scan = () => act('calibration-scan',
    () => api.post(`/projects/${enc(projectId)}/evidence-graph/calibrations/scan`),
    '矛盾扫描完成（新待办见列表）');
  return (
    <Card title="矛盾断言校准" extra={canWrite ? (
      <span style={{ display: 'inline-flex', gap: 8 }}>
        <Button size="sm" loading={busy === 'calibration-scan'} onClick={scan}>
          扫描矛盾
        </Button>
        <Button size="sm" variant="primary" icon="plus" onClick={onManual}>
          手工校准
        </Button>
      </span>
    ) : null}>
      <div className="card-pad" style={{ paddingTop: 6 }}>
        <p className="muted small" style={{ marginTop: 0 }}>
          同上下文极性相反、或已确认与已废弃并存的事实会自动生成校准待办
          （事实写入即触发，扫描幂等）。启发式只生成待办，不自动改事实；
          关闭待办必须写校准结论。
        </p>
        {!calibrations.length ? (
          <Empty title="暂无校准待办"
            description="当前事实间未检出同上下文矛盾；新事实写入后会自动再检。" />
        ) : calibrations.map(item => (
          <div key={item.id} className="rowline">
            <Tag tone={calibrationMeta(item.status).tone} dot>
              {calibrationMeta(item.status).label}
            </Tag>
            <Tag>{item.origin === 'auto' ? '自动生成' : '手工创建'}</Tag>
            <span className="grow">
              <span className="mono small">{item.fact_a_key || item.fact_a_id}</span>
              {' ↔ '}
              <span className="mono small">{item.fact_b_key || item.fact_b_id}</span>
              <span className="muted small" style={{ display: 'block' }}>{item.reason}</span>
              <span className="muted small" style={{ display: 'block' }}>
                上下文 {item.context_key}
                {item.fact_a_summary ? ` · A：${item.fact_a_summary}` : ''}
                {item.fact_b_summary ? ` · B：${item.fact_b_summary}` : ''}
              </span>
              {item.resolution ? (
                <span className="small" style={{ display: 'block' }}>
                  校准结论：{item.resolution}
                  {item.resolved_by ? <span className="muted">（{item.resolved_by}）</span> : null}
                </span>
              ) : null}
            </span>
            {canWrite && item.status === 'open' ? (
              <Button size="sm" variant="text" onClick={() => onResolve(item)}>
                校准处理
              </Button>
            ) : null}
          </div>
        ))}
      </div>
    </Card>
  );
}

function CalibrationDrawer({ projectId, item, act, onClose }) {
  const toast = useToast();
  const [status, setStatus] = useState('resolved');
  const [resolution, setResolution] = useState('');
  const [saving, setSaving] = useState(false);
  const submit = async () => {
    if (!resolution.trim()) { toast.error('关闭校准待办必须填写校准结论'); return; }
    setSaving(true);
    const result = await act('calibration-save', () => api.put(
      `/projects/${enc(projectId)}/evidence-graph/calibrations/${enc(item.id)}`,
      { status, resolution }),
    '校准待办已处理');
    setSaving(false);
    if (result) onClose();
  };
  return (
    <DrawerShell title="校准处理" onClose={onClose} onSubmit={submit}
      submitLabel="保存校准结论" saving={saving}>
      <p className="small" style={{ marginTop: 0 }}>
        <span className="mono">{item.fact_a_key}</span> ↔{' '}
        <span className="mono">{item.fact_b_key}</span>
      </p>
      <p className="muted small">{item.reason}</p>
      <Field label="处理结果" required>
        <Select value={status} aria-label="处理结果"
          options={CALIBRATION_STATUSES.filter(s => s.value !== 'open')
            .map(s => ({ value: s.value, label: s.label }))}
          onChange={e => setStatus(e.target.value)} />
      </Field>
      <Field label="校准结论" required hint="哪条成立、依据什么（基线/负对照/复核记录）">
        <Textarea rows={4} value={resolution}
          placeholder="例如：以独立复核为准，普通用户可访问成立；403 为未登录负对照"
          onChange={e => setResolution(e.target.value)} />
      </Field>
      <p className="muted small">
        校准结论不会自动改事实；需要改事实时到上方「修订」并填写原因与影响范围。
      </p>
    </DrawerShell>
  );
}

function CalibrationNewDrawer({ projectId, facts, act, onClose }) {
  const toast = useToast();
  const [form, setForm] = useState({ fact_a_id: '', fact_b_id: '', reason: '' });
  const [saving, setSaving] = useState(false);
  const options = facts.map(f => ({ value: f.id, label: `${f.fact_key} · ${f.summary || ''}` }));
  const submit = async () => {
    if (!form.fact_a_id || !form.fact_b_id || form.fact_a_id === form.fact_b_id) {
      toast.error('请选择两条不同事实'); return;
    }
    if (!form.reason.trim()) { toast.error('请填写矛盾说明'); return; }
    setSaving(true);
    const result = await act('calibration-new', () => api.post(
      `/projects/${enc(projectId)}/evidence-graph/calibrations`, form),
    '校准待办已创建');
    setSaving(false);
    if (result) onClose();
  };
  return (
    <DrawerShell title="手工创建校准待办" onClose={onClose} onSubmit={submit}
      submitLabel="创建待办" saving={saving}>
      <Field label="事实 A" required>
        <Select options={options} value={form.fact_a_id} aria-label="事实 A"
          placeholder="选择事实"
          onChange={e => setForm(prev => ({ ...prev, fact_a_id: e.target.value }))} />
      </Field>
      <Field label="事实 B" required>
        <Select options={options} value={form.fact_b_id} aria-label="事实 B"
          placeholder="选择事实"
          onChange={e => setForm(prev => ({ ...prev, fact_b_id: e.target.value }))} />
      </Field>
      <Field label="矛盾说明" required>
        <Textarea rows={3} value={form.reason}
          onChange={e => setForm(prev => ({ ...prev, reason: e.target.value }))} />
      </Field>
    </DrawerShell>
  );
}

/* ---------------- 独立复核 ---------------- */

function ReviewSection({ canWrite, reviews, vulnerabilities, onNew }) {
  return (
    <Card title="独立复核（负对照强制）" extra={canWrite ? (
      <Button size="sm" variant="primary" icon="plus" onClick={onNew}>发起复核</Button>
    ) : null}>
      <div className="card-pad" style={{ paddingTop: 6 }}>
        <p className="muted small" style={{ marginTop: 0 }}>
          复核必须引用基线事实与负对照事实，且原始发现不能自证
          （关联该漏洞的事实不能作基线/负对照）。结论已验证/未复现/待补证
          分别打通漏洞验证状态已复现确认/已排除/人工复核。
        </p>
        {!reviews.length ? (
          <Empty title="暂无独立复核记录"
            description={vulnerabilities.length
              ? '选择项目漏洞，带基线与负对照事实发起复核。'
              : '本项目暂无漏洞记录，复核对象为空。'}
            action={canWrite && vulnerabilities.length ? (
              <Button size="sm" variant="primary" icon="plus" onClick={onNew}>
                发起复核
              </Button>
            ) : null} />
        ) : reviews.map(review => (
          <div key={review.id} className="rowline">
            <Tag tone={verdictMeta(review.verdict).tone} dot>
              {verdictMeta(review.verdict).label}
            </Tag>
            <span className="grow">
              <strong>{review.vulnerability_title || review.vulnerability_id}</strong>
              <span className="muted small">
                {' '}· 验证状态 → {review.verification_status_after || '—'}
                {review.evidence_level_after ? ` · ${review.evidence_level_after}` : ''}
                {review.reviewer ? ` · ${review.reviewer}` : ''}
                {' '}· {formatTime(review.created_at)}
              </span>
              <span className="muted small" style={{ display: 'block' }}>
                基线 <span className="mono">{review.baseline_fact_key || '—'}</span>
                {' '}· 负对照 <span className="mono">{review.negative_control_fact_key || '—'}</span>
              </span>
              {review.method ? (
                <span className="muted small" style={{ display: 'block' }}>
                  方法：{review.method}
                </span>
              ) : null}
              <span className="small" style={{ display: 'block' }}>{review.note}</span>
            </span>
            <Button size="sm" variant="text"
              onClick={() => navigate('vulnerabilities', { id: review.vulnerability_id })}>
              查看漏洞
            </Button>
          </div>
        ))}
      </div>
    </Card>
  );
}

function ReviewDrawer({ projectId, facts, vulnerabilities, act, onClose }) {
  const toast = useToast();
  const [form, setForm] = useState({
    vulnerability_id: '', verdict: 'verified',
    baseline_fact_id: '', negative_control_fact_id: '',
    method: '', note: ''
  });
  const [saving, setSaving] = useState(false);
  const update = patch => setForm(prev => ({ ...prev, ...patch }));
  const factOptions = facts.map(f => ({
    value: f.id,
    label: `${f.fact_key}${f.related_vulnerability_id
      && f.related_vulnerability_id === form.vulnerability_id
      ? '（原始发现，不可自证）' : ''}`
  }));
  const submit = async () => {
    const error = validateReview(form, facts);
    if (error) { toast.error(error); return; }
    setSaving(true);
    const result = await act('review-save', () => api.post(
      `/projects/${enc(projectId)}/evidence-graph/reviews`, form),
    `独立复核已记录：${verdictMeta(form.verdict).label} → ${verdictMeta(form.verdict).mapsTo}`);
    setSaving(false);
    if (result) onClose();
  };
  return (
    <DrawerShell wide title="独立复核" onClose={onClose} onSubmit={submit}
      submitLabel="提交复核结论" saving={saving}>
      <Alert tone="warning">
        负对照强制：基线与负对照事实必填且互不相同；原始发现不能自证，
        后端会拒绝关联该漏洞的事实作引用。
      </Alert>
      <Field label="复核漏洞" required>
        <Select value={form.vulnerability_id} aria-label="复核漏洞" placeholder="选择漏洞"
          options={vulnerabilities.map(v => ({
            value: v.id,
            label: `${v.title || v.id}（${v.severity || ''} · ${v.verification_status || 'pending'}）`
          }))}
          onChange={e => update({ vulnerability_id: e.target.value })} />
      </Field>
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
    </DrawerShell>
  );
}
