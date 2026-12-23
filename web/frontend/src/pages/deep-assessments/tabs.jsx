import { useCallback, useEffect, useRef, useState } from 'react';
import { api, downloadFile, errorMessage } from '../../lib/http.js';
import { navigate } from '../../lib/router.js';
import {
  displayValue, formatNumber, formatTime, statusMeta
} from '../../lib/format.js';
import {
  Alert, Button, Card, Checkbox, Drawer, Empty, ErrorState, Field,
  Input, JsonView, MarkdownView, SearchInput, Select, SeverityTag, SkeletonRows,
  Table, Tag, Textarea, Toolbar, useToast
} from '../../components/ui.jsx';

/**
 * 深度测评详情页签（意图/事实/资产/图谱/漏洞/验收/证据/报告）。
 * 响应形状多为前端消费推断：列表统一兼容具名字段与首个数组字段，
 * 详情保留原始 JSON 抽屉，未知字段不丢弃。
 */

export const STATUS_LABELS = {
  draft: '草稿', running: '运行中', pending: '待处理', completed: '已完成',
  blocked: '受阻', failed: '失败', paused: '已暂停', pausing: '暂停中',
  cancelling: '停止中', cancelled: '已取消', stopped_no_yield: '无成果止损',
  recovering: '待恢复', waiting_retry: '等待模型恢复', waiting_input: '待答复',
  waiting_progress: '等待新进展', needs_review: '待核对', uncertain: '结果不明',
  interrupted: '已中断', cleanup_unconfirmed: '待确认资源停止', retired: '已撤下',
  reconciled: '已核对', yielded: '分段完成', archived: '已归档',
  observed: '直接观察', inferred: '推断待证', reported: '待独立复核',
  confirmed: '复核确认', refuted: '复核否定', inconclusive: '复核未定',
  missing: '缺证据', has_evidence: '已有证据', open: '待处理', closed: '已关闭'
};

export function AssessmentStatusTag({ status }) {
  if (!status) return '—';
  const label = STATUS_LABELS[status] || STATUS_LABELS[String(status).toLowerCase()];
  if (!label) return <Tag tone="neutral" dot>未知状态</Tag>;
  const tone = ['completed', 'reconciled', 'has_evidence', 'confirmed'].includes(status)
    ? 'success'
    : ['failed', 'blocked', 'missing'].includes(status) ? 'danger'
      : ['running', 'pausing', 'cancelling'].includes(status) ? 'info'
        : ['needs_review', 'uncertain', 'waiting_input', 'cleanup_unconfirmed'].includes(status)
          ? 'warning' : 'neutral';
  return <Tag tone={tone} dot>{label}</Tag>;
}

const ENUM_LABELS = {
  target: '目标', service: '服务', credential: '凭据', vulnerability: '漏洞',
  note: '备注', other: '其他', host: '主机', domain: '域名', ip: 'IP',
  url: '网址', endpoint: '端点', asset: '资产', fact: '事实',
  password: '账号密码', bearer: 'Bearer 令牌', cookie: 'Cookie',
  header: '自定义 Header', api_key: 'API Key', web: 'Web', network: '网络'
};
export const enumLabel = value => {
  if (value === undefined || value === null || value === '') return '—';
  return ENUM_LABELS[String(value).toLowerCase()] || '未知类型';
};

export function isRevisionConflict(err) {
  // BUG-R3: 409 也用于验收未达成等业务拦截，只有明确 revision 文案才算版本冲突，
  // 其余 409 展示后端原文（如「目标验收未达成，不能标记完成（缺 N 条：…）」）。
  return /revision|版本冲突|已被其他操作修改|已被修改/i.test(
    `${err?.payload?.error?.code || err?.payload?.code || ''} ${err?.message || ''}`);
}

