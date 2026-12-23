import { useEffect, useRef, useState } from 'react';
import { api, errorMessage } from '../../lib/http.js';
import { navigate } from '../../lib/router.js';
import { formatTime } from '../../lib/format.js';
import {
  Alert, Button, Card, Checkbox, Confirm, Drawer, Empty, ErrorState, Field, Input,
  JsonView, MarkdownView, SearchInput, Select, SkeletonRows, Switch, Table, Tag,
  Textarea, Toolbar, useToast
} from '../../components/ui.jsx';
import { formatNumber } from '../../lib/format.js';
import {
  CONFIDENCE_OPTIONS, ConfidenceTag, EDGE_TYPE_HINTS, FACT_CATEGORIES,
  categoryLabel, listOf, useResource
} from './shared.jsx';

const enc = encodeURIComponent;

/* ================= 事实黑板 ================= */

const EMPTY_FACT = {
  fact_key: '', category: 'note', summary: '', body: '', confidence: 'tentative',
  pinned: false, related_vulnerability_id: '', confirmation_note: '', links_text: ''
};

function FactForm({ projectId, factKey, onClose, onSaved }) {
  const toast = useToast();
  const editing = Boolean(factKey);
  const [form, setForm] = useState(EMPTY_FACT);
  const [factId, setFactId] = useState('');
  const [loading, setLoading] = useState(editing);
  const [loadError, setLoadError] = useState(null);
  const [saving, setSaving] = useState(false);
  const update = patch => setForm(prev => ({ ...prev, ...patch })); // R4: 不得引用未定义 formDirtyRef（曾致输入抛错不落字段）

  useEffect(() => {
    if (!editing) return undefined;
    let cancelled = false;
    api.get(`/projects/${enc(projectId)}/facts`, { fact_key: factKey, include_links: 'true' })
      .then(payload => {
        if (cancelled) return;
        const fact = listOf(payload, 'facts')[0] || payload?.fact || payload || {};
        setFactId(fact.id || '');
        setForm({
          fact_key: fact.fact_key || factKey,
          category: fact.category || 'note',
          summary: fact.summary || '',
          body: fact.body || '',
          confidence: String(fact.confidence || 'tentative').toLowerCase(),
          pinned: Boolean(fact.pinned),
          related_vulnerability_id: fact.related_vulnerability_id || '',
          confirmation_note: '',
          links_text: (fact.incoming_links || [])
            .map(e => `${e.edge_type || e.type || ''}: ${e.source_fact_key || e.from || ''}`.trim())
            .join('\n')
        });
      })
      .catch(err => { if (!cancelled) setLoadError(err); })
      .finally(() => { if (!cancelled) setLoading(false); });
    return () => { cancelled = true; };
  }, [editing, factKey, projectId]);

  const [errors, setErrors] = useState({});
  const submit = async () => {
    const key = form.fact_key.trim();
    const summary = form.summary.trim();
    const nextErrors = {};
    if (!key) nextErrors.fact_key = '请填写 fact_key';
    else if (key.length > 128 || !/^[A-Za-z0-9][A-Za-z0-9._/:-]*$/.test(key)) {
      // BUG-R4: 保存前校验并标红，不再静默失败。
      nextErrors.fact_key = 'fact_key 须以字母/数字开头，仅含字母、数字及 . _ / : -，最长 128 字符';
    }
    if (!summary) nextErrors.summary = '请填写摘要';
    if (form.confidence === 'confirmed' && !form.confirmation_note.trim()) {
      nextErrors.confirmation_note = '升级为已确认需要填写审核说明';
    }
    setErrors(nextErrors);
    const firstKey = ['fact_key', 'summary', 'confirmation_note'].find(k => nextErrors[k]);
    if (firstKey) {
      toast.error('请修正标红的字段后再保存');
      document.getElementById(`fact-${firstKey}`)?.focus();
      return;
    }
    if (editing && !factId) { toast.error('事实尚未加载完成，无法保存'); return; }
    setSaving(true);
    try {
      const payload = {
        fact_key: key,
        category: form.category || 'note',
        summary,
        body: form.body,
        confidence: form.confidence || 'tentative',
        pinned: Boolean(form.pinned),
        related_vulnerability_id: form.related_vulnerability_id.trim(),
        confirmation_note: form.confirmation_note.trim(),
        links_text: form.links_text
      };
      if (editing) await api.put(`/projects/${enc(projectId)}/facts/${enc(factId)}`, payload);
      else await api.post(`/projects/${enc(projectId)}/facts`, payload);
      toast.success(editing ? '事实已保存' : '事实已添加');
      onSaved();
    } catch (err) {
      toast.error(errorMessage(err, '保存事实失败'));
    } finally {
      setSaving(false);
    }
  };

  const categoryOptions = FACT_CATEGORIES.some(([v]) => v === form.category)
    ? FACT_CATEGORIES.map(([value, label]) => ({ value, label: `${label}（${value}）` }))
    : [...FACT_CATEGORIES.map(([value, label]) => ({ value, label: `${label}（${value}）` })),
      { value: form.category, label: `${form.category}（自定义）` }];

  return (
    <Drawer open wide title={editing ? '编辑事实' : '新建事实'} onClose={onClose}
      footer={(
        <>
          <Button onClick={onClose} disabled={saving}>取消</Button>
          <Button variant="primary" loading={saving} disabled={loading} onClick={submit}>保存</Button>
        </>
      )}>
      {loadError ? <ErrorState error={loadError} onRetry={onClose} />
        : loading ? <SkeletonRows rows={5} /> : (
          <>
            <div className="form-grid">
              <Field label="fact_key" required hint="项目内唯一键，如 target:example.com"
                error={errors.fact_key} htmlFor="fact-fact_key">
                <Input id="fact-fact_key" value={form.fact_key}
                  invalid={Boolean(errors.fact_key)}
                  onChange={e => { update({ fact_key: e.target.value }); setErrors(prev => ({ ...prev, fact_key: undefined })); }} />
              </Field>
              <Field label="分类">
                <Select options={categoryOptions} value={form.category}
                  onChange={e => update({ category: e.target.value })} />
              </Field>
              <Field label="置信度">
                <Select options={CONFIDENCE_OPTIONS} value={form.confidence}
                  onChange={e => update({ confidence: e.target.value })} />
              </Field>
              <Field label="关联漏洞 ID" hint="可选">
                <Input value={form.related_vulnerability_id}
                  onChange={e => update({ related_vulnerability_id: e.target.value })} />
              </Field>
            </div>
            <Field label="摘要" required error={errors.summary} htmlFor="fact-summary">
              <Textarea id="fact-summary" rows={2} value={form.summary}
                invalid={Boolean(errors.summary)}
                onChange={e => { update({ summary: e.target.value }); setErrors(prev => ({ ...prev, summary: undefined })); }} />
            </Field>
            <Field label="审核说明" required={form.confidence === 'confirmed'}
              error={errors.confirmation_note} htmlFor="fact-confirmation_note"
              hint={form.confidence === 'confirmed' ? '说明为何把这条事实标为已确认' : '仅置信度为已确认时需要'}>
              <Textarea id="fact-confirmation_note" rows={2} value={form.confirmation_note}
                invalid={Boolean(errors.confirmation_note)}
                disabled={form.confidence !== 'confirmed'}
                onChange={e => update({ confirmation_note: e.target.value })} />
            </Field>
            <Field label="正文（body，Markdown）" hint="验证步骤、POC、请求/响应等">
              <Textarea code rows={9} value={form.body}
                placeholder={'## 验证步骤\n1. …'}
                onChange={e => update({ body: e.target.value })} />
            </Field>
            <Field label="关系边（来源 → 本事实）"
              hint={`每行一条：type: source_fact_key。常用类型：${EDGE_TYPE_HINTS.join('、')}`}>
              <Textarea code rows={4} value={form.links_text}
                placeholder={'discovered_on: target:example.com'}
                onChange={e => update({ links_text: e.target.value })} />
            </Field>
            <Switch checked={form.pinned} onChange={v => update({ pinned: v })}
              ariaLabel="置顶该事实" label="置顶该事实" />
          </>
        )}
    </Drawer>
  );
}

