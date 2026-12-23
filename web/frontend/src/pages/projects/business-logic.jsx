import { useMemo, useState } from 'react';
import { api, errorMessage } from '../../lib/http.js';
import { navigate } from '../../lib/router.js';
import { formatNumber } from '../../lib/format.js';
import {
  Alert, Button, Card, Checkbox, Confirm, Drawer, Empty, ErrorState, Field,
  Input, Select, SkeletonRows, Stat, Table, Tag, Textarea, Toolbar, useToast
} from '../../components/ui.jsx';
import { useResource } from './shared.jsx';
import {
  CASE_STATUSES, CHECK_STATUSES, CONCLUSIONS, EDGE_RELATIONS, NODE_KINDS,
  SOURCE_LABELS, caseStatusLabel, caseToIntent, checkMeta, conclusionMeta,
  coverageFromChecklist, describeEdge, groupNodes, nodeKindLabel,
  relationLabel, validateConclusion
} from './business-logic.js';

/**
 * 业务逻辑挖洞（项目详情页签）：业务链路建模（接口依赖/角色权限/状态
 * 流转）+ 假设驱动用例（假设/预期/实际/结论）+ 逻辑检查清单与覆盖。
 * 资产端点/项目事实/工具记录只作候选建议，人工确认后才加入链路。
 */
const enc = encodeURIComponent;

