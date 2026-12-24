import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Alert, Button, Card, Confirm, Drawer, Empty, ErrorState, Field, Input,
  PageHeader, SearchInput, Select, SkeletonRows, StatusTag, Table, Tabs, Tag,
  Textarea, Toolbar, useToast
} from '../../components/ui.jsx';
import { useAuth } from '../../lib/auth.jsx';
import { errorMessage } from '../../lib/http.js';
import { navigate, useQuery } from '../../lib/router.js';
import { formatTime } from '../../lib/format.js';
import Terminal from './Terminal.jsx';
import FilesPanel from './FilesPanel.jsx';
import {
  ENCODING_OPTIONS, METHOD_OPTIONS, OS_OPTIONS, TYPE_OPTIONS,
  createConnection, deleteConnection, execCommand, getConnectionState,
  listAiConversations, listConnections, listProjects, probeConnection,
  saveConnectionState, typeLabel, updateConnection
} from './api.js';
import '../pages-b.css';

/**
 * WebShell 管理：连接 CRUD/探活 + 终端/文件/命令历史/AI 会话/备忘录。
 * 深链接：?id=<连接ID>&tab=terminal|files|history|ai|memo。
 * 权限：webshell:write 管新建/编辑/执行/文件写/状态持久化；
 *       删除按旧行为 webshell:delete 或 webshell:write 任一即可。
 */

const TABS = [
  { key: 'terminal', label: '虚拟终端' },
  { key: 'files', label: '文件管理' },
  { key: 'history', label: '命令历史' },
  { key: 'ai', label: 'AI 会话' },
  { key: 'memo', label: '备忘录' }
];

const EMPTY_FORM = {
  url: '', password: '', type: 'php', method: 'post', cmd_param: '',
  encoding: 'auto', os: 'auto', remark: '', project_id: ''
};

function formFromRecord(record) {
  if (!record) return { ...EMPTY_FORM };
  return {
    url: record.url || '',
    // 后端返回的口令可能是掩码常量：原样回写表示不改口令，故编辑时预填原值不动。
    password: record.password || '',
    type: record.type || 'php',
    // 旧 GET 连接打开编辑即映射为 POST，避免密码进 URL（后端拒绝 GET+密码）
    method: 'post',
    cmd_param: record.cmdParam || record.cmd_param || '',
    encoding: record.encoding || 'auto',
    os: record.os || 'auto',
    remark: record.remark || '',
    project_id: record.project_id || ''
  };
}