export function FactsPanel({ projectId, canWrite, canDelete, onChanged }) {
  const toast = useToast();
  const [search, setSearch] = useState('');
  const [applied, setApplied] = useState('');
  const [category, setCategory] = useState('');
  const [confidence, setConfidence] = useState('');
  const [sparseOnly, setSparseOnly] = useState(false);
  const [hideDeprecated, setHideDeprecated] = useState(true);
  const [formKey, setFormKey] = useState(undefined); // undefined 关闭，'' 新建，fact_key 编辑
  const [detail, setDetail] = useState(null);
  const [confirm, setConfirm] = useState(null);
  const [confirmLoading, setConfirmLoading] = useState(false);

  const facts = useResource(
    () => api.get(`/projects/${enc(projectId)}/facts`, {
      limit: 200,
      include_link_counts: 'true',
      exclude_deprecated: hideDeprecated ? 'true' : undefined,
      search: applied || undefined,
      category: category || undefined,
      confidence: confidence || undefined,
      sparse_only: sparseOnly ? 'true' : undefined
    }),
    [projectId, applied, category, confidence, sparseOnly, hideDeprecated]
  );
  const rows = listOf(facts.data, 'facts');

  const runConfirm = async () => {
    if (!confirm) return;
    setConfirmLoading(true);
    try {
      await confirm.run();
      setConfirm(null);
      facts.reload(true);
      onChanged?.();
    } catch (err) {
      toast.error(errorMessage(err));
    } finally {
      setConfirmLoading(false);
    }
  };

  const openDetail = async row => {
    setDetail({ row, loading: true, data: null, error: null });
    try {
      const payload = await api.get(`/projects/${enc(projectId)}/facts`, {
        fact_key: row.fact_key, include_links: 'true'
      });
      const fact = listOf(payload, 'facts')[0] || payload?.fact || row;
      setDetail({ row, loading: false, data: fact, error: null });
    } catch (err) {
      setDetail({ row, loading: false, data: null, error: err });
    }
  };

  return (
    <Card title="事实黑板" extra={canWrite ? (
      <Button variant="primary" size="sm" icon="plus" onClick={() => setFormKey('')}>新建事实</Button>
    ) : null}>
      <div>
        <Toolbar>
          <SearchInput value={search} placeholder="搜索 key、摘要、body…"
            onChange={setSearch} onSubmit={v => setApplied(v.trim())} />
          <Button icon="search" onClick={() => setApplied(search.trim())}>搜索</Button>
          <Select value={category} placeholder="全部分类" aria-label="分类"
            options={FACT_CATEGORIES.map(([value, label]) => ({ value, label }))}
            onChange={e => setCategory(e.target.value)} />
          <Select value={confidence} placeholder="全部置信度" aria-label="置信度"
            options={CONFIDENCE_OPTIONS} onChange={e => setConfidence(e.target.value)} />
          <Checkbox checked={sparseOnly} onChange={setSparseOnly} label="仅待补全" />
          <Checkbox checked={hideDeprecated} onChange={setHideDeprecated} label="隐藏已废弃" />
          {(applied || category || confidence || sparseOnly) ? (
            <Button size="sm" variant="text" onClick={() => {
              setSearch(''); setApplied(''); setCategory('');
              setConfidence(''); setSparseOnly(false);
            }}>清除筛选</Button>
          ) : null}
          <Toolbar.Spacer />
          <Button icon="refresh" loading={facts.loading} onClick={() => facts.reload()}>刷新</Button>
        </Toolbar>
      </div>
      {facts.error && !facts.loading ? (
        <ErrorState error={facts.error} onRetry={() => facts.reload()} />
      ) : (
        <Table
          columns={[
            {
              key: 'fact_key', label: 'fact_key', ellipsis: true, title: r => r.fact_key || '',
              render: r => (
                <span>
                  <span className="mono">{r.fact_key || '—'}</span>
                  {r.pinned ? <> <Tag tone="info">置顶</Tag></> : null}
                </span>
              )
            },
            { key: 'category', label: '分类', width: 110, render: r => <Tag>{categoryLabel(r.category)}</Tag> },
            {
              key: 'summary', label: '摘要', ellipsis: true, title: r => r.summary || '',
              render: r => r.summary || '—'
            },
            {
              key: 'link_counts', label: '关系', width: 90,
              render: r => {
                const c = r.link_counts;
                if (c && typeof c === 'object') {
                  return `入 ${formatNumber(c.incoming ?? c.in ?? 0)} · 出 ${formatNumber(c.outgoing ?? c.out ?? 0)}`;
                }
                return c ?? '—';
              }
            },
            { key: 'confidence', label: '置信度', width: 110, render: r => <ConfidenceTag value={r.confidence} /> },
            { key: 'updated_at', label: '更新时间', width: 150, render: r => formatTime(r.updated_at) }
          ]}
          rows={rows} rowKey={r => r.id || r.fact_key} loading={facts.loading}
          emptyTitle={(applied || category || confidence || sparseOnly)
            ? '没有符合条件的结果' : '暂无事实'}
          emptyDescription={(applied || category || confidence || sparseOnly)
            ? '当前筛选下没有事实，试试放宽条件。'
            : '跨会话共享的项目事实会沉淀在这里。'}
          emptyAction={(applied || category || confidence || sparseOnly) ? (
            <Button size="sm" onClick={() => {
              setSearch(''); setApplied(''); setCategory('');
              setConfidence(''); setSparseOnly(false);
            }}>清除筛选</Button>
          ) : canWrite ? (
            <Button size="sm" variant="primary" icon="plus"
              onClick={() => setFormKey('')}>新建事实</Button>
          ) : null}
          onRowClick={openDetail}
          actions={r => {
            const deprecated = String(r.confidence || '').toLowerCase() === 'deprecated';
            return (
              <>
                <Button variant="text" size="sm" onClick={() => openDetail(r)}>详情</Button>
                {canWrite ? <Button variant="text" size="sm" onClick={() => setFormKey(r.fact_key)}>编辑</Button> : null}
                {canWrite && !deprecated ? (
                  <Button variant="text" size="sm" onClick={() => setConfirm({
                    title: '废弃事实', confirmLabel: '废弃',
                    message: `确定废弃事实「${r.fact_key}」吗？废弃后默认不在黑板与图谱中展示，可恢复。`,
                    run: async () => {
                      await api.post(`/projects/${enc(projectId)}/facts/deprecate`, { fact_key: r.fact_key });
                      toast.success('事实已废弃');
                    }
                  })}>废弃</Button>
                ) : null}
                {canWrite && deprecated ? (
                  <Button variant="text" size="sm" onClick={() => setConfirm({
                    title: '恢复事实', confirmLabel: '恢复',
                    message: `确定恢复事实「${r.fact_key}」为待确认状态吗？`,
                    run: async () => {
                      await api.post(`/projects/${enc(projectId)}/facts/restore`,
                        { fact_key: r.fact_key, confidence: 'tentative' });
                      toast.success('事实已恢复');
                    }
                  })}>恢复</Button>
                ) : null}
                {canDelete ? (
                  <Button variant="text" size="sm" className="danger" onClick={() => setConfirm({
                    title: '删除事实', confirmLabel: '删除', danger: true,
                    message: `确定永久删除事实「${r.fact_key}」吗？此操作不可恢复。`,
                    run: async () => {
                      await api.del(`/projects/${enc(projectId)}/facts/${enc(r.id)}`);
                      toast.success('事实已删除');
                    }
                  })}>删除</Button>
                ) : null}
              </>
            );
          }}
        />
      )}

      {formKey !== undefined ? (
        <FactForm projectId={projectId} factKey={formKey || null}
          onClose={() => setFormKey(undefined)}
          onSaved={() => { setFormKey(undefined); facts.reload(true); onChanged?.(); }} />
      ) : null}

      <Drawer open={Boolean(detail)} wide title={detail?.row?.fact_key || '事实详情'}
        onClose={() => setDetail(null)}>
        {detail?.loading ? <SkeletonRows rows={5} />
          : detail?.error ? <ErrorState error={detail.error} onRetry={() => openDetail(detail.row)} />
            : detail?.data ? (
              <>
                <dl className="kv">
                  <dt>分类</dt><dd><Tag>{categoryLabel(detail.data.category)}</Tag></dd>
                  <dt>置信度</dt><dd><ConfidenceTag value={detail.data.confidence} /></dd>
                  <dt>摘要</dt><dd>{detail.data.summary || '—'}</dd>
                  <dt>更新时间</dt><dd>{formatTime(detail.data.updated_at)}</dd>
                  {detail.data.related_vulnerability_id ? (
                    <><dt>关联漏洞</dt><dd className="mono">{detail.data.related_vulnerability_id}</dd></>
                  ) : null}
                </dl>
                {detail.data.body ? (
                  <div style={{ marginTop: 18 }}>
                    <h4 style={{ marginBottom: 8 }}>正文</h4>
                    <MarkdownView source={detail.data.body} />
                  </div>
                ) : null}
                {(detail.data.incoming_links || []).length ? (
                  <div style={{ marginTop: 18 }}>
                    <h4 style={{ marginBottom: 8 }}>入边关系</h4>
                    {detail.data.incoming_links.map((e, i) => (
                      <div key={e.id || i} className="small" style={{ marginBottom: 6 }}>
                        <span className="mono">{e.source_fact_key || e.from}</span>{' '}
                        <Tag>{e.edge_type || e.type || '关联'}</Tag> → 本事实
                      </div>
                    ))}
                  </div>
                ) : null}
                <div style={{ marginTop: 18 }}>
                  <h4 style={{ marginBottom: 8 }}>原始数据</h4>
                  <JsonView value={detail.data} />
                </div>
              </>
            ) : null}
      </Drawer>

      <Confirm open={Boolean(confirm)} title={confirm?.title} message={confirm?.message}
        danger={confirm?.danger} confirmLabel={confirm?.confirmLabel}
        loading={confirmLoading} onConfirm={runConfirm} onCancel={() => setConfirm(null)} />
    </Card>
  );
}