export default function BusinessLogicPanel({ projectId, canWrite }) {
  const toast = useToast();
  const overview = useResource(() => api.get(`/projects/${enc(projectId)}/business-logic`), [projectId]);
  const data = overview.data;
  const flows = data?.flows || [];
  const cases = data?.cases || [];
  const checklist = data?.checklist || [];
  const coverage = data?.coverage || coverageFromChecklist(checklist);
  const [flowId, setFlowId] = useState('');
  const flow = flows.find(f => f.id === flowId) || flows[0] || null;
  const [drawer, setDrawer] = useState(null); // {kind, ...}
  const [confirm, setConfirm] = useState(null);
  const [busy, setBusy] = useState('');

  const apply = payload => {
    const next = payload?.overview || payload;
    if (next?.flows) overview.reload(true);
    return next;
  };
  const act = async (key, fn, success) => {
    setBusy(key);
    try {
      const result = await fn();
      apply(result);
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
          title="业务逻辑数据加载失败" />
      </Card>
    );
  }

  return (
    <div className="pg-bizlogic">
      <style>{`.pg-bizlogic .flow-pills{display:flex;gap:8px;flex-wrap:wrap;margin-bottom:14px}
.pg-bizlogic .node-cols{display:grid;grid-template-columns:repeat(auto-fit,minmax(210px,1fr));gap:0 28px}
.pg-bizlogic .node-col h4{margin:0 0 8px;font-size:13px}
.pg-bizlogic .node-row{display:flex;gap:8px;align-items:baseline;padding:7px 0;border-bottom:1px solid var(--hairline-2)}
.pg-bizlogic .node-row .grow{flex:1;min-width:0}
.pg-bizlogic .edge-row{display:flex;gap:8px;align-items:baseline;padding:6px 0;border-bottom:1px solid var(--hairline-2)}
.pg-bizlogic .check-row2{display:flex;gap:10px;align-items:center;padding:7px 0;border-bottom:1px solid var(--hairline-2);flex-wrap:wrap}
.pg-bizlogic .check-row2 .grow{flex:1;min-width:220px}
.pg-bizlogic section.card{margin-bottom:22px}`}</style>

      <div className="grid grid-stats" style={{ marginBottom: 16 }}>
        <Stat label="业务链路" icon="branch" value={formatNumber(coverage.flow_count ?? flows.length)}
          sub={`${formatNumber(coverage.node_count ?? 0)} 节点 · ${formatNumber(coverage.edge_count ?? 0)} 关系`} />
        <Stat label="逻辑用例" icon="checklist" value={formatNumber(coverage.case_count ?? cases.length)}
          sub={`待验证 ${formatNumber(coverage.pending_cases ?? 0)} · 已确认问题 ${formatNumber(coverage.confirmed_cases ?? 0)}`} />
        <Stat label="清单覆盖" icon="target"
          value={`${formatNumber(coverage.coverage_percent ?? 0)}%`}
          sub={`已覆盖 ${formatNumber(coverage.covered_items ?? 0)} / 适用 ${formatNumber(coverage.applicable_items ?? 0)} 项`} />
        <Stat label="未测条目" icon="alert" value={formatNumber(coverage.untested_items ?? 0)}
          tone={(coverage.untested_items || 0) > 0 ? 'warning' : undefined}
          sub={(coverage.issue_found_items || 0) > 0
            ? `发现问题 ${formatNumber(coverage.issue_found_items)} 项` : '未测不计覆盖'} />
      </div>

      <FlowSection projectId={projectId} canWrite={canWrite} flows={flows} flow={flow}
        derived={data?.derived} busy={busy}
        onSelectFlow={setFlowId}
        onNewFlow={() => setDrawer({ kind: 'flow' })}
        onEditFlow={f => setDrawer({ kind: 'flow', flow: f })}
        onDeleteFlow={f => setConfirm({
          title: '删除业务链路', danger: true, confirmLabel: '删除链路',
          message: `删除链路「${f.name}」及其节点/关系？关联用例保留但解除链路关联。`,
          run: () => act('flow-del', () => api.del(`/projects/${enc(projectId)}/business-logic/flows/${enc(f.id)}`), '链路已删除')
        })}
        onNewNode={preset => setDrawer({ kind: 'node', flow, preset })}
        onEditNode={node => setDrawer({ kind: 'node', flow, node })}
        onDeleteNode={node => setConfirm({
          title: '删除节点', danger: true, confirmLabel: '删除节点',
          message: `删除节点「${node.name}」及其关系？`,
          run: () => act('node-del', () => api.del(`/projects/${enc(projectId)}/business-logic/nodes/${enc(node.id)}`), '节点已删除')
        })}
        onNewEdge={() => setDrawer({ kind: 'edge', flow })}
        onDeleteEdge={edge => act('edge-del',
          () => api.del(`/projects/${enc(projectId)}/business-logic/edges/${enc(edge.id)}`), '关系已删除')} />

      <CaseSection projectId={projectId} canWrite={canWrite} cases={cases} flows={flows}
        flow={flow} scenarios={data?.scenarios || []} busy={busy} act={act}
        onNew={() => setDrawer({ kind: 'case', flow })}
        onEdit={c => setDrawer({ kind: 'case', testCase: c })}
        onGenerate={() => setDrawer({ kind: 'generate', flow })}
        onConvertDeep={c => setDrawer({ kind: 'convert-deep', testCase: c })}
        onDelete={c => setConfirm({
          title: '删除用例', danger: true, confirmLabel: '删除用例',
          message: `删除用例「${c.title}」？已转出的任务/意图不受影响。`,
          run: () => act('case-del', () => api.del(`/projects/${enc(projectId)}/business-logic/cases/${enc(c.id)}`), '用例已删除')
        })} />

      <ChecklistSection projectId={projectId} canWrite={canWrite}
        checklist={checklist} coverage={coverage} busy={busy} act={act}
        onMark={(scenario, item) => setDrawer({ kind: 'check', scenario, item })} />

      {drawer?.kind === 'flow' ? (
        <FlowDrawer projectId={projectId} flow={drawer.flow} act={act}
          onClose={() => setDrawer(null)}
          onSaved={id => { setDrawer(null); if (id) setFlowId(id); }} />
      ) : null}
      {drawer?.kind === 'node' ? (
        <NodeDrawer projectId={projectId} flow={drawer.flow} node={drawer.node}
          preset={drawer.preset} act={act} onClose={() => setDrawer(null)} />
      ) : null}
      {drawer?.kind === 'edge' ? (
        <EdgeDrawer projectId={projectId} flow={drawer.flow} act={act}
          onClose={() => setDrawer(null)} />
      ) : null}
      {drawer?.kind === 'case' ? (
        <CaseDrawer projectId={projectId} flows={flows} flow={drawer.flow}
          testCase={drawer.testCase} scenarios={data?.scenarios || []} act={act}
          onClose={() => setDrawer(null)} />
      ) : null}
      {drawer?.kind === 'generate' ? (
        <GenerateDrawer projectId={projectId} flows={flows} flow={drawer.flow}
          scenarios={data?.scenarios || []} act={act}
          onClose={() => setDrawer(null)} />
      ) : null}
      {drawer?.kind === 'convert-deep' ? (
        <ConvertDeepDrawer projectId={projectId} testCase={drawer.testCase} act={act}
          onClose={() => setDrawer(null)} />
      ) : null}
      {drawer?.kind === 'check' ? (
        <CheckDrawer projectId={projectId} scenario={drawer.scenario}
          item={drawer.item} act={act} onClose={() => setDrawer(null)} />
      ) : null}
      <Confirm open={Boolean(confirm)} title={confirm?.title} message={confirm?.message}
        danger={confirm?.danger} confirmLabel={confirm?.confirmLabel}
        onConfirm={async () => { await confirm.run(); setConfirm(null); }}
        onCancel={() => setConfirm(null)} />
    </div>
  );
}

/* ---------------- 链路建模 ---------------- */

