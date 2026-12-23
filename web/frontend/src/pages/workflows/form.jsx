import { useEffect, useMemo, useRef, useState } from 'react';
import { api, errorMessage } from '../../lib/http.js';
import { useAuth } from '../../lib/auth.jsx';
import { formatBytes, formatNumber, formatTime } from '../../lib/format.js';
import {
  Alert, Button, Card, Checkbox, Confirm, Drawer, Empty, Field, Input,
  JsonView, Select, Switch, Table, Tag, Textarea, Toolbar, useToast
} from '../../components/ui.jsx';
import {
  NODE_TYPE_OPTIONS, PACKAGE_ACTION_LABELS, graphSummary, graphTemplate,
  listOf, nodeTypeLabel, packageErrorText, parseGraph
} from './shared.jsx';

/**
 * 工作流编辑器：元数据 + graph 结构化节点/连线编辑与 JSON 文本双向同步，
 * 校验（/workflows/validate）与试运行（/workflows/dry-run）。
 * AI 草稿（/workflows/generate-draft）与工作流包导入
 * （inspections → imports 两段式）也在本文件。
 */

const enc = encodeURIComponent;
const EMPTY_FORM = { id: '', name: '', description: '', version: 1, enabled: true, graph: '' };

function initialForm(workflow, draft) {
  if (workflow) {
    let graphText = workflow.graph_json || '';
    if (!graphText && workflow.graph) graphText = JSON.stringify(workflow.graph);
    try { graphText = JSON.stringify(JSON.parse(graphText), null, 2); } catch { /* 保留原文 */ }
    return {
      id: workflow.id || '', name: workflow.name || '',
      description: workflow.description || '',
      version: workflow.version ?? 1, enabled: workflow.enabled !== false,
      graph: graphText
    };
  }
  if (draft?.graph) {
    return {
      id: '', name: draft.meta?.name || '', description: draft.meta?.description || '',
      version: 1, enabled: draft.meta?.enabled !== false,
      graph: JSON.stringify(draft.graph, null, 2)
    };
  }
  return { ...EMPTY_FORM, graph: JSON.stringify(graphTemplate(), null, 2) };
}

