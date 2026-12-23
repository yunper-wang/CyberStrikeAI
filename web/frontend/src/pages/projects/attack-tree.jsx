import { useMemo, useState } from 'react';
import { api, errorMessage } from '../../lib/http.js';
import { formatNumber, formatTime } from '../../lib/format.js';
import {
  Alert, Button, Card, Drawer, Empty, ErrorState, Field, Input, Select,
  SkeletonRows, Stat, Tag, Textarea, useToast
} from '../../components/ui.jsx';
import { useResource } from './shared.jsx';
import {
  NODE_SOURCE_KINDS, NODE_STATUSES, VERIFY_STAGES, VERIFY_STATUSES,
  allowedNodeTransitions, buildTree, checklistFor, ciGateText, coverageText,
  nodeSourceLabel, nodeStatusMeta, shortHash, validateCheckForm,
  validateNodeForm, verifyStatusMeta
} from './attack-tree.js';

/**
 * 攻击任务树（项目详情页签，开源 AI 挖洞模式借鉴，只借模式不抄代码）：
 * - 渗透任务树/OPPLAN：父子节点、objective 与验收、状态流转校验、
 *   来源关联工单/用例/漏洞/事实、覆盖统计诚实口径；
 * - 实证门：no exploit no report——报告/SARIF 仅已复现确认+L3+，
 *   未达门单列阻断原因；八阶段可利用性验证清单挂漏洞/工单；
 * - 执行纪律：RoE 只读视图、执行回执（哈希/策略版本/操作者）、
 *   重复调用卡死检测 + mentor 换路建议工单（恒待批准）。
 * 只做编排、门禁与记账，不自动攻击真实目标。
 */
const enc = encodeURIComponent;

function downloadJson(filename, value) {
  const blob = new Blob([JSON.stringify(value, null, 2)],
    { type: 'application/json' });
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = filename;
  a.click();
  URL.revokeObjectURL(url);
}

