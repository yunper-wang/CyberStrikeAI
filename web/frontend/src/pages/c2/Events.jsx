import { useCallback, useEffect, useRef, useState } from 'react';
import {
  Button, Card, Confirm, Drawer, ErrorState, Input, JsonView, Pagination,
  Select, Stat, Switch, Table, Tag, Toolbar, useToast
} from '../../components/ui.jsx';
import { errorMessage } from '../../lib/http.js';
import { formatTime } from '../../lib/format.js';
import {
  EVENT_CATEGORIES, EVENT_LEVELS, TIME_PRESETS, deleteEvents,
  eventCategoryLabel, eventLevelMeta, listEvents, presetToSince, streamEvents
} from './api.js';

/**
 * C2 事件：分页列表（级别/类别/会话/时间窗筛选）+ SSE 实时流。
 * SSE 收到事件后防抖刷新列表并在顶部提示新事件数；断线退避重连见 api.streamEvents。
 */

const STREAM_META = {
  connecting: { label: '实时流连接中', tone: 'info' },
  live: { label: '实时流已连接', tone: 'success' },
  reconnecting: { label: '实时流重连中', tone: 'warning' },
  stopped: { label: '实时流已停止', tone: 'danger' },
  off: { label: '实时流已关闭', tone: 'neutral' }
};