function FlowSection(props) {
  const {
    canWrite, flows, flow, derived, busy, onSelectFlow, onNewFlow, onEditFlow,
    onDeleteFlow, onNewNode, onEditNode, onDeleteNode, onNewEdge, onDeleteEdge
  } = props;
  const groups = useMemo(() => groupNodes(flow), [flow]);
  const suggestions = useMemo(() => {
    const list = [];
    for (const e of derived?.asset_endpoints || []) {
      list.push({
        key: `asset-${e.id}`, source: 'asset', sourceRef: e.id,
        label: `${e.method || 'GET'} ${e.path}`,
        detail: [e.host || e.domain, e.business_system].filter(Boolean).join(' · '),
        preset: {
          kind: 'endpoint', name: e.title || e.path, method: e.method || 'GET',
          path: e.path, asset_id: e.asset_id, source: 'asset', source_ref: e.id
        }
      });
    }
    for (const f of derived?.fact_paths || []) {
      list.push({
        key: `fact-${f.path}`, source: 'fact', sourceRef: f.fact_id,
        label: f.path, detail: `事实 ${f.fact_key} · ${f.summary || ''}`,
        preset: {
          kind: 'endpoint', name: f.path, method: '', path: f.path,
          source: 'fact', source_ref: f.fact_id
        }
      });
    }
    for (const t of derived?.tool_paths || []) {
      list.push({
        key: `tool-${t.path}`, source: 'tool', sourceRef: t.execution_id,
        label: t.path, detail: `工具 ${t.tool_name}`,
        preset: {
          kind: 'endpoint', name: t.path, method: '', path: t.path,
          source: 'tool', source_ref: t.execution_id
        }
      });
    }
    const existing = new Set((flow?.nodes || []).map(n => n.path).filter(Boolean));
    return list.filter(s => !existing.has(s.preset.path)).slice(0, 30);
  }, [derived, flow]);

  return (
    <Card title="业务链路建模" extra={canWrite ? (
      <Button size="sm" variant="primary" icon="plus" onClick={onNewFlow}>新建链路</Button>
    ) : null}>
      <div className="card-pad" style={{ paddingTop: 6 }}>
        <p className="muted small" style={{ marginTop: 0 }}>
          先建模再挖洞：把接口依赖、角色权限与状态流转画清楚，逻辑漏洞才有对照面。
          资产端点、项目事实与工具记录只作候选建议，人工确认加入后才算建模。
        </p>
        {!flows.length ? (
          <Empty title="暂无业务链路"
            description="新建一条链路（如「下单支付」「注册找回密码」），再添加接口、角色与状态节点。"
            action={canWrite ? (
              <Button size="sm" variant="primary" icon="plus" onClick={onNewFlow}>新建链路</Button>
            ) : null} />
        ) : (
          <>
            <div className="flow-pills" role="tablist" aria-label="业务链路">
              {flows.map(f => (
                <Button key={f.id} size="sm"
                  variant={flow?.id === f.id ? 'primary' : undefined}
                  onClick={() => onSelectFlow(f.id)}>
                  {f.name}（{formatNumber(f.nodes?.length || 0)} 节点）
                </Button>
              ))}
            </div>
            {flow ? (
              <>
                <Toolbar>
                  <strong>{flow.name}</strong>
                  {flow.description ? <span className="muted small">{flow.description}</span> : null}
                  <Toolbar.Spacer />
                  {canWrite ? (
                    <>
                      <Button size="sm" icon="plus" onClick={() => onNewNode()}>添加节点</Button>
                      <Button size="sm" icon="plus" disabled={(flow.nodes || []).length < 2}
                        onClick={onNewEdge}>添加关系</Button>
                      <Button size="sm" variant="text" onClick={() => onEditFlow(flow)}>编辑链路</Button>
                      <Button size="sm" variant="text" className="danger"
                        onClick={() => onDeleteFlow(flow)}>删除</Button>
                    </>
                  ) : null}
                </Toolbar>
                <div className="node-cols">
                  {NODE_KINDS.map(({ value, label }) => (
                    <div key={value} className="node-col">
                      <h4>{label}（{formatNumber(groups[value].length)}）</h4>
                      {groups[value].length ? groups[value].map(node => (
                        <div key={node.id} className="node-row">
                          <span className="grow">
                            <span title={node.description || node.name}>
                              {node.kind === 'endpoint' && node.method
                                ? <span className="mono small">{node.method} </span> : null}
                              {node.name}
                            </span>
                            <span className="muted small" style={{ display: 'block' }}>
                              {[
                                node.kind === 'endpoint' ? node.path : '',
                                node.role_name ? `角色 ${node.role_name}` : '',
                                node.state_name ? `状态 ${node.state_name}` : '',
                                SOURCE_LABELS[node.source] || ''
                              ].filter(Boolean).join(' · ')}
                            </span>
                          </span>
                          {canWrite ? (
                            <>
                              <Button size="sm" variant="text" onClick={() => onEditNode(node)}>编辑</Button>
                              <Button size="sm" variant="text" className="danger"
                                onClick={() => onDeleteNode(node)}>删除</Button>
                            </>
                          ) : null}
                        </div>
                      )) : <p className="muted small">暂无{label}节点</p>}
                    </div>
                  ))}
                </div>
                <h4 style={{ margin: '18px 0 6px', fontSize: 13 }}>
                  依赖 / 权限 / 流转关系（{formatNumber(flow.edges?.length || 0)}）
                </h4>
                {(flow.edges || []).length ? flow.edges.map(edge => (
                  <div key={edge.id} className="edge-row">
                    <Tag tone={edge.relation === 'allows' ? 'info'
                      : edge.relation === 'transitions' ? 'warning' : 'neutral'}>
                      {relationLabel(edge.relation)}
                    </Tag>
                    <span className="grow" style={{ flex: 1, minWidth: 0 }}>
                      {describeEdge(edge, flow)}
                    </span>
                    {canWrite ? (
                      <Button size="sm" variant="text" className="danger" loading={busy === 'edge-del'}
                        onClick={() => onDeleteEdge(edge)}>删除</Button>
                    ) : null}
                  </div>
                )) : (
                  <p className="muted small">
                    暂无关系。接口依赖（A 依赖 B）、角色权限（角色 允许访问 接口）、
                    状态流转（状态 流转到 状态）都在这里建模。
                  </p>
                )}
              </>
            ) : null}
          </>
        )}
        {derived ? (
          <details style={{ marginTop: 16 }}>
            <summary>
              候选接口建议（资产端点 {formatNumber(derived.asset_endpoints?.length || 0)} ·
              事实路径 {formatNumber(derived.fact_paths?.length || 0)} ·
              工具路径 {formatNumber(derived.tool_paths?.length || 0)}）
            </summary>
            <p className="muted small">{derived.note}</p>
            {suggestions.length ? suggestions.map(s => (
              <div key={s.key} className="edge-row">
                <Tag>{SOURCE_LABELS[s.source]}</Tag>
                <span className="mono small" style={{ flex: 1, minWidth: 0 }} title={s.detail}>
                  {s.label}
                  {s.detail ? <span className="muted"> · {s.detail}</span> : null}
                </span>
                {canWrite && flow ? (
                  <Button size="sm" variant="text" onClick={() => onNewNode(s.preset)}>
                    加入链路
                  </Button>
                ) : null}
              </div>
            )) : <p className="muted small">暂无未建模的候选接口（或已全部加入当前链路）。</p>}
          </details>
        ) : null}
      </div>
    </Card>
  );
}

