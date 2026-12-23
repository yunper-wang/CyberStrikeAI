import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Alert, Button, Card, Checkbox, Confirm, Drawer, Empty, ErrorState, Field,
  Input, JsonView, SearchInput, Select, SkeletonRows, Switch, Table, Tabs,
  Tag, Textarea, Toolbar, useToast
} from '../../components/ui.jsx';
import { api, errorMessage } from '../../lib/http.js';
import { formatBytes, formatDuration, formatRelative, formatTime } from '../../lib/format.js';
import Terminal from './Terminal.jsx';
import {
  SESSION_STATUSES, createSessionTask, createTask, deleteSession,
  deleteSessions, downloadTaskResult, getSession, listListeners, listSessions,
  pollTask, sessionStatusMeta, setSessionNote, setSessionSleep,
  taskStatusMeta, uploadSessionFile
} from './api.js';

/**
 * C2 会话：左列表（筛选 + 10s 自动刷新）+ 右详情（终端/文件/任务/信息）。
 * 终端发命令 = 创建 shell 任务后轮询结果（盘点 §6.2，无 WebSocket）。
 * 深链接 id 由父级 query 传入。
 */

function joinRemote(base, name) {
  if (!base || base === '.') return name;
  const sep = base.includes('\\') && !base.includes('/') ? '\\' : '/';
  return base.endsWith(sep) ? `${base}${name}` : `${base}${sep}${name}`;
}
function remoteParent(path) {
  const trimmed = String(path || '.').replace(/[/\\]+$/, '');
  if (!trimmed || trimmed === '.') return '.';
  const idx = Math.max(trimmed.lastIndexOf('/'), trimmed.lastIndexOf('\\'));
  if (idx < 0) return '.';
  if (idx === 0) return trimmed[0];
  return trimmed.slice(0, idx) || '.';
}

/** 解析 ls 任务结果文本（Unix/Windows 常见形态），解析不到返回空并由调用方展示原文。 */
function parseRemoteListing(text) {
  const items = [];
  for (const rawLine of String(text || '').split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || /^total\s+\d+$/i.test(line)) continue;
    const unix = /^([dlbcps-][rwxstST-]{9})[.+@]?\s+\d+\s+\S+\s+\S+\s+(\d+)\s+\S+\s+\d+\s+[\d:]+\s+(.+)$/.exec(line);
    if (unix) {
      const name = unix[3].split(' -> ')[0].trim();
      if (name !== '.' && name !== '..') {
        items.push({ name, isDir: unix[1].startsWith('d'), size: unix[1].startsWith('d') ? '' : unix[2] });
      }
      continue;
    }
    const win = /^(?:\d{4}[/-]\d{1,2}[/-]\d{1,2}\s+\d{1,2}:\d{2}(?::\d{2})?\s+)?(<DIR>|<JUNCTION>|<SYMLINKD>|[\d,]+)\s+(.+)$/i.exec(line);
    if (win && /<|^\d/.test(win[1])) {
      const name = win[2].trim();
      if (name !== '.' && name !== '..') {
        const isDir = /^</.test(win[1]);
        items.push({ name, isDir, size: isDir ? '' : win[1].replace(/,/g, '') });
      }
      continue;
    }
    if (!/\s{2,}/.test(line) && line.length < 300) {
      const isDir = line.endsWith('/') || line.endsWith('\\');
      const name = line.replace(/[/\\]+$/, '');
      if (name && name !== '.' && name !== '..') items.push({ name, isDir, size: '' });
    }
  }
  return items;
}