export default function AttackTreePanel({ projectId, canWrite }) {
  const toast = useToast();
  const overview = useResource(
    () => api.get(`/projects/${enc(projectId)}/pentest-ops`), [projectId]);
  const data = overview.data;
  const [drawer, setDrawer] = useState(null);
  const [busy, setBusy] = useState('');
  const [checkSubject, setCheckSubject] = useState({ kind: 'vulnerability', id: '' });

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

  const tree = useMemo(() => buildTree(data?.nodes || []), [data]);

  if (overview.loading && !data) {
    return <Card pad><SkeletonRows rows={8} /></Card>;
  }
  if (overview.error && !data) {
    return (
      <Card>
        <ErrorState error={overview.error} onRetry={() => overview.reload()}
          title="攻击任务树数据加载失败" />
        <p className="muted small">
          后端重建后该接口才可用；加载失败不代表无节点，此处不伪造数据。
        </p>
      </Card>
    );
  }

  const coverage = data?.coverage || {};
  const gate = data?.gate || {};
  const roe = data?.roe || {};
  const vulns = data?.vulnerabilities || [];
  const orders = data?.source_candidates?.work_orders || [];
  const subjectOptions = checkSubject.kind === 'vulnerability'
    ? vulns.map(v => ({ value: v.id, label: `${v.title}（${v.severity}）` }))
    : orders.map(o => ({ value: o.id, label: o.title }));
  const checklist = checkSubject.id
    ? checklistFor(data?.verification_checks, checkSubject.kind, checkSubject.id)
    : [];

  const downloadSarif = async () => {
    const result = await act('sarif', () => api.get(
      `/projects/${enc(projectId)}/pentest-ops/sarif`));
    if (result?.sarif) {
      downloadJson(result.filename || 'cyberstrikeai.sarif', result.sarif);
      toast.success(`SARIF 已导出：${result.result_count} 条报告级发现（仅确认+L3+）`);
    }
  };
  const downloadGate = async () => {
    const result = await act('gate', () => api.get(
      `/projects/${enc(projectId)}/pentest-ops/gate-summary`));
    if (result) {
      downloadJson(`ci-gate-${projectId}.json`, result);
      toast.success(ciGateText(result.gate?.ci_gate));
    }
  };
  const stuckScan = async () => {
    const result = await act('stuck', () => api.post(
      `/projects/${enc(projectId)}/pentest-ops/stuck-scan`,
      { threshold: data?.stuck_threshold_default || 5 }));
    if (result?.stuck_scan) {
      const scan = result.stuck_scan;
      toast.success(
        `卡死检测：超阈值组 ${scan.groups_over_threshold}，新增告警 ${scan.alerts_created}，`
        + `mentor 建议工单 ${scan.mentor_orders_created}（待批准），已存在跳过 ${scan.skipped_existing}`);
    }
  };

  return (
    <div className="pg-attacktree">
      <style>{`.pg-attacktree section.card{margin-bottom:22px}
.pg-attacktree .tree-node{padding:8px 10px;border:1px solid var(--hairline-2);border-radius:12px;margin:8px 0;background:var(--surface)}
.pg-attacktree .tree-children{margin-left:22px;border-left:1px solid var(--hairline-2);padding-left:14px}
.pg-attacktree .meta{display:flex;gap:6px;flex-wrap:wrap;margin-top:6px}
.pg-attacktree .kv-row{display:flex;gap:10px;padding:7px 0;border-bottom:1px solid var(--hairline-2)}
.pg-attacktree .kv-key{min-width:110px;color:var(--muted)}
.pg-attacktree .toolbar-row{display:flex;gap:8px;flex-wrap:wrap;align-items:center;margin-bottom:12px}
.pg-attacktree .toolbar-row .select{border-radius:var(--radius-pill);min-height:34px;width:auto;min-width:160px}
.pg-attacktree .stage-grid{display:grid;grid-template-columns:repeat(4,minmax(150px,1fr));gap:10px}
.pg-attacktree .stage{padding:10px 12px;border:1px solid var(--hairline-2);border-radius:12px}
@media (max-width:900px){.pg-attacktree .stage-grid{grid-template-columns:repeat(2,1fr)}}
@media (max-width:640px){.pg-attacktree .stage-grid{grid-template-columns:1fr}.pg-attacktree .tree-children{margin-left:8px;padding-left:8px}}`}</style>

      <div className="grid grid-stats" style={{ marginBottom: 16 }}>
        <Stat label="任务树节点" icon="checklist"
          value={formatNumber(coverage.total ?? 0)}
          sub={coverageText(coverage)} />
        <Stat label="待探索 / 进行中" icon="search"
          value={`${formatNumber(coverage.unexplored ?? 0)} / ${formatNumber(coverage.in_progress ?? 0)}`}
          sub="未结论节点不计入覆盖分子" />
        <Stat label="报告级发现" icon="bug"
          value={formatNumber(gate.report_ready_count ?? 0)}
          sub={`未达实证门 ${formatNumber(gate.blocked_count ?? 0)} 条单列阻断`} />
        <Stat label="CI 门禁" icon="check"
          value={gate.ci_gate?.result || '—'}
          sub={ciGateText(gate.ci_gate)} />
      </div>
      {data?.note ? <Alert tone="info">{data.note}</Alert> : null}

      <Card title="攻击任务树（OPPLAN）" extra={canWrite ? (
        <Button variant="primary" onClick={() => setDrawer({ kind: 'create-node' })}>
          新建节点
        </Button>
      ) : null}>
        <p className="muted small" style={{ marginTop: 0 }}>
          根节点即 objective 目标；每个节点须有目标与验收，来源可关联工单/用例/漏洞/事实。
          父节点在子节点未结论时不能完成；终态结论改写须先重开。
        </p>
        {!tree.length ? (
          <Empty title="暂无任务树节点"
            description="新建根节点（objective）后逐层拆解攻击面，待探索/进行中/已完成/已证伪/不适用全程留痕。" />
        ) : tree.map(node => (
          <TreeNode key={node.id} node={node} canWrite={canWrite}
            onOpen={id => setDrawer({ kind: 'node', nodeId: id })}
            onAddChild={parentId => setDrawer({ kind: 'create-node', parentId })} />
        ))}
        {(data?.opplan || []).length ? (
          <>
            <h4 style={{ marginTop: 18 }}>OPPLAN 目标进度</h4>
            {data.opplan.map(item => (
              <div className="kv-row" key={item.node_id}>
                <span className="kv-key">{item.title}</span>
                <span>
                  目标：{item.objective || '—'}；验收：{item.acceptance || '未填写'}；
                  子节点{coverageText(item.children)}
                </span>
              </div>
            ))}
          </>
        ) : null}
      </Card>

      <Card title="实证门（no exploit no report）" extra={(
        <span style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
          <Button loading={busy === 'sarif'} onClick={downloadSarif}>
            导出 SARIF 2.1.0
          </Button>
          <Button loading={busy === 'gate'} onClick={downloadGate}>
            导出 CI 门禁摘要
          </Button>
        </span>
      )}>
        <Alert tone={gate.ci_gate?.result === 'fail' ? 'error'
          : gate.ci_gate?.result === 'incomplete' ? 'warning' : 'info'}>
          {gate.note} {ciGateText(gate.ci_gate)}
        </Alert>
        <h4>门禁清单</h4>
        {(gate.checklist || []).map(item => (
          <div className="kv-row" key={item}>
            <span className="kv-key">门禁</span><span>{item}</span>
          </div>
        ))}
        <h4 style={{ marginTop: 16 }}>
          未达门阻断清单（{formatNumber(gate.blocked_count ?? 0)}）
        </h4>
        {(gate.blocked || []).length ? gate.blocked.map(item => (
          <div className="kv-row" key={item.id}>
            <span className="kv-key">{item.title}</span>
            <span>
              {item.severity} · {item.verification_status} · {item.evidence_level}
              {' — '}{(item.blockers || []).join('；')}
            </span>
          </div>
        )) : <p className="muted small">无阻断项（或本项目暂无漏洞记录）。</p>}
      </Card>

      <Card title="八阶段可利用性验证清单" extra={canWrite ? (
        <Button onClick={() => setDrawer({
          kind: 'check',
          subjectKind: checkSubject.kind,
          subjectId: checkSubject.id
        })}>
          登记阶段结论
        </Button>
      ) : null}>
        <p className="muted small" style={{ marginTop: 0 }}>
          发现 → 可达 → 可触发 → 可利用 → 影响 → 负对照 → 修复验证 → 回归，
          顺序晋级；下结论须说明或证据引用，模型自述不算验证。
        </p>
        <div className="toolbar-row">
          <Select aria-label="验证主体类型" value={checkSubject.kind}
            options={[
              { value: 'vulnerability', label: '漏洞' },
              { value: 'work_order', label: '工单' }
            ]}
            onChange={e => setCheckSubject({ kind: e.target.value, id: '' })} />
          <Select aria-label="验证主体" value={checkSubject.id}
            placeholder="选择漏洞/工单查看清单" options={subjectOptions}
            onChange={e => setCheckSubject(s => ({ ...s, id: e.target.value }))} />
        </div>
        {!checkSubject.id ? (
          <Empty title="未选择验证主体"
            description="选择漏洞或工单后显示八阶段状态，缺失阶段为待验证。" />
        ) : (
          <div className="stage-grid">
            {checklist.map(stage => (
              <div className="stage" key={stage.value}>
                <strong>{stage.label}</strong>
                <div className="meta">
                  <Tag tone={verifyStatusMeta(stage.status).tone}>
                    {verifyStatusMeta(stage.status).label}
                  </Tag>
                </div>
                {stage.check ? (
                  <p className="muted small">
                    {stage.check.note || stage.check.evidence_ref || ''}
                    {stage.check.checked_by
                      ? ` · ${stage.check.checked_by} · ${formatTime(stage.check.checked_at)}`
                      : ''}
                  </p>
                ) : <p className="muted small">无记录</p>}
              </div>
            ))}
          </div>
        )}
      </Card>

      <Card title="执行纪律（RoE 只读 / 回执 / 卡死检测）" extra={canWrite ? (
        <span style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
          <Button loading={busy === 'stuck'} onClick={stuckScan}>
            运行卡死检测
          </Button>
          <Button onClick={() => setDrawer({ kind: 'receipt' })}>
            记录执行回执
          </Button>
        </span>
      ) : null}>
        <h4 style={{ marginTop: 0 }}>RoE 只读视图</h4>
        <div className="kv-row">
          <span className="kv-key">授权范围</span>
          <span>{(roe.targets || []).join('、') || '未配置 targets（见项目设置）'}</span>
        </div>
        <div className="kv-row">
          <span className="kv-key">排除</span>
          <span>{(roe.exclude || []).join('、') || '无'}</span>
        </div>
        <div className="kv-row">
          <span className="kv-key">备注/严格模式</span>
          <span>{roe.notes || '—'}{roe.strict_targets ? ' · 严格白名单' : ''}
            {roe.noise_profile ? ` · 噪声档 ${roe.noise_profile}` : ''}</span>
        </div>
        <div className="kv-row">
          <span className="kv-key">accept / 名单</span>
          <span>{roe.accept_mode} · {(roe.dispatchers || []).join('、') || '名单未配置'}
            {roe.separate_approver ? ' · 禁止自批强制分离' : ''}</span>
        </div>
        <div className="kv-row">
          <span className="kv-key">四维预算上限</span>
          <span>
            轮次 {roe.budget_caps?.max_rounds || '未设置'} · token {roe.budget_caps?.max_tokens || '未设置'}
            {' · '}分钟 {roe.budget_caps?.max_minutes || '未设置'}
            {' · '}花费 {roe.budget_caps?.max_cost_cents || '未设置'} 分
          </span>
        </div>
        <div className="kv-row">
          <span className="kv-key">策略版本</span>
          <span>{roe.policy_version || '—'}
            {roe.updated_by ? ` · ${roe.updated_by} · ${formatTime(roe.updated_at)}` : ''}</span>
        </div>
        <p className="muted small">{roe.note}</p>

        <h4 style={{ marginTop: 18 }}>卡死告警</h4>
        {(data?.stuck_alerts || []).length ? data.stuck_alerts.map(alert => (
          <div className="kv-row" key={alert.id}>
            <span className="kv-key">{alert.tool_name}</span>
            <span>
              同参数重复 {alert.repeat_count} 次（阈值 {alert.threshold}），
              参数哈希 {shortHash(alert.arguments_hash)}，
              mentor 工单 {alert.mentor_order_id || '—'}（待批准，见挖洞工单）
              {' · '}{formatTime(alert.created_at)}
            </span>
          </div>
        )) : (
          <p className="muted small">
            无告警记录。运行卡死检测后，同工具同参数达阈值
            （默认 {data?.stuck_threshold_default || 5} 次）将告警并生成 mentor 换路建议工单。
          </p>
        )}

        <h4 style={{ marginTop: 18 }}>执行回执（已记录）</h4>
        {(data?.receipts || []).length ? data.receipts.map(receipt => (
          <div className="kv-row" key={receipt.id}>
            <span className="kv-key">{receipt.tool_name}</span>
            <span>
              {receipt.summary || '—'} · {receipt.status} · 操作者 {receipt.operator}
              {' · '}{formatTime(receipt.created_at)}
              <br />
              <span className="muted small">
                命令哈希 {shortHash(receipt.command_hash)} · 回执哈希 {shortHash(receipt.receipt_hash)}
                {' · '}策略版本 {receipt.policy_version}
              </span>
            </span>
          </div>
        )) : <p className="muted small">无已记录回执（命令原文只进哈希不落库）。</p>}

        <h4 style={{ marginTop: 18 }}>工具执行派生回执（存量）</h4>
        {(data?.derived_receipts || []).length ? data.derived_receipts.slice(0, 20).map(receipt => (
          <div className="kv-row" key={receipt.id}>
            <span className="kv-key">{receipt.tool_name}</span>
            <span>
              {receipt.status} · 操作者 {receipt.operator || '未记录'}
              {' · '}{formatTime(receipt.created_at)}
              <br />
              <span className="muted small">
                命令哈希 {shortHash(receipt.command_hash)} · 回执哈希 {shortHash(receipt.receipt_hash)}
                {' · '}策略版本 {receipt.policy_version}（{receipt.policy_version_note}）
              </span>
            </span>
          </div>
        )) : <p className="muted small">本项目暂无工具执行记录。</p>}
      </Card>

      {drawer?.kind === 'create-node' ? (
        <NodeDrawer projectId={projectId} data={data} busy={busy} act={act}
          parentId={drawer.parentId || ''} onClose={() => setDrawer(null)} />
      ) : null}
      {drawer?.kind === 'node' ? (
        <NodeDetailDrawer projectId={projectId} canWrite={canWrite}
          node={(data?.nodes || []).find(n => n.id === drawer.nodeId)}
          nodes={data?.nodes || []} busy={busy} act={act}
          onClose={() => setDrawer(null)} />
      ) : null}
      {drawer?.kind === 'check' ? (
        <CheckDrawer projectId={projectId} data={data} busy={busy} act={act}
          initialKind={drawer.subjectKind} initialId={drawer.subjectId}
          onClose={() => setDrawer(null)} />
      ) : null}
      {drawer?.kind === 'receipt' ? (
        <ReceiptDrawer projectId={projectId} data={data} busy={busy} act={act}
          onClose={() => setDrawer(null)} />
      ) : null}
    </div>
  );
}