export default function WorkflowForm({ workflow, draft, onClose, onSaved }) {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const canValidate = hasPermission('workflow:execute');
  const editing = Boolean(workflow?.id);
  const [form, setForm] = useState(() => initialForm(workflow, draft));
  const [check, setCheck] = useState(null);
  const [saving, setSaving] = useState(false);
  const [aiOpen, setAiOpen] = useState(false);
  const [errors, setErrors] = useState({});
  const [confirmClose, setConfirmClose] = useState(false);
  const initialRef = useRef(JSON.stringify(initialForm(workflow, draft)));
  const dirty = JSON.stringify(form) !== initialRef.current;
  const requestClose = () => {
    if (saving) return;
    if (dirty) setConfirmClose(true);
    else onClose();
  };
  const update = patch => {
    setForm(prev => ({ ...prev, ...patch }));
    setErrors(prev => {
      const next = { ...prev };
      for (const key of Object.keys(patch)) delete next[key];
      return next;
    });
  };
  const summary = useMemo(() => graphSummary(form.graph), [form.graph]);

  const setGraphObject = graph => update({ graph: JSON.stringify(graph, null, 2) });

  const validate = async () => {
    if (!form.graph.trim()) { setCheck({ tone: 'warning', text: '流程图为空，无可校验内容' }); return; }
    let parsed;
    try {
      parsed = JSON.parse(form.graph);
    } catch (err) {
      setCheck({ tone: 'error', text: `JSON 解析失败：${err.message}` });
      return;
    }
    setCheck({ tone: 'info', text: '校验中…' });
    try {
      const result = await api.post('/workflows/validate', { graph: parsed });
      const issues = result?.errors || result?.issues || result?.validation || [];
      if (Array.isArray(issues) && issues.length) {
        setCheck({
          tone: 'warning',
          text: `校验发现 ${formatNumber(issues.length)} 个问题：${issues.map(i => i.message || i).join('；')}`
        });
      } else {
        setCheck({ tone: 'success', text: '流程图校验通过' });
      }
    } catch (err) {
      setCheck({ tone: 'error', text: `校验失败：${errorMessage(err)}` });
    }
  };

  const dryRun = async () => {
    if (!form.graph.trim()) { setCheck({ tone: 'warning', text: '流程图为空，无法试运行' }); return; }
    let parsed;
    try {
      parsed = JSON.parse(form.graph);
    } catch (err) {
      setCheck({ tone: 'error', text: `JSON 解析失败：${err.message}` });
      return;
    }
    setCheck({ tone: 'info', text: '试运行中…' });
    try {
      const response = await api.post('/workflows/dry-run', {
        graph: parsed, inputs: { message: 'ping', target: 'example.com' }
      });
      const result = response?.result || response;
      const steps = Array.isArray(result?.steps) ? result.steps : [];
      setCheck({
        tone: 'success',
        text: steps.length
          ? `试运行完成，共 ${formatNumber(steps.length)} 步：${steps.map(s => `${s.nodeId || s.node_id || ''} ${s.status || ''}`).join(' → ')}`
          : '试运行完成（无步骤明细返回）'
      });
    } catch (err) {
      setCheck({ tone: 'error', text: `试运行失败：${errorMessage(err)}` });
    }
  };

  const submit = async () => {
    const id = form.id.trim();
    const name = form.name.trim();
    const nextErrors = {};
    if (!id) nextErrors.id = '请填写工作流 ID';
    if (!name) nextErrors.name = '请填写工作流名称';
    if (form.graph.trim()) {
      try { JSON.parse(form.graph); } catch {
        nextErrors.graph = '流程图必须是合法 JSON';
      }
    }
    setErrors(nextErrors);
    const firstKey = ['id', 'name', 'graph'].find(key => nextErrors[key]);
    if (firstKey) {
      toast.error('请修正标红的字段后再保存');
      document.getElementById(`wf-${firstKey}`)?.focus();
      return;
    }
    setSaving(true);
    try {
      const body = {
        id, name, description: form.description,
        version: Number(form.version) || 0,
        enabled: Boolean(form.enabled),
        graph: form.graph.trim() ? JSON.parse(form.graph) : undefined
      };
      const saved = editing
        ? await api.put(`/workflows/${enc(id)}`, body)
        : await api.post('/workflows', body);
      toast.success('工作流已保存');
      onSaved(saved?.workflow || null);
    } catch (err) {
      toast.error(errorMessage(err, '保存工作流失败'));
    } finally {
      setSaving(false);
    }
  };

  return (
    <Drawer open wide title={editing ? '编辑工作流' : '新建工作流'} onClose={requestClose}
      footer={(
        <>
          <Button onClick={requestClose} disabled={saving}>取消</Button>
          <Button variant="primary" loading={saving} onClick={submit}>保存</Button>
        </>
      )}>
      <div className="form-grid">
        <Field label="工作流 ID" required error={errors.id} htmlFor="wf-id"
          hint={editing ? 'ID 不可修改' : '唯一标识，如 web-scan-basic'}>
          <Input id="wf-id" value={form.id} disabled={editing} invalid={Boolean(errors.id)}
            onChange={e => update({ id: e.target.value })} />
        </Field>
        <Field label="名称" required error={errors.name} htmlFor="wf-name">
          <Input id="wf-name" value={form.name} invalid={Boolean(errors.name)}
            onChange={e => update({ name: e.target.value })} />
        </Field>
        <Field label="版本">
          <Input type="number" value={form.version}
            onChange={e => update({ version: e.target.value })} />
        </Field>
        <Field label="启用状态">
          <Switch checked={form.enabled} onChange={v => update({ enabled: v })}
            ariaLabel="启用状态" label={form.enabled ? '已启用' : '已禁用'} />
        </Field>
      </div>
      <Field label="描述">
        <Textarea rows={2} value={form.description}
          onChange={e => update({ description: e.target.value })} />
      </Field>

      <Toolbar>
        <strong>图定义</strong>
        <span className="muted small">
          {summary.error ? 'JSON 解析失败'
            : `${formatNumber(summary.nodes.length)} 个节点 · ${formatNumber(summary.edges.length)} 条连线`}
        </span>
        <Toolbar.Spacer />
        <Button size="sm" onClick={() => setAiOpen(true)}>AI 生成草稿</Button>
        <Button size="sm" onClick={() => {
          try {
            update({ graph: JSON.stringify(JSON.parse(form.graph), null, 2) });
          } catch { toast.error('流程图不是合法 JSON，无法格式化'); }
        }}>格式化</Button>
        <Button size="sm" onClick={() => setGraphObject(graphTemplate())}>恢复模板</Button>
        <Button size="sm" disabled={!canValidate}
          title={canValidate ? '' : '需要 workflow:execute 权限'}
          onClick={validate}>校验</Button>
        <Button size="sm" disabled={!canValidate}
          title={canValidate ? '' : '需要 workflow:execute 权限'}
          onClick={dryRun}>试运行</Button>
      </Toolbar>
      {check ? (
        <div style={{ marginBottom: 12 }}>
          <Alert tone={check.tone === 'error' ? 'error' : check.tone}>{check.text}</Alert>
        </div>
      ) : null}

      <GraphStructuredEditor graphText={form.graph} onChange={setGraphObject} />

      <Field label="流程图 JSON（graph）" error={errors.graph} htmlFor="wf-graph"
        hint="与上方结构化编辑双向同步">
        <Textarea id="wf-graph" code rows={14} value={form.graph}
          invalid={Boolean(errors.graph)}
          onChange={e => update({ graph: e.target.value })} />
      </Field>
      <Confirm open={confirmClose} title="放弃未保存的修改？" danger
        confirmLabel="放弃修改"
        message="工作流表单有未保存的修改，关闭后将丢失。确定放弃吗？"
        onConfirm={() => { setConfirmClose(false); onClose(); }}
        onCancel={() => setConfirmClose(false)} />

      {aiOpen ? (
        <AiDraftDrawer onClose={() => setAiOpen(false)}
          onApply={result => {
            setAiOpen(false);
            setForm(prev => ({
              ...prev,
              name: result.meta?.name || prev.name,
              description: result.meta?.description || prev.description,
              enabled: result.meta?.enabled !== false,
              graph: JSON.stringify(result.graph, null, 2)
            }));
            toast.success('AI 草稿已填入编辑器，请检查后保存');
          }} />
      ) : null}
    </Drawer>
  );
}