/* ================= 关联对话 ================= */

export function ConversationsPanel({ projectId, canWrite, onChanged }) {
  const toast = useToast();
  const [confirm, setConfirm] = useState(null);
  const [confirmLoading, setConfirmLoading] = useState(false);
  const convs = useResource(
    () => api.get(`/projects/${enc(projectId)}/conversations`, { limit: 100 }),
    [projectId]
  );
  const rows = listOf(convs.data, 'conversations');

  const runConfirm = async () => {
    if (!confirm) return;
    setConfirmLoading(true);
    try {
      await confirm.run();
      setConfirm(null);
      convs.reload(true);
      onChanged?.();
    } catch (err) {
      toast.error(errorMessage(err));
    } finally {
      setConfirmLoading(false);
    }
  };

  return (
    <Card title="关联对话">
      {convs.error && !convs.loading ? (
        <ErrorState error={convs.error} onRetry={() => convs.reload()} />
      ) : (
        <Table
          columns={[
            {
              key: 'title', label: '对话标题', ellipsis: true, title: r => r.title || r.id,
              render: r => (
                <button type="button" className="btn btn-text btn-sm" title={r.title || r.id}
                  onClick={() => navigate('chat', { conversation: r.id })}>
                  {r.title || '未命名对话'}
                </button>
              )
            },
            {
              key: 'id', label: '对话 ID', width: 220, ellipsis: true, title: r => r.id,
              render: r => <span className="mono">{r.id}</span>
            },
            {
              key: 'updated_at', label: '更新时间', width: 160,
              render: r => formatTime(r.updated_at || r.updatedAt || r.created_at || r.createdAt)
            }
          ]}
          rows={rows} rowKey={r => r.id} loading={convs.loading}
          emptyTitle="暂无关联对话" emptyDescription="在对话页把会话绑定到本项目后，会出现在这里。"
          actions={r => (
            <>
              <Button variant="text" size="sm"
                onClick={() => navigate('chat', { conversation: r.id })}>打开对话</Button>
              {canWrite ? (
                <Button variant="text" size="sm" title="将对话攻击链沉淀为项目事实与边"
                  onClick={() => setConfirm({
                    title: '沉淀攻击链', confirmLabel: '沉淀攻击链',
                    message: `将对话「${r.title || r.id}」的攻击链沉淀为项目事实与关系边吗？`,
                    run: async () => {
                      const result = await api.post(
                        `/projects/${enc(projectId)}/promote-attack-chain/${enc(r.id)}`);
                      toast.success(`沉淀完成：新建事实 ${result?.facts_created ?? 0}、更新 ${result?.facts_updated ?? 0}、关系边 ${result?.edges_created ?? 0}`);
                    }
                  })}>沉淀攻击链</Button>
              ) : null}
              {canWrite ? (
                <Button variant="text" size="sm" className="danger"
                  onClick={() => setConfirm({
                    title: '解除关联', confirmLabel: '解除关联', danger: true,
                    message: `确定把对话「${r.title || r.id}」从本项目解除关联吗？对话本身不会被删除。`,
                    run: async () => {
                      await api.put(`/conversations/${enc(r.id)}/project`, { projectId: '' });
                      toast.success('已解除关联');
                    }
                  })}>解除关联</Button>
              ) : null}
            </>
          )}
        />
      )}
      <Confirm open={Boolean(confirm)} title={confirm?.title} message={confirm?.message}
        danger={confirm?.danger} confirmLabel={confirm?.confirmLabel}
        loading={confirmLoading} onConfirm={runConfirm} onCancel={() => setConfirm(null)} />
    </Card>
  );
}