function TreeNode({ node, canWrite, onOpen, onAddChild }) {
  const meta = nodeStatusMeta(node.status);
  return (
    <div>
      <article className="tree-node" aria-label={`节点 ${node.title}`}>
        <strong style={{ cursor: 'pointer' }} role="button" tabIndex={0}
          onClick={() => onOpen(node.id)}
          onKeyDown={e => { if (e.key === 'Enter') onOpen(node.id); }}>
          {node.title}
        </strong>
        {node.orphan ? <Tag tone="warning">父节点缺失</Tag> : null}
        <div className="meta">
          <Tag tone={meta.tone}>{meta.label}</Tag>
          <Tag tone="neutral">
            {nodeSourceLabel(node.source_kind)}
            {node.source_label ? `：${node.source_label}` : ''}
          </Tag>
        </div>
        <p className="muted small" style={{ margin: '6px 0 0' }}>
          目标：{node.objective || '—'}
          {node.acceptance ? ` · 验收：${node.acceptance}` : ' · 验收未填写'}
          {node.result_note ? ` · 结论：${node.result_note}` : ''}
        </p>
        <div style={{ marginTop: 8, display: 'flex', gap: 8 }}>
          <Button size="sm" onClick={() => onOpen(node.id)}>详情/流转</Button>
          {canWrite ? (
            <Button size="sm" onClick={() => onAddChild(node.id)}>加子节点</Button>
          ) : null}
        </div>
      </article>
      {node.children?.length ? (
        <div className="tree-children">
          {node.children.map(child => (
            <TreeNode key={child.id} node={child} canWrite={canWrite}
              onOpen={onOpen} onAddChild={onAddChild} />
          ))}
        </div>
      ) : null}
    </div>
  );
}