/* ---------- 结构化节点/连线编辑 ---------- */
/** 节点配置 JSON 本地草稿：输入中不回写/不丢字，合法才同步到 graph。 */
function NodeConfigInput({ value, label, onCommit }) {
  const external = JSON.stringify(value || {});
  const [text, setText] = useState(external);
  const [focused, setFocused] = useState(false);
  useEffect(() => { if (!focused) setText(external); }, [external, focused]);
  let invalid = false;
  try { JSON.parse(text); } catch { invalid = true; }
  return (
    <span style={{ display: 'block' }}>
      <Input value={text} invalid={invalid} aria-label={label}
        onFocus={() => setFocused(true)}
        onBlur={() => setFocused(false)}
        onChange={e => {
          setText(e.target.value);
          try { onCommit(JSON.parse(e.target.value)); } catch { /* 草稿保留，标红提示 */ }
        }} />
      {invalid ? (
        <span className="field-error" role="alert">JSON 无效，尚未同步到 graph</span>
      ) : null}
    </span>
  );
}

function GraphStructuredEditor({ graphText, onChange }) {
  const [pendingDelete, setPendingDelete] = useState(null);
  const { graph, error } = useMemo(() => parseGraph(graphText), [graphText]);
  if (error || !graph) {
    return (
      <Alert tone="warning">
        graph JSON 暂不可解析，修正下方 JSON 后可继续使用结构化编辑。
      </Alert>
    );
  }
  const nodes = graph.nodes;
  const edges = graph.edges;
  const setNodes = next => onChange({ ...graph, nodes: next });
  const setEdges = next => onChange({ ...graph, edges: next });
  const patchNode = (index, patch) => setNodes(
    nodes.map((n, i) => (i === index ? { ...n, ...patch } : n)));
  const nodeOptions = nodes.map(n => ({
    value: n.id, label: `${n.label || n.id} (${n.id})`
  }));

  return (
    <div style={{ marginBottom: 16 }}>
      <div style={{ display: 'flex', alignItems: 'center', marginBottom: 8 }}>
        <h4 style={{ flex: 1 }}>节点</h4>
        <Button size="sm" icon="plus" onClick={() => {
          const id = `node-${nodes.length + 1}`;
          setNodes([...nodes, {
            id, type: 'tool', label: id,
            position: { x: 80 + nodes.length * 60, y: 140 }, config: {}
          }]);
        }}>添加节点</Button>
      </div>
      {nodes.length ? (
        <Table sortable={false}
          columns={[
            {
              key: 'id', label: '节点 ID', width: 160,
              render: (r, i) => (
                <Input value={r.id || ''} aria-label={`节点 ID（${r.label || r.id || i + 1}）`}
                  onChange={e => patchNode(i, { id: e.target.value })} />
              )
            },
            {
              key: 'type', label: '类型', width: 120,
              render: (r, i) => (
                <Select value={r.type || 'tool'} options={NODE_TYPE_OPTIONS}
                  aria-label={`节点类型（${r.label || r.id || i + 1}）`}
                  onChange={e => patchNode(i, { type: e.target.value })} />
              )
            },
            {
              key: 'label', label: '标签',
              render: (r, i) => (
                <Input value={r.label || ''} aria-label={`节点标签（${r.id || i + 1}）`}
                  onChange={e => patchNode(i, { label: e.target.value })} />
              )
            },
            {
              key: 'config', label: '配置（JSON）', width: 240,
              render: (r, i) => (
                <NodeConfigInput key={`${i}-${r.id || ''}`} value={r.config}
                  label={`节点配置（${r.label || r.id || i + 1}）`}
                  onCommit={config => patchNode(i, { config })} />
              )
            }
          ]}
          rows={nodes.map((n, i) => ({ ...n, __i: i }))} rowKey={r => `node-${r.__i}`} loading={false}
          emptyTitle="暂无节点"
          actions={(r, i) => (
            <Button variant="text" size="sm" className="danger"
              aria-label={`删除节点 ${r.label || r.id}`}
              onClick={() => setPendingDelete({ kind: 'node', index: i, row: r })}>删除</Button>
          )}
        />
      ) : (
        <Empty title="暂无节点" description="添加节点或恢复模板后在此结构化编辑。"
          action={(
            <Button size="sm" variant="primary" icon="plus" onClick={() => {
              const id = `node-${nodes.length + 1}`;
              setNodes([...nodes, {
                id, type: 'tool', label: id,
                position: { x: 80, y: 140 }, config: {}
              }]);
            }}>添加节点</Button>
          )} />
      )}

      <div style={{ display: 'flex', alignItems: 'center', margin: '16px 0 8px' }}>
        <h4 style={{ flex: 1 }}>连线</h4>
        <Button size="sm" icon="plus" disabled={nodes.length < 2} onClick={() => {
          setEdges([...edges, {
            id: `e${edges.length + 1}`,
            source: nodes[0].id, target: nodes[1].id, label: ''
          }]);
        }}>添加连线</Button>
      </div>
      {edges.length ? (
        <Table sortable={false}
          columns={[
            {
              key: 'source', label: '来源节点',
              render: (r, i) => (
                <Select value={r.source} options={nodeOptions} aria-label={`来源节点（连线 ${i + 1}）`}
                  onChange={e => setEdges(edges.map((edge, idx) => (
                    idx === i ? { ...edge, source: e.target.value } : edge)))} />
              )
            },
            {
              key: 'target', label: '目标节点',
              render: (r, i) => (
                <Select value={r.target} options={nodeOptions} aria-label={`目标节点（连线 ${i + 1}）`}
                  onChange={e => setEdges(edges.map((edge, idx) => (
                    idx === i ? { ...edge, target: e.target.value } : edge)))} />
              )
            },
            {
              key: 'label', label: '标签', width: 160,
              render: (r, i) => (
                <Input value={r.label || ''} aria-label={`连线标签（连线 ${i + 1}）`}
                  onChange={e => setEdges(edges.map((edge, idx) => (
                    idx === i ? { ...edge, label: e.target.value } : edge)))} />
              )
            }
          ]}
          rows={edges.map((e, i) => ({ ...e, __i: i }))} rowKey={r => `edge-${r.__i}`} loading={false}
          emptyTitle="暂无连线"
          actions={(r, i) => (
            <Button variant="text" size="sm" className="danger"
              aria-label={`删除连线 ${r.source} 到 ${r.target}`}
              onClick={() => setPendingDelete({ kind: 'edge', index: i, row: r })}>删除</Button>
          )}
        />
      ) : <p className="muted small">暂无连线。</p>}
      <Confirm open={Boolean(pendingDelete)}
        title={pendingDelete?.kind === 'node' ? '删除节点' : '删除连线'}
        danger confirmLabel="删除"
        message={pendingDelete?.kind === 'node'
          ? `确定删除节点「${pendingDelete.row.label || pendingDelete.row.id}」吗？与之相连的连线将一并删除。`
          : `确定删除连线「${pendingDelete?.row.source} → ${pendingDelete?.row.target}」吗？`}
        onConfirm={() => {
          if (pendingDelete.kind === 'node') {
            setNodes(nodes.filter((_, idx) => idx !== pendingDelete.index));
            setEdges(edges.filter(e => e.source !== pendingDelete.row.id
              && e.target !== pendingDelete.row.id));
          } else {
            setEdges(edges.filter((_, idx) => idx !== pendingDelete.index));
          }
          setPendingDelete(null);
        }}
        onCancel={() => setPendingDelete(null)} />
    </div>
  );
}