export default function EventsPanel({ canDelete }) {
  const toast = useToast();
  const [rows, setRows] = useState([]);
  const [total, setTotal] = useState(0);
  const [counts, setCounts] = useState({});
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState(null);
  const [page, setPage] = useState(1);
  const [pageSize, setPageSize] = useState(20);
  const [level, setLevel] = useState('');
  const [category, setCategory] = useState('');
  const [preset, setPreset] = useState('24h');
  const [sessionInput, setSessionInput] = useState('');
  const [sessionFilter, setSessionFilter] = useState('');
  const [selected, setSelected] = useState(() => new Set());
  const [detail, setDetail] = useState(null);
  const [confirmDelete, setConfirmDelete] = useState(null); // ids[]
  const [deleting, setDeleting] = useState(false);
  const [streamOn, setStreamOn] = useState(true);
  const [streamState, setStreamState] = useState('connecting');
  const [liveCount, setLiveCount] = useState(0);
  const reloadTimerRef = useRef(null);

  const load = useCallback(async silent => {
    if (!silent) setLoading(true);
    try {
      const payload = await listEvents({
        page,
        page_size: pageSize,
        level: level || undefined,
        category: category || undefined,
        session_id: sessionFilter || undefined,
        since: presetToSince(preset)
      });
      const list = Array.isArray(payload?.events) ? payload.events : [];
      setRows(list);
      setTotal(Number(payload?.total ?? list.length));
      setCounts(payload?.level_counts || {});
      setError(null);
    } catch (err) {
      if (!silent) setError(err);
    } finally {
      if (!silent) setLoading(false);
    }
  }, [page, pageSize, level, category, sessionFilter, preset]);

  useEffect(() => { load(false); }, [load]);
  useEffect(() => { setSelected(new Set()); }, [page, level, category, sessionFilter, preset]);

  /* 5s 轮询兜底 + SSE 实时推送（收到事件 250ms 防抖刷新） */
  useEffect(() => {
    const timer = setInterval(() => { if (!document.hidden) load(true); }, 5000); // BUG-44
    return () => clearInterval(timer);
  }, [load]);

  useEffect(() => {
    if (!streamOn) { setStreamState('off'); return undefined; }
    const stop = streamEvents({
      onEvent: () => {
        setLiveCount(n => n + 1);
        if (reloadTimerRef.current) clearTimeout(reloadTimerRef.current);
        reloadTimerRef.current = setTimeout(() => load(true), 250);
      },
      onState: setStreamState,
      onError: err => {
        if (err?.status >= 400 && err?.status < 500) {
          toast.error(`事件实时流不可用：${errorMessage(err)}（列表仍可手动刷新）`);
        }
      }
    });
    return () => {
      stop();
      if (reloadTimerRef.current) clearTimeout(reloadTimerRef.current);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [streamOn, load]);

  const remove = async () => {
    const ids = confirmDelete;
    setDeleting(true);
    try {
      const result = await deleteEvents(ids);
      toast.success(`已删除 ${result?.deleted ?? ids.length} 条事件`);
      setSelected(prev => new Set([...prev].filter(id => !ids.includes(id))));
      setConfirmDelete(null);
      load(false);
    } catch (err) {
      toast.error(errorMessage(err, '删除失败'));
    } finally { setDeleting(false); }
  };

  const streamMeta = STREAM_META[streamState] || STREAM_META.off;

  return (
    <div>
      <div className="grid grid-stats">
        <Stat label="当前筛选" value={total} icon="bolt" />
        <Stat label="信息" value={counts.info || 0} icon="info" />
        <Stat label="警告" value={counts.warn || 0} icon="alert"
          tone={counts.warn ? 'warning' : undefined} />
        <Stat label="严重" value={counts.critical || 0} icon="alert"
          tone={counts.critical ? 'danger' : undefined} />
      </div>

      <Card>
        <div>
          <Toolbar>
            <Select value={level} placeholder="全部级别" style={{ width: 130 }}
              aria-label="按事件级别筛选"
              options={EVENT_LEVELS.map(o => ({ value: o.value, label: o.label }))}
              onChange={e => { setLevel(e.target.value); setPage(1); }} />
            <Select value={category} placeholder="全部类别" style={{ width: 130 }}
              aria-label="按事件类别筛选"
              options={EVENT_CATEGORIES}
              onChange={e => { setCategory(e.target.value); setPage(1); }} />
            <Select value={preset} style={{ width: 140 }} aria-label="按时间范围筛选"
              options={TIME_PRESETS.map(p => ({ value: p.value, label: p.label }))}
              onChange={e => { setPreset(e.target.value); setPage(1); }} />
            <span style={{ display: 'flex', gap: 6 }}>
              <Input value={sessionInput} placeholder="会话 ID" style={{ width: 180 }}
                aria-label="按会话 ID 筛选"
                onChange={e => setSessionInput(e.target.value)}
                onKeyDown={e => {
                  if (e.key === 'Enter') { setSessionFilter(sessionInput.trim()); setPage(1); }
                }} />
              <Button icon="search" onClick={() => { setSessionFilter(sessionInput.trim()); setPage(1); }}>
                筛选
              </Button>
            </span>
            <Toolbar.Spacer />
            <Tag tone={streamMeta.tone} dot>{streamMeta.label}</Tag>
            {liveCount > 0 ? <Tag tone="brand">实时收到 {liveCount} 条</Tag> : null}
            <Switch checked={streamOn} onChange={setStreamOn} label="实时流" />
            {canDelete && selected.size > 0 ? (
              <Button variant="danger" icon="trash"
                onClick={() => setConfirmDelete([...selected])}>
                批量删除（{selected.size}）
              </Button>
            ) : null}
            <Button icon="refresh" loading={loading} onClick={() => load(false)}>刷新</Button>
          </Toolbar>
        </div>

        {error && !loading ? <ErrorState error={error} onRetry={() => load(false)} /> : (
          <>
            <Table loading={loading}
              columns={[
                {
                  key: 'level', label: '级别', width: 90,
                  render: row => {
                    const meta = eventLevelMeta(row.level);
                    return <Tag tone={meta.tone} dot>{meta.label}</Tag>;
                  }
                },
                {
                  key: 'category', label: '类别', width: 110,
                  render: row => eventCategoryLabel(row.category)
                },
                { key: 'message', label: '消息', ellipsis: true },
                {
                  key: 'sessionId', label: '会话', width: 150,
                  render: row => <span className="mono">{row.sessionId || '—'}</span>
                },
                {
                  key: 'taskId', label: '任务', width: 150,
                  render: row => <span className="mono">{row.taskId || '—'}</span>
                },
                {
                  key: 'createdAt', label: '时间', width: 170,
                  render: row => formatTime(row.createdAt, { seconds: true })
                }
              ]}
              rows={rows} rowKey={row => row.id}
              emptyTitle="暂无事件" emptyDescription="当前筛选条件下没有事件记录。"
              selection={canDelete ? {
                selected,
                onToggle: (row, checked) => setSelected(prev => {
                  const next = new Set(prev);
                  if (checked) next.add(row.id); else next.delete(row.id);
                  return next;
                }),
                onToggleAll: checked =>
                  setSelected(checked ? new Set(rows.map(r => r.id)) : new Set())
              } : undefined}
              actions={row => (
                <>
                  <Button variant="text" size="sm" onClick={() => setDetail(row)}>详情</Button>
                  {canDelete ? (
                    <Button variant="text" size="sm" className="danger"
                      onClick={() => setConfirmDelete([row.id])}>删除</Button>
                  ) : null}
                </>
              )} />
            <Pagination page={page} pageSize={pageSize} total={total}
              onPage={setPage}
              onPageSize={size => { setPageSize(size); setPage(1); }} />
          </>
        )}
      </Card>

      <Drawer open={Boolean(detail)} title="事件详情" onClose={() => setDetail(null)}>
        {detail ? (
          <>
            <dl className="kv">
              <div style={{ display: 'contents' }}>
                <dt>级别</dt>
                <dd><Tag tone={eventLevelMeta(detail.level).tone} dot>
                  {eventLevelMeta(detail.level).label}</Tag></dd>
              </div>
              <div style={{ display: 'contents' }}>
                <dt>类别</dt><dd>{eventCategoryLabel(detail.category)}</dd>
              </div>
              <div style={{ display: 'contents' }}>
                <dt>消息</dt><dd>{detail.message || '—'}</dd>
              </div>
              <div style={{ display: 'contents' }}>
                <dt>时间</dt><dd>{formatTime(detail.createdAt, { seconds: true })}</dd>
              </div>
            </dl>
            <div style={{ marginTop: 20 }}>
              <h4 style={{ marginBottom: 8 }}>原始数据</h4>
              <JsonView value={detail} />
            </div>
          </>
        ) : null}
      </Drawer>

      <Confirm open={Boolean(confirmDelete)} title="删除事件" danger confirmLabel="删除"
        loading={deleting}
        message={`确定删除选中的 ${confirmDelete?.length || 0} 条事件吗？此操作不可恢复。`}
        onConfirm={remove} onCancel={() => setConfirmDelete(null)} />
    </div>
  );
}