function NodeDrawer({ projectId, data, busy, act, parentId, onClose }) {
  const toast = useToast();
  const [form, setForm] = useState({
    title: '', parent_id: parentId, objective: '', acceptance: '',
    source_kind: 'manual', source_ref: ''
  });
  const set = (key, value) => setForm(f => ({ ...f, [key]: value }));
  const candidates = data?.source_candidates || {};
  const sourceOptions = {
    work_order: (candidates.work_orders || []).map(o => ({
      value: o.id, label: `工单：${o.title}`
    })),
    logic_case: (candidates.logic_cases || []).map(c => ({
      value: c.id, label: `逻辑用例：${c.title}`
    })),
    vulnerability: (data?.vulnerabilities || []).map(v => ({
      value: v.id, label: `漏洞：${v.title}`
    })),
    fact: (candidates.facts || []).map(f => ({
      value: f.id, label: `事实：${f.title}`
    }))
  }[form.source_kind] || [];
  const submit = async () => {
    const error = validateNodeForm(form);
    if (error) {
      toast.error(error);
      return;
    }
    const result = await act('create-node', () => api.post(
      `/projects/${enc(projectId)}/pentest-ops/attack-tree/nodes`, form),
    '节点已创建（待探索）');
    if (result) onClose();
  };
  return (
    <Drawer open title="新建任务树节点" onClose={onClose} footer={(
      <>
        <Button onClick={onClose}>取消</Button>
        <Button variant="primary" loading={busy === 'create-node'} onClick={submit}>
          创建节点
        </Button>
      </>
    )}>
      <Field label="父节点" hint="留空为根节点（objective）">
        <Select value={form.parent_id} placeholder="根节点"
          options={(data?.nodes || []).map(n => ({
            value: n.id, label: n.title
          }))}
          onChange={e => set('parent_id', e.target.value)} />
      </Field>
      <Field label="节点标题" required>
        <Input value={form.title} maxLength={200}
          placeholder="例如：订单接口越权面"
          onChange={e => set('title', e.target.value)} />
      </Field>
      <Field label="objective 目标" required hint="这个节点要确认什么">
        <Textarea rows={3} value={form.objective} maxLength={2000}
          placeholder="改 id 是否可读他人订单"
          onChange={e => set('objective', e.target.value)} />
      </Field>
      <Field label="验收标准" hint="完成前必须填写并对照结论">
        <Textarea rows={2} value={form.acceptance} maxLength={2000}
          placeholder="负对照 403 / 本人 200，证据回填"
          onChange={e => set('acceptance', e.target.value)} />
      </Field>
      <Field label="来源">
        <Select value={form.source_kind} options={NODE_SOURCE_KINDS}
          onChange={e => setForm(f => ({
            ...f, source_kind: e.target.value, source_ref: ''
          }))} />
      </Field>
      {sourceOptions.length ? (
        <Field label="来源记录" hint="须为本项目真实记录，后端校验">
          <Select value={form.source_ref} placeholder="选择来源记录（可选）"
            options={sourceOptions}
            onChange={e => set('source_ref', e.target.value)} />
        </Field>
      ) : null}
    </Drawer>
  );
}