/* ---------- AI 草稿 ---------- */
const AI_EXAMPLES = [
  '对目标资产执行子域名发现、端口扫描、目录探测与漏洞扫描，发现高危漏洞时提交人工审批并输出渗透测试报告',
  '持续监控一个域名的子域名、证书和暴露页面，发现新增资产后生成报告',
  '对登录接口做弱口令与验证码绕过检查，命中后走人工审批再输出结论'
];
// BUG-41: 步骤只对应真实阶段（拉工具清单→后端生成→本地校验结果），不演假进度。
const AI_STEPS = [
  ['match', '匹配工具'], ['draft', '生成草稿'], ['audit', '校验审计']
];

export function AiDraftDrawer({ onClose, onApply }) {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const [prompt, setPrompt] = useState('');
  const [includeObjective, setIncludeObjective] = useState(true);
  const [allowSchedule, setAllowSchedule] = useState(false);
  const [allowHighRisk, setAllowHighRisk] = useState(false);
  const [allowFallback, setAllowFallback] = useState(true);
  const [generating, setGenerating] = useState(false);
  const [activeStep, setActiveStep] = useState('');
  const [result, setResult] = useState(null);

  const [toolsWarning, setToolsWarning] = useState('');
  const fetchAvailableTools = async () => {
    if (!hasPermission('config:read') && !hasPermission('mcp:read')) {
      // BUG-41: 无权限拉不到工具清单时明示，草稿可能缺工具引用。
      setToolsWarning('当前账号无工具清单读取权限，草稿将不带可用工具列表生成，工具引用可能不完整。');
      return [];
    }
    setToolsWarning('');
    const tools = [];
    let page = 1;
    for (;;) {
      const data = await api.get('/config/tools', { page, page_size: 100 });
      const batch = listOf(data, 'tools');
      tools.push(...batch.map(t => t.name || t.id).filter(Boolean));
      if (batch.length < 100 || tools.length >= Number(data?.total || tools.length)) break;
      page += 1;
      if (page > 20) break;
    }
    return tools;
  };

  const [promptError, setPromptError] = useState('');
  const generate = async () => {
    const text = prompt.trim();
    if (!text) {
      setPromptError('请先描述工作流需求');
      toast.error('请修正标红的字段后再生成');
      document.getElementById('wf-ai-prompt')?.focus();
      return;
    }
    setPromptError('');
    setGenerating(true);
    setResult(null);
    setActiveStep('match');
    try {
      const availableTools = await fetchAvailableTools(); // BUG-11: 工具清单失败直接报错，不以空集生成
      setActiveStep('draft');
      const response = await api.post('/workflows/generate-draft', {
        prompt: text,
        options: {
          include_objective: Boolean(includeObjective),
          allow_schedule: Boolean(allowSchedule),
          allow_high_risk: Boolean(allowHighRisk),
          allow_fallback: Boolean(allowFallback)
        },
        available_tools: availableTools
      }, { timeout: 100000 });
      setActiveStep('audit');
      const draft = response?.result || response;
      if (!draft?.graph) throw new Error('生成失败：后端未返回草稿图');
      setResult(draft);
      setActiveStep('done');
      const issues = draft.audit?.validation;
      if (Array.isArray(issues) && issues.length) {
        toast.warning('草稿仍有校验问题，请调整需求后重试。');
      }
    } catch (err) {
      setActiveStep('');
      toast.error(errorMessage(err, '生成失败'));
    } finally {
      setGenerating(false);
    }
  };

  const validationErrors = result?.audit?.validation || [];
  const savable = Boolean(result?.graph)
    && result?.audit?.savable !== false && validationErrors.length === 0;
  const summary = result?.graph ? graphSummary(result.graph) : { nodes: [], edges: [] };

  return (
    <Drawer open wide title="AI 生成工作流草稿" onClose={onClose}
      footer={(
        <>
          <Button onClick={onClose} disabled={generating}>取消</Button>
          <Button loading={generating} onClick={generate}>生成草稿</Button>
          <Button variant="primary" disabled={!savable}
            onClick={() => onApply(result)}>填入编辑器</Button>
        </>
      )}>
      <Field label="工作流需求" required error={promptError} htmlFor="wf-ai-prompt">
        <Textarea id="wf-ai-prompt" rows={4} value={prompt} invalid={Boolean(promptError)}
          placeholder="例如：持续监控一个域名的子域名、证书和暴露页面，发现新增资产后生成报告"
          onChange={e => { setPrompt(e.target.value); setPromptError(''); }} />
      </Field>
      <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', marginBottom: 14 }}>
        {AI_EXAMPLES.map(example => (
          <Button key={example} size="sm" onClick={() => setPrompt(example)}>
            {example.slice(0, 18)}…
          </Button>
        ))}
      </div>
      <div style={{ display: 'flex', gap: 18, flexWrap: 'wrap', marginBottom: 14 }}>
        <Checkbox checked={includeObjective} disabled={generating}
          onChange={setIncludeObjective} label="同时生成 objective 配置" />
        <Checkbox checked={allowSchedule} disabled={generating}
          onChange={setAllowSchedule} label="允许生成定时触发建议" />
        <Checkbox checked={allowHighRisk} disabled={generating}
          onChange={setAllowHighRisk} label="允许包含高风险节点草稿" />
        <Checkbox checked={allowFallback} disabled={generating}
          onChange={setAllowFallback} label="AI 失败时允许确定性兜底" />
      </div>
      {toolsWarning ? <Alert tone="warning">{toolsWarning}</Alert> : null}
      {activeStep ? (
        <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', marginBottom: 14 }}>
          {AI_STEPS.map(([key, label], index) => {
            const activeIdx = AI_STEPS.findIndex(([k]) => k === activeStep);
            const done = activeStep === 'done' || (activeIdx >= 0 && index < activeIdx);
            const current = activeStep === key;
            return (
              <Tag key={key} tone={done ? 'success' : current ? 'info' : 'neutral'}>
                {done ? '✓ ' : `${index + 1}. `}{label}
              </Tag>
            );
          })}
        </div>
      ) : null}
      {result ? (
        <Card pad>
          {result.fallback_reason ? (
            <div style={{ marginBottom: 12 }}>
              <Alert tone="warning">
                大模型生成不可用，已使用确定性兜底：{result.fallback_reason}
              </Alert>
            </div>
          ) : null}
          <p className="small" style={{ marginTop: 0 }}>
            <strong>{result.meta?.name || '未命名草稿'}</strong>
            <span className="muted">
              {' '}· 节点 {formatNumber(result.stats?.nodes ?? summary.nodes.length)}
              {' '}· 连线 {formatNumber(result.stats?.edges ?? summary.edges.length)}
            </span>
          </p>
          {result.meta?.description
            ? <p className="muted small">{result.meta.description}</p> : null}
          <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap', marginBottom: 12 }}>
            {summary.nodes.map(node => (
              <Tag key={node.id} tone="info">
                {nodeTypeLabel(node.type)} · {node.label || node.id}
              </Tag>
            ))}
          </div>
          {validationErrors.length ? (
            <Alert tone="warning">
              校验问题：{validationErrors.map(i => i.message || i).join('；')}
            </Alert>
          ) : (
            <Alert tone="success">草稿校验通过，可填入编辑器检查后保存。</Alert>
          )}
          <div style={{ marginTop: 12 }}>
            <JsonView value={result.graph} maxHeight={260} />
          </div>
        </Card>
      ) : null}
    </Drawer>
  );
}