export default function SessionsPanel({ selectedId, onSelect, canWrite, canDelete }) {
  const toast = useToast();
  const [sessions, setSessions] = useState([]);
  const [listeners, setListeners] = useState([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState(null);
  const [status, setStatus] = useState('');
  const [listenerId, setListenerId] = useState('');
  const [keyword, setKeyword] = useState('');
  const [appliedKeyword, setAppliedKeyword] = useState('');
  const [suspicious, setSuspicious] = useState(false);
  const [autoRefresh, setAutoRefresh] = useState(true);
  const [confirmBatch, setConfirmBatch] = useState(null); // 锁定的 id 集合
  const [batchDeleting, setBatchDeleting] = useState(false);

  const load = useCallback(async silent => {
    if (!silent) setLoading(true);
    try {
      const query = {
        status: status || undefined,
        listener_id: listenerId || undefined,
        search: appliedKeyword || undefined,
        suspicious: suspicious ? '1' : undefined,
        limit: 200
      };
      const [sessionPayload, listenerPayload] = await Promise.all([
        listSessions(query),
        listListeners().catch(() => ({ listeners: [] }))
      ]);
      setSessions(Array.isArray(sessionPayload?.sessions) ? sessionPayload.sessions : []);
      setListeners(Array.isArray(listenerPayload?.listeners) ? listenerPayload.listeners : []);
      setError(null);
    } catch (err) {
      if (!silent) setError(err);
    } finally {
      if (!silent) setLoading(false);
    }
  }, [status, listenerId, appliedKeyword, suspicious]);

  useEffect(() => { load(false); }, [load]);
  useEffect(() => {
    if (!autoRefresh) return undefined;
    const timer = setInterval(() => { if (!document.hidden) load(true); }, 10000); // BUG-44
    return () => clearInterval(timer);
  }, [autoRefresh, load]);

  const selected = useMemo(
    () => sessions.find(item => String(item.id) === String(selectedId)) || null,
    [sessions, selectedId]
  );

  const removeFiltered = async () => {
    const ids = confirmBatch || [];
    setBatchDeleting(true);
    try {
      const result = await deleteSessions(ids);
      toast.success(`已删除 ${result?.deleted ?? ids.length} 个会话`);
      setConfirmBatch(null);
      onSelect('');
      load(false);
    } catch (err) {
      toast.error(errorMessage(err, '批量删除失败'));
    } finally { setBatchDeleting(false); }
  };

  return (
    <div>
      <style>{`
        .c2s-layout{display:grid;grid-template-columns:minmax(280px,360px) minmax(0,1fr);gap:0;align-items:stretch}
        .c2s-item{display:block;width:100%;text-align:left;border:0;border-bottom:1px solid var(--hairline-2);background:transparent;padding:12px 10px;border-radius:var(--radius-sm);color:var(--text);font:inherit;cursor:pointer}
        .c2s-item:hover{background:var(--surface-2)}
        .c2s-item.active{background:var(--surface-hover)}
        @media (max-width:900px){.c2s-layout{grid-template-columns:minmax(0,1fr)}}
      `}</style>
      <div className="c2s-layout">
        <Card title={`会话列表（${sessions.length}）`} extra={(
          <Switch checked={autoRefresh} onChange={setAutoRefresh} label="自动刷新" />
        )} style={{ display: 'flex', flexDirection: 'column', minHeight: 540 }}>
          <div className="pgb-filters" style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
            <SearchInput value={keyword} placeholder="搜索主机 / 用户 / IP…"
              ariaLabel="搜索会话"
              onChange={setKeyword}
              onSubmit={v => setAppliedKeyword(v.trim())} />
            <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
              <Select value={status} placeholder="全部状态" style={{ flex: '1 1 120px' }}
                aria-label="按会话状态筛选"
                options={SESSION_STATUSES.map(o => ({ value: o.value, label: o.label }))}
                onChange={e => setStatus(e.target.value)} />
              <Select value={listenerId} placeholder="全部监听器" style={{ flex: '1 1 140px' }}
                aria-label="按监听器筛选"
                options={listeners.map(l => ({ value: l.id, label: l.name || l.id }))}
                onChange={e => setListenerId(e.target.value)} />
            </div>
            <Toolbar>
              <Checkbox checked={suspicious} onChange={setSuspicious} label="仅可疑会话" />
              <Toolbar.Spacer />
              <Button size="sm" icon="refresh" loading={loading} onClick={() => load(false)}>刷新</Button>
              <Button size="sm" icon="trash" className="danger"
                disabled={!canDelete || !sessions.length}
                onClick={() => setConfirmBatch(sessions.map(item => item.id))}>
                删除筛选结果（前 {sessions.length} 条）
              </Button>
            </Toolbar>
          </div>
          <div style={{ flex: 1, overflowY: 'auto', marginTop: 6 }}>
            {error ? <ErrorState error={error} onRetry={() => load(false)} />
              : loading && !sessions.length ? <SkeletonRows rows={6} />
                : sessions.length === 0 ? (
                  <Empty title="暂无会话"
                    description="没有符合筛选条件的上线会话；确认监听器已启动且载荷已回连。" />
                ) : sessions.map(session => {
                  const meta = sessionStatusMeta(session.status);
                  return (
                    <button key={session.id} type="button"
                      aria-current={String(session.id) === String(selectedId) ? 'true' : undefined}
                      className={`c2s-item${String(session.id) === String(selectedId) ? ' active' : ''}`}
                      onClick={() => onSelect(session.id)}>
                      <span style={{ display: 'flex', gap: 8, alignItems: 'center' }}>
                        <strong className="ellipsis" style={{ flex: 1, minWidth: 0 }}
                          title={session.hostname || undefined}>
                          {session.hostname || '未知主机'}
                        </strong>
                        <Tag tone={meta.tone} dot>{meta.label}</Tag>
                        {session.isAdmin ? <Tag tone="danger">ROOT</Tag> : null}
                      </span>
                      <span className="muted small" style={{ display: 'block', marginTop: 3 }}>
                        {session.username || '—'} · {session.os || '—'}/{session.arch || '—'}
                      </span>
                      <span className="muted small" style={{ display: 'flex', gap: 8, marginTop: 2 }}>
                        <span className="mono">{session.internalIp || session.externalIp || '—'}</span>
                        <span title={formatTime(session.lastCheckIn, { seconds: true })}>
                          {formatRelative(session.lastCheckIn)}
                        </span>
                      </span>
                    </button>
                  );
                })}
          </div>
        </Card>

        <Card style={{ display: 'flex', flexDirection: 'column', minHeight: 540, minWidth: 0 }}>
          {!selected ? (
            <Empty title="选择会话"
              description="在左侧列表中点击一个会话，查看终端、文件与任务详情。" />
          ) : (
            <SessionDetail key={selected.id} session={selected}
              canWrite={canWrite} canDelete={canDelete}
              onChanged={() => load(true)}
              onDeleted={() => { onSelect(''); load(false); }} />
          )}
        </Card>
      </div>

      <Confirm open={Boolean(confirmBatch)} title="删除筛选结果" danger
        confirmLabel={`删除前 ${confirmBatch?.length || 0} 条`} loading={batchDeleting}
        message={`将删除确认时锁定的 ${confirmBatch?.length || 0} 个会话（列表最多加载前 200 条，筛选结果超过 200 条时其余不会被删除）。此操作不可恢复。`}
        onConfirm={removeFiltered} onCancel={() => setConfirmBatch(null)} />
    </div>
  );
}

function SessionDetail({ session, canWrite, canDelete, onChanged, onDeleted }) {
  const toast = useToast();
  const [detail, setDetail] = useState(session);
  const [tab, setTab] = useState('terminal');
  const [sleepForm, setSleepForm] = useState(null);
  const [noteForm, setNoteForm] = useState(null);
  const [saving, setSaving] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [formTouched, setFormTouched] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [history, setHistory] = useState([]);

  const detailSeqRef = useRef(0);
  const [detailDegraded, setDetailDegraded] = useState(false);
  const loadDetail = useCallback(async () => {
    const seq = ++detailSeqRef.current; // BUG-23
    const sid = session.id;
    try {
      const payload = await getSession(sid);
      if (seq !== detailSeqRef.current) return;
      const inner = payload?.session || payload;
      if (inner && typeof inner === 'object') setDetail({ ...session, ...inner });
      setDetailDegraded(false);
    } catch {
      if (seq === detailSeqRef.current) setDetailDegraded(true); // BUG-35
    }
  }, [session]);

  useEffect(() => { loadDetail(); }, [loadDetail]);

  const meta = sessionStatusMeta(detail.status);

  const sleepError = sleepForm
    && (!Number.isInteger(Number(sleepForm.sleepSeconds))
      || Number(sleepForm.sleepSeconds) < 1 || sleepForm.sleepSeconds === '')
    ? 'Sleep 须为不小于 1 的整数秒，不会自动改成默认值。' : '';
  const jitterError = sleepForm
    && (!Number.isInteger(Number(sleepForm.jitterPercent))
      || Number(sleepForm.jitterPercent) < 0 || Number(sleepForm.jitterPercent) > 100
      || sleepForm.jitterPercent === '')
    ? 'Jitter 须为 0–100 的整数百分比。' : '';
  const noteError = noteForm && String(noteForm.note || '').trim().length > 2000
    ? '备注不能超过 2000 字。' : '';

  const submitSleep = async () => {
    setFormTouched(true);
    if (sleepError || jitterError) {
      requestAnimationFrame(() =>
        document.querySelector('[aria-invalid="true"]')?.focus?.());
      return;
    }
    const sleepSeconds = Number(sleepForm.sleepSeconds);
    const jitterPercent = Number(sleepForm.jitterPercent);
    setSaving(true);
    try {
      await setSessionSleep(detail.id, sleepSeconds, jitterPercent);
      toast.success('心跳配置已保存');
      setSleepForm(null);
      loadDetail();
      onChanged();
    } catch (err) {
      toast.error(errorMessage(err, '保存失败'));
    } finally {
      setSaving(false);
    }
  };

  const submitNote = async () => {
    setFormTouched(true);
    const note = String(noteForm.note || '').trim();
    if (noteError) {
      requestAnimationFrame(() =>
        document.querySelector('[aria-invalid="true"]')?.focus?.());
      return;
    }
    setSaving(true);
    try {
      await setSessionNote(detail.id, note);
      toast.success('备注已保存');
      setNoteForm(null);
      loadDetail();
      onChanged();
    } catch (err) {
      toast.error(errorMessage(err, '保存失败'));
    } finally {
      setSaving(false);
    }
  };

  const remove = async () => {
    setDeleting(true);
    try {
      await deleteSession(detail.id);
      toast.success('会话已删除');
      setConfirmDelete(false);
      onDeleted();
    } catch (err) {
      toast.error(errorMessage(err, '删除失败'));
    } finally { setDeleting(false); }
  };

  const execute = async command => {
    const created = await createSessionTask(detail.id, {
      task_type: 'shell',
      payload: { command, timeout_seconds: 60 }
    });
    const taskId = created?.task?.id || created?.id;
    if (!taskId) throw new Error('任务创建响应缺少任务 ID');
    if (created?.task?.status === 'pending_approval') {
      return { ok: false, error: '任务待人机协同审批，批准后将在任务页签中执行' };
    }
    const task = await pollTask(taskId);
    if (!task) return { ok: false, error: '等待任务结果超时，可在任务页签查看' };
    if (!['success', 'failed', 'cancelled'].includes(task.status)) {
      return { ok: false, error: `任务仍在${taskStatusMeta(task.status).label}，可在任务页签查看结果` };
    }
    return {
      ok: task.status === 'success',
      output: task.resultText || '',
      error: task.error || (task.status === 'cancelled' ? '任务已取消' : '')
    };
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', flex: 1, minHeight: 0, paddingTop: 2 }}>
      {detailDegraded ? <Alert tone="warning">会话详情加载失败，以下为列表行数据（可能不完整）。</Alert> : null}
      <Toolbar>
        <strong className="ellipsis" style={{ maxWidth: 360 }}>{detail.hostname || '未知主机'}</strong>
        <Tag tone={meta.tone} dot>{meta.label}</Tag>
        {detail.isAdmin ? <Tag tone="danger">ROOT</Tag> : null}
        <span className="muted small">
          sleep {detail.sleepSeconds || 0}s ± {detail.jitterPercent || 0}%
        </span>
        <Toolbar.Spacer />
        <Button size="sm" icon="clock" disabled={!canWrite}
          onClick={() => {
            setFormTouched(false);
            setSleepForm({
              sleepSeconds: detail.sleepSeconds ?? '',
              jitterPercent: detail.jitterPercent ?? ''
            });
          }}>心跳配置</Button>
        <Button size="sm" icon="edit" disabled={!canWrite}
          onClick={() => { setFormTouched(false); setNoteForm({ note: detail.note || '' }); }}>备注</Button>
        <Button size="sm" icon="trash" className="danger" disabled={!canDelete}
          onClick={() => setConfirmDelete(true)}>删除会话</Button>
      </Toolbar>
      <Tabs tabs={[
        { key: 'terminal', label: '终端' },
        { key: 'files', label: '文件' },
        { key: 'tasks', label: '任务' },
        { key: 'info', label: '信息' }
      ]} value={tab} onChange={setTab} />

      {tab === 'terminal' ? (
        <Terminal
          connectionState={detail.status === 'active' ? 'online'
            : ['dead', 'killed'].includes(detail.status) ? 'offline' : 'unknown'}
          connectionLabel={meta.label}
          lastActivityAt={detail.lastCheckIn || detail.last_check_in}
          prompt={`${detail.username || 'beacon'}@${detail.hostname || 'host'}>`}
          disabled={!canWrite}
          disabledHint="当前账号没有下发任务的权限（c2:write）"
          history={history}
          onCommand={cmd => setHistory(prev =>
            (prev[prev.length - 1] === cmd ? prev : [...prev, cmd].slice(-200)))}
          welcome="命令将作为 shell 任务下发并等待回连结果（逐条执行）"
          onExecute={execute} />
      ) : null}
      {tab === 'files' ? <SessionFiles session={detail} canWrite={canWrite} /> : null}
      {tab === 'tasks' ? <SessionTasks session={detail} /> : null}
      {tab === 'info' ? <SessionInfo session={detail} /> : null}

      <Drawer open={Boolean(sleepForm)} title="心跳配置" onClose={() => setSleepForm(null)}
        footer={(
          <>
            <Button onClick={() => setSleepForm(null)} disabled={saving}>取消</Button>
            <Button variant="primary" loading={saving} onClick={submitSleep}>保存</Button>
          </>
        )}>
        <p className="muted small" style={{ marginBottom: 14 }}>
          保存后将写入服务端并下发 sleep 任务，下次回连生效。
        </p>
        <Field label="Sleep（秒）" required hint="不小于 1 的整数；服务端未返回时请手动填写，不会默认填 5。"
          error={formTouched ? sleepError || undefined : undefined}>
          <Input type="number" min="1" step="1" value={sleepForm?.sleepSeconds ?? ''}
            invalid={Boolean(formTouched && sleepError)}
            onBlur={() => setFormTouched(true)}
            onChange={e => setSleepForm(f => ({ ...f, sleepSeconds: e.target.value }))} />
        </Field>
        <Field label="Jitter（%）" required hint="0–100"
          error={formTouched ? jitterError || undefined : undefined}>
          <Input type="number" min="0" max="100" step="1" value={sleepForm?.jitterPercent ?? ''}
            invalid={Boolean(formTouched && jitterError)}
            onBlur={() => setFormTouched(true)}
            onChange={e => setSleepForm(f => ({ ...f, jitterPercent: e.target.value }))} />
        </Field>
      </Drawer>

      <Drawer open={Boolean(noteForm)} title="会话备注" onClose={() => setNoteForm(null)}
        footer={(
          <>
            <Button onClick={() => setNoteForm(null)} disabled={saving}>取消</Button>
            <Button variant="primary" loading={saving} onClick={submitNote}>保存</Button>
          </>
        )}>
        <Field label="备注" hint="最多 2000 字"
          error={formTouched ? noteError || undefined : undefined}>
          <Textarea rows={6} value={noteForm?.note || ''} placeholder="添加备注，便于识别该会话…"
            invalid={Boolean(formTouched && noteError)}
            onBlur={() => setFormTouched(true)}
            onChange={e => setNoteForm({ note: e.target.value })} />
        </Field>
      </Drawer>

      <Confirm open={confirmDelete} title="删除会话" danger confirmLabel="删除"
        loading={deleting}
        message={`确定删除会话 ${detail.hostname || detail.id} 吗？此操作不可恢复。`}
        onConfirm={remove} onCancel={() => setConfirmDelete(false)} />
    </div>
  );
}

function SessionFiles({ session, canWrite }) {
  const toast = useToast();
  const [path, setPath] = useState('.');
  const [pathInput, setPathInput] = useState('.');
  const [items, setItems] = useState([]);
  const [raw, setRaw] = useState('');
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState(null);
  const [uploading, setUploading] = useState(false);
  const fileInputRef = useRef(null);

  const runTask = async (taskType, payload) => {
    const created = await createTask({ session_id: session.id, task_type: taskType, payload });
    const taskId = created?.task?.id || created?.id;
    if (!taskId) throw new Error('任务创建响应缺少任务 ID');
    if (created?.task?.status === 'pending_approval') {
      throw new Error('任务待人机协同审批');
    }
    const task = await pollTask(taskId);
    if (!task || task.status !== 'success') {
      throw new Error(task?.error || '任务执行失败或等待超时');
    }
    return task;
  };

  const load = useCallback(async target => {
    if (!canWrite) return;
    const dest = String(target ?? '.').trim() || '.';
    setLoading(true);
    setError(null);
    try {
      const task = await runTask('ls', { path: dest });
      setRaw(task.resultText || '');
      setItems(parseRemoteListing(task.resultText || ''));
      setPath(dest);
      setPathInput(dest);
    } catch (err) {
      setError(err);
    } finally {
      setLoading(false);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [session.id, canWrite]);

  useEffect(() => { load('.'); }, [load]);

  if (!canWrite) {
    return <Alert tone="warning">浏览远端文件需要下发 ls 任务，当前账号没有 c2:write 权限。</Alert>;
  }

  const download = async item => {
    try {
      const task = await runTask('download', { path: joinRemote(path, item.name) });
      await downloadTaskResult(task.id, item.name);
      toast.success('下载成功');
    } catch (err) {
      toast.error(errorMessage(err, '下载失败'));
    }
  };

  const onUploadPicked = async event => {
    const file = event.target.files?.[0];
    event.target.value = '';
    if (!file) return;
    const remote = joinRemote(path, file.name);
    setUploading(true);
    try {
      const staged = await uploadSessionFile(session.id, remote, file);
      const fileId = staged?.file_id;
      if (!fileId) throw new Error('上传暂存响应缺少 file_id');
      await runTask('upload', { remote_path: remote, file_id: fileId });
      toast.success('上传成功');
      load(path);
    } catch (err) {
      toast.error(errorMessage(err, '上传失败'));
    } finally {
      setUploading(false);
    }
  };

  return (
    <div>
      <Toolbar>
        <Button size="sm" icon="chevronLeft" disabled={loading}
          onClick={() => load(remoteParent(path))}>上级目录</Button>
        <Button size="sm" icon="refresh" loading={loading} onClick={() => load(path)}>刷新</Button>
        <span style={{ display: 'flex', gap: 6, flex: '1 1 240px', minWidth: 180 }}>
          <Input value={pathInput} placeholder="远端路径" aria-label="远端路径"
            onChange={e => setPathInput(e.target.value)}
            onKeyDown={e => { if (e.key === 'Enter') load(pathInput); }} />
          <Button size="sm" icon="search" onClick={() => load(pathInput)}>跳转</Button>
        </span>
        <Toolbar.Spacer />
        <Button size="sm" icon="upload" loading={uploading}
          onClick={() => fileInputRef.current?.click()}>上传文件</Button>
        <input ref={fileInputRef} type="file" hidden onChange={onUploadPicked} />
      </Toolbar>
      <p className="muted small" style={{ marginBottom: 10 }}>
        当前目录：<span className="mono">{path}</span>（经 ls/download/upload 任务读写）
      </p>
      {error ? <ErrorState error={error} onRetry={() => load(path)} />
        : loading && !items.length ? <SkeletonRows rows={6} />
          : items.length ? (
            <Table
              columns={[
                {
                  key: 'name', label: '名称', ellipsis: true,
                  render: row => (
                    <Button variant="text" size="sm"
                      onClick={() => (row.isDir ? load(joinRemote(path, row.name)) : download(row))}>
                      <span className="mono">{row.name}{row.isDir ? '/' : ''}</span>
                    </Button>
                  )
                },
                {
                  key: 'type', label: '类型', width: 90,
                  render: row => <Tag tone={row.isDir ? 'info' : 'neutral'}>{row.isDir ? '目录' : '文件'}</Tag>
                },
                {
                  key: 'size', label: '大小', width: 110,
                  render: row => (row.size === '' ? '—' : formatBytes(Number(row.size)))
                }
              ]}
              rows={items} rowKey={row => row.name} emptyTitle="此目录为空" actionsWidth={110}
              actions={row => (row.isDir
                ? <Button variant="text" size="sm" onClick={() => load(joinRemote(path, row.name))}>打开</Button>
                : <Button variant="text" size="sm" icon="download" onClick={() => download(row)}>下载</Button>)} />
          ) : raw.trim() ? (
            <>
              <Alert tone="warning">未能解析目录列表结构，以下为 ls 任务原始输出。</Alert>
              <pre className="code-block">{raw}</pre>
            </>
          ) : <Empty title="此目录为空" description="远端未返回任何条目。" />}
    </div>
  );
}

function SessionTasks({ session }) {
  const [rows, setRows] = useState([]);
  const [total, setTotal] = useState(0);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState(null);

  const load = useCallback(async silent => {
    if (!silent) setLoading(true);
    try {
      const payload = await api.get('/c2/tasks', {
        page: 1, page_size: 50, session_id: session.id
      });
      const list = Array.isArray(payload?.tasks) ? payload.tasks : [];
      setRows(list);
      setTotal(Number(payload?.total ?? list.length));
      setError(null);
    } catch (err) {
      if (!silent) setError(err);
    } finally {
      if (!silent) setLoading(false);
    }
  }, [session.id]);

  useEffect(() => { load(false); }, [load]);
  useEffect(() => {
    const timer = setInterval(() => { if (!document.hidden) load(true); }, 5000); // BUG-44
    return () => clearInterval(timer);
  }, [load]);

  if (error) return <ErrorState error={error} onRetry={() => load(false)} />;
  return (
    <div>
      <Toolbar>
        <span className="muted small">该会话最近任务（共 {total} 条，5 秒自动刷新）</span>
        <Toolbar.Spacer />
        <Button size="sm" icon="refresh" loading={loading} onClick={() => load(false)}>刷新</Button>
      </Toolbar>
      <Table loading={loading}
        columns={[
          { key: 'taskType', label: '类型', width: 110, render: row => <span className="mono">{row.taskType || '—'}</span> },
          {
            key: 'payload', label: '命令/路径', ellipsis: true,
            render: row => <span className="mono">{row.payload?.command || row.payload?.path || '—'}</span>
          },
          {
            key: 'status', label: '状态', width: 100,
            render: row => {
              const meta = taskStatusMeta(row.status);
              return <Tag tone={meta.tone} dot>{meta.label}</Tag>;
            }
          },
          { key: 'durationMs', label: '耗时', width: 90, render: row => formatDuration(row.durationMs) },
          { key: 'createdAt', label: '创建时间', width: 150, render: row => formatTime(row.createdAt) }
        ]}
        rows={rows} rowKey={row => row.id}
        emptyTitle="暂无任务" emptyDescription="在终端执行命令后，任务会记录到这里。" />
    </div>
  );
}

function SessionInfo({ session }) {
  const rows = [
    ['会话 ID', session.id],
    ['植入体 UUID', session.implantUuid],
    ['主机名', session.hostname],
    ['用户名', session.username],
    ['进程', session.processName],
    ['PID', session.pid],
    ['操作系统', session.os],
    ['架构', session.arch],
    ['管理员', session.isAdmin ? '是' : '否'],
    ['内网 IP', session.internalIp],
    ['外网 IP', session.externalIp],
    ['Sleep', `${session.sleepSeconds || 0}s ± ${session.jitterPercent || 0}%`],
    ['首次上线', formatTime(session.firstSeenAt, { seconds: true })],
    ['上次心跳', formatTime(session.lastCheckIn, { seconds: true })],
    ['状态', sessionStatusMeta(session.status).label],
    ['监听器', session.listenerId],
    ['备注', session.note]
  ];
  return (
    <div>
      <dl className="kv">
        {rows.map(([label, value]) => (
          <div key={label} style={{ display: 'contents' }}>
            <dt>{label}</dt>
            <dd>{value === undefined || value === null || value === '' ? '—' : String(value)}</dd>
          </div>
        ))}
      </dl>
      {session.metadata && Object.keys(session.metadata).length > 0 ? (
        <div style={{ marginTop: 20 }}>
          <h4 style={{ marginBottom: 8 }}>元数据</h4>
          <JsonView value={session.metadata} />
        </div>
      ) : null}
    </div>
  );
}