function NodeDetailDrawer({
  projectId, canWrite, node, nodes, busy, act, onClose
}) {
  const toast = useToast();
  const [note, setNote] = useState('');
  const [edit, setEdit] = useState(null);
  if (!node) {
    return (
      <Drawer open title="节点详情" onClose={onClose}>
        <Empty title="节点不存在或已刷新" description="关闭后重新打开查看。" />
      </Drawer>
    );
  }
  const form = edit || {
    title: node.title, objective: node.objective,
    acceptance: node.acceptance, parent_id: node.parent_id
  };
  const transition = async status => {
    if (['completed', 'disproven', 'not_applicable'].includes(status)
      && !note.trim()) {
      toast.error('置终态必须填写结论说明/证据引用');
      return;
    }
    const result = await act(`node-${status}`, () => api.post(
      `/projects/${enc(projectId)}/pentest-ops/attack-tree/nodes/${enc(node.id)}/transition`,
      { status, note: note.trim() }),
    `节点已置「${nodeStatusMeta(status).label}」`);
    if (result) setNote('');
  };
  const save = async () => {
    const result = await act('node-save', () => api.put(
      `/projects/${enc(projectId)}/pentest-ops/attack-tree/nodes/${enc(node.id)}`,
      form), '节点已保存');
    if (result) setEdit(null);
  };
  const remove = async () => {
    const result = await act('node-delete', () => api.del(
      `/projects/${enc(projectId)}/pentest-ops/attack-tree/nodes/${enc(node.id)}`),
    '节点已删除');
    if (result) onClose();
  };
  return (
    <Drawer open wide title={node.title} onClose={onClose}
      footer={<Button onClick={onClose}>关闭</Button>}>
      <div className="meta" style={{ marginBottom: 12 }}>
        <Tag tone={nodeStatusMeta(node.status).tone}>
          {nodeStatusMeta(node.status).label}
        </Tag>
        <Tag tone="neutral">
          {nodeSourceLabel(node.source_kind)}
          {node.source_label ? `：${node.source_label}` : ''}
        </Tag>
      </div>
      <div className="kv-row">
        <span className="kv-key">目标</span><span>{node.objective || '—'}</span>
      </div>
      <div className="kv-row">
        <span className="kv-key">验收</span><span>{node.acceptance || '未填写'}</span>
      </div>
      <div className="kv-row">
        <span className="kv-key">结论</span><span>{node.result_note || '无记录'}</span>
      </div>
      <div className="kv-row">
        <span className="kv-key">创建</span>
        <span>{node.created_by} · {formatTime(node.created_at)}</span>
      </div>

      {canWrite ? (
        <>
          <h4 style={{ marginTop: 18 }}>状态流转</h4>
          <Field label="结论说明" hint="已完成/已证伪/不适用必填（证据引用）">
            <Textarea rows={2} value={note} maxLength={2000}
              placeholder="负对照 403，证据 ev-…"
              onChange={e => setNote(e.target.value)} />
          </Field>
          <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
            {allowedNodeTransitions(node.status).map(status => (
              <Button key={status} variant="primary"
                loading={busy === `node-${status}`}
                onClick={() => transition(status)}>
                置{nodeStatusMeta(status).label}
              </Button>
            ))}
          </div>
          <h4 style={{ marginTop: 18 }}>编辑节点</h4>
          <Field label="标题">
            <Input value={form.title} maxLength={200}
              onChange={e => setEdit({ ...form, title: e.target.value })} />
          </Field>
          <Field label="objective 目标">
            <Textarea rows={2} value={form.objective} maxLength={2000}
              onChange={e => setEdit({ ...form, objective: e.target.value })} />
          </Field>
          <Field label="验收标准">
            <Textarea rows={2} value={form.acceptance} maxLength={2000}
              onChange={e => setEdit({ ...form, acceptance: e.target.value })} />
          </Field>
          <Field label="父节点" hint="不能挂到自身或后代下（防环）">
            <Select value={form.parent_id} placeholder="根节点"
              options={nodes.filter(n => n.id !== node.id).map(n => ({
                value: n.id, label: n.title
              }))}
              onChange={e => setEdit({ ...form, parent_id: e.target.value })} />
          </Field>
          <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
            <Button loading={busy === 'node-save'} onClick={save}>保存编辑</Button>
            <Button variant="danger" loading={busy === 'node-delete'} onClick={remove}>
              删除节点
            </Button>
          </div>
          <p className="muted small">有子节点的节点不能直接删除，先处理子节点。</p>
        </>
      ) : null}
    </Drawer>
  );
}