/* ---------------- 假设驱动用例 ---------------- */

function CaseSection(props) {
  const {
    projectId, canWrite, cases, busy, act, onNew, onEdit, onGenerate,
    onConvertDeep, onDelete
  } = props;
  const [scenarioFilter, setScenarioFilter] = useState('all');
  const [conclusionFilter, setConclusionFilter] = useState('all');
  const filtered = cases.filter(c =>
    (scenarioFilter === 'all' || c.scenario === scenarioFilter)
    && (conclusionFilter === 'all' || c.conclusion === conclusionFilter));
  const convertTask = async testCase => {
    const result = await act(`convert-${testCase.id}`,
      () => api.post(`/projects/${enc(projectId)}/business-logic/cases/${enc(testCase.id)}/convert-task`),
      '已转批量任务（待授权确认后才能启动）');
    if (result?.queue_id) navigate('tasks', { id: result.queue_id });
  };
  return (
    <Card title="假设驱动用例" extra={canWrite ? (
      <span style={{ display: 'inline-flex', gap: 8 }}>
        <Button size="sm" onClick={onGenerate}>按场景生成</Button>
        <Button size="sm" variant="primary" icon="plus" onClick={onNew}>新建用例</Button>
      </span>
    ) : null}>
      <div className="card-pad" style={{ paddingTop: 6 }}>
        <p className="muted small" style={{ marginTop: 0 }}>
          每条用例先写假设与预期（安全行为），验证后回填实际结果再下结论；
          无实际结果不能给出确认/排除结论。生成用例本身不算测过。
        </p>
        <Toolbar>
          <Select value={scenarioFilter} aria-label="逻辑场景"
            options={[{ value: 'all', label: '全部场景' },
              ...(props.scenarios || []).map(s => ({ value: s.key, label: s.name }))]}
            onChange={e => setScenarioFilter(e.target.value)} />
          <Select value={conclusionFilter} aria-label="结论"
            options={[{ value: 'all', label: '全部结论' },
              ...CONCLUSIONS.map(c => ({ value: c.value, label: c.label }))]}
            onChange={e => setConclusionFilter(e.target.value)} />
          <Toolbar.Spacer />
          <span className="muted small">共 {formatNumber(filtered.length)} 条</span>
        </Toolbar>
        <Table sortable={false} rows={filtered} rowKey={r => r.id}
          emptyTitle="暂无逻辑用例"
          emptyDescription="按六类场景（越权/流程绕过/金额数量篡改/重复提交/状态篡改/多租户隔离）生成，或手工新建。"
          emptyAction={canWrite ? (
            <Button size="sm" variant="primary" onClick={onGenerate}>按场景生成</Button>
          ) : null}
          columns={[
            {
              key: 'title', label: '用例 / 假设', ellipsis: true,
              title: r => r.title,
              render: r => (
                <span>
                  <strong title={r.title}>{r.title}</strong>
                  <span className="muted small ellipsis" style={{ display: 'block' }}
                    title={r.hypothesis}>假设：{r.hypothesis}</span>
                  {r.actual ? (
                    <span className="muted small ellipsis" style={{ display: 'block' }}
                      title={r.actual}>实际：{r.actual}</span>
                  ) : null}
                </span>
              )
            },
            {
              key: 'scenario', label: '场景', width: 120,
              render: r => <Tag tone="info">{r.scenario_name || r.scenario}</Tag>
            },
            {
              key: 'conclusion', label: '结论', width: 170,
              render: r => (
                <span style={{ display: 'inline-flex', gap: 6, flexWrap: 'wrap' }}>
                  <Tag tone={conclusionMeta(r.conclusion).tone} dot>
                    {conclusionMeta(r.conclusion).label}
                  </Tag>
                  <Tag>{caseStatusLabel(r.status)}</Tag>
                </span>
              )
            }
          ]}
          actions={r => canWrite ? (
            <>
              <Button size="sm" variant="text" onClick={() => onEdit(r)}>编辑/回填</Button>
              {r.status !== 'converted_task' ? (
                <Button size="sm" variant="text" loading={busy === `convert-${r.id}`}
                  onClick={() => convertTask(r)}>转任务</Button>
              ) : (
                <Button size="sm" variant="text"
                  onClick={() => navigate('tasks', { id: r.converted_ref })}>查看任务</Button>
              )}
              {r.status !== 'converted_deep' ? (
                <Button size="sm" variant="text" onClick={() => onConvertDeep(r)}>
                  转深度测评
                </Button>
              ) : (
                <Button size="sm" variant="text"
                  onClick={() => navigate('deep-assessments', { id: r.converted_ref })}>
                  查看测评
                </Button>
              )}
              <Button size="sm" variant="text" className="danger"
                onClick={() => onDelete(r)}>删除</Button>
            </>
          ) : null} />
      </div>
    </Card>
  );
}