export function useLoad(fetcher, deps) {
  const [state, setState] = useState({ loading: true, data: null, error: null });
  const seqRef = useRef(0);
  const fetcherRef = useRef(fetcher);
  fetcherRef.current = fetcher;
  const reload = useCallback(async (silent = false) => {
    const seq = ++seqRef.current;
    if (!silent) setState(prev => ({ ...prev, loading: true }));
    try {
      const data = await fetcherRef.current();
      if (seq === seqRef.current) setState({ loading: false, data, error: null });
      return data;
    } catch (err) {
      if (seq === seqRef.current) {
        setState(prev => ({ loading: false, data: prev.data, error: err }));
      }
      return null;
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, deps);
  useEffect(() => { reload(); }, [reload]);
  return { ...state, reload };
}

export function listOf(payload, ...keys) {
  if (Array.isArray(payload)) return payload;
  if (!payload || typeof payload !== 'object') return [];
  for (const key of keys) if (Array.isArray(payload[key])) return payload[key];
  return []; // BUG-25 不猜首个数组字段
}

export function titleOf(row, fallback = '未命名') {
  return row?.title || row?.name || row?.subject || row?.summary
    || row?.objective || row?.label || row?.key || row?.fact_key
    || row?.target || row?.url || row?.host || row?.id || fallback;
}

export function PanelState({
  loading, error, empty, emptyTitle, emptyDescription, emptyAction, onRetry, children
}) {
  if (loading && empty) return <SkeletonRows rows={5} />;
  if (error && empty) return <ErrorState error={error} onRetry={onRetry} />;
  if (empty) {
    return (
      <Empty title={emptyTitle || '暂无数据'} description={emptyDescription}
        action={emptyAction} />
    );
  }
  return (
    <>
      {error ? (
        <div style={{ marginBottom: 10 }}>
          <Alert tone="warning"
            action={<Button size="sm" icon="refresh" onClick={onRetry}>重试</Button>}>
            刷新失败，当前展示上次数据：{errorMessage(error)}
          </Alert>
        </div>
      ) : null}
      {children}
    </>
  );
}
export function DetailDrawer({ title, data, onClose, children }) {
  return (
    <Drawer open={Boolean(data)} wide title={title} onClose={onClose}>
      {data ? (
        <div style={{ minWidth: 0 }}>
          {data._detailDegraded ? (
            <Alert tone="warning">详情加载失败，以下为列表行数据（可能不完整），请重试打开。</Alert>
          ) : null}
          {children}
          <h4 style={{ margin: '16px 0 8px' }}>原始数据</h4>
          <JsonView value={data} maxHeight={420} />
        </div>
      ) : null}
    </Drawer>
  );
}

function Pager({ offset, pageSize, hasMore, total, onOffset }) {
  return (
    <Toolbar>
      <span className="muted small">
        {total !== undefined && total !== null ? `共 ${formatNumber(total)} 条 · ` : ''}
        显示第 {formatNumber(offset + 1)} 条起
      </span>
      <Toolbar.Spacer />
      <Button size="sm" disabled={offset <= 0}
        onClick={() => onOffset(Math.max(0, offset - pageSize))}>上一页</Button>
      <Button size="sm" disabled={!hasMore}
        onClick={() => onOffset(offset + pageSize)}>下一页</Button>
    </Toolbar>
  );
}

const timeCol = (key, label = '更新时间') => ({
  key, label, width: 150,
  sortValue: row => row[key] || row.updated_at || row.created_at || '',
  render: row => (
    <span title={formatTime(row[key] || row.updated_at || row.created_at,
      { seconds: true })}>
      {formatTime(row[key] || row.updated_at || row.created_at)}
    </span>
  )
});

/* ================= 意图 ================= */
export function IntentsTab({ id, task, canWrite, onChanged, initialStepId }) {
  const toast = useToast();
  const [status, setStatus] = useState('');
  const [offset, setOffset] = useState(0);
  const [detail, setDetail] = useState(null);
  const [busy, setBusy] = useState('');
  const { data, loading, error, reload } = useLoad(
    () => api.get(`/deep-assessments/${id}/intents`, { status: status || undefined, offset }),
    [id, status, offset]);
  const rows = listOf(data, 'intents', 'items', 'steps');

  const control = async (action, row, extra = {}) => {
    setBusy(`${action}-${row.id}`);
    try {
      await api.post(`/deep-assessments/${id}/control/${action}`, {
        revision: task?.revision, step_id: row.id, ...extra
      });
      toast.success('操作已提交');
      reload();
      onChanged?.();
    } catch (err) {
      toast.error(isRevisionConflict(err)
        ? '版本冲突：测评已被其他操作修改，已刷新，请确认后重试'
        : errorMessage(err, '操作失败'));
      if (isRevisionConflict(err)) { reload(); onChanged?.(); }
    } finally {
      setBusy('');
    }
  };

  const reconcile = async row => {
    setBusy(`reconcile-${row.id}`);
    try {
      await api.post(`/deep-assessments/${id}/control/reconcile`, {
        revision: task?.revision, step_id: row.id,
        reconciled: true, cleanup_confirmed: true
      });
      toast.success('已核对该方向');
      await reload(); // BUG-35
      onChanged?.();
    } catch (err) {
      toast.error(errorMessage(err, '核对失败'));
    } finally {
      setBusy('');
    }
  };

  const stepSeqRef = useRef(0);
  const openStep = async row => {
    const seq = ++stepSeqRef.current; // BUG-23
    setDetail(row);
    try {
      const payload = await api.get(`/deep-assessments/${id}/steps/${encodeURIComponent(row.id)}`);
      if (seq === stepSeqRef.current) setDetail({ ...row, ...(payload?.step || payload) });
    } catch {
      if (seq === stepSeqRef.current) setDetail({ ...row, _detailDegraded: true }); // BUG-35
    }
  };

  return (
    <Card pad>
      <Toolbar>
        <Select value={status} aria-label="意图状态" style={{ width: 170 }}
          options={[{ value: '', label: '全部状态' },
            ...['pending', 'running', 'completed', 'blocked', 'failed', 'paused',
              'needs_review', 'uncertain', 'retired'].map(v => ({
              value: v, label: STATUS_LABELS[v] || statusMeta(v).label
            }))]}
          onChange={e => { setStatus(e.target.value); setOffset(0); }} />
        <Toolbar.Spacer />
        <Button icon="refresh" loading={loading} onClick={reload}>刷新</Button>
      </Toolbar>
      <PanelState loading={loading} error={error} empty={!rows.length} onRetry={reload}
        emptyTitle={status ? '没有符合条件的结果' : '暂无探索意图'}
        emptyDescription={status ? '当前状态筛选下没有探索意图。' : '测评规划出的探索方向会出现在这里。'}
        emptyAction={status ? (
          <Button size="sm" onClick={() => { setStatus(''); setOffset(0); }}>清除筛选</Button>
        ) : null}>
        <Table sortable={false} rows={rows} rowKey={row => row.id || titleOf(row)}
          columns={[
            { key: 'title', label: '意图', ellipsis: true, title: row => titleOf(row), render: row => titleOf(row) },
            { key: 'status', label: '状态', width: 120, render: row => <AssessmentStatusTag status={row.status} /> },
            { key: 'priority', label: '优先级', width: 90, render: row => displayValue(row.priority) },
            timeCol('updated_at')
          ]}
          actions={row => (
            <>
              <Button variant="text" size="sm" onClick={() => openStep(row)}>详情</Button>
              {canWrite && ['running', 'pending'].includes(row.status) ? (
                <Button variant="text" size="sm" loading={busy === `intent-pause-${row.id}`}
                  onClick={() => control('intent-pause', row)}>暂停</Button>
              ) : null}
              {canWrite && ['paused', 'blocked'].includes(row.status) ? (
                <Button variant="text" size="sm" loading={busy === `intent-resume-${row.id}`}
                  onClick={() => control('intent-resume', row)}>继续</Button>
              ) : null}
              {canWrite && row.status === 'blocked' ? (
                <Button variant="text" size="sm" loading={busy === `intent-unblock-${row.id}`}
                  onClick={() => control('intent-unblock', row)}>解除阻塞</Button>
              ) : null}
              {canWrite && ['failed', 'uncertain', 'needs_review'].includes(row.status) ? (
                <>
                  <Button variant="text" size="sm" loading={busy === `retry-${row.id}`}
                    onClick={() => control('retry', row, { reconciled: true, cleanup_confirmed: true })}>
                    重试
                  </Button>
                  <Button variant="text" size="sm" loading={busy === `reconcile-${row.id}`}
                    onClick={() => reconcile(row)}>核对</Button>
                </>
              ) : null}
              {canWrite && row.status !== 'retired' && row.status !== 'completed' ? (
                <Button variant="text" size="sm" className="danger"
                  loading={busy === `intent-retire-${row.id}`}
                  onClick={() => control('intent-retire', row)}>撤下</Button>
              ) : null}
            </>
          )} />
        <Pager offset={offset} pageSize={50} total={data?.total}
          hasMore={Boolean(data?.has_more) || rows.length >= 50} onOffset={setOffset} />
      </PanelState>
      {initialStepId ? (
        <p className="muted small">深链接指定步骤：{initialStepId}</p>
      ) : null}
      <DetailDrawer title={detail ? titleOf(detail) : '意图详情'} data={detail}
        onClose={() => setDetail(null)} />
    </Card>
  );
}

/* ================= 事实 ================= */
export function FactsTab({ id, initialFactId }) {
  const [confidence, setConfidence] = useState('');
  const [offset, setOffset] = useState(0);
  const [detail, setDetail] = useState(null);
  const { data, loading, error, reload } = useLoad(
    () => api.get(`/deep-assessments/${id}/facts`,
      { confidence: confidence || undefined, offset }),
    [id, confidence, offset]);
  const rows = listOf(data, 'facts', 'items');
  return (
    <Card pad>
      <Toolbar>
        <Select value={confidence} aria-label="可信度" style={{ width: 180 }}
          options={[{ value: '', label: '全部可信度' },
            { value: 'observed', label: '直接观察' },
            { value: 'inferred', label: '推断待证' }]}
          onChange={e => { setConfidence(e.target.value); setOffset(0); }} />
        <Toolbar.Spacer />
        <Button icon="refresh" loading={loading} onClick={reload}>刷新</Button>
      </Toolbar>
      <PanelState loading={loading} error={error} empty={!rows.length} onRetry={reload}
        emptyTitle={confidence ? '没有符合条件的结果' : '暂无事实'}
        emptyDescription={confidence ? '当前可信度筛选下没有事实。' : '测评沉淀的事实会出现在这里。'}
        emptyAction={confidence ? (
          <Button size="sm" onClick={() => { setConfidence(''); setOffset(0); }}>
            清除筛选
          </Button>
        ) : null}>
        <Table sortable={false} rows={rows} rowKey={row => row.id || row.fact_key || titleOf(row)}
          columns={[
            { key: 'title', label: '事实', ellipsis: true, title: row => titleOf(row), render: row => titleOf(row) },
            {
              key: 'confidence', label: '可信度', width: 110,
              render: row => <AssessmentStatusTag status={row.confidence || row.state} />
            },
            { key: 'category', label: '类别', width: 120, render: row => enumLabel(row.category || row.kind) },
            timeCol('updated_at', '时间')
          ]}
          actions={row => (
            <Button variant="text" size="sm" onClick={() => setDetail(row)}>详情</Button>
          )} />
        <Pager offset={offset} pageSize={50} total={data?.total}
          hasMore={Boolean(data?.has_more) || rows.length >= 50} onOffset={setOffset} />
      </PanelState>
      {initialFactId ? <p className="muted small">深链接指定事实：{initialFactId}</p> : null}
      <DetailDrawer title={detail ? titleOf(detail) : '事实详情'} data={detail}
        onClose={() => setDetail(null)}>
        {detail?.value || detail?.content ? (
          <p style={{ whiteSpace: 'pre-wrap', overflowWrap: 'anywhere' }}>
            {String(detail.value || detail.content)}
          </p>
        ) : null}
      </DetailDrawer>
    </Card>
  );
}

/* ================= 资产与攻击面 ================= */
export function AssetsTab({ id, task, canWrite, observation }) {
  const toast = useToast();
  const [offset, setOffset] = useState(0);
  const [detail, setDetail] = useState(null);
  const [pickerOpen, setPickerOpen] = useState(false);
  const [assetQuery, setAssetQuery] = useState('');
  const [assetPage, setAssetPage] = useState(1);
  const [selected, setSelected] = useState(new Set());
  const [saving, setSaving] = useState(false);

  const assets = useLoad(
    () => api.get(`/deep-assessments/${id}/assets`,
      { offset, observation: observation || undefined }),
    [id, offset, observation]);
  const surface = useLoad(
    () => api.get(`/deep-assessments/${id}/surface-items`, { offset: 0 }), [id]);
  const candidates = useLoad(
    () => (pickerOpen
      ? api.get('/assets', {
        page: assetPage, page_size: 10, q: assetQuery || undefined,
        project_id: task?.project_id || undefined
      })
      : Promise.resolve(null)),
    [pickerOpen, assetPage, assetQuery, task?.project_id]);

  const assetRows = listOf(assets.data, 'assets', 'items');
  const endpointRows = listOf(assets.data, 'endpoints');
  const surfaceRows = listOf(surface.data, 'items', 'surface_items', 'surfaceItems');
  const candidateRows = listOf(candidates.data, 'assets', 'items');

  const addAssets = async () => {
    if (!selected.size) return;
    setSaving(true);
    try {
      await api.post(`/deep-assessments/${id}/assets`, { asset_ids: [...selected] });
      toast.success(`已加入 ${formatNumber(selected.size)} 个资产`);
      setSelected(new Set());
      setPickerOpen(false);
      assets.reload();
    } catch (err) {
      toast.error(errorMessage(err, '加入资产失败'));
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="grid" style={{ alignContent: 'start' }}>
      <Card title="测评资产" pad
        extra={canWrite ? (
          <Button size="sm" icon="plus" onClick={() => setPickerOpen(true)}>加入资产</Button>
        ) : null}>
        <PanelState loading={assets.loading} error={assets.error} empty={!assetRows.length}
          onRetry={assets.reload} emptyTitle="暂无资产"
          emptyDescription="把项目资产加入测评范围后会出现在这里。"
          emptyAction={canWrite ? (
            <Button size="sm" variant="primary" icon="plus"
              onClick={() => setPickerOpen(true)}>加入资产</Button>
          ) : null}>
          <Table sortable={false} rows={assetRows} rowKey={row => row.id || titleOf(row)}
            columns={[
              { key: 'target', label: '资产', ellipsis: true, title: row => titleOf(row), render: row => titleOf(row) },
              { key: 'type', label: '类型', width: 110, render: row => enumLabel(row.type || row.kind) },
              { key: 'status', label: '状态', width: 110, render: row => <AssessmentStatusTag status={row.status} /> },
              timeCol('updated_at')
            ]}
            actions={row => (
              <Button variant="text" size="sm" onClick={() => setDetail(row)}>详情</Button>
            )} />
          <Pager offset={offset} pageSize={50} total={assets.data?.total}
            hasMore={Boolean(assets.data?.has_more) || assetRows.length >= 50}
            onOffset={setOffset} />
        </PanelState>
        {endpointRows.length ? (
          <>
            <h4 style={{ margin: '16px 0 8px' }}>已发现端点（{formatNumber(endpointRows.length)}）</h4>
            <Table sortable={false} rows={endpointRows} rowKey={(row, i) => row.id || row.url || i}
              columns={[
                { key: 'url', label: '端点', ellipsis: true, title: row => titleOf(row), render: row => titleOf(row) },
                { key: 'method', label: '方法', width: 90, render: row => (row.method ? String(row.method).toUpperCase() : '—') },
                { key: 'status', label: '状态', width: 110, render: row => <AssessmentStatusTag status={row.status || row.state} /> }
              ]} />
          </>
        ) : null}
      </Card>

      <SurfaceItemsCard id={id} canWrite={canWrite} rows={surfaceRows}
        loading={surface.loading} error={surface.error} reload={surface.reload} />

      <Drawer open={pickerOpen} wide title="加入资产" onClose={() => setPickerOpen(false)}
        footer={(
          <>
            <Button onClick={() => setPickerOpen(false)}>取消</Button>
            <Button variant="primary" loading={saving} disabled={!selected.size}
              onClick={addAssets}>加入所选（{formatNumber(selected.size)}）</Button>
          </>
        )}>
        <Toolbar>
          <SearchInput value={assetQuery} placeholder="搜索资产…"
            onChange={v => { setAssetQuery(v); setAssetPage(1); setSelected(new Set()); }} />
          <Toolbar.Spacer />
          <Button size="sm" disabled={assetPage <= 1}
            onClick={() => { setAssetPage(p => p - 1); setSelected(new Set()); }}>上一页</Button>
          <Button size="sm" disabled={candidateRows.length < 10}
            onClick={() => { setAssetPage(p => p + 1); setSelected(new Set()); }}>下一页</Button>
        </Toolbar>
        <PanelState loading={candidates.loading} error={candidates.error}
          empty={!candidateRows.length} onRetry={candidates.reload}
          emptyTitle={assetQuery ? '没有符合条件的结果' : '暂无可选资产'}
          emptyDescription={assetQuery ? '当前搜索下没有匹配的资产。' : '资产库中没有匹配的资产。'}
          emptyAction={assetQuery ? (
            <Button size="sm" onClick={() => {
              setAssetQuery(''); setAssetPage(1); setSelected(new Set());
            }}>清除筛选</Button>
          ) : null}>
          <Table sortable={false} rows={candidateRows} rowKey={row => row.id}
            columns={[
              { key: 'target', label: '资产', ellipsis: true, title: row => titleOf(row), render: row => titleOf(row) },
              { key: 'type', label: '类型', width: 110, render: row => enumLabel(row.type) }
            ]}
            selection={{
              selected,
              onToggle: (row, checked) => setSelected(prev => {
                const next = new Set(prev);
                if (checked) next.add(row.id); else next.delete(row.id);
                return next;
              }),
              onToggleAll: checked => setSelected(
                checked ? new Set(candidateRows.map(r => r.id)) : new Set())
            }} />
        </PanelState>
      </Drawer>
      <DetailDrawer title={detail ? titleOf(detail) : '资产详情'} data={detail}
        onClose={() => setDetail(null)} />
    </div>
  );
}

/** 攻击面条目：列表 + 新建/编辑（revision 乐观锁）。 */
function SurfaceItemsCard({ id, canWrite, rows, loading, error, reload }) {
  const toast = useToast();
  const [editing, setEditing] = useState(null);
  const [form, setForm] = useState({ title: '', target: '', note: '' });
  const [saving, setSaving] = useState(false);
  const [detail, setDetail] = useState(null);

  const openForm = row => {
    setEditing(row || {});
    setForm({
      title: row?.title || row?.name || '',
      target: row?.target || row?.url || '',
      note: row?.note || row?.description || ''
    });
  };
  const [formError, setFormError] = useState('');
  const save = async () => {
    if (!form.title.trim() && !form.target.trim()) {
      setFormError('标题与目标至少填写一项');
      toast.error('请修正标红的字段后再保存');
      document.getElementById('surface-title')?.focus();
      return;
    }
    setFormError('');
    setSaving(true);
    const body = {
      title: form.title.trim(), target: form.target.trim(), note: form.note.trim()
    };
    try {
      if (editing?.id) {
        await api.put(`/deep-assessments/${id}/surface-items/${encodeURIComponent(editing.id)}`,
          { ...body, revision: editing.revision });
      } else {
        await api.post(`/deep-assessments/${id}/surface-items`, body);
      }
      toast.success('已保存攻击面条目');
      setEditing(null);
      reload();
    } catch (err) {
      toast.error(isRevisionConflict(err)
        ? '版本冲突：条目已被修改，已刷新列表，请重新编辑'
        : errorMessage(err, '保存失败'));
      if (isRevisionConflict(err)) { setEditing(null); reload(); }
    } finally {
      setSaving(false);
    }
  };

  return (
    <Card title="攻击面条目" pad
      extra={canWrite ? (
        <Button size="sm" icon="plus" onClick={() => openForm(null)}>新建条目</Button>
      ) : null}>
      <PanelState loading={loading} error={error} empty={!rows.length} onRetry={reload}
        emptyTitle="暂无攻击面条目" emptyDescription="人工补充的攻击面入口会出现在这里。"
        emptyAction={canWrite ? (
          <Button size="sm" variant="primary" icon="plus"
            onClick={() => openForm(null)}>新建条目</Button>
        ) : null}>
        <Table sortable={false} rows={rows} rowKey={row => row.id || titleOf(row)}
          columns={[
            { key: 'title', label: '条目', ellipsis: true, title: row => titleOf(row), render: row => titleOf(row) },
            { key: 'target', label: '目标', ellipsis: true, title: row => row.target || row.url || '', render: row => displayValue(row.target || row.url) },
            { key: 'status', label: '状态', width: 110, render: row => <AssessmentStatusTag status={row.status || row.state} /> },
            timeCol('updated_at')
          ]}
          actions={row => (
            <>
              <Button variant="text" size="sm" onClick={() => setDetail(row)}>详情</Button>
              {canWrite ? (
                <Button variant="text" size="sm" onClick={() => openForm(row)}>编辑</Button>
              ) : null}
            </>
          )} />
      </PanelState>
      <Drawer open={Boolean(editing)} title={editing?.id ? '编辑攻击面条目' : '新建攻击面条目'}
        onClose={() => setEditing(null)}
        footer={(
          <>
            <Button onClick={() => setEditing(null)}>取消</Button>
            <Button variant="primary" loading={saving} onClick={save}>保存</Button>
          </>
        )}>
        <Field label="标题" error={formError} htmlFor="surface-title">
          <Input id="surface-title" value={form.title} invalid={Boolean(formError)}
            onChange={e => { setForm({ ...form, title: e.target.value }); setFormError(''); }} />
        </Field>
        <Field label="目标（URL / 主机）" error={formError} htmlFor="surface-target">
          <Input id="surface-target" value={form.target} invalid={Boolean(formError)}
            onChange={e => { setForm({ ...form, target: e.target.value }); setFormError(''); }} />
        </Field>
        <Field label="备注"><Textarea rows={3} value={form.note}
          onChange={e => setForm({ ...form, note: e.target.value })} /></Field>
        <p className="muted small">编辑保存携带 revision 做乐观锁，冲突时会提示并刷新。</p>
      </Drawer>
      <DetailDrawer title={detail ? titleOf(detail) : '条目详情'} data={detail}
        onClose={() => setDetail(null)} />
    </Card>
  );
}

/* ================= 图谱 ================= */
export function GraphTab({ id, initialFactId }) {
  const toast = useToast();
  const [view, setView] = useState('');
  const [scope, setScope] = useState('');
  const [offset, setOffset] = useState(0);
  const [nodeDetail, setNodeDetail] = useState(null);
  const [pathData, setPathData] = useState(null);
  const { data, loading, error, reload } = useLoad(
    () => api.get(`/deep-assessments/${id}/graph`,
      { view: view || undefined, scope: scope || undefined, offset, limit: 80 }),
    [id, view, scope, offset]);
  const graph = data?.graph || data || {};
  const nodes = listOf(graph, 'nodes', 'items');
  const edges = listOf(graph, 'edges', 'links', 'relations');

  const openNode = async node => {
    setNodeDetail(node);
    try {
      const payload = await api.get(`/deep-assessments/${id}/graph/node`,
        { node_id: node.id, offset: 0, links_offset: 0 });
      setNodeDetail({ ...node, ...(payload?.node || payload) });
    } catch (err) {
      toast.warning(`节点下钻失败：${errorMessage(err)}`);
    }
  };
  const loadPath = async factId => {
    try {
      const payload = await api.get(`/deep-assessments/${id}/evidence-path`,
        { fact_id: factId });
      setPathData(payload);
    } catch (err) {
      toast.error(errorMessage(err, '加载证据路径失败'));
    }
  };

  return (
    <Card pad>
      <Toolbar>
        <Input value={view} placeholder="视图 view（选填）" style={{ width: 170 }}
          onChange={e => setView(e.target.value)} />
        <Input value={scope} placeholder="范围 scope（选填）" style={{ width: 170 }}
          onChange={e => setScope(e.target.value)} />
        <Button icon="search" onClick={() => { setOffset(0); reload(); }}>查询</Button>
        <Toolbar.Spacer />
        <Button icon="refresh" loading={loading} onClick={reload}>刷新</Button>
      </Toolbar>
      <PanelState loading={loading} error={error} empty={!nodes.length && !edges.length}
        onRetry={reload} emptyTitle="暂无图谱数据"
        emptyDescription="测评产生事实与关系后，这里会展示探索图谱节点与关系。">
        <p className="muted small">
          节点 {formatNumber(nodes.length)} 个 · 关系 {formatNumber(edges.length)} 条
          （列表式呈现，图形布局待后端节点坐标契约确认后补齐）
        </p>
        {nodes.length ? (
          <Table sortable={false} rows={nodes} rowKey={row => row.id || titleOf(row)}
            columns={[
              { key: 'title', label: '节点', ellipsis: true, title: row => titleOf(row), render: row => titleOf(row) },
              { key: 'kind', label: '类型', width: 130, render: row => enumLabel(row.kind || row.type) },
              { key: 'state', label: '状态', width: 120, render: row => <AssessmentStatusTag status={row.state || row.status} /> }
            ]}
            actions={row => (
              <>
                <Button variant="text" size="sm" onClick={() => openNode(row)}>下钻</Button>
                <Button variant="text" size="sm" onClick={() => loadPath(row.id)}>证据路径</Button>
              </>
            )} />
        ) : null}
        {edges.length ? (
          <>
            <h4 style={{ margin: '16px 0 8px' }}>关系</h4>
            {edges.slice(0, 100).map((edge, i) => (
              <div key={edge.id || i} className="small" style={{ padding: '5px 0', borderBottom: '1px solid var(--border)' }}>
                {String(edge.source ?? edge.from ?? '?')} → {String(edge.target ?? edge.to ?? '?')}
                {edge.label || edge.type ? `（${enumLabel(edge.label || edge.type) === '未知类型' ? '关联' : enumLabel(edge.label || edge.type)}）` : ''}
              </div>
            ))}
          </>
        ) : null}
        <Pager offset={offset} pageSize={80} total={data?.total}
          hasMore={Boolean(data?.has_more)} onOffset={setOffset} />
      </PanelState>
      {initialFactId ? (
        <Button size="sm" style={{ marginTop: 8 }} onClick={() => loadPath(initialFactId)}>
          查看深链接事实的证据路径
        </Button>
      ) : null}
      <DetailDrawer title={nodeDetail ? titleOf(nodeDetail) : '节点详情'}
        data={nodeDetail} onClose={() => setNodeDetail(null)} />
      <DetailDrawer title="证据路径" data={pathData} onClose={() => setPathData(null)} />
    </Card>
  );
}

/* ================= 漏洞 findings ================= */
export function FindingsTab({ id, canWrite }) {
  const toast = useToast();
  const [offset, setOffset] = useState(0);
  const [detail, setDetail] = useState(null);
  const [consolidating, setConsolidating] = useState(false);
  const { data, loading, error, reload } = useLoad(
    () => api.get(`/deep-assessments/${id}/vulnerabilities`, { limit: 20, offset }),
    [id, offset]);
  const rows = listOf(data, 'vulnerabilities', 'items', 'findings');

  const detailSeqRef = useRef(0);
  const openDetail = async row => {
    const seq = ++detailSeqRef.current; // BUG-23
    setDetail(row);
    try {
      const payload = await api.get(
        `/deep-assessments/${id}/vulnerabilities/${encodeURIComponent(row.id)}`);
      if (seq === detailSeqRef.current) setDetail({ ...row, ...(payload?.vulnerability || payload) });
    } catch {
      if (seq === detailSeqRef.current) setDetail({ ...row, _detailDegraded: true });
    }
  };
  const consolidate = async () => {
    setConsolidating(true);
    try {
      const payload = await api.post(`/deep-assessments/${id}/vulnerabilities/consolidate`, {});
      toast.success(`已合并去重${payload?.distinct_total !== undefined
        ? `，去重后 ${formatNumber(payload.distinct_total)} 条` : ''}`);
      await reload(); // BUG-35
    } catch (err) {
      toast.error(errorMessage(err, '合并去重失败'));
    } finally {
      setConsolidating(false);
    }
  };
  const exportOne = async row => {
    try {
      await downloadFile(
        `/deep-assessments/${id}/vulnerabilities/${encodeURIComponent(row.id)}/export`,
        { filename: `finding-${row.id}.md` });
      toast.success('已开始下载');
    } catch (err) {
      toast.error(errorMessage(err, '导出失败'));
    }
  };

  return (
    <Card pad>
      <Toolbar>
        <span className="muted small">本测评发现的漏洞</span>
        <Toolbar.Spacer />
        {canWrite ? (
          <Button icon="branch" loading={consolidating} onClick={consolidate}>合并去重</Button>
        ) : null}
        <Button icon="refresh" loading={loading} onClick={reload}>刷新</Button>
      </Toolbar>
      <PanelState loading={loading} error={error} empty={!rows.length} onRetry={reload}
        emptyTitle="暂无漏洞发现" emptyDescription="测评确认的漏洞会出现在这里。">
        <Table sortable={false} rows={rows} rowKey={row => row.id || titleOf(row)}
          columns={[
            { key: 'title', label: '漏洞', ellipsis: true, title: row => titleOf(row), render: row => titleOf(row) },
            { key: 'severity', label: '严重度', width: 90, render: row => <SeverityTag severity={row.severity} /> },
            { key: 'status', label: '状态', width: 110, render: row => <AssessmentStatusTag status={row.status} /> },
            timeCol('created_at', '发现时间')
          ]}
          actions={row => (
            <>
              <Button variant="text" size="sm" onClick={() => openDetail(row)}>详情</Button>
              <Button variant="text" size="sm"
                onClick={() => navigate('vulnerabilities', { id: row.id })}>漏洞页</Button>
              <Button variant="text" size="sm" onClick={() => exportOne(row)}>导出</Button>
            </>
          )} />
        <Pager offset={offset} pageSize={20} total={data?.total}
          hasMore={Boolean(data?.has_more) || rows.length >= 20} onOffset={setOffset} />
      </PanelState>
      <DetailDrawer title={detail ? titleOf(detail) : '漏洞详情'} data={detail}
        onClose={() => setDetail(null)}>
        {detail?.description ? (
          <MarkdownView source={detail.description} />
        ) : null}
      </DetailDrawer>
    </Card>
  );
}

/* ================= 验收 ================= */
export function AcceptanceTab({ id, canWrite, initialCriterion, task, onChanged, control }) {
  const toast = useToast();
  const [editing, setEditing] = useState(null);
  const [form, setForm] = useState({
    factIds: '', receiptIds: '', needsReview: false, reviewNote: '',
    achieved: false, evidenceNote: ''
  });
  const [saving, setSaving] = useState(false);
  const [linking, setLinking] = useState(false);
  const [detail, setDetail] = useState(null);
  const [sourceKind, setSourceKind] = useState('fact');
  const [sourceQuery, setSourceQuery] = useState('');
  const [sources, setSources] = useState(null);

  const { data, loading, error, reload } = useLoad(
    () => api.get(`/deep-assessments/${id}/acceptance`), [id]);
  const rows = listOf(data, 'rows', 'items', 'criteria');

  const autoLink = async () => {
    setLinking(true);
    try {
      const payload = await api.post(`/deep-assessments/${id}/acceptance/auto-link`, {});
      toast.success(`自动关联完成：新关联 ${payload?.linked != null ? formatNumber(payload.linked) : '—'} 条，跳过 ${payload?.skipped != null ? formatNumber(payload.skipped) : '—'} 条`);
      reload();
    } catch (err) {
      toast.error(errorMessage(err, '自动关联失败'));
    } finally {
      setLinking(false);
    }
  };

  const openEdit = row => {
    setEditing(row);
    setForm({
      factIds: (row.fact_ids || (row.facts || []).map(f => f.id || f)).join(', '),
      receiptIds: (row.receipt_ids || (row.receipts || []).map(r => r.id || r)).join(', '),
      needsReview: Boolean(row.needs_review),
      reviewNote: row.review_note || '',
      achieved: Boolean(row.achieved),
      evidenceNote: row.evidence_note || ''
    });
    setSources(null);
  };

  const searchSources = async () => {
    try {
      const payload = await api.get(`/deep-assessments/${id}/acceptance/sources`,
        { kind: sourceKind, q: sourceQuery || undefined, offset: 0 });
      setSources(listOf(payload, 'sources', 'items', 'facts', 'receipts'));
    } catch (err) {
      toast.error(errorMessage(err, '搜索可关联来源失败'));
    }
  };

  const save = async () => {
    const split = text => text.split(/[\s,，]+/).map(s => s.trim()).filter(Boolean);
    setSaving(true);
    try {
      await api.put(
        `/deep-assessments/${id}/acceptance/${encodeURIComponent(editing.id ?? editing.number)}`,
        {
          revision: editing.revision,
          fact_ids: split(form.factIds),
          receipt_ids: split(form.receiptIds),
          needs_review: form.needsReview,
          review_note: form.reviewNote.trim()
        });
      if (control && task) {
        const items = rows.map(row => ({
          id: `a${row.number ?? row.id}`,
          text: row.text || row.criterion || row.title || '',
          achieved: row === editing ? form.achieved : Boolean(row.achieved),
          evidenceNote: row === editing ? form.evidenceNote.trim() : (row.evidence_note || '')
        })).filter(item => item.text);
        const result = await control('acceptance-items', { acceptance_items: items });
        if (!result) throw new Error('保存验收达成状态失败');
        onChanged?.();
      }
      toast.success('已保存验收关联与达成状态');
      setEditing(null);
      reload();
    } catch (err) {
      toast.error(isRevisionConflict(err)
        ? '版本冲突：验收行已被修改，已刷新，请重新编辑'
        : errorMessage(err, '保存失败'));
      if (isRevisionConflict(err)) { setEditing(null); reload(); }
    } finally {
      setSaving(false);
    }
  };

  const loadPath = async row => {
    try {
      const payload = await api.get(`/deep-assessments/${id}/evidence-path`,
        { criterion: row.number ?? row.id });
      setDetail({ ...row, evidence_path: payload });
    } catch (err) {
      toast.error(errorMessage(err, '加载证据路径失败'));
    }
  };

  return (
    <Card pad>
      <Toolbar>
        <span className="muted small">
          验收条件与证据关联 · 已达成 {rows.filter(r => r.achieved).length}/{rows.length}
          （未全部达成不能标记完成）
        </span>
        <Toolbar.Spacer />
        {canWrite ? (
          <Button icon="branch" loading={linking} onClick={autoLink}>自动关联证据</Button>
        ) : null}
        <Button icon="refresh" loading={loading} onClick={reload}>刷新</Button>
      </Toolbar>
      <PanelState loading={loading} error={error} empty={!rows.length} onRetry={reload}
        emptyTitle="暂无验收条件" emptyDescription="创建测评时填写的验收条件会出现在这里。">
        <Table sortable={false} rows={rows} rowKey={row => row.id ?? row.number ?? titleOf(row)}
          columns={[
            {
              key: 'number', label: '编号', width: 70, numeric: true,
              sortValue: row => Number(row.number ?? row.id) || 0,
              render: row => displayValue(row.number ?? row.id)
            },
            {
              key: 'criterion', label: '验收条件', ellipsis: true,
              title: row => row.criterion || row.title || row.text || titleOf(row),
              render: row => row.criterion || row.title || row.text || titleOf(row)
            },
            {
              key: 'state', label: '证据状态', width: 130,
              render: row => <AssessmentStatusTag status={row.state || row.status} />
            },
            {
              key: 'achieved', label: '达成', width: 150,
              render: row => (
                <span>
                  <Tag tone={row.achieved ? 'success' : 'neutral'} dot>
                    {row.achieved ? '已达成' : '未达成'}
                  </Tag>
                  {row.evidence_note ? (
                    <span className="muted small ellipsis" style={{ display: 'block' }}
                      title={row.evidence_note}>{row.evidence_note}</span>
                  ) : null}
                </span>
              )
            },
            {
              key: 'facts', label: '关联事实', width: 100, numeric: true,
              sortValue: row => row.facts?.length ?? row.fact_ids?.length ?? 0,
              render: row => {
                const n = row.facts?.length ?? row.fact_ids?.length;
                return n === undefined || n === null ? '—' : formatNumber(n);
              }
            },
            {
              key: 'receipts', label: '关联回执', width: 100, numeric: true,
              sortValue: row => row.receipts?.length ?? row.receipt_ids?.length ?? 0,
              render: row => {
                const n = row.receipts?.length ?? row.receipt_ids?.length;
                return n === undefined || n === null ? '—' : formatNumber(n);
              }
            }
          ]}
          actions={row => (
            <>
              <Button variant="text" size="sm" onClick={() => loadPath(row)}>证据路径</Button>
              {canWrite ? (
                <Button variant="text" size="sm" onClick={() => openEdit(row)}>编辑关联</Button>
              ) : null}
            </>
          )} />
      </PanelState>
      {initialCriterion ? (
        <p className="muted small">深链接指定验收条件：{initialCriterion}</p>
      ) : null}

      <Drawer open={Boolean(editing)} wide title="编辑验收关联"
        onClose={() => setEditing(null)}
        footer={(
          <>
            <Button onClick={() => setEditing(null)}>取消</Button>
            <Button variant="primary" loading={saving} onClick={save}>保存</Button>
          </>
        )}>
        <p style={{ marginTop: 0 }}>
          {editing?.criterion || editing?.title || titleOf(editing || {})}
        </p>
        <Field label="目标达成">
          <Checkbox checked={form.achieved} label="该验收条目已达成"
            onChange={v => setForm({ ...form, achieved: v })} />
        </Field>
        <Field label="证据说明">
          <Textarea rows={2} value={form.evidenceNote}
            placeholder="达成依据：事实/回执/报告位置"
            onChange={e => setForm({ ...form, evidenceNote: e.target.value })} />
        </Field>
        <Field label="关联事实 ID（逗号或空格分隔）">
          <Textarea rows={2} value={form.factIds}
            onChange={e => setForm({ ...form, factIds: e.target.value })} />
        </Field>
        <Field label="关联回执 ID（逗号或空格分隔）">
          <Textarea rows={2} value={form.receiptIds}
            onChange={e => setForm({ ...form, receiptIds: e.target.value })} />
        </Field>
        <Field label="复核">
          <Checkbox checked={form.needsReview} label="需要人工复核"
            onChange={v => setForm({ ...form, needsReview: v })} />
        </Field>
        <Field label="复核备注">
          <Textarea rows={2} value={form.reviewNote}
            onChange={e => setForm({ ...form, reviewNote: e.target.value })} />
        </Field>
        <h4 style={{ margin: '16px 0 8px' }}>搜索可关联来源</h4>
        <Toolbar>
          <Select value={sourceKind} aria-label="来源类型" style={{ width: 130 }}
            options={[{ value: 'fact', label: '事实' }, { value: 'receipt', label: '回执' }]}
            onChange={e => setSourceKind(e.target.value)} />
          <SearchInput value={sourceQuery} placeholder="搜索来源…"
            onChange={setSourceQuery} onSubmit={searchSources} />
          <Button icon="search" onClick={searchSources}>搜索</Button>
        </Toolbar>
        {sources === null ? <p className="muted small">搜索后可点选 ID 加入上方关联。</p>
          : !sources.length ? <Empty title="无匹配来源" />
            : sources.map((source, i) => (
              <div key={source.id || i} style={{
                display: 'flex', gap: 8, alignItems: 'center', padding: '7px 0',
                borderBottom: '1px solid var(--border)', minWidth: 0
              }}>
                <span style={{ flex: 1, minWidth: 0 }} className="ellipsis"
                  title={titleOf(source)}>{titleOf(source)}</span>
                <Button size="sm" onClick={() => {
                  const key = sourceKind === 'fact' ? 'factIds' : 'receiptIds';
                  setForm(prev => ({
                    ...prev,
                    [key]: prev[key] ? `${prev[key]}, ${source.id}` : String(source.id)
                  }));
                }}>加入</Button>
              </div>
            ))}
      </Drawer>
      <DetailDrawer title="验收证据路径" data={detail} onClose={() => setDetail(null)} />
    </Card>
  );
}

/* ================= 证据 ================= */
export function EvidenceTab({ id, initialStepId }) {
  const toast = useToast();
  const [offset, setOffset] = useState(0);
  const [stepId, setStepId] = useState(initialStepId || '');
  const [detail, setDetail] = useState(null);
  const [assetId, setAssetId] = useState('');
  const [assetEvidence, setAssetEvidence] = useState(null);

  const receipts = useLoad(
    () => api.get(`/deep-assessments/${id}/receipts`,
      { offset, step_id: stepId || undefined }),
    [id, offset, stepId]);
  const rows = listOf(receipts.data, 'receipts', 'items');

  const loadAssetEvidence = async kind => {
    if (!assetId.trim()) return;
    const path = kind === 'history' ? 'evidence-history' : 'endpoint-evidence';
    try {
      const payload = await api.get(`/deep-assessments/${id}/${path}`,
        { asset_id: assetId.trim() });
      setAssetEvidence({ kind, payload });
    } catch (err) {
      toast.error(errorMessage(err, '加载资产证据失败'));
    }
  };

  return (
    <div className="grid" style={{ alignContent: 'start' }}>
      <Card title="执行回执" pad>
        <Toolbar>
          <Input value={stepId} placeholder="按步骤 ID 过滤（选填）" style={{ width: 220 }}
            onChange={e => { setStepId(e.target.value); setOffset(0); }} />
          <Toolbar.Spacer />
          <Button icon="refresh" loading={receipts.loading} onClick={receipts.reload}>刷新</Button>
        </Toolbar>
        <PanelState loading={receipts.loading} error={receipts.error} empty={!rows.length}
          onRetry={receipts.reload}
          emptyTitle={stepId ? '没有符合条件的结果' : '暂无执行回执'}
          emptyDescription={stepId
            ? '当前步骤筛选下没有执行回执。'
            : '工具执行产生的证据回执会出现在这里。'}
          emptyAction={stepId ? (
            <Button size="sm" onClick={() => { setStepId(''); setOffset(0); }}>
              清除筛选
            </Button>
          ) : null}>
          <Table sortable={false} rows={rows} rowKey={row => row.id || titleOf(row)}
            columns={[
              { key: 'title', label: '回执', ellipsis: true, title: row => titleOf(row), render: row => titleOf(row) },
              { key: 'tool', label: '工具', width: 140, ellipsis: true, title: row => row.tool_name || row.tool || '', render: row => displayValue(row.tool_name || row.tool) },
              { key: 'status', label: '状态', width: 110, render: row => <AssessmentStatusTag status={row.status || row.state} /> },
              timeCol('created_at', '时间')
            ]}
            actions={row => (
              <>
                <Button variant="text" size="sm" onClick={() => setDetail(row)}>详情</Button>
                <Button variant="text" size="sm"
                  onClick={() => navigate('mcp', { tab: 'evidence', assessment: id })}>
                  证据页
                </Button>
              </>
            )} />
          <Pager offset={offset} pageSize={50} total={receipts.data?.total}
            hasMore={Boolean(receipts.data?.has_more) || rows.length >= 50}
            onOffset={setOffset} />
        </PanelState>
      </Card>

      <Card title="按资产查证据" pad>
        <Toolbar>
          <Input value={assetId} placeholder="资产 ID" style={{ width: 240 }}
            onChange={e => setAssetId(e.target.value)} />
          <Button disabled={!assetId.trim()} onClick={() => loadAssetEvidence('endpoint')}>
            端点证据
          </Button>
          <Button disabled={!assetId.trim()} onClick={() => loadAssetEvidence('history')}>
            证据历史
          </Button>
        </Toolbar>
        {assetEvidence ? (
          <JsonView value={assetEvidence.payload} maxHeight={360} />
        ) : (
          <p className="muted small" style={{ margin: 0 }}>
            输入资产 ID 后可查看该资产的端点证据与历史证据，查询结果将显示在此。
          </p>
        )}
      </Card>
      <DetailDrawer title={detail ? titleOf(detail) : '回执详情'} data={detail}
        onClose={() => setDetail(null)} />
    </div>
  );
}

/* ================= 报告 ================= */
export function ReportTab({ id, task }) {
  const toast = useToast();
  const [lang, setLang] = useState(task?.language || 'zh-CN');
  const [downloading, setDownloading] = useState(false);
  const { data, loading, error, reload } = useLoad(
    () => api.get(`/deep-assessments/${id}/report`, { lang }), [id, lang]);
  const markdown = typeof data === 'string' ? data
    : data?.markdown || data?.content || data?.report || '';

  const download = async () => {
    setDownloading(true);
    try {
      await downloadFile(`/deep-assessments/${id}/report`,
        { query: { lang }, filename: `deep-assessment-${id}.md` });
      toast.success('已开始下载报告');
    } catch (err) {
      toast.error(errorMessage(err, '下载报告失败'));
    } finally {
      setDownloading(false);
    }
  };
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(markdown);
      toast.success('已复制报告 Markdown');
    } catch {
      toast.error('复制失败，请手动选择文本');
    }
  };

  return (
    <Card pad>
      <Toolbar>
        <Select value={lang} aria-label="报告语言" style={{ width: 150 }}
          options={[{ value: 'zh-CN', label: '简体中文' },
            { value: 'en-US', label: 'English' }]}
          onChange={e => setLang(e.target.value)} />
        <Toolbar.Spacer />
        <Button icon="copy" disabled={!markdown} onClick={copy}>复制 Markdown</Button>
        <Button icon="download" loading={downloading} onClick={download}>下载报告</Button>
        <Button icon="refresh" loading={loading} onClick={reload}>刷新</Button>
      </Toolbar>
      <PanelState loading={loading} error={error} empty={!markdown} onRetry={reload}
        emptyTitle="暂无报告内容"
        emptyDescription="测评完成或产生阶段成果后，这里会展示报告预览。">
        <div style={{ minWidth: 0, overflowWrap: 'anywhere' }}>
          <MarkdownView source={markdown} />
        </div>
      </PanelState>
    </Card>
  );
}