/* ---------- 工作流包导入 ---------- */
export function PackageImportDrawer({ onClose, onImported }) {
  const toast = useToast();
  const [file, setFile] = useState(null);
  const [inspection, setInspection] = useState(null);
  const [action, setAction] = useState('');
  const [renameId, setRenameId] = useState('');
  const [result, setResult] = useState(null);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [confirmOverwrite, setConfirmOverwrite] = useState(false);
  const fileRef = useRef(null);

  const conflictState = inspection?.conflict?.state || '';
  const availableActions = useMemo(() => {
    const actions = inspection?.conflict?.actions || inspection?.actions;
    if (Array.isArray(actions) && actions.length) return actions;
    return conflictState && conflictState !== 'none'
      ? ['keep_existing', 'overwrite', 'rename'] : ['create'];
  }, [inspection, conflictState]);

  const pickFile = picked => {
    if (!picked) return;
    if (picked.size > 10 * 1024 * 1024) {
      setError('文件超过 10 MiB 限制，请选择更小的本地包。');
      return;
    }
    setError('');
    setFile(picked);
    setInspection(null);
    setResult(null);
    setAction('');
  };

  const inspect = async () => {
    if (!file) { setError('请选择本地工作流包后再预检。'); return; }
    setBusy(true);
    setError('');
    try {
      const form = new FormData();
      form.append('file', file, file.name || 'workflow.csapkg.zip');
      const payload = await api.post('/workflow-package-inspections', form);
      const summary = payload?.inspection || payload;
      setInspection(summary);
      const actions = summary?.conflict?.actions || summary?.actions
        || (summary?.conflict?.state && summary.conflict.state !== 'none'
          ? ['keep_existing', 'overwrite', 'rename'] : ['create']);
      setAction(actions[0] || 'create');
      toast.success('预检完成，请确认处理方式');
    } catch (err) {
      setError(packageErrorText(err, '预检失败'));
    } finally {
      setBusy(false);
    }
  };

  const doImport = async () => {
    if (!inspection?.id) { setError('请先选择本地包并完成预检。'); return; }
    if (!action) { setError('请选择处理方式。'); return; }
    if (action === 'rename' && !renameId.trim()) {
      setError('另存为新 ID 时请填写新工作流 ID。'); return;
    }
    const idempotencyKey = window.crypto?.randomUUID?.();
    if (!idempotencyKey) {
      setError('浏览器无法生成导入请求标识，请刷新页面后重试。'); return;
    }
    setBusy(true);
    setError('');
    try {
      const payload = await api.post('/workflow-package-imports', {
        inspection_id: inspection.id,
        resolution: {
          action,
          ...(action === 'rename' ? { new_id: renameId.trim() } : {}),
          idempotency_key: idempotencyKey
        },
        confirm_overwrite: action === 'overwrite'
      });
      setResult(payload?.import || payload);
      toast.success('工作流包导入完成');
      onImported?.();
    } catch (err) {
      setError(packageErrorText(err, '导入失败'));
    } finally {
      setBusy(false);
    }
  };

  const workflow = inspection?.workflow;

  return (
    <Drawer open wide title="导入工作流包" onClose={onClose}
      footer={(
        <>
          <Button onClick={onClose} disabled={busy}>关闭</Button>
          <Button loading={busy} disabled={!file || Boolean(result)} onClick={inspect}>
            {inspection ? '重新预检' : '预检'}
          </Button>
          <Button variant="primary" loading={busy}
            disabled={!inspection || Boolean(result) || !action}
            onClick={() => {
              if (action === 'overwrite') setConfirmOverwrite(true);
              else doImport();
            }}>
            确认导入
          </Button>
        </>
      )}>
      {error ? <div style={{ marginBottom: 12 }}><Alert tone="error">{error}</Alert></div> : null}
      <p className="muted small" style={{ marginTop: 0 }}>
        仅支持单个 .csapkg.zip，文件不得超过 10 MiB。先预检查看包内工作流与冲突，再确认导入。
      </p>
      <Toolbar>
        <Button icon="upload" onClick={() => fileRef.current?.click()}>选择本地包</Button>
        <input ref={fileRef} type="file" accept=".zip,.csapkg.zip" hidden
          onChange={e => pickFile(e.target.files?.[0])} />
        <span className="muted small">
          {file ? `${file.name} · ${formatBytes(file.size)}` : '未选择文件'}
        </span>
      </Toolbar>

      {inspection ? (
        <div style={{ marginTop: 8 }}>
          <dl className="kv">
            <dt>预检 ID</dt><dd className="mono small">{inspection.id}</dd>
            {workflow ? (
              <>
                <dt>工作流</dt>
                <dd>{workflow.name || workflow.id}
                  <span className="mono faint small"> {workflow.id}</span></dd>
                {workflow.description
                  ? (<><dt>描述</dt><dd>{workflow.description}</dd></>) : null}
                {workflow.version !== undefined
                  ? (<><dt>版本</dt><dd>{workflow.version}</dd></>) : null}
              </>
            ) : null}
            <dt>冲突状态</dt>
            <dd>{conflictState && conflictState !== 'none'
              ? (
                <Tag tone="warning">
                  {{ id_conflict: 'ID 冲突', exists: '本地已存在', conflict: '存在冲突' }[conflictState]
                    || '存在冲突'}
                </Tag>
              )
              : <Tag tone="success">无冲突</Tag>}</dd>
            {inspection.expires_at ? (
              <><dt>预检有效期</dt><dd>{formatTime(inspection.expires_at)}</dd></>
            ) : null}
          </dl>

          <h4 style={{ margin: '18px 0 10px' }}>处理方式</h4>
          {availableActions.map(value => (
            <label key={value} className="check-row"
              style={{ display: 'flex', marginBottom: 10 }}>
              <input type="radio" name="package-action" value={value}
                checked={action === value} onChange={() => setAction(value)} />
              <span>
                <strong>{PACKAGE_ACTION_LABELS[value] || '未知处理方式'}</strong>
                <span className="muted small">
                  {value === 'create' ? ' · 导入后创建一个新的本地工作流'
                    : value === 'keep_existing' ? ' · 不修改当前本地工作流'
                      : value === 'overwrite' ? ' · 替换名称、描述、图定义和启用状态'
                        : ' · 以新 ID 另存一份'}
                </span>
              </span>
            </label>
          ))}
          {action === 'rename' ? (
            <Field label="新工作流 ID" required>
              <Input value={renameId} placeholder="例如：web-scan-basic-copy"
                onChange={e => setRenameId(e.target.value)} />
            </Field>
          ) : null}
        </div>
      ) : null}

      {result ? (
        <div style={{ marginTop: 16 }}>
          <Alert tone="success">导入完成。</Alert>
          <div style={{ marginTop: 12 }}><JsonView value={result} /></div>
        </div>
      ) : null}

      <Confirm open={confirmOverwrite} title="覆盖本地版本" danger
        confirmLabel="确认覆盖"
        message="覆盖将替换本地工作流的名称、描述、图定义和启用状态，确定继续吗？"
        loading={busy}
        onConfirm={async () => { setConfirmOverwrite(false); await doImport(); }}
        onCancel={() => setConfirmOverwrite(false)} />
    </Drawer>
  );
}