/* ---------------- 检查清单与覆盖 ---------------- */

function ChecklistSection({ canWrite, checklist, coverage, onMark }) {
  return (
    <Card title="逻辑漏洞检查清单与覆盖">
      <div className="card-pad" style={{ paddingTop: 6 }}>
        <p className="muted small" style={{ marginTop: 0 }}>
          覆盖 {formatNumber(coverage.covered_items ?? 0)} / 适用
          {' '}{formatNumber(coverage.applicable_items ?? 0)} 项
          （{formatNumber(coverage.coverage_percent ?? 0)}%）；
          未测 {formatNumber(coverage.untested_items ?? 0)} 项不计覆盖，
          不适用 {formatNumber(coverage.not_applicable_items ?? 0)} 项须说明并剔除分母，
          发现问题 {formatNumber(coverage.issue_found_items ?? 0)} 项。
        </p>
        {checklist.map(scenario => (
          <div key={scenario.key} style={{ marginBottom: 14 }}>
            <h4 style={{ margin: '10px 0 4px', fontSize: 13 }}>
              {scenario.name}
              <span className="muted small">
                {' '}· {scenario.description} · 用例 {formatNumber(scenario.case_count ?? 0)}
                （待验证 {formatNumber(scenario.pending_count ?? 0)} ·
                已确认 {formatNumber(scenario.confirmed_count ?? 0)}）
              </span>
            </h4>
            {(scenario.items || []).map(item => (
              <div key={item.item_key} className="check-row2">
                <Tag tone={checkMeta(item.status).tone} dot>{checkMeta(item.status).label}</Tag>
                <span className="grow">
                  {item.label}
                  {item.note ? (
                    <span className="muted small" style={{ display: 'block' }}>
                      说明：{item.note}
                      {item.marked_by ? `（${item.marked_by}）` : ''}
                    </span>
                  ) : null}
                </span>
                {canWrite ? (
                  <Button size="sm" variant="text" onClick={() => onMark(scenario, item)}>
                    标记
                  </Button>
                ) : null}
              </div>
            ))}
          </div>
        ))}
      </div>
    </Card>
  );
}

/* ---------------- 抽屉表单 ---------------- */

function DrawerShell({ title, onClose, onSubmit, submitLabel, saving, children }) {
  return (
    <Drawer open title={title} onClose={onClose} footer={(
      <>
        <Button onClick={onClose} disabled={saving}>取消</Button>
        <Button variant="primary" loading={saving} onClick={onSubmit}>{submitLabel}</Button>
      </>
    )}>
      {children}
    </Drawer>
  );
}

function FlowDrawer({ projectId, flow, act, onClose, onSaved }) {
  const [name, setName] = useState(flow?.name || '');
  const [description, setDescription] = useState(flow?.description || '');
  const [saving, setSaving] = useState(false);
  const submit = async () => {
    setSaving(true);
    const result = await act('flow-save', () => (flow
      ? api.put(`/projects/${enc(projectId)}/business-logic/flows/${enc(flow.id)}`, { name, description })
      : api.post(`/projects/${enc(projectId)}/business-logic/flows`, { name, description })),
    flow ? '链路已保存' : '链路已创建');
    setSaving(false);
    if (result) onSaved(result.id || flow?.id);
  };
  return (
    <DrawerShell title={flow ? '编辑业务链路' : '新建业务链路'} onClose={onClose}
      onSubmit={submit} submitLabel={flow ? '保存' : '创建'} saving={saving}>
      <Field label="链路名称" required hint="例如：下单支付、注册找回密码、审批报销">
        <Input value={name} maxLength={120} onChange={e => setName(e.target.value)} />
      </Field>
      <Field label="说明">
        <Textarea rows={3} value={description} maxLength={2000}
          placeholder="这条链路的业务目标、关键关卡与数据对象…"
          onChange={e => setDescription(e.target.value)} />
      </Field>
    </DrawerShell>
  );
}