function CheckDrawer({
  projectId, data, busy, act, initialKind, initialId, onClose
}) {
  const toast = useToast();
  const [form, setForm] = useState({
    subject_kind: initialKind || 'vulnerability',
    subject_id: initialId || '',
    stage: 'discovered', status: 'passed', note: '', evidence_ref: ''
  });
  const set = (key, value) => setForm(f => ({ ...f, [key]: value }));
  const options = form.subject_kind === 'vulnerability'
    ? (data?.vulnerabilities || []).map(v => ({
      value: v.id, label: `${v.title}（${v.severity} · ${v.evidence_level}）`
    }))
    : (data?.source_candidates?.work_orders || []).map(o => ({
      value: o.id, label: o.title
    }));
  const submit = async () => {
    const error = validateCheckForm(form);
    if (error) {
      toast.error(error);
      return;
    }
    const result = await act('check', () => api.post(
      `/projects/${enc(projectId)}/pentest-ops/verification-checks`, form),
    '阶段结论已登记');
    if (result) onClose();
  };
  return (
    <Drawer open title="登记八阶段验证结论" onClose={onClose} footer={(
      <>
        <Button onClick={onClose}>取消</Button>
        <Button variant="primary" loading={busy === 'check'} onClick={submit}>
          登记
        </Button>
      </>
    )}>
      <Alert tone="info">
        顺序晋级：前置阶段未通过/不适用时，后段不能先通过。
        下结论须说明或证据引用。
      </Alert>
      <Field label="主体类型">
        <Select value={form.subject_kind}
          options={[
            { value: 'vulnerability', label: '漏洞' },
            { value: 'work_order', label: '工单' }
          ]}
          onChange={e => setForm(f => ({
            ...f, subject_kind: e.target.value, subject_id: ''
          }))} />
      </Field>
      <Field label="验证主体" required>
        <Select value={form.subject_id} placeholder="选择漏洞/工单"
          options={options}
          onChange={e => set('subject_id', e.target.value)} />
      </Field>
      <Field label="阶段">
        <Select value={form.stage} options={VERIFY_STAGES}
          onChange={e => set('stage', e.target.value)} />
      </Field>
      <Field label="结论">
        <Select value={form.status} options={VERIFY_STATUSES}
          onChange={e => set('status', e.target.value)} />
      </Field>
      <Field label="说明">
        <Textarea rows={3} value={form.note} maxLength={2000}
          placeholder="实际响应、负对照结果、影响范围…"
          onChange={e => set('note', e.target.value)} />
      </Field>
      <Field label="证据引用">
        <Input value={form.evidence_ref} maxLength={500}
          placeholder="ev-… / 证据图引用"
          onChange={e => set('evidence_ref', e.target.value)} />
      </Field>
    </Drawer>
  );
}

