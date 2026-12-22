import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { api, errorMessage } from '../../lib/http.js';
import { useAuth } from '../../lib/auth.jsx';
import { useQuery } from '../../lib/router.js';
import { formatTime } from '../../lib/format.js';
import {
  Alert, Button, Card, Confirm, Drawer, Empty, ErrorState, Field, Input,
  JsonView, MarkdownView, PageHeader, SearchInput, Select, SkeletonRows,
  Table, Tabs, Tag, Textarea, Toolbar, useToast
} from '../../components/ui.jsx';
import '../pages-b.css';

/**
 * 智能体合并页：智能体管理（Markdown 智能体目录，以 filename 为键）
 * + 任务验收（runtime missions）。深链接 ?tab=catalog|missions，
 * missions 页签需 agent:execute（旧契约）。
 */

const AGENTS_PATH = '/multi-agent/markdown-agents';
const agentPath = filename => `${AGENTS_PATH}/${encodeURIComponent(filename)}`;

const KIND_LABELS = { sub: '子智能体', orchestrator: '编排智能体', plan_execute: '计划执行' };
const kindLabel = kind => KIND_LABELS[kind] || kind || '子智能体';

function useLoader(loader, deps) {
  const [state, setState] = useState({ data: null, loading: true, error: null });
  const seq = useRef(0);
  const load = useCallback(async () => {
    const id = ++seq.current;
    setState(s => ({ ...s, loading: true }));
    try {
      const data = await loader();
      if (id === seq.current) setState({ data, loading: false, error: null });
    } catch (error) {
      if (id === seq.current) setState(s => ({ ...s, loading: false, error }));
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, deps);
  useEffect(() => { load(); }, [load]);
  return { ...state, reload: load };
}

export default function AgentsPage() {
  const { hasPermission } = useAuth();
  const [query, patch] = useQuery();
  const tabs = [
    { key: 'catalog', label: '智能体管理' },
    ...(hasPermission('agent:execute') ? [{ key: 'missions', label: '任务验收' }] : [])
  ];
  const tab = tabs.some(t => t.key === query.tab) ? query.tab : 'catalog';
  return (
    <div className="pgb pgb-agents">
      <PageHeader title="智能体" description="维护 Markdown 智能体目录，查看运行任务的验收结论与证据。" />
      <Tabs tabs={tabs} value={tab} onChange={key => patch({ tab: key })} />
      {tab === 'catalog' ? <Catalog /> : <Missions />}
    </div>
  );
}

function Catalog() {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const canWrite = hasPermission('agents:write');
  const canDelete = hasPermission('agents:delete');
  const [keyword, setKeyword] = useState('');
  const [detail, setDetail] = useState(null);
  const [editor, setEditor] = useState(null);
  const [confirmDelete, setConfirmDelete] = useState(null);
  const [opening, setOpening] = useState('');
  const [busy, setBusy] = useState('');

  const list = useLoader(() => api.get(AGENTS_PATH), []);
  const allRows = Array.isArray(list.data?.agents) ? list.data.agents : [];
  const rows = useMemo(() => {
    const needle = keyword.trim().toLowerCase();
    if (!needle) return allRows;
    return allRows.filter(item => [item.name, item.id, item.filename, item.description, item.bind_role]
      .some(v => String(v || '').toLowerCase().includes(needle)));
  }, [allRows, keyword]);

  const openAgent = async (row, mode) => {
    setOpening(`${mode}:${row.filename}`);
    try {
      const agent = await api.get(agentPath(row.filename));
      const merged = { ...row, ...agent, filename: row.filename };
      if (mode === 'edit') {
        setEditor({
          agent: merged,
          form: {
            filename: row.filename, name: merged.name || '', description: merged.description || '',
            kind: merged.kind || 'sub',
            tools: Array.isArray(merged.tools) ? merged.tools.join(', ') : '',
            instruction: merged.instruction || '',
            bind_role: merged.bind_role || '',
            max_iterations: merged.max_iterations ?? ''
          },
          error: ''
        });
      } else setDetail(merged);
    } catch (err) { toast.error(errorMessage(err, '加载智能体失败')); }
    finally { setOpening(''); }
  };

  const openCreate = () => setEditor({
    agent: null,
    form: { filename: '', name: '', description: '', kind: 'sub', tools: '', instruction: '', bind_role: '', max_iterations: '' },
    error: ''
  });

  const [editorTouched, setEditorTouched] = useState(false);
  const save = async () => {
    const form = editor.form;
    setEditorTouched(true);
    if (!form.name.trim() || !form.instruction.trim()
      || (form.max_iterations !== '' && !/^\d+$/.test(String(form.max_iterations).trim()))) {
      requestAnimationFrame(() =>
        document.querySelector('[aria-invalid="true"]')?.focus?.());
      return;
    }
    setBusy('save');
    try {
      const body = {
        name: form.name.trim(),
        description: form.description.trim(),
        instruction: form.instruction,
        kind: form.kind || 'sub',
        tools: String(form.tools || '').split(',').map(s => s.trim()).filter(Boolean),
        bind_role: form.bind_role.trim() || undefined,
        max_iterations: form.max_iterations === '' ? undefined : Number(form.max_iterations)
      };
      if (editor.agent) {
        await api.put(agentPath(editor.agent.filename), { ...body, id: editor.agent.id });
      } else {
        await api.post(AGENTS_PATH, { ...body, filename: form.filename.trim() });
      }
      toast.success('智能体已保存');
      setEditor(null);
      list.reload();
    } catch (err) {
      setEditor(e => ({ ...e, error: errorMessage(err, '保存失败') }));
    } finally { setBusy(''); }
  };

  const setForm = patch => setEditor(e => ({ ...e, form: { ...e.form, ...patch } }));

  return (
    <div>
      <Card title={`智能体目录（${rows.length}${keyword ? ` / ${allRows.length}` : ''}）`} extra={(
        <Toolbar>
          <Button icon="refresh" loading={list.loading} onClick={list.reload}>刷新</Button>
          {canWrite ? <Button variant="primary" icon="plus" onClick={openCreate}>新建智能体</Button> : null}
        </Toolbar>
      )}>
        <div>
          <Toolbar>
            <SearchInput value={keyword} placeholder="搜索名称、文件或绑定角色…" onChange={setKeyword} />
          </Toolbar>
        </div>
        {list.error && !list.loading ? (
          <ErrorState error={list.error} onRetry={list.reload} />
        ) : (
          <Table
            columns={[
              { key: 'name', label: '智能体', ellipsis: true, render: row => (
                <span>
                  <strong>{row.name || row.id || row.filename}</strong>
                  {row.is_orchestrator ? <> <Tag tone="brand">编排</Tag></> : null}
                  <span className="muted small mono ellipsis" title={row.filename}
                    style={{ display: 'block', maxWidth: 320 }}>{row.filename}</span>
                </span>
              ) },
              { key: 'kind', label: '类型', width: 120, render: row => <Tag>{kindLabel(row.kind)}</Tag> },
              { key: 'bind_role', label: '绑定角色', width: 150, render: row => row.bind_role || '—' },
              { key: 'description', label: '描述', ellipsis: true,
                title: row => row.description || '',
                render: row => row.description || '—' }
            ]}
            rows={rows} rowKey={row => row.filename} loading={list.loading}
            emptyTitle={keyword ? '没有匹配的智能体' : '暂无智能体'}
            emptyDescription={canWrite ? '新建智能体后，可在此编辑其指令与工具。' : '当前账号只能查看。'}
            actions={row => (
              <>
                <Button variant="text" size="sm" loading={opening === `details:${row.filename}`}
                  onClick={() => openAgent(row, 'details')}>详情</Button>
                {canWrite ? (
                  <Button variant="text" size="sm" loading={opening === `edit:${row.filename}`}
                    onClick={() => openAgent(row, 'edit')}>编辑</Button>
                ) : null}
                {canDelete ? (
                  <Button variant="text" size="sm" className="danger" onClick={() => setConfirmDelete(row)}>删除</Button>
                ) : null}
              </>
            )}
          />
        )}
      </Card>

      <Drawer open={Boolean(editor)} wide title={editor?.agent ? '编辑智能体' : '新建智能体'}
        onClose={() => setEditor(null)}
        footer={(
          <>
            <Button onClick={() => setEditor(null)} disabled={busy === 'save'}>取消</Button>
            <Button variant="primary" loading={busy === 'save'} onClick={save}>保存</Button>
          </>
        )}>
        {editor ? (
          <>
            {editor.error ? <Alert tone="error">{editor.error}</Alert> : null}
            <div className="form-grid">
              <Field label="文件名" hint={editor.agent ? '编辑时不可改名。' : '留空由后端生成，例如 recon-agent.md。'}>
                <Input value={editor.form.filename} disabled={Boolean(editor.agent)}
                  placeholder="recon-agent.md"
                  onChange={e => setForm({ filename: e.target.value })} />
              </Field>
              <Field label="名称" required
                error={editorTouched && !editor.form.name.trim() ? '名称为必填项。' : undefined}>
                <Input value={editor.form.name}
                  invalid={Boolean(editorTouched && !editor.form.name.trim())}
                  onBlur={() => setEditorTouched(true)}
                  onChange={e => setForm({ name: e.target.value })} />
              </Field>
              <Field label="类型">
                <Select value={editor.form.kind} onChange={e => setForm({ kind: e.target.value })}
                  options={Object.entries(KIND_LABELS).map(([value, label]) => ({ value, label }))} />
              </Field>
              <Field label="绑定角色" hint="对应角色管理中的角色名，可留空。">
                <Input value={editor.form.bind_role} onChange={e => setForm({ bind_role: e.target.value })} />
              </Field>
              <Field label="最大迭代次数"
                error={editorTouched && editor.form.max_iterations !== ''
                  && !/^\d+$/.test(String(editor.form.max_iterations).trim())
                  ? '须为非负整数。' : undefined}>
                <Input type="number" min="0" step="1" value={editor.form.max_iterations}
                  invalid={Boolean(editorTouched && editor.form.max_iterations !== ''
                    && !/^\d+$/.test(String(editor.form.max_iterations).trim()))}
                  onBlur={() => setEditorTouched(true)}
                  onChange={e => setForm({ max_iterations: e.target.value })} />
              </Field>
              <Field label="可用工具" hint="逗号分隔，例如 toolName, mcp::tool。">
                <Input value={editor.form.tools} placeholder="toolName, mcp::tool"
                  onChange={e => setForm({ tools: e.target.value })} />
              </Field>
            </div>
            <Field label="描述">
              <Input value={editor.form.description} onChange={e => setForm({ description: e.target.value })} />
            </Field>
            <Field label="指令" required hint="Markdown 格式的系统指令。"
              error={editorTouched && !editor.form.instruction.trim() ? '指令为必填项。' : undefined}>
              <Textarea rows={14} value={editor.form.instruction}
                invalid={Boolean(editorTouched && !editor.form.instruction.trim())}
                onBlur={() => setEditorTouched(true)}
                onChange={e => setForm({ instruction: e.target.value })} />
            </Field>
          </>
        ) : null}
      </Drawer>

      <Drawer open={Boolean(detail)} wide title={detail?.name || detail?.filename || '智能体详情'}
        onClose={() => setDetail(null)}>
        {detail ? (
          <>
            <dl className="kv">
              <dt>文件名</dt><dd className="mono">{detail.filename || '—'}</dd>
              <dt>ID</dt><dd className="mono">{detail.id || '—'}</dd>
              <dt>类型</dt><dd>{kindLabel(detail.kind)}</dd>
              <dt>绑定角色</dt><dd>{detail.bind_role || '—'}</dd>
              <dt>最大迭代</dt><dd>{detail.max_iterations ?? '—'}</dd>
              <dt>工具</dt><dd>{Array.isArray(detail.tools) && detail.tools.length ? detail.tools.join('、') : '—'}</dd>
              <dt>描述</dt><dd>{detail.description || '—'}</dd>
            </dl>
            <h4 style={{ margin: '18px 0 8px' }}>指令</h4>
            <MarkdownView source={detail.instruction || ''} />
            {detail.raw ? (
              <>
                <h4 style={{ margin: '18px 0 8px' }}>原始 Markdown</h4>
                <JsonView value={typeof detail.raw === 'string' ? detail.raw : detail.raw} />
              </>
            ) : null}
          </>
        ) : null}
      </Drawer>

      <Confirm open={Boolean(confirmDelete)} danger title="删除智能体"
        message={`确定删除智能体「${confirmDelete?.name || confirmDelete?.filename || ''}」吗？此操作不可恢复。`}
        confirmLabel="删除" loading={busy === 'delete'}
        onCancel={() => setConfirmDelete(null)}
        onConfirm={async () => {
          setBusy('delete');
          try {
            await api.del(agentPath(confirmDelete.filename));
            toast.success('已删除');
            setConfirmDelete(null);
            list.reload();
          } catch (err) { toast.error(errorMessage(err, '删除失败')); }
          finally { setBusy(''); }
        }} />
    </div>
  );
}

/* ================= 任务验收 ================= */

const MISSION_STATUS = {
  running: ['执行中', 'info'], verified: ['已验收', 'success'],
  needs_attention: ['需处理', 'danger'], completed: ['已完成', 'success'],
  failed: ['失败', 'danger'], pending: ['待处理', 'warning']
};
const VERDICT_STATUS = {
  met: ['已达成', 'success'], unmet: ['未达成', 'danger'],
  partial: ['部分达成', 'warning'], unknown: ['未知', 'neutral']
};
const missionTag = status => {
  const [label, tone] = MISSION_STATUS[status] || [status || '—', 'neutral'];
  return <Tag tone={tone} dot>{label}</Tag>;
};
const verdictTag = status => {
  const [label, tone] = VERDICT_STATUS[status] || [status || '—', 'neutral'];
  return <Tag tone={tone}>{label}</Tag>;
};

function Missions() {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const canCreate = hasPermission('agent:execute');
  const [selectedId, setSelectedId] = useState('');
  const [detail, setDetail] = useState(null);
  const [evidence, setEvidence] = useState([]);
  const [evidenceError, setEvidenceError] = useState(null);
  const [formTouched, setFormTouched] = useState(false);
  const [detailLoading, setDetailLoading] = useState(false);
  const [detailError, setDetailError] = useState(null);
  const [createOpen, setCreateOpen] = useState(false);
  const [form, setForm] = useState({ missionId: '', objective: '', criteria: '', maxTurns: 12, maxRepairRounds: 0, maxReviewAttempts: 2 });
  const [formError, setFormError] = useState('');
  const [submitting, setSubmitting] = useState(false);

  const list = useLoader(() => api.get('/runtime/missions', { limit: 100 }), []);
  const rows = Array.isArray(list.data?.missions) ? list.data.missions : [];

  const openDetail = useCallback(async missionId => {
    setSelectedId(missionId);
    setDetail(null); setEvidence([]); setEvidenceError(null);
    setDetailError(null); setDetailLoading(true);
    try {
      const [mission, evResult] = await Promise.all([
        api.get(`/runtime/missions/${encodeURIComponent(missionId)}`),
        api.get('/runtime/evidence', { missionId, limit: 500 })
          .then(ev => ({ ev })).catch(err => ({ err }))
      ]);
      setDetail(mission?.mission || mission);
      if (evResult.err) {
        /* 证据拉取失败不掩盖成「暂无证据」 */
        setEvidenceError(evResult.err);
        setEvidence([]);
      } else {
        const ev = evResult.ev;
        setEvidence(Array.isArray(ev?.evidence) ? ev.evidence : Array.isArray(ev?.items) ? ev.items : []);
      }
    } catch (err) { setDetailError(err); }
    finally { setDetailLoading(false); }
  }, []);

  const numFieldError = (value, min, label) => (
    value === '' || !Number.isInteger(Number(value)) || Number(value) < min
      ? `${label}须为不小于 ${min} 的整数，不会自动改成默认值。` : '');
  const maxTurnsError = numFieldError(form.maxTurns, 1, '最大轮次');
  const maxRepairError = numFieldError(form.maxRepairRounds, 0, '最大修复轮次');
  const maxReviewError = numFieldError(form.maxReviewAttempts, 1, '最大复核次数');

  const submitCreate = async () => {
    const objective = form.objective.trim();
    const criteria = form.criteria.split(/\r?\n/).map(s => s.trim()).filter(Boolean);
    setFormTouched(true);
    if (!objective || !criteria.length || maxTurnsError || maxRepairError || maxReviewError) {
      setFormError(!objective || !criteria.length
        ? '请填写任务目标和至少一条验收标准。' : '请修正标红的数值字段。');
      requestAnimationFrame(() =>
        document.querySelector('[aria-invalid="true"]')?.focus?.());
      return;
    }
    setSubmitting(true); setFormError('');
    try {
      const payload = {
        objective, criteria,
        maxTurns: Number(form.maxTurns),
        maxRepairRounds: Number(form.maxRepairRounds),
        maxReviewAttempts: Number(form.maxReviewAttempts)
      };
      if (form.missionId.trim()) payload.missionId = form.missionId.trim();
      const result = await api.post('/runtime/missions', payload);
      toast.success('任务已提交并完成验收');
      setCreateOpen(false);
      setForm({ missionId: '', objective: '', criteria: '', maxTurns: 12, maxRepairRounds: 0, maxReviewAttempts: 2 });
      await list.reload();
      const missionId = result?.mission?.missionId || payload.missionId;
      if (missionId) openDetail(missionId);
    } catch (err) { setFormError(errorMessage(err, '任务提交失败')); }
    finally { setSubmitting(false); }
  };

  const verdicts = Array.isArray(detail?.verdicts) ? detail.verdicts
    : Array.isArray(detail?.checkpoint?.verdicts) ? detail.checkpoint.verdicts : [];
  const workerResponse = detail?.workerResponse || detail?.response || detail?.result?.response || '';

  return (
    <div>
      {rows.length >= 100 ? (
        <Alert tone="warning">仅显示最近 100 条验收任务，更早的任务未在此列出。</Alert>
      ) : null}
      <Card title={`验收任务（${rows.length}${rows.length >= 100 ? '，已截断' : ''}）`} extra={(
        <Toolbar>
          <Button icon="refresh" loading={list.loading} onClick={list.reload}>刷新</Button>
          {canCreate ? <Button variant="primary" icon="plus" onClick={() => setCreateOpen(true)}>新建验收任务</Button> : null}
        </Toolbar>
      )}>
        {list.error && !list.loading ? (
          <ErrorState error={list.error} onRetry={list.reload} />
        ) : (
          <Table
            columns={[
              { key: 'missionId', label: '任务 ID', width: 220,
                render: row => <span className="mono">{row.missionId || row.id || '—'}</span> },
              { key: 'objective', label: '任务目标', ellipsis: true,
                render: row => row.objective || row.contract?.objective || '—' },
              { key: 'status', label: '验收状态', width: 120, render: row => missionTag(row.status) },
              { key: 'criteria', label: '验收标准', width: 110,
                render: row => {
                  const c = row.criteria || row.contract?.criteria;
                  return Array.isArray(c) ? `${c.length} 条` : '—';
                } },
              { key: 'updatedAtMs', label: '更新时间', width: 170,
                render: row => formatTime(row.updatedAtMs ? new Date(row.updatedAtMs) : row.updatedAt) }
            ]}
            rows={rows} rowKey={row => row.missionId || row.id} loading={list.loading}
            emptyTitle="暂无验收任务"
            emptyDescription="提交带验收标准的任务后，这里会显示结论与真实工具证据。"
            actions={row => (
              <Button variant="text" size="sm" onClick={() => openDetail(row.missionId || row.id)}>详情</Button>
            )}
          />
        )}
      </Card>

      <Drawer open={createOpen} wide title="新建验收任务" onClose={() => setCreateOpen(false)}
        footer={(
          <>
            <Button onClick={() => setCreateOpen(false)} disabled={submitting}>取消</Button>
            <Button variant="primary" loading={submitting} onClick={submitCreate}>提交并验收</Button>
          </>
        )}>
        {formError ? <Alert tone="error">{formError}</Alert> : null}
        <Field label="任务 ID" hint="留空将自动生成。">
          <Input value={form.missionId} placeholder="留空自动生成"
            onChange={e => setForm(f => ({ ...f, missionId: e.target.value }))} />
        </Field>
        <Field label="任务目标" required
          error={formTouched && !form.objective.trim() ? '任务目标为必填项。' : undefined}>
          <Textarea rows={3} value={form.objective} placeholder="描述需要完成并验证的任务"
            invalid={Boolean(formTouched && !form.objective.trim())}
            onBlur={() => setFormTouched(true)}
            onChange={e => setForm(f => ({ ...f, objective: e.target.value }))} />
        </Field>
        <Field label="验收标准" required hint="每行一条；每条标准必须由真实工具证据证明。"
          error={formTouched && !form.criteria.trim() ? '至少填写一条验收标准。' : undefined}>
          <Textarea rows={6} value={form.criteria} placeholder={'例如：已确认目标服务版本\n例如：漏洞可复现并留有证据'}
            invalid={Boolean(formTouched && !form.criteria.trim())}
            onBlur={() => setFormTouched(true)}
            onChange={e => setForm(f => ({ ...f, criteria: e.target.value }))} />
        </Field>
        <div className="form-grid">
          <Field label="最大轮次" required error={formTouched ? maxTurnsError || undefined : undefined}>
            <Input type="number" min="1" step="1" value={form.maxTurns}
              invalid={Boolean(formTouched && maxTurnsError)}
              onBlur={() => setFormTouched(true)}
              onChange={e => setForm(f => ({ ...f, maxTurns: e.target.value }))} />
          </Field>
          <Field label="最大修复轮次" required
            error={formTouched ? maxRepairError || undefined : undefined}>
            <Input type="number" min="0" step="1" value={form.maxRepairRounds}
              invalid={Boolean(formTouched && maxRepairError)}
              onBlur={() => setFormTouched(true)}
              onChange={e => setForm(f => ({ ...f, maxRepairRounds: e.target.value }))} />
          </Field>
          <Field label="最大复核次数" required
            error={formTouched ? maxReviewError || undefined : undefined}>
            <Input type="number" min="1" step="1" value={form.maxReviewAttempts}
              invalid={Boolean(formTouched && maxReviewError)}
              onBlur={() => setFormTouched(true)}
              onChange={e => setForm(f => ({ ...f, maxReviewAttempts: e.target.value }))} />
          </Field>
        </div>
      </Drawer>

      <Drawer open={Boolean(selectedId)} wide title="验收任务详情" onClose={() => setSelectedId('')}>
        {detailLoading ? <SkeletonRows rows={8} /> : detailError ? (
          <ErrorState error={detailError} onRetry={() => openDetail(selectedId)} />
        ) : detail ? (
          <div>
            <dl className="kv">
              <dt>任务 ID</dt><dd className="mono">{detail.contract?.missionId || detail.missionId || selectedId}</dd>
              <dt>验收状态</dt><dd>{missionTag(detail.status)}</dd>
              <dt>任务目标</dt><dd>{detail.contract?.objective || detail.objective || '—'}</dd>
              <dt>更新时间</dt><dd>{formatTime(detail.updatedAtMs ? new Date(detail.updatedAtMs) : detail.updatedAt)}</dd>
            </dl>

            {workerResponse ? (
              <>
                <h4 style={{ margin: '20px 0 8px' }}>执行结果</h4>
                <MarkdownView source={workerResponse} />
              </>
            ) : null}

            <h4 style={{ margin: '20px 0 8px' }}>验收结论</h4>
            {verdicts.length ? verdicts.map((verdict, i) => (
              <Card key={verdict.criterionId || i} pad className="pgb-result">
                <div style={{ display: 'flex', gap: 8, alignItems: 'center', flexWrap: 'wrap' }}>
                  {verdictTag(verdict.status)}
                  <strong>{verdict.criterionId || `标准 ${i + 1}`}</strong>
                </div>
                <p style={{ margin: '8px 0 0' }}>{verdict.reason || '—'}</p>
                {Array.isArray(verdict.evidenceIds) && verdict.evidenceIds.length ? (
                  <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap', marginTop: 8 }}>
                    {verdict.evidenceIds.map(id => <Tag key={id}>{id}</Tag>)}
                  </div>
                ) : null}
              </Card>
            )) : <Empty title="暂无验收结论" description="任务完成后结论会出现在这里。" />}

            <h4 style={{ margin: '20px 0 8px' }}>
              真实工具证据（{evidence.length}{evidence.length >= 500 ? '，已截断' : ''}）
            </h4>
            {evidence.length >= 500 ? (
              <Alert tone="warning">证据超过 500 条，仅显示前 500 条。</Alert>
            ) : null}
            {evidenceError ? (
              <ErrorState error={evidenceError} title="工具证据加载失败"
                onRetry={() => openDetail(selectedId)} />
            ) : (
            <Table
              columns={[
                { key: 'tool_name', label: '工具', width: 180, render: row => row.tool_name || row.toolName || '—' },
                { key: 'content', label: '结果', ellipsis: true, render: row => (
                  <span>
                    <Tag tone={row.is_error ? 'danger' : 'success'}>{row.is_error ? '错误' : '成功'}</Tag>
                    {' '}{row.content || '—'}{row.truncated ? '（已截断）' : ''}
                  </span>
                ) },
                { key: 'execution_id', label: '执行 ID', width: 200,
                  render: row => <span className="mono">{row.execution_id || '—'}</span> },
                { key: 'created_at_ms', label: '时间', width: 170,
                  render: row => formatTime(row.created_at_ms ? new Date(row.created_at_ms) : row.created_at) }
              ]}
              rows={evidence} rowKey={row => row.id || row.execution_id || row.created_at_ms || JSON.stringify(row)}
              emptyTitle="暂无工具证据" emptyDescription="验收引用的是真实工具执行记录。"
            />
            )}
          </div>
        ) : null}
      </Drawer>
    </div>
  );
}