function NodeDrawer({ projectId, flow, node, preset, act, onClose }) {
  const initial = node || preset || {};
  const [form, setForm] = useState({
    kind: initial.kind || 'endpoint', name: initial.name || '',
    method: initial.method || '', path: initial.path || '',
    asset_id: initial.asset_id || '', role_name: initial.role_name || '',
    state_name: initial.state_name || '', description: initial.description || '',
    source: initial.source || 'manual', source_ref: initial.source_ref || '',
    sort_order: initial.sort_order || 0
  });
  const [saving, setSaving] = useState(false);
  const set = (key, value) => setForm(f => ({ ...f, [key]: value }));
  const submit = async () => {
    setSaving(true);
    const result = await act('node-save', () => (node
      ? api.put(`/projects/${enc(projectId)}/business-logic/nodes/${enc(node.id)}`, form)
      : api.post(`/projects/${enc(projectId)}/business-logic/flows/${enc(flow.id)}/nodes`, form)),
    node ? '节点已保存' : '节点已加入链路');
    setSaving(false);
    if (result) onClose();
  };
  return (
    <DrawerShell title={node ? '编辑节点' : `添加节点到「${flow?.name || ''}」`}
      onClose={onClose} onSubmit={submit} submitLabel={node ? '保存' : '添加'} saving={saving}>
      {preset && !node ? (
        <Alert tone="info">
          候选来自{SOURCE_LABELS[preset.source] || '人工'}，确认内容无误后加入；
          加入前不计入建模。
        </Alert>
      ) : null}
      <Field label="节点类型" required>
        <Select value={form.kind} options={NODE_KINDS}
          onChange={e => set('kind', e.target.value)} />
      </Field>
      <Field label="名称" required>
        <Input value={form.name} maxLength={200} onChange={e => set('name', e.target.value)} />
      </Field>
      {form.kind === 'endpoint' ? (
        <>
          <Field label="方法">
            <Select value={form.method} placeholder="未定"
              options={['GET', 'POST', 'PUT', 'PATCH', 'DELETE'].map(m => ({ value: m, label: m }))}
              onChange={e => set('method', e.target.value)} />
          </Field>
          <Field label="接口路径" required>
            <Input value={form.path} maxLength={300} placeholder="/api/orders/{id}/pay"
              onChange={e => set('path', e.target.value)} />
          </Field>
        </>
      ) : null}
      {form.kind === 'role' ? (
        <Field label="角色名" required>
          <Input value={form.role_name} maxLength={120} placeholder="普通用户 / 商户 / 管理员"
            onChange={e => set('role_name', e.target.value)} />
        </Field>
      ) : null}
      {form.kind === 'state' ? (
        <Field label="状态名" required>
          <Input value={form.state_name} maxLength={120} placeholder="待支付 / 已支付 / 已取消"
            onChange={e => set('state_name', e.target.value)} />
        </Field>
      ) : null}
      <Field label="说明">
        <Textarea rows={3} value={form.description} maxLength={2000}
          placeholder="前置条件、关键参数、数据对象…"
          onChange={e => set('description', e.target.value)} />
      </Field>
    </DrawerShell>
  );
}

function EdgeDrawer({ projectId, flow, act, onClose }) {
  const nodes = flow?.nodes || [];
  const [form, setForm] = useState({
    source_node_id: nodes[0]?.id || '', target_node_id: nodes[1]?.id || '',
    relation: 'depends', condition_text: ''
  });
  const [saving, setSaving] = useState(false);
  const set = (key, value) => setForm(f => ({ ...f, [key]: value }));
  const nodeOptions = nodes.map(n => ({
    value: n.id, label: `${nodeKindLabel(n.kind)} · ${n.name}`
  }));
  const submit = async () => {
    setSaving(true);
    const result = await act('edge-save',
      () => api.post(`/projects/${enc(projectId)}/business-logic/flows/${enc(flow.id)}/edges`, form), '关系已添加');
    setSaving(false);
    if (result) onClose();
  };
  return (
    <DrawerShell title={`添加关系到「${flow?.name || ''}」`} onClose={onClose}
      onSubmit={submit} submitLabel="添加" saving={saving}>
      <Field label="源节点" required>
        <Select value={form.source_node_id} options={nodeOptions}
          onChange={e => set('source_node_id', e.target.value)} />
      </Field>
      <Field label="关系" required
        hint="依赖=接口依赖；允许访问=角色权限；流转到=状态流转；先于=步骤先后">
        <Select value={form.relation} options={EDGE_RELATIONS}
          onChange={e => set('relation', e.target.value)} />
      </Field>
      <Field label="目标节点" required>
        <Select value={form.target_node_id} options={nodeOptions}
          onChange={e => set('target_node_id', e.target.value)} />
      </Field>
      <Field label="条件">
        <Input value={form.condition_text} maxLength={500}
          placeholder="例如：订单状态=待支付 且 金额已复核"
          onChange={e => set('condition_text', e.target.value)} />
      </Field>
    </DrawerShell>
  );
}