/* ================= 项目凭据 ================= */

const AUTH_KINDS = [
  { value: 'bearer', label: 'Bearer Token' },
  { value: 'cookie', label: 'Cookie' },
  { value: 'password', label: '账号密码' },
  { value: 'header', label: '自定义 Header' },
  { value: 'api_key', label: 'API Key' },
  { value: 'other', label: '其他' }
];
const CRED_STATUS = {
  active: ['有效', 'success'], expired: ['已过期', 'warning'], revoked: ['已撤销', 'danger']
};

function CredentialsSection({ projectId, canWrite }) {
  const toast = useToast();
  const [formOpen, setFormOpen] = useState(false);
  const [saving, setSaving] = useState(false);
  const [confirm, setConfirm] = useState(null);
  const [confirmLoading, setConfirmLoading] = useState(false);
  const [draft, setDraft] = useState({
    label: '', auth_kind: 'bearer', role_tag: '', username: '', target_scope: '',
    allowed_purposes: '', expires_at: '', secret: '', notes: ''
  });
  const creds = useResource(
    () => api.get(`/projects/${enc(projectId)}/credentials`), [projectId]);
  const rows = listOf(creds.data, 'credentials');
  const update = patch => setDraft(prev => ({ ...prev, ...patch }));

  const [credErrors, setCredErrors] = useState({});
  const submit = async () => {
    const nextErrors = {};
    if (!draft.label.trim()) nextErrors.label = '请填写凭据名称';
    if (!draft.secret.trim()) nextErrors.secret = '请填写密钥 / Token / Cookie / 密码';
    setCredErrors(nextErrors);
    const firstKey = ['label', 'secret'].find(k => nextErrors[k]);
    if (firstKey) {
      toast.error('请修正标红的字段后再保存');
      document.getElementById(`cred-${firstKey}`)?.focus();
      return;
    }
    setSaving(true);
    try {
      await api.post(`/projects/${enc(projectId)}/credentials`, {
        label: draft.label.trim(),
        auth_kind: draft.auth_kind,
        role_tag: draft.role_tag.trim(),
        username: draft.username.trim(),
        target_scope: draft.target_scope.trim(),
        allowed_purposes: draft.allowed_purposes.split(',').map(s => s.trim()).filter(Boolean),
        expires_at: draft.expires_at.trim(),
        secret: draft.secret,
        notes: draft.notes.trim()
      });
      toast.success('凭据已保存（加密存储，不回显）');
      setDraft({
        label: '', auth_kind: 'bearer', role_tag: '', username: '', target_scope: '',
        allowed_purposes: '', expires_at: '', secret: '', notes: ''
      });
      setFormOpen(false);
      creds.reload(true);
    } catch (err) {
      toast.error(errorMessage(err, '保存凭据失败'));
    } finally {
      setSaving(false);
    }
  };

  const runConfirm = async () => {
    if (!confirm) return;
    setConfirmLoading(true);
    try {
      await confirm.run();
      setConfirm(null);
      creds.reload(true);
    } catch (err) {
      toast.error(errorMessage(err));
    } finally {
      setConfirmLoading(false);
    }
  };

  return (
    <div style={{ marginTop: 24 }}>
      <div style={{ display: 'flex', alignItems: 'center', gap: 12, marginBottom: 10 }}>
        <h4 style={{ flex: 1 }}>项目凭据</h4>
        {canWrite ? (
          <Button size="sm" icon="plus" onClick={() => setFormOpen(v => !v)}>
            {formOpen ? '收起' : '添加凭据'}
          </Button>
        ) : null}
      </div>
      <p className="muted small" style={{ marginTop: 0 }}>
        供 Agent 在授权范围内提取使用的测试凭据，加密保存且不回显明文。
      </p>
      {formOpen && canWrite ? (
        <div style={{
          background: 'var(--surface-2)', borderRadius: 'var(--radius-lg)',
          padding: '18px 20px 4px', marginBottom: 14
        }}>
          <div className="form-grid">
            <Field label="名称" required error={credErrors.label} htmlFor="cred-label">
              <Input id="cred-label" value={draft.label} placeholder="如：测试管理员 Token"
                invalid={Boolean(credErrors.label)}
                onChange={e => { update({ label: e.target.value }); setCredErrors(prev => ({ ...prev, label: undefined })); }} />
            </Field>
            <Field label="认证类型">
              <Select options={AUTH_KINDS} value={draft.auth_kind}
                onChange={e => update({ auth_kind: e.target.value })} />
            </Field>
            <Field label="角色标签">
              <Input value={draft.role_tag} placeholder="如 admin / user"
                onChange={e => update({ role_tag: e.target.value })} />
            </Field>
            <Field label="用户名">
              <Input value={draft.username} placeholder="可选"
                onChange={e => update({ username: e.target.value })} />
            </Field>
            <Field label="绑定目标范围">
              <Input value={draft.target_scope} placeholder="如 app.example.com, 10.0.0.0/24"
                onChange={e => update({ target_scope: e.target.value })} />
            </Field>
            <Field label="用途白名单" hint="逗号分隔，如 http_auth,idor_compare">
              <Input value={draft.allowed_purposes}
                onChange={e => update({ allowed_purposes: e.target.value })} />
            </Field>
            <Field label="过期日期" hint="YYYY-MM-DD 或 RFC3339，可选">
              <Input value={draft.expires_at}
                onChange={e => update({ expires_at: e.target.value })} />
            </Field>
            <Field label="备注">
              <Input value={draft.notes} onChange={e => update({ notes: e.target.value })} />
            </Field>
          </div>
          <Field label="密钥 / Token / Cookie / 密码" required hint="加密保存，不回显"
            error={credErrors.secret} htmlFor="cred-secret">
            <Input id="cred-secret" type="password" autoComplete="new-password"
              value={draft.secret} invalid={Boolean(credErrors.secret)}
              onChange={e => { update({ secret: e.target.value }); setCredErrors(prev => ({ ...prev, secret: undefined })); }} />
          </Field>
          <div style={{ display: 'flex', gap: 8, justifyContent: 'flex-end' }}>
            <Button onClick={() => setFormOpen(false)} disabled={saving}>取消</Button>
            <Button variant="primary" loading={saving} onClick={submit}>保存凭据</Button>
          </div>
        </div>
      ) : null}
      {creds.error && !creds.loading ? (
        <ErrorState error={creds.error} onRetry={() => creds.reload()} />
      ) : !creds.loading && !rows.length ? (
        <Empty icon="key" title="暂无项目凭据" description="添加后 Agent 可在授权范围内提取使用。" />
      ) : (
        <Table
          columns={[
            {
              key: 'label', label: '名称', ellipsis: true, title: r => r.label || '',
              render: r => r.label || '—'
            },
            {
              key: 'auth_kind', label: '类型', width: 130,
              render: r => AUTH_KINDS.find(k => k.value === r.auth_kind)?.label || (r.auth_kind ? '未知类型' : '—')
            },
            { key: 'role_tag', label: '角色', width: 100, render: r => r.role_tag || '—' },
            {
              key: 'target_scope', label: '目标范围', ellipsis: true,
              title: r => r.target_scope || '', render: r => r.target_scope || '—'
            },
            {
              key: 'status', label: '状态', width: 100,
              render: r => {
                const meta = CRED_STATUS[String(r.status || 'active').toLowerCase()]
                  || [r.status ? '未知状态' : '—', 'neutral'];
                return <Tag tone={meta[1]} dot>{meta[0]}</Tag>;
              }
            },
            { key: 'expires_at', label: '过期时间', width: 150, render: r => formatTime(r.expires_at) }
          ]}
          rows={rows} rowKey={r => r.id} loading={creds.loading}
          emptyTitle="暂无项目凭据"
          actions={canWrite ? r => (
            <>
              {String(r.status || 'active').toLowerCase() !== 'revoked' ? (
                <Button variant="text" size="sm" onClick={() => setConfirm({
                  title: '撤销凭据', confirmLabel: '立即撤销', danger: true,
                  message: `确认立即撤销「${r.label}」？撤销后所有入口的 Agent 将无法再提取该凭据。`,
                  run: async () => {
                    await api.post(`/projects/${enc(projectId)}/credentials/${enc(r.id)}/revoke`,
                      { reason: 'operator_revoked' });
                    toast.success('凭据已撤销');
                  }
                })}>撤销</Button>
              ) : null}
            </>
          ) : undefined}
        />
      )}
      <Confirm open={Boolean(confirm)} title={confirm?.title} message={confirm?.message}
        danger={confirm?.danger} confirmLabel={confirm?.confirmLabel}
        loading={confirmLoading} onConfirm={runConfirm} onCancel={() => setConfirm(null)} />
    </div>
  );
}