function ReceiptDrawer({ projectId, data, busy, act, onClose }) {
  const toast = useToast();
  const [form, setForm] = useState({
    tool_name: '', summary: '', command: '', status: 'completed',
    work_order_id: ''
  });
  const set = (key, value) => setForm(f => ({ ...f, [key]: value }));
  const submit = async () => {
    if (!form.tool_name.trim()) {
      toast.error('请填写工具/命令名');
      return;
    }
    const result = await act('receipt', () => api.post(
      `/projects/${enc(projectId)}/pentest-ops/receipts`, form),
    '执行回执已记录（命令原文只进哈希）');
    if (result) onClose();
  };
  return (
    <Drawer open title="记录执行回执" onClose={onClose} footer={(
      <>
        <Button onClick={onClose}>取消</Button>
        <Button variant="primary" loading={busy === 'receipt'} onClick={submit}>
          记录回执
        </Button>
      </>
    )}>
      <Alert tone="info">
        本操作只记账不执行命令。命令原文只计算哈希不落库；
        策略版本为记录时快照，操作者为当前登录用户。
      </Alert>
      <Field label="工具/命令名" required>
        <Input value={form.tool_name} maxLength={200}
          placeholder="例如 http_request"
          onChange={e => set('tool_name', e.target.value)} />
      </Field>
      <Field label="摘要">
        <Input value={form.summary} maxLength={1000}
          placeholder="负对照请求 / 枚举确认…"
          onChange={e => set('summary', e.target.value)} />
      </Field>
      <Field label="命令原文（只进哈希）">
        <Textarea rows={3} value={form.command} maxLength={4000}
          placeholder="粘贴实际命令，落库仅哈希"
          onChange={e => set('command', e.target.value)} />
      </Field>
      <Field label="状态">
        <Select value={form.status}
          options={[
            { value: 'completed', label: '已完成' },
            { value: 'failed', label: '失败' },
            { value: 'blocked', label: '被拦截' }
          ]}
          onChange={e => set('status', e.target.value)} />
      </Field>
      <Field label="关联工单（可选）">
        <Select value={form.work_order_id} placeholder="不关联"
          options={(data?.source_candidates?.work_orders || []).map(o => ({
            value: o.id, label: o.title
          }))}
          onChange={e => set('work_order_id', e.target.value)} />
      </Field>
    </Drawer>
  );
}