function CaseDrawer({ projectId, flows, flow, testCase, scenarios, act, onClose }) {
  const [form, setForm] = useState({
    flow_id: testCase?.flow_id || flow?.id || '',
    scenario: testCase?.scenario || scenarios[0]?.key || 'privilege_escalation',
    title: testCase?.title || '', hypothesis: testCase?.hypothesis || '',
    expected: testCase?.expected || '', actual: testCase?.actual || '',
    conclusion: testCase?.conclusion || 'pending',
    status: testCase?.status || 'draft',
    target_ref: testCase?.target_ref || '',
    role_context: testCase?.role_context || '',
    converted_ref: testCase?.converted_ref || ''
  });
  const [saving, setSaving] = useState(false);
  const set = (key, value) => setForm(f => ({ ...f, [key]: value }));
  const conclusionError = validateConclusion(form.conclusion, form.actual);
  const submit = async () => {
    setSaving(true);
    const result = await act('case-save', () => (testCase
      ? api.put(`/projects/${enc(projectId)}/business-logic/cases/${enc(testCase.id)}`, form)
      : api.post(`/projects/${enc(projectId)}/business-logic/cases`, form)),
    testCase ? '用例已保存' : '用例已创建');
    setSaving(false);
    if (result) onClose();
  };
  return (
    <DrawerShell title={testCase ? '编辑/回填用例' : '新建假设用例'} onClose={onClose}
      onSubmit={submit} submitLabel={testCase ? '保存' : '创建'} saving={saving}>
      <Field label="逻辑场景" required>
        <Select value={form.scenario}
          options={[...scenarios.map(s => ({ value: s.key, label: s.name })),
            { value: 'custom', label: '自定义' }]}
          onChange={e => set('scenario', e.target.value)} />
      </Field>
      <Field label="关联链路">
        <Select value={form.flow_id} placeholder="不关联"
          options={flows.map(f => ({ value: f.id, label: f.name }))}
          onChange={e => set('flow_id', e.target.value)} />
      </Field>
      <Field label="标题" required>
        <Input value={form.title} maxLength={300} onChange={e => set('title', e.target.value)} />
      </Field>
      <Field label="目标引用">
        <Input value={form.target_ref} maxLength={300}
          placeholder="接口/对象/单据类型，如 POST /api/orders/{id}/pay"
          onChange={e => set('target_ref', e.target.value)} />
      </Field>
      <Field label="角色上下文">
        <Input value={form.role_context} maxLength={300}
          placeholder="以什么身份验证，如 普通用户A / 商户 / 未登录"
          onChange={e => set('role_context', e.target.value)} />
      </Field>
      <Field label="假设" required hint="怀疑服务端缺了什么校验">
        <Textarea rows={3} value={form.hypothesis} maxLength={4000}
          onChange={e => set('hypothesis', e.target.value)} />
      </Field>
      <Field label="预期（安全行为）">
        <Textarea rows={3} value={form.expected} maxLength={4000}
          onChange={e => set('expected', e.target.value)} />
      </Field>
      <Field label="实际结果" error={conclusionError || undefined}
        hint="验证后回填：实际请求/响应与业务结果">
        <Textarea rows={3} value={form.actual} maxLength={8000}
          onChange={e => set('actual', e.target.value)} />
      </Field>
      <Field label="结论" required>
        <Select value={form.conclusion}
          options={CONCLUSIONS.map(c => ({ value: c.value, label: c.label }))}
          onChange={e => set('conclusion', e.target.value)} />
      </Field>
      <Field label="状态">
        <Select value={form.status} options={CASE_STATUSES}
          onChange={e => set('status', e.target.value)} />
      </Field>
    </DrawerShell>
  );
}