/* ================= 项目设置（含范围） ================= */

function readScope(raw) {
  try {
    const scope = String(raw || '').trim() ? JSON.parse(raw) : {};
    return scope && typeof scope === 'object' && !Array.isArray(scope) ? scope : null;
  } catch {
    return null;
  }
}

export function SettingsPanel({ project, canWrite, canDelete, onChanged, onDelete }) {
  const toast = useToast();
  const [form, setForm] = useState({
    name: '', description: '', scope_json: '', lessons_mode: 'off', status: 'active', pinned: false
  });
  const [saving, setSaving] = useState(false);
  const [confirm, setConfirm] = useState(null);
  const [confirmLoading, setConfirmLoading] = useState(false);

  const formProjectIdRef = useRef(null);
  const formDirtyRef = useRef(false);
  useEffect(() => {
    if (!project) return;
    const switching = formProjectIdRef.current !== String(project.id);
    // BUG-28 同项目刷新不覆盖脏修改；切换项目才全量同步
    if (!switching && formDirtyRef.current) return;
    formProjectIdRef.current = String(project.id);
    formDirtyRef.current = false;
    setForm({
      name: project.name || '',
      description: project.description || '',
      scope_json: project.scope_json || '',
      lessons_mode: project.lessons_mode || 'off',
      status: project.status || 'active',
      pinned: Boolean(project.pinned)
    });
  }, [project]);

  const update = patch => setForm(prev => ({ ...prev, ...patch }));
  const scope = readScope(form.scope_json);
  const constraints = Array.isArray(scope?.constraints) ? scope.constraints : [];
  const constraintsEditable = constraints.every(
    r => r && typeof r === 'object' && !Array.isArray(r));
  const updateScope = patch => { formDirtyRef.current = true; setForm(prev => {
    const current = readScope(prev.scope_json);
    return current ? { ...prev, scope_json: JSON.stringify({ ...current, ...patch }, null, 2) } : prev;
  }); };

  const [settingsErrors, setSettingsErrors] = useState({});
  const save = async () => {
    const scopeRaw = form.scope_json.trim();
    const nextErrors = {};
    if (!form.name.trim()) nextErrors.name = '请输入项目名称';
    if (scopeRaw && !readScope(scopeRaw)) {
      nextErrors.scope_json = '范围 JSON 不是合法的 JSON 对象';
    }
    setSettingsErrors(nextErrors);
    const firstKey = ['name', 'scope_json'].find(k => nextErrors[k]);
    if (firstKey) {
      toast.error('请修正标红的字段后再保存');
      document.getElementById(`settings-${firstKey}`)?.focus();
      return;
    }
    setSaving(true);
    try {
      await api.put(`/projects/${enc(project.id)}`, {
        name: form.name.trim(),
        description: form.description,
        scope_json: scopeRaw,
        ...(form.lessons_mode !== (project.lessons_mode || 'off')
          ? { lessons_mode: form.lessons_mode } : {}),
        ...(form.status !== (project.status || 'active') ? { status: form.status } : {}),
        pinned: Boolean(form.pinned)
      });
      toast.success('项目设置已保存');
      formDirtyRef.current = false;
      onChanged?.();
    } catch (err) {
      toast.error(errorMessage(err, '保存项目设置失败'));
    } finally {
      setSaving(false);
    }
  };

  const archived = (project?.status || 'active') === 'archived';
  const runConfirm = async () => {
    if (!confirm) return;
    setConfirmLoading(true);
    try {
      await confirm.run();
      setConfirm(null);
    } catch (err) {
      toast.error(errorMessage(err));
    } finally {
      setConfirmLoading(false);
    }
  };

  return (
    <Card title="项目设置">
      <div className="card-pad">
        <div className="form-grid">
          <Field label="项目名称" required error={settingsErrors.name}
            htmlFor="settings-name"
            hint={`${formatNumber(form.name.length)} / 120 字，超出将截断`}>
            <Input id="settings-name" value={form.name} disabled={!canWrite} maxLength={120}
              invalid={Boolean(settingsErrors.name)}
              onChange={e => { update({ name: e.target.value }); setSettingsErrors(prev => ({ ...prev, name: undefined })); }} />
          </Field>
          <Field label="状态">
            <Select value={form.status} disabled={!canWrite}
              options={[
                { value: 'active', label: '进行中' },
                { value: 'archived', label: '已归档' }
              ]}
              onChange={e => update({ status: e.target.value })} />
          </Field>
        </div>
        <Field label="项目描述" hint={`仅供团队成员查阅，Agent 不会读取；需让 Agent 知晓的内容请写入事实黑板（${formatNumber(form.description.length)} / 4,000 字，超出将截断）`}>
          <Textarea rows={3} value={form.description} disabled={!canWrite} maxLength={4000}
            onChange={e => update({ description: e.target.value })} />
        </Field>
        <div style={{ display: 'flex', gap: 24, flexWrap: 'wrap', margin: '6px 0 14px' }}>
          <Switch checked={form.pinned} disabled={!canWrite}
            onChange={v => update({ pinned: v })} ariaLabel="置顶项目" label="置顶项目" />
          <Switch checked={form.lessons_mode === 'shadow' || form.lessons_mode === 'inject'}
            disabled={!canWrite}
            onChange={v => update({ lessons_mode: v ? 'shadow' : 'off' })}
            ariaLabel="处置经验影子审计" label="处置经验影子审计" />
          {form.lessons_mode === 'shadow' || form.lessons_mode === 'inject' ? (
            <Switch checked={form.lessons_mode === 'inject'} disabled={!canWrite}
              onChange={v => update({ lessons_mode: v ? 'inject' : 'shadow' })}
              ariaLabel="注入活跃经验到上下文" label="注入活跃经验到上下文" />
          ) : null}
        </div>

        <Field label="测试范围（scope JSON）" error={settingsErrors.scope_json}
          htmlFor="settings-scope_json"
          hint="范围、排除项和操作约束保存在同一份 JSON。新增目标需明确授权。">
          <Textarea id="settings-scope_json" code rows={8} value={form.scope_json}
            disabled={!canWrite} invalid={Boolean(settingsErrors.scope_json)}
            placeholder={'{\n  "targets": ["https://example.com"],\n  "exclude": ["*.cdn.example.com"],\n  "notes": "仅授权 Web 应用层测试"\n}'}
            onChange={e => { update({ scope_json: e.target.value }); setSettingsErrors(prev => ({ ...prev, scope_json: undefined })); }} />
        </Field>
        {canWrite ? (
          <div style={{ display: 'flex', gap: 8, marginBottom: 14 }}>
            <Button size="sm" onClick={() => {
              const parsed = readScope(form.scope_json);
              if (!parsed) { toast.error('范围 JSON 不是合法的 JSON 对象'); return; }
              update({ scope_json: JSON.stringify(parsed, null, 2) });
            }}>格式化 JSON</Button>
            <Button size="sm" onClick={() => update({
              scope_json: JSON.stringify({
                targets: ['https://example.com'],
                exclude: ['*.cdn.example.com'],
                notes: '仅授权 Web 应用层测试'
              }, null, 2)
            })}>插入示例</Button>
          </div>
        ) : null}

        {!scope || !constraintsEditable ? (
          <Alert tone="warning">请在 JSON 中修正范围对象和操作约束列表后，再使用结构化编辑。</Alert>
        ) : (
          <>
            <h4 style={{ margin: '6px 0 10px' }}>操作约束</h4>
            {constraints.map((rule, index) => (
              <div key={index} style={{
                display: 'flex', gap: 8, alignItems: 'center', flexWrap: 'wrap', marginBottom: 8
              }}>
                <Select value={rule.kind || 'deny'} disabled={!canWrite} aria-label="约束类型"
                  options={[
                    { value: 'allow', label: '允许' },
                    { value: 'deny', label: '禁止' }
                  ]}
                  onChange={e => updateScope({
                    constraints: constraints.map((r, i) => i === index ? { ...r, kind: e.target.value } : r)
                  })} />
                <Input value={typeof rule.text === 'string' ? rule.text : ''} disabled={!canWrite}
                  placeholder="约束内容" style={{ flex: '1 1 260px' }}
                  onChange={e => updateScope({
                    constraints: constraints.map((r, i) => i === index ? { ...r, text: e.target.value } : r)
                  })} />
                <span className="muted small">
                  {rule.origin === 'goals' ? '目标建议，待人工确认' : '人工'}
                </span>
                {canWrite ? (
                  <Button size="sm" onClick={() => updateScope({
                    constraints: constraints.filter((_, i) => i !== index)
                  })}>删除</Button>
                ) : null}
              </div>
            ))}
            {canWrite ? (
              <Button size="sm" icon="plus" onClick={() => updateScope({
                constraints: [...constraints, { kind: 'deny', text: '', origin: 'human' }]
              })}>添加约束</Button>
            ) : null}
            <div className="form-grid" style={{ marginTop: 16 }}>
              <Field label="噪音档位">
                <Select value={scope.noise_profile || 'off'} disabled={!canWrite}
                  options={[
                    { value: 'off', label: '关闭' },
                    { value: 'quiet', label: '低噪音' },
                    { value: 'balanced', label: '均衡' },
                    { value: 'aggressive', label: '维护窗口' }
                  ]}
                  onChange={e => updateScope({ noise_profile: e.target.value })} />
              </Field>
            </div>
            <Switch checked={Boolean(scope.strict_targets)} disabled={!canWrite}
              onChange={v => updateScope({ strict_targets: v })}
              ariaLabel="目标白名单严格模式"
              label="目标白名单严格模式（全入口拦截不在 targets 内的目标）" />
          </>
        )}

        {canWrite ? (
          <div style={{ display: 'flex', gap: 8, justifyContent: 'flex-end', marginTop: 20 }}>
            <Button variant="primary" loading={saving} onClick={save}>保存设置</Button>
          </div>
        ) : null}

        <CredentialsSection projectId={project.id} canWrite={canWrite} />

        <div style={{
          marginTop: 28, borderTop: '1px solid var(--border)', paddingTop: 18,
          display: 'flex', gap: 10, flexWrap: 'wrap', alignItems: 'center'
        }}>
          <div style={{ flex: 1, minWidth: 220 }}>
            <strong>危险区</strong>
            <p className="muted small" style={{ margin: '2px 0 0' }}>
              归档后项目默认不出现在进行中列表；删除将连带清理会话、漏洞、资产与服务器文件。
            </p>
          </div>
          {canWrite ? (
            <Button onClick={() => setConfirm({
              title: archived ? '恢复项目' : '归档项目',
              confirmLabel: archived ? '恢复为进行中' : '归档',
              message: archived
                ? `确定把项目「${project.name}」恢复为进行中吗？`
                : `确定归档项目「${project.name}」吗？`,
              run: async () => {
                await api.put(`/projects/${enc(project.id)}`,
                  { status: archived ? 'active' : 'archived' });
                toast.success(archived ? '项目已恢复' : '项目已归档');
                onChanged?.();
              }
            })}>{archived ? '恢复为进行中' : '归档项目'}</Button>
          ) : null}
          {canDelete ? (
            <Button variant="danger" icon="trash" onClick={() => onDelete?.(project)}>删除项目</Button>
          ) : null}
        </div>
      </div>
      <Confirm open={Boolean(confirm)} title={confirm?.title} message={confirm?.message}
        danger={confirm?.danger} confirmLabel={confirm?.confirmLabel}
        loading={confirmLoading} onConfirm={runConfirm} onCancel={() => setConfirm(null)} />
    </Card>
  );
}