export default function WebshellPage() {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const canWrite = hasPermission('webshell:write');
  const canDelete = hasPermission('webshell:delete');
  const [query, patchQuery] = useQuery();
  const selectedId = query.id || '';
  const activeTab = TABS.some(t => t.key === query.tab) ? query.tab : 'terminal';

  const [connections, setConnections] = useState([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState(null);
  const [keyword, setKeyword] = useState('');
  const [projects, setProjects] = useState([]);
  const [probeState, setProbeState] = useState({});
  const [probingAll, setProbingAll] = useState(false);
  const [form, setForm] = useState(null);
  const [formError, setFormError] = useState('');
  const [saving, setSaving] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(null);
  const [deleting, setDeleting] = useState(false);
  const [formTouched, setFormTouched] = useState(false);

  const [memo, setMemo] = useState('');
  const [history, setHistory] = useState([]);
  const rawStateRef = useRef({});
  const persistTimerRef = useRef(null);
  const selectedIdRef = useRef(selectedId);
  selectedIdRef.current = selectedId;
  useEffect(() => () => { if (persistTimerRef.current) clearTimeout(persistTimerRef.current); }, []);
  const [queuedRun, setQueuedRun] = useState(null);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const list = await listConnections();
      setConnections(list);
      setError(null);
    } catch (err) {
      setError(err);
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => { load(); }, [load]);
  useEffect(() => { listProjects().then(setProjects); }, []);

  const selected = useMemo(
    () => connections.find(item => String(item.id) === String(selectedId)) || null,
    [connections, selectedId]
  );

  const filtered = useMemo(() => {
    const kw = keyword.trim().toLowerCase();
    if (!kw) return connections;
    return connections.filter(item =>
      [item.url, item.remark, item.type, item.id]
        .some(v => String(v || '').toLowerCase().includes(kw)));
  }, [connections, keyword]);

  const select = id => patchQuery({ id: id || null }, { replace: true });
  const setTab = tab => patchQuery({ tab }, { replace: true });

  /* connection state 持久化：rawStateRef 保存全量不透明对象，写回只覆盖 memo/commands */
  const persist = useCallback((nextMemo, nextHistory) => {
    if (!canWrite || !selectedId) return;
    if (persistTimerRef.current) clearTimeout(persistTimerRef.current);
    // BUG-08: 快照绑定发起时的连接与 rawState，切连接后不写错连接。
    const targetId = selectedId;
    const baseState = rawStateRef.current;
    persistTimerRef.current = setTimeout(() => {
      const state = { ...baseState, memo: nextMemo, commands: nextHistory };
      if (String(selectedIdRef.current) === String(targetId)) rawStateRef.current = state;
      saveConnectionState(targetId, state).catch(err => {
        toast.error(errorMessage(err, '备忘/历史保存失败，刷新后可能丢失'));
      });
    }, 700);
  }, [canWrite, selectedId, toast]);

  useEffect(() => {
    let cancelled = false;
    setMemo('');
    setHistory([]);
    rawStateRef.current = {};
    if (!selectedId) return () => { cancelled = true; };
    getConnectionState(selectedId)
      .then(payload => {
        if (cancelled) return;
        const state = payload?.state && typeof payload.state === 'object' ? payload.state : {};
        rawStateRef.current = state;
        setMemo(typeof state.memo === 'string' ? state.memo : '');
        setHistory(Array.isArray(state.commands) ? state.commands : []);
      })
      .catch(() => { /* 状态读取失败不影响终端/文件主流程 */ });
    return () => { cancelled = true; };
  }, [selectedId]);

  const recordCommand = useCallback(command => {
    setHistory(prev => {
      const next = [...prev, { command, at: new Date().toISOString() }].slice(-200);
      persist(memo, next);
      return next;
    });
  }, [memo, persist]);

  /* 探活 */
  const probe = useCallback(async connection => {
    setProbeState(prev => ({ ...prev, [connection.id]: 'probing' }));
    try {
      const result = await probeConnection(connection);
      setProbeState(prev => ({ ...prev, [connection.id]: result.ok ? 'ok' : 'fail' }));
      return result;
    } catch (err) {
      setProbeState(prev => ({ ...prev, [connection.id]: 'fail' }));
      return { ok: false, error: errorMessage(err) };
    }
  }, []);

  const probeOne = async connection => {
    const result = await probe(connection);
    if (result.ok) toast.success('连接可用（探活回显正常）');
    else toast.error(`连接不可用${result.error ? `：${result.error}` : '（未收到探活回显）'}`);
  };

  const probeAll = async () => {
    setProbingAll(true);
    let okCount = 0;
    for (const connection of connections) {
      const result = await probe(connection);
      if (result.ok) okCount += 1;
    }
    setProbingAll(false);
    toast.info(`探活完成：${okCount}/${connections.length} 个连接可用`);
  };

  /* 连接表单 */
  const openForm = record => {
    setFormError('');
    setFormTouched(false);
    setForm({ record: record || null, values: formFromRecord(record) });
  };

  const urlError = (() => {
    const url = String(form?.values.url || '').trim();
    if (!url) return 'Shell 地址为必填项。';
    try {
      const parsed = new URL(url);
      if (!['http:', 'https:'].includes(parsed.protocol)) {
        return 'Shell 地址须以 http:// 或 https:// 开头。';
      }
    } catch { return 'Shell 地址格式不正确，示例：https://example.com/shell.php'; }
    return '';
  })();

  const submitForm = async () => {
    const values = form.values;
    const url = String(values.url || '').trim();
    setFormTouched(true);
    if (urlError) {
      setFormError(urlError);
      requestAnimationFrame(() =>
        document.querySelector('[aria-invalid="true"]')?.focus?.());
      return;
    }
    const body = {
      url,
      password: values.password || '',
      type: values.type || 'php',
      method: 'post',
      cmd_param: String(values.cmd_param || '').trim(),
      encoding: values.encoding || 'auto',
      os: values.os || 'auto',
      remark: String(values.remark || '').trim(),
      project_id: values.project_id || ''
    };
    setSaving(true);
    try {
      if (form.record) {
        await updateConnection(form.record.id, body);
        toast.success('连接已保存');
      } else {
        const created = await createConnection(body);
        toast.success('连接已添加');
        const newId = created?.id || created?.connection?.id;
        if (newId) select(newId);
      }
      setForm(null);
      load();
    } catch (err) {
      toast.error(errorMessage(err, '保存失败'));
    } finally {
      setSaving(false);
    }
  };

  const remove = async () => {
    setDeleting(true);
    try {
      await deleteConnection(confirmDelete.id);
      toast.success('连接已删除');
      if (String(confirmDelete.id) === String(selectedId)) select('');
      setConfirmDelete(null);
      load();
    } catch (err) {
      toast.error(errorMessage(err, '删除失败'));
    } finally { setDeleting(false); }
  };

  const projectOptions = [
    { value: '', label: '不绑定项目' },
    ...projects.map(p => ({ value: p.id, label: p.name || p.id }))
  ];

  const probeTag = id => {
    const state = probeState[id];
    if (state === 'probing') return <Tag tone="info" dot>探活中</Tag>;
    if (state === 'ok') return <Tag tone="success" dot>可用</Tag>;
    if (state === 'fail') return <Tag tone="danger" dot>不可用</Tag>;
    return <Tag>未测试</Tag>;
  };

  const setField = (name, value) =>
    setForm(f => ({ ...f, values: { ...f.values, [name]: value } }));

  return (
    <div className="pgb pgb-webshell">
      <style>{`
        .ws3-layout{display:grid;grid-template-columns:minmax(280px,360px) minmax(0,1fr);gap:0;align-items:stretch}
        .ws3-conn-item{display:block;width:100%;text-align:left;border:0;border-bottom:1px solid var(--hairline-2);background:transparent;padding:12px 10px;border-radius:var(--radius-sm);color:var(--text);font:inherit;cursor:pointer}
        .ws3-conn-item:hover{background:var(--surface-2)}
        .ws3-conn-item.active{background:var(--surface-hover)}
        @media (max-width:900px){.ws3-layout{grid-template-columns:minmax(0,1fr)}}
      `}</style>
      <PageHeader title="WebShell 管理"
        description="统一管理 WebShell 连接，代理执行命令并浏览目标文件"
        actions={(
          <>
            <Button icon="refresh" loading={loading} onClick={load}>刷新</Button>
            {canWrite ? (
              <Button variant="primary" icon="plus" onClick={() => openForm(null)}>添加连接</Button>
            ) : null}
          </>
        )} />

      {!canWrite ? (
        <Alert tone="warning">当前账号没有 webshell:write 权限：可查看连接与文件列表，执行命令与写操作已禁用。</Alert>
      ) : null}

      <div className="ws3-layout">
        <Card title={`连接列表（${connections.length}）`} extra={(
          <Button size="sm" loading={probingAll} disabled={!connections.length}
            onClick={probeAll}>全部测试</Button>
        )} style={{ display: 'flex', flexDirection: 'column', minHeight: 520 }}>
          <div className="pgb-filters">
            <SearchInput value={keyword} placeholder="搜索地址 / 备注 / 类型…"
              ariaLabel="搜索连接" onChange={setKeyword} />
          </div>
          <div style={{ flex: 1, overflowY: 'auto', marginTop: 10 }}>
            {error ? <ErrorState error={error} onRetry={load} />
              : loading && !connections.length ? <SkeletonRows rows={6} />
                : filtered.length === 0 ? (
                  <Empty title={connections.length ? '暂无匹配连接' : '暂无连接'}
                    description={connections.length ? '换个关键词试试。' : '点击右上角「添加连接」新建第一个连接。'} />
                ) : filtered.map(connection => (
                  <button key={connection.id} type="button"
                    aria-current={String(connection.id) === String(selectedId) ? 'true' : undefined}
                    className={`ws3-conn-item${String(connection.id) === String(selectedId) ? ' active' : ''}`}
                    onClick={() => select(connection.id)}>
                    <span style={{ display: 'flex', gap: 8, alignItems: 'center' }}>
                      <strong className="ellipsis" style={{ flex: 1, minWidth: 0 }}
                        title={connection.remark || connection.url || connection.id}>
                        {connection.remark || connection.url || connection.id}
                      </strong>
                      {probeTag(connection.id)}
                    </span>
                    <span className="mono muted ellipsis" title={connection.url || undefined}
                      style={{ display: 'block', marginTop: 3 }}>
                      {connection.url || '—'}
                    </span>
                    <span style={{ display: 'flex', gap: 6, marginTop: 6 }}>
                      <Tag tone="brand">{typeLabel(connection.type)}</Tag>
                      <Tag>{String(connection.method || 'post').toUpperCase()}</Tag>
                      {connection.os && connection.os !== 'auto' ? <Tag>{connection.os}</Tag> : null}
                    </span>
                  </button>
                ))}
          </div>
        </Card>

        <Card style={{ display: 'flex', flexDirection: 'column', minHeight: 520, minWidth: 0 }}>
          {!selected ? (
            <Empty title="选择连接"
              description="在左侧列表中点击一个连接，使用终端、文件管理、命令历史与 AI 会话。"
              action={canWrite ? (
                <Button variant="primary" icon="plus" onClick={() => openForm(null)}>添加连接</Button>
              ) : null} />
          ) : (
            <div style={{ display: 'flex', flexDirection: 'column', flex: 1, minHeight: 0, paddingTop: 2 }}>
              <Toolbar>
                <strong className="ellipsis" style={{ maxWidth: 420 }}>
                  {selected.remark || selected.url}
                </strong>
                <Tag tone="brand">{typeLabel(selected.type)}</Tag>
                {probeTag(selected.id)}
                <Toolbar.Spacer />
                <Button size="sm" icon="bolt"
                  loading={probeState[selected.id] === 'probing'}
                  onClick={() => probeOne(selected)}>测试连接</Button>
                <Button size="sm" icon="edit" disabled={!canWrite}
                  onClick={() => openForm(selected)}>编辑</Button>
                <Button size="sm" icon="trash" className="danger" disabled={!canDelete}
                  onClick={() => setConfirmDelete(selected)}>删除</Button>
              </Toolbar>
              <p className="mono muted small ellipsis" title={selected.url} style={{ marginBottom: 8 }}>
                {selected.url}
              </p>
              <Tabs tabs={TABS} value={activeTab} onChange={setTab} />

              {activeTab === 'terminal' ? (
                <Terminal key={selected.id}
                  connectionState={probeState[selected.id] === 'ok' ? 'online'
                    : probeState[selected.id] === 'fail' ? 'offline'
                      : probeState[selected.id] === 'probing' ? 'probing' : 'unknown'}
                  onReconnect={() => probeOne(selected)}
                  prompt={`${typeLabel(selected.type).toLowerCase()}>`}
                  disabled={!canWrite}
                  history={history.map(h => h.command)}
                  onCommand={recordCommand}
                  queuedCommand={queuedRun}
                  welcome={`已连接 ${selected.url}（逐条执行，无交互式会话）`}
                  onExecute={command => execCommand(selected, command)} />
              ) : null}

              {activeTab === 'files' ? (
                <FilesPanel key={selected.id} connection={selected} canWrite={canWrite} />
              ) : null}

              {activeTab === 'history' ? (
                <HistoryPanel history={history} canWrite={canWrite}
                  onRun={command => {
                    setTab('terminal');
                    setQueuedRun({ command, nonce: Date.now() });
                  }}
                  onRemove={index => {
                    const next = history.filter((_, i) => i !== index);
                    setHistory(next);
                    persist(memo, next);
                  }}
                  onClear={() => { setHistory([]); persist(memo, []); }} />
              ) : null}

              {activeTab === 'ai' ? <AiPanel key={selected.id} connection={selected} /> : null}

              {activeTab === 'memo' ? (
                <div>
                  <Textarea rows={14} value={memo} disabled={!canWrite}
                    placeholder="记录该连接的备忘（随连接状态持久化到服务端）…"
                    onChange={e => { setMemo(e.target.value); persist(e.target.value, history); }} />
                  <p className="muted small" style={{ marginTop: 8 }}>
                    输入后自动保存；与命令历史一同存放在连接 state 中。
                  </p>
                </div>
              ) : null}
            </div>
          )}
        </Card>
      </div>

      <Drawer open={Boolean(form)}
        title={form?.record ? '编辑连接' : '添加连接'}
        onClose={() => setForm(null)}
        footer={(
          <>
            <Button onClick={() => setForm(null)} disabled={saving}>取消</Button>
            <Button variant="primary" loading={saving} onClick={submitForm}>保存</Button>
          </>
        )}>
        {form ? (
          <div>
            {formError ? <Alert tone="error">{formError}</Alert> : null}
            <Field label="Shell 地址" required
              error={formTouched ? urlError || undefined : undefined}>
              <Input value={form.values.url} placeholder="https://example.com/shell.php"
                invalid={Boolean(formTouched && urlError)}
                onBlur={() => setFormTouched(true)}
                onChange={e => setField('url', e.target.value)} />
            </Field>
            <Field label="连接密码/密钥"
              hint={form.record ? '不修改则保持原值（后端掩码原样回写表示不改口令）' : '如冰蝎/蚁剑的连接密码'}>
              <Input type="password" autoComplete="new-password" value={form.values.password}
                onChange={e => setField('password', e.target.value)} />
            </Field>
            <div className="form-grid">
              <Field label="Shell 类型">
                <Select options={TYPE_OPTIONS} value={form.values.type}
                  onChange={e => setField('type', e.target.value)} />
              </Field>
              <Field label="请求方法" hint="密码走 POST 请求体，不进 URL/日志">
                <Select options={METHOD_OPTIONS} value={form.values.method}
                  onChange={e => setField('method', e.target.value)} />
              </Field>
              <Field label="命令参数名">
                <Input value={form.values.cmd_param} placeholder="cmd"
                  onChange={e => setField('cmd_param', e.target.value)} />
              </Field>
              <Field label="编码">
                <Select options={ENCODING_OPTIONS} value={form.values.encoding}
                  onChange={e => setField('encoding', e.target.value)} />
              </Field>
              <Field label="目标系统">
                <Select options={OS_OPTIONS} value={form.values.os}
                  onChange={e => setField('os', e.target.value)} />
              </Field>
              <Field label="所属项目">
                <Select options={projectOptions} value={form.values.project_id}
                  onChange={e => setField('project_id', e.target.value)} />
              </Field>
            </div>
            <Field label="备注">
              <Input value={form.values.remark} placeholder="可选的备注说明"
                onChange={e => setField('remark', e.target.value)} />
            </Field>
          </div>
        ) : null}
      </Drawer>

      <Confirm open={Boolean(confirmDelete)} title="删除连接" danger confirmLabel="删除"
        loading={deleting}
        message={`确定删除连接 ${confirmDelete?.remark || confirmDelete?.url || ''} 吗？此操作不可恢复。`}
        onConfirm={remove} onCancel={() => setConfirmDelete(null)} />
    </div>
  );
}

function HistoryPanel({ history, canWrite, onRun, onRemove, onClear }) {
  const [confirmClear, setConfirmClear] = useState(false);
  const rows = history.map((item, index) => ({ ...item, index })).reverse();
  return (
    <div>
      <Toolbar>
        <span className="muted small">本连接的命令历史（随连接状态持久化，最多 200 条）</span>
        <Toolbar.Spacer />
        <Button size="sm" icon="trash" className="danger"
          disabled={!canWrite || !history.length}
          onClick={() => setConfirmClear(true)}>清空历史</Button>
      </Toolbar>
      <Table
        columns={[
          {
            key: 'command', label: '命令', ellipsis: true, title: row => row.command,
            render: row => <span className="mono">{row.command}</span>
          },
          { key: 'at', label: '执行时间', width: 170, render: row => formatTime(row.at, { seconds: true }) }
        ]}
        rows={rows} rowKey={row => `${row.index}-${row.at}`} actionsWidth={150}
        emptyTitle="暂无命令历史" emptyDescription="在终端执行命令后会记录到这里。"
        actions={row => (
          <>
            <Button variant="text" size="sm" icon="play" disabled={!canWrite}
              onClick={() => onRun(row.command)}>重跑</Button>
            <Button variant="text" size="sm" className="danger" disabled={!canWrite}
              onClick={() => onRemove(row.index)}>删除</Button>
          </>
        )} />
      <Confirm open={confirmClear} title="清空历史" danger confirmLabel="清空"
        message="确定清空该连接的全部命令历史吗？"
        onConfirm={() => { onClear(); setConfirmClear(false); }}
        onCancel={() => setConfirmClear(false)} />
    </div>
  );
}

function AiPanel({ connection }) {
  const [items, setItems] = useState([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState(null);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const payload = await listAiConversations(connection.id);
      const list = Array.isArray(payload) ? payload
        : payload?.conversations || payload?.items || [];
      setItems(Array.isArray(list) ? list : []);
      setError(null);
    } catch (err) {
      setError(err);
    } finally {
      setLoading(false);
    }
  }, [connection.id]);

  useEffect(() => { load(); }, [load]);

  if (error) return <ErrorState error={error} onRetry={load} />;
  if (loading) return <SkeletonRows rows={5} />;
  if (!items.length) {
    return <Empty title="暂无 AI 会话"
      description="该连接尚未关联 AI 对话；在对话页提及该连接后，关联会话会出现在这里。" />;
  }
  return (
    <Table actionsWidth={120}
      columns={[
        { key: 'title', label: '会话', ellipsis: true, title: row => row.title || row.id,
          render: row => row.title || row.id },
        {
          key: 'updatedAt', label: '更新时间', width: 170,
          render: row => formatTime(row.updatedAt || row.updated_at || row.createdAt || row.created_at)
        },
        {
          key: 'status', label: '状态', width: 110,
          render: row => (row.status ? <StatusTag status={row.status} /> : '—')
        }
      ]}
      rows={items} rowKey={row => row.id}
      emptyTitle="暂无 AI 会话"
      actions={row => (
        <Button variant="text" size="sm" icon="external"
          onClick={() => navigate('chat', { conversation: row.id })}>打开对话</Button>
      )} />
  );
}