function GenerateDrawer({ projectId, flows, flow, scenarios, act, onClose }) {
  const [flowId, setFlowId] = useState(flow?.id || '');
  const [selected, setSelected] = useState(scenarios.map(s => s.key));
  const [targetRef, setTargetRef] = useState('');
  const [roleContext, setRoleContext] = useState('');
  const [saving, setSaving] = useState(false);
  const toggle = key => setSelected(prev =>
    prev.includes(key) ? prev.filter(k => k !== key) : [...prev, key]);
  const submit = async () => {
    setSaving(true);
    const result = await act('case-generate', () => api.post(
      `/projects/${enc(projectId)}/business-logic/cases/generate`,
      { flow_id: flowId, scenarios: selected, target_ref: targetRef, role_context: roleContext }));
    setSaving(false);
    if (result) onClose();
  };
  return (
    <DrawerShell title="按场景生成逻辑用例" onClose={onClose} onSubmit={submit}
      submitLabel="生成用例" saving={saving}>
      <p className="muted small" style={{ marginTop: 0 }}>
        每场景生成模板用例（假设/预期已预填，实际与结论待回填）；
        同链路同标题已存在则跳过，不重复刷。生成不算测过。
      </p>
      <Field label="关联链路">
        <Select value={flowId} placeholder="不关联（用目标引用）"
          options={flows.map(f => ({ value: f.id, label: f.name }))}
          onChange={e => setFlowId(e.target.value)} />
      </Field>
      <Field label="目标引用" hint="留空则用链路名与接口节点拼装">
        <Input value={targetRef} maxLength={300}
          placeholder="如 POST /api/orders/{id}/pay"
          onChange={e => setTargetRef(e.target.value)} />
      </Field>
      <Field label="角色上下文">
        <Input value={roleContext} maxLength={300}
          placeholder="如 普通用户A（另备他人账号对照）"
          onChange={e => setRoleContext(e.target.value)} />
      </Field>
      <Field label="场景" required>
        <div>
          {scenarios.map(s => (
            <Checkbox key={s.key} checked={selected.includes(s.key)}
              label={`${s.name}（${formatNumber(s.template_count || 0)} 条模板）`}
              onChange={() => toggle(s.key)} />
          ))}
        </div>
      </Field>
      {!selected.length ? <Alert tone="warning">至少选择一个场景。</Alert> : null}
    </DrawerShell>
  );
}

function ConvertDeepDrawer({ projectId, testCase, act, onClose }) {
  const toast = useToast();
  const list = useResource(() => api.get('/deep-assessments', { limit: 50 }), []);
  const rows = (list.data?.tasks || list.data?.items || [])
    .filter(r => !r.project_id || r.project_id === projectId);
  const [assessmentId, setAssessmentId] = useState('');
  const [saving, setSaving] = useState(false);
  const submit = async () => {
    if (!assessmentId) { toast.error('请选择深度测评'); return; }
    setSaving(true);
    try {
      const detail = await api.get(`/deep-assessments/${enc(assessmentId)}`);
      const task = detail?.task || detail;
      await api.post(`/deep-assessments/${enc(assessmentId)}/control/add_intent`, {
        revision: task?.revision, ...caseToIntent(testCase)
      });
      const result = await act('case-convert-deep', () => api.put(
        `/projects/${enc(projectId)}/business-logic/cases/${enc(testCase.id)}`,
        { ...testCase, status: 'converted_deep', converted_ref: assessmentId }),
      '已转深度测评意图');
      if (result) onClose();
    } catch (err) {
      toast.error(errorMessage(err, '转深度测评失败'));
    } finally {
      setSaving(false);
    }
  };
  return (
    <DrawerShell title="转深度测评意图" onClose={onClose} onSubmit={submit}
      submitLabel="加入意图" saving={saving}>
      <p className="muted small" style={{ marginTop: 0 }}>
        用例「{testCase.title}」将作为新意图加入所选深度测评；
        测评的授权范围校验照常生效，越界目标会被拦截。
      </p>
      {list.loading ? <SkeletonRows rows={3} /> : rows.length ? (
        <Field label="深度测评" required>
          <Select value={assessmentId} placeholder="请选择"
            options={rows.map(r => ({
              value: r.id,
              label: `${r.name || '未命名测评'}（${r.status || ''}）`
            }))}
            onChange={e => setAssessmentId(e.target.value)} />
        </Field>
      ) : (
        <Empty title="暂无可用深度测评"
          description="先在深度测评页创建并绑定本项目，再回来转意图。"
          action={(
            <Button size="sm" variant="primary"
              onClick={() => navigate('deep-assessments', { create: 1, project_id: projectId })}>
              新建深度测评
            </Button>
          )} />
      )}
    </DrawerShell>
  );
}

function CheckDrawer({ projectId, scenario, item, act, onClose }) {
  const [status, setStatus] = useState(item.status || 'untested');
  const [note, setNote] = useState(item.note || '');
  const [saving, setSaving] = useState(false);
  const submit = async () => {
    setSaving(true);
    const result = await act('check-mark', () => api.put(
      `/projects/${enc(projectId)}/business-logic/checklist`,
      { scenario: scenario.key, item_key: item.item_key, status, note }),
    '清单标记已保存');
    setSaving(false);
    if (result) onClose();
  };
  return (
    <DrawerShell title={`标记：${scenario.name}`} onClose={onClose} onSubmit={submit}
      submitLabel="保存标记" saving={saving}>
      <p style={{ marginTop: 0 }}>{item.label}</p>
      <Field label="状态" required>
        <Select value={status}
          options={CHECK_STATUSES.map(s => ({ value: s.value, label: s.label }))}
          onChange={e => setStatus(e.target.value)} />
      </Field>
      <Field label="说明"
        hint={status === 'not_applicable' ? '不适用必填说明'
          : status === 'issue_found' ? '发现问题必填证据/用例引用' : '可选'}>
        <Textarea rows={3} value={note} maxLength={1000}
          onChange={e => setNote(e.target.value)} />
      </Field>
    </DrawerShell>
  );
}
