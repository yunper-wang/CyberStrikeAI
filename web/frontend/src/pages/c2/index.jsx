import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import ResourcePage from '../../components/ResourcePage.jsx';
import {
  Alert, Button, Confirm, Drawer, Field, Input, JsonView, PageHeader, Select,
  Tabs, Tag, Textarea, useToast
} from '../../components/ui.jsx';
import { useAuth } from '../../lib/auth.jsx';
import { errorMessage } from '../../lib/http.js';
import { useQuery } from '../../lib/router.js';
import { formatDuration, formatTime } from '../../lib/format.js';
import SessionsPanel from './Sessions.jsx';
import EventsPanel from './Events.jsx';
import PayloadsPanel from './Payloads.jsx';
import {
  LISTENER_TYPES, TASK_STATUSES, TASK_TYPES, TIME_PRESETS, cancelTask,
  createTask, deleteTasks, downloadTaskResult, getTask, listProfiles,
  listProjects, listenerTypeLabel, presetToSince, startListener, stopListener,
  taskStatusMeta, waitTaskEndpoint
} from './api.js';
import '../pages-b.css';

/**
 * C2 合并页：监听器 / 会话 / 任务 / 载荷 / 事件 / 流量伪装六个子页签。
 * 深链接：?tab=listeners|sessions|tasks|payloads|events|profiles（默认 listeners），
 *         sessions 内 ?id=<会话ID>，tasks 内 ?session_id=<会话ID>。
 * 权限：c2:write 管写操作，删除按旧行为 c2:delete 或 c2:write 任一即可；无 c2:read 页面守卫。
 * 监听器/任务/配置走 ResourcePage 引擎，会话终端与事件流自写（见 Sessions/Events）。
 */

const TABS = [
  { key: 'listeners', label: '监听器' },
  { key: 'sessions', label: '会话' },
  { key: 'tasks', label: '任务' },
  { key: 'payloads', label: '载荷' },
  { key: 'events', label: '事件' },
  { key: 'profiles', label: '流量伪装' }
];

const PERMISSION = { write: 'c2:write', delete: 'c2:delete c2:write' };

function listenerStatusTag(status) {
  if (status === 'running') return <Tag tone="success" dot>运行中</Tag>;
  if (status === 'error') return <Tag tone="danger" dot>异常</Tag>;
  if (status === 'stopped') return <Tag dot>已停止</Tag>;
  return <Tag dot>{status || '—'}</Tag>;
}

function parseConfigJson(row) {
  try { return JSON.parse(row?.configJson || '{}') || {}; } catch { return {}; }
}

export default function C2Page() {
  const { hasPermission } = useAuth();
  const canWrite = hasPermission('c2:write');
  const canDelete = hasPermission('c2:delete');
  const [query, patchQuery] = useQuery();
  const activeTab = TABS.some(t => t.key === query.tab) ? query.tab : 'listeners';

  const [profiles, setProfiles] = useState([]);
  const [projects, setProjects] = useState([]);
  useEffect(() => {
    listProfiles()
      .then(payload => setProfiles(Array.isArray(payload?.profiles) ? payload.profiles : []))
      .catch(() => setProfiles([]));
    listProjects().then(setProjects);
  }, [activeTab]);

  const profileOptions = useMemo(() => [
    { value: '', label: '不使用' },
    ...profiles.map(p => ({ value: p.id, label: p.name || p.id }))
  ], [profiles]);
  const projectOptions = useMemo(() => [
    { value: '', label: '不绑定项目' },
    ...projects.map(p => ({ value: p.id, label: p.name || p.id }))
  ], [projects]);

  return (
    <div className="pgb pgb-c2">
      {/* 统一骨架：标题在上、页签在下（与全站合并页一致）；
          ResourcePage 页签用 hideTitle 只保留按钮行，避免双标题 */}
      <PageHeader
        title={{
          listeners: 'C2 监听器', sessions: 'C2 会话', tasks: 'C2 任务',
          payloads: 'C2 载荷', events: 'C2 事件', profiles: 'C2 流量伪装'
        }[activeTab]}
        description={{
          listeners: '创建并启停 C2 监听器，启停状态即时同步到后端',
          sessions: '查看上线会话，下发命令、浏览文件并管理任务历史',
          tasks: '查看与下发 C2 任务，跟踪执行结果',
          payloads: '生成单行反弹命令，或交叉编译完整 Beacon 二进制',
          events: '监听器、会话、任务与 OPSEC 事件留痕，实时流推送',
          profiles: '管理流量伪装配置，匹配监听器回调特征'
        }[activeTab]} />
      {!canWrite ? (
        <Alert tone="warning">当前账号没有 c2:write 权限：可查看列表与事件，写操作已禁用。</Alert>
      ) : null}
      <Tabs tabs={TABS} value={activeTab}
        onChange={tab => patchQuery({ tab }, { replace: true })} />

      {activeTab === 'listeners' ? (
        <ResourcePage
          title="C2 监听器" hideTitle description="创建并启停 C2 监听器，启停状态即时同步到后端"
          listEndpoint="/c2/listeners" listKey="listeners" searchable={false}
          columns={[
            { key: 'name', label: '名称', ellipsis: true },
            {
              key: 'type', label: '类型', width: 150,
              render: value => listenerTypeLabel(value)
            },
            {
              key: 'bind', label: '绑定地址', width: 190,
              value: row => row,
              render: (_, row) => (
                <span className="mono">{row.bindHost || '127.0.0.1'}:{row.bindPort ?? '—'}</span>
              )
            },
            {
              key: 'callback', label: '回连地址', width: 180, ellipsis: true,
              value: row => parseConfigJson(row).callback_host || '',
              render: value => (value ? <span className="mono">{value}</span> : '—')
            },
            { key: 'status', label: '状态', width: 110, render: value => listenerStatusTag(value) },
            { key: 'remark', label: '备注', ellipsis: true },
            { key: 'startedAt', label: '启动时间', type: 'time', width: 150 }
          ]}
          detail={{ title: row => row.name || '监听器详情' }}
          form={{
            createLabel: '创建监听器', twoColumn: true,
            fields: [
              { name: 'name', label: '名称', required: true, placeholder: '如 http-4444' },
              { name: 'type', label: '类型', type: 'select', options: LISTENER_TYPES, defaultValue: 'http_beacon' },
              { name: 'bindHost', label: '绑定地址', placeholder: '127.0.0.1', defaultValue: '127.0.0.1' },
              {
                name: 'bindPort', label: '绑定端口（1–65535）', type: 'number',
                required: true, defaultValue: 4444, min: 1, max: 65535, step: 1,
                validate: v => (Number.isInteger(Number(v)) && Number(v) >= 1 && Number(v) <= 65535
                  ? '' : '绑定端口须为 1–65535 的整数。')
              },
              {
                name: 'callback_host', label: '回连地址（可选）', placeholder: '公网 IP 或域名',
                hint: '编辑时留空表示保持原值'
              },
              { name: 'profileId', label: '流量伪装 Profile', type: 'select', options: profileOptions },
              { name: 'project_id', label: '所属项目', type: 'select', options: projectOptions },
              { name: 'remark', label: '备注', placeholder: '可选的备注说明' },
              {
                name: 'default_sleep', label: '默认 Sleep（秒，≥1）', type: 'number',
                placeholder: '5', hint: '编辑时留空表示保持原值', min: 1, step: 1,
                validate: v => (v === '' || v === undefined || v === null
                  || (Number.isInteger(Number(v)) && Number(v) >= 1)
                  ? '' : 'Sleep 须为不小于 1 的整数秒，不会自动改成默认值。')
              },
              {
                name: 'default_jitter', label: '默认 Jitter（%，0–100）', type: 'number',
                placeholder: '0', hint: '编辑时留空表示保持原值', min: 0, max: 100, step: 1,
                validate: v => (v === '' || v === undefined || v === null
                  || (Number.isInteger(Number(v)) && Number(v) >= 0 && Number(v) <= 100)
                  ? '' : 'Jitter 须为 0–100 的整数。')
              },
              {
                name: 'max_concurrent_tasks', label: '单会话并发任务上限（0 不限）', type: 'number',
                placeholder: '0', hint: '编辑时留空表示保持原值', min: 0, step: 1,
                validate: v => (v === '' || v === undefined || v === null
                  || (Number.isInteger(Number(v)) && Number(v) >= 0)
                  ? '' : '并发上限须为非负整数。')
              },
              { name: 'allow_legacy_shell', label: '允许旧版 Shell 协议', type: 'switch' }
            ],
            transform: (values, row) => {
              const original = parseConfigJson(row);
              const pick = (value, fallback) =>
                (value === undefined || value === '' || value === null ? fallback : value);
              const callbackHost = String(pick(values.callback_host, original.callback_host || '')).trim();
              const sleepRaw = pick(values.default_sleep, original.default_sleep ?? 5);
              const jitterRaw = pick(values.default_jitter, original.default_jitter ?? 0);
              const concurrentRaw = pick(
                values.max_concurrent_tasks, original.max_concurrent_tasks ?? 0);
              if (!Number.isInteger(Number(sleepRaw)) || Number(sleepRaw) < 1) {
                throw new Error('默认 Sleep 须为不小于 1 的整数秒。');
              }
              if (!Number.isInteger(Number(jitterRaw))
                || Number(jitterRaw) < 0 || Number(jitterRaw) > 100) {
                throw new Error('默认 Jitter 须为 0–100 的整数。');
              }
              if (!Number.isInteger(Number(concurrentRaw)) || Number(concurrentRaw) < 0) {
                throw new Error('单会话并发任务上限须为非负整数。');
              }
              if (!Number.isInteger(Number(values.bindPort))
                || Number(values.bindPort) < 1 || Number(values.bindPort) > 65535) {
                throw new Error('绑定端口须为 1–65535 的整数。');
              }
              return {
                name: String(values.name || '').trim(),
                type: values.type || 'http_beacon',
                project_id: values.project_id || row?.project_id || '',
                bind_host: String(values.bindHost || '').trim() || '127.0.0.1',
                bind_port: Number(values.bindPort),
                callback_host: callbackHost,
                profile_id: values.profileId || '',
                remark: String(values.remark || '').trim(),
                config: {
                  ...original,
                  callback_host: callbackHost,
                  default_sleep: Number(sleepRaw),
                  default_jitter: Number(jitterRaw),
                  max_concurrent_tasks: Number(concurrentRaw),
                  allow_legacy_shell: Boolean(values.allow_legacy_shell)
                }
              };
            }
          }}
          deleteEndpoint="/c2/listeners/{id}"
          actions={[
            {
              label: '启动', icon: 'play', permission: 'c2:write',
              visible: row => row.status !== 'running',
              onClick: async row => { await startListener(row.id); }
            },
            {
              label: '停止', icon: 'stop', permission: 'c2:write',
              visible: row => row.status === 'running',
              confirm: '确定停止该监听器吗？已上线会话将无法回连。',
              onClick: async row => { await stopListener(row.id); }
            }
          ]}
          permission={PERMISSION}
          emptyTitle="暂无监听器"
          emptyDescription="创建监听器后，可在「载荷」页签生成回连载荷。" />
      ) : null}

      {activeTab === 'sessions' ? (
        <SessionsPanel selectedId={query.id || ''}
          onSelect={id => patchQuery({ id: id || null }, { replace: true })}
          canWrite={canWrite} canDelete={canDelete} />
      ) : null}

      {activeTab === 'tasks' ? (
        <TasksPanel canWrite={canWrite} canDelete={canDelete}
          initialSessionId={query.session_id || ''}
          onSessionFilter={sessionId =>
            patchQuery({ session_id: sessionId || null }, { replace: true })} />
      ) : null}

      {activeTab === 'payloads' ? <PayloadsPanel canWrite={canWrite} /> : null}

      {activeTab === 'events' ? <EventsPanel canDelete={canDelete} /> : null}

      {activeTab === 'profiles' ? (
        <ResourcePage
          title="C2 流量伪装" hideTitle description="维护 HTTP/HTTPS Beacon 的 UA、URI 与响应头模板"
          listEndpoint="/c2/profiles" listKey="profiles" searchable={false}
          columns={[
            { key: 'name', label: '名称', ellipsis: true },
            { key: 'userAgent', label: 'User-Agent', ellipsis: true },
            {
              key: 'uris', label: 'URI 列表', ellipsis: true,
              render: value => (Array.isArray(value) ? value.join('、') : value || '—')
            },
            {
              key: 'jitter', label: 'Jitter 范围', width: 150,
              value: row => row,
              render: (_, row) => `${row.jitterMinMs ?? 0}–${row.jitterMaxMs ?? 0} ms`
            },
            { key: 'createdAt', label: '创建时间', type: 'time', width: 150 }
          ]}
          detail={{ title: row => row.name || 'Profile 详情' }}
          form={{
            createLabel: '创建 Profile',
            fields: [
              { name: 'name', label: 'Profile 名称', required: true },
              { name: 'userAgent', label: 'User-Agent', placeholder: 'Mozilla/5.0 ...' },
              {
                name: 'uris', label: 'URI 列表（每行一个）', type: 'textarea', rows: 4,
                placeholder: '/api/v1/check\n/static/app.js'
              },
              {
                name: 'jitterMinMs', label: 'Jitter 最小值 (ms)', type: 'number',
                defaultValue: 0, min: 0, step: 1,
                validate: (v, values) => (Number.isInteger(Number(v)) && Number(v) >= 0
                  && Number(v) <= Number(values.jitterMaxMs || 0)
                  ? '' : 'Jitter 须满足 0 ≤ 最小值 ≤ 最大值（整数 ms）。')
              },
              {
                name: 'jitterMaxMs', label: 'Jitter 最大值 (ms)', type: 'number',
                defaultValue: 0, min: 0, step: 1,
                validate: v => (Number.isInteger(Number(v)) && Number(v) >= 0
                  ? '' : 'Jitter 最大值须为非负整数 ms。')
              },
              {
                name: 'requestHeaders', label: '请求头（JSON 对象）', type: 'json', rows: 4,
                placeholder: '{"Accept": "text/html"}'
              },
              {
                name: 'responseHeaders', label: '响应头（JSON 对象）', type: 'json', rows: 4,
                placeholder: '{"Server": "nginx"}'
              },
              { name: 'bodyTemplate', label: '响应体模板', type: 'textarea', rows: 4 }
            ],
            transform: values => {
              const min = Number(values.jitterMinMs);
              const max = Number(values.jitterMaxMs);
              if (min < 0 || max < min) {
                throw new Error('Jitter 必须满足 0 <= 最小值 <= 最大值');
              }
              return {
                name: String(values.name || '').trim(),
                userAgent: String(values.userAgent || '').trim(),
                uris: (Array.isArray(values.uris)
                  ? values.uris
                  : String(values.uris || '').split(/[\r\n,]+/))
                  .map(item => String(item).trim()).filter(Boolean),
                jitterMinMs: min,
                jitterMaxMs: max,
                requestHeaders: values.requestHeaders || {},
                responseHeaders: values.responseHeaders || {},
                bodyTemplate: String(values.bodyTemplate || '')
              };
            }
          }}
          deleteEndpoint="/c2/profiles/{id}"
          permission={PERMISSION}
          emptyTitle="暂无流量伪装 Profile"
          emptyDescription="创建 Profile 后可在监听器上绑定，伪装 Beacon 流量特征。" />
      ) : null}
    </div>
  );
}

/**
 * 任务页签：ResourcePage 列表 + 自写下发抽屉/详情（无 PUT/DELETE 单条端点，
 * 单删走 DELETE /c2/tasks 带 body ids，与批量删除同一端点）。
 */
function TasksPanel({ canWrite, canDelete, initialSessionId, onSessionFilter }) {
  const toast = useToast();
  const [status, setStatus] = useState('');
  const [taskType, setTaskType] = useState('');
  const [preset, setPreset] = useState('all');
  const [sessionInput, setSessionInput] = useState(initialSessionId);
  const [sessionFilter, setSessionFilter] = useState(initialSessionId);
  const [creating, setCreating] = useState(false);
  const [detail, setDetail] = useState(null);
  const [confirmCancel, setConfirmCancel] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const reloadRef = useRef(null);

  const query = useMemo(() => ({
    status: status || undefined,
    task_type: taskType || undefined,
    session_id: sessionFilter || undefined,
    since: presetToSince(preset)
  }), [status, taskType, sessionFilter, preset]);

  /* 5s 轮询：ResourcePage 无轮询钩子，经 toolbarExtra 捕获其 reload */
  useEffect(() => {
    const timer = setInterval(() => { if (!document.hidden) reloadRef.current?.(); }, 5000); // BUG-44
    return () => clearInterval(timer);
  }, []);

  const openDetail = async row => {
    setDetail({ ...row, loading: true });
    try {
      const payload = await getTask(row.id);
      setDetail({ ...row, ...(payload?.task || payload || {}), loading: false });
    } catch (err) {
      toast.error(errorMessage(err, '加载任务详情失败'));
      setDetail({ ...row, loading: false });
    }
  };

  const waitResult = async row => {
    try {
      toast.info('等待任务结果（最长 30 秒）…');
      const payload = await waitTaskEndpoint(row.id, 30);
      const task = payload?.task || payload;
      toast.info(`任务状态：${taskStatusMeta(task?.status).label}`);
      reloadRef.current?.();
      if (detail?.id === row.id && task) setDetail({ ...detail, ...task });
    } catch (err) {
      toast.error(errorMessage(err, '等待结果失败'));
    }
  };

  return (
    <>
      <ResourcePage
        title="C2 任务" hideTitle description="按状态、类型、会话与时间窗筛选任务，5 秒自动轮询最新状态"
        listEndpoint="/c2/tasks" listKey="tasks" searchable={false}
        query={query}
        headerActions={canWrite ? (
          <Button variant="primary" icon="plus" onClick={() => setCreating(true)}>下发任务</Button>
        ) : null}
        toolbarExtra={ctx => {
          reloadRef.current = ctx.reload;
          return (
            <>
              <Select value={status} placeholder="全部状态" style={{ width: 130 }}
                aria-label="按任务状态筛选"
                options={TASK_STATUSES.map(o => ({ value: o.value, label: o.label }))}
                onChange={e => setStatus(e.target.value)} />
              <Select value={taskType} placeholder="全部类型" style={{ width: 140 }}
                aria-label="按任务类型筛选"
                options={TASK_TYPES}
                onChange={e => setTaskType(e.target.value)} />
              <Select value={preset} style={{ width: 140 }} aria-label="按时间范围筛选"
                options={TIME_PRESETS.map(p => ({ value: p.value, label: p.label }))}
                onChange={e => setPreset(e.target.value)} />
              <span style={{ display: 'flex', gap: 6 }}>
                <Input value={sessionInput} placeholder="会话 ID" style={{ width: 180 }}
                  aria-label="按会话 ID 筛选"
                  onChange={e => setSessionInput(e.target.value)}
                  onKeyDown={e => {
                    if (e.key === 'Enter') {
                      setSessionFilter(sessionInput.trim());
                      onSessionFilter(sessionInput.trim());
                    }
                  }} />
                <Button icon="search" onClick={() => {
                  setSessionFilter(sessionInput.trim());
                  onSessionFilter(sessionInput.trim());
                }}>筛选</Button>
              </span>
            </>
          );
        }}
        columns={[
          {
            key: 'id', label: '任务', width: 150, ellipsis: true,
            render: value => <span className="mono">{value}</span>
          },
          {
            key: 'sessionId', label: '会话', width: 150, ellipsis: true,
            render: value => <span className="mono">{value || '—'}</span>
          },
          { key: 'taskType', label: '类型', width: 110, render: value => <span className="mono">{value || '—'}</span> },
          {
            key: 'payload', label: '命令/路径', ellipsis: true,
            render: value => (
              <span className="mono">{value?.command || value?.path || '—'}</span>
            )
          },
          {
            key: 'status', label: '状态', width: 100,
            render: value => {
              const meta = taskStatusMeta(value);
              return <Tag tone={meta.tone} dot>{meta.label}</Tag>;
            }
          },
          { key: 'durationMs', label: '耗时', width: 90, render: value => formatDuration(value) },
          { key: 'createdAt', label: '创建时间', type: 'time', width: 150 }
        ]}
        batchDelete={canDelete
          ? { endpoint: '/c2/tasks', bodyKey: 'ids', method: 'DELETE' } : undefined}
        actions={[
          { label: '查看', onClick: row => openDetail(row) },
          {
            label: '等待结果',
            visible: row => ['queued', 'sent', 'running'].includes(row.status),
            onClick: row => waitResult(row)
          },
          {
            label: '取消', permission: 'c2:write',
            visible: row => ['queued', 'sent', 'running'].includes(row.status),
            confirm: '确定取消该任务吗？',
            onClick: async row => { await cancelTask(row.id); }
          },
          {
            label: '结果文件',
            visible: row => Boolean(row.resultBlobPath),
            onClick: async row => {
              await downloadTaskResult(row.id);
              toast.success('已开始下载结果文件');
            }
          },
          {
            label: '删除', danger: true, permission: 'c2:delete c2:write',
            confirm: '确定从服务器删除该任务记录吗？此操作不可恢复。',
            onClick: async row => { await deleteTasks([row.id]); }
          }
        ]}
        permission={PERMISSION}
        emptyTitle="暂无任务"
        emptyDescription="当前筛选条件下没有任务；可在会话终端执行命令或点击「下发任务」。" />

      <Confirm open={confirmCancel} danger title="取消任务" confirmLabel="确认取消"
        loading={cancelling}
        message="确定取消该任务吗？已下发的命令可能已在目标执行。"
        onCancel={() => setConfirmCancel(false)}
        onConfirm={async () => {
          setCancelling(true);
          try {
            await cancelTask(detail.id);
            toast.success('任务已取消');
            setConfirmCancel(false);
            setDetail(null);
            reloadRef.current?.();
          } catch (err) {
            toast.error(errorMessage(err, '取消失败'));
          } finally { setCancelling(false); }
        }} />
      <CreateTaskDrawer open={creating} defaultSessionId={sessionFilter}
        onClose={() => setCreating(false)}
        onCreated={() => { setCreating(false); reloadRef.current?.(); }} />

      <Drawer open={Boolean(detail)} wide title="任务详情" onClose={() => setDetail(null)}
        footer={detail && ['queued', 'sent', 'running'].includes(detail.status) ? (
          <>
            <Button onClick={() => waitResult(detail)}>等待结果</Button>
            {canWrite ? (
              <Button variant="danger" onClick={() => setConfirmCancel(true)}>取消任务</Button>
            ) : null}
          </>
        ) : null}>
        {detail ? (
          <div>
            <dl className="kv">
              <div style={{ display: 'contents' }}><dt>任务 ID</dt><dd className="mono">{detail.id}</dd></div>
              <div style={{ display: 'contents' }}><dt>会话</dt><dd className="mono">{detail.sessionId || '—'}</dd></div>
              <div style={{ display: 'contents' }}><dt>类型</dt><dd className="mono">{detail.taskType || '—'}</dd></div>
              <div style={{ display: 'contents' }}>
                <dt>状态</dt>
                <dd><Tag tone={taskStatusMeta(detail.status).tone} dot>
                  {taskStatusMeta(detail.status).label}</Tag></dd>
              </div>
              <div style={{ display: 'contents' }}>
                <dt>创建时间</dt><dd>{formatTime(detail.createdAt, { seconds: true })}</dd>
              </div>
              <div style={{ display: 'contents' }}>
                <dt>耗时</dt><dd>{formatDuration(detail.durationMs)}</dd>
              </div>
            </dl>
            <h4 style={{ margin: '20px 0 8px' }}>参数</h4>
            <JsonView value={detail.payload || {}} />
            {detail.resultText ? (
              <>
                <h4 style={{ margin: '20px 0 8px' }}>输出</h4>
                <pre className="code-block">{detail.resultText}</pre>
              </>
            ) : null}
            {detail.error ? (
              <>
                <h4 style={{ margin: '20px 0 8px' }}>错误</h4>
                <pre className="code-block" style={{ color: 'var(--danger)' }}>{detail.error}</pre>
              </>
            ) : null}
            {detail.resultBlobPath ? (
              <Button icon="download" style={{ marginTop: 16 }}
                onClick={async () => {
                  try {
                    await downloadTaskResult(detail.id);
                    toast.success('已开始下载结果文件');
                  } catch (err) {
                    toast.error(errorMessage(err, '下载失败'));
                  }
                }}>下载结果文件</Button>
            ) : null}
          </div>
        ) : null}
      </Drawer>
    </>
  );
}

const COMMAND_TYPES = new Set(['shell', 'exec']);
const PATH_TYPES = new Set(['ls', 'download', 'cd']);

function CreateTaskDrawer({ open, defaultSessionId, onClose, onCreated }) {
  const toast = useToast();
  const [values, setValues] = useState({
    session_id: '', task_type: 'shell', command: '', timeout_seconds: '60', extra: ''
  });
  const [submitting, setSubmitting] = useState(false);
  const [touched, setTouched] = useState(false);

  useEffect(() => {
    if (open) {
      setTouched(false);
      setValues({
        session_id: defaultSessionId || '', task_type: 'shell',
        command: '', timeout_seconds: '60', extra: ''
      });
    }
  }, [open, defaultSessionId]);

  const sessionError = !values.session_id.trim() ? '会话 ID 为必填项。' : '';
  const commandError = !values.command.trim()
    ? (COMMAND_TYPES.has(values.task_type) ? '命令为必填项。' : '路径为必填项。') : '';
  const timeoutError = COMMAND_TYPES.has(values.task_type)
    && (!Number.isInteger(Number(values.timeout_seconds))
      || Number(values.timeout_seconds) < 1 || Number(values.timeout_seconds) > 3600
      || values.timeout_seconds === '')
    ? '超时须为 1–3600 的整数秒。' : '';

  const submit = async () => {
    setTouched(true);
    if (sessionError || commandError || timeoutError) {
      requestAnimationFrame(() =>
        document.querySelector('[aria-invalid="true"]')?.focus?.());
      return;
    }
    const payload = {};
    const command = values.command.trim();
    if (COMMAND_TYPES.has(values.task_type)) {
      payload.command = command;
      payload.timeout_seconds = Number(values.timeout_seconds);
    } else if (command) {
      payload.path = command;
    }
    const extra = values.extra.trim();
    if (extra) {
      try { Object.assign(payload, JSON.parse(extra)); }
      catch { payload.raw = extra; }
    }
    setSubmitting(true);
    try {
      await createTask({
        session_id: values.session_id.trim(),
        task_type: values.task_type || 'shell',
        payload,
        source: 'manual'
      });
      toast.success('任务已下发');
      onCreated();
    } catch (err) {
      toast.error(errorMessage(err, '下发任务失败'));
    } finally {
      setSubmitting(false);
    }
  };

  const set = (name, value) => setValues(v => ({ ...v, [name]: value }));

  return (
    <Drawer open={open} title="下发任务" onClose={onClose}
      footer={(
        <>
          <Button onClick={onClose} disabled={submitting}>取消</Button>
          <Button variant="primary" loading={submitting} onClick={submit}>下发</Button>
        </>
      )}>
      <Field label="会话 ID" required error={touched ? sessionError || undefined : undefined}>
        <Input value={values.session_id} placeholder="目标会话 ID"
          invalid={Boolean(touched && sessionError)} onBlur={() => setTouched(true)}
          onChange={e => set('session_id', e.target.value)} />
      </Field>
      <Field label="类型">
        <Select options={TASK_TYPES} value={values.task_type}
          onChange={e => set('task_type', e.target.value)} />
      </Field>
      <Field label={COMMAND_TYPES.has(values.task_type) ? '命令' : '路径'} required
        error={touched ? commandError || undefined : undefined}>
        <Input value={values.command}
          invalid={Boolean(touched && commandError)} onBlur={() => setTouched(true)}
          placeholder={COMMAND_TYPES.has(values.task_type) ? 'whoami' : '/etc/passwd'}
          onChange={e => set('command', e.target.value)} />
      </Field>
      {COMMAND_TYPES.has(values.task_type) ? (
        <Field label="超时（秒，1–3600）"
          error={touched ? timeoutError || undefined : undefined}>
          <Input type="number" min="1" max="3600" step="1" value={values.timeout_seconds}
            invalid={Boolean(touched && timeoutError)} onBlur={() => setTouched(true)}
            onChange={e => set('timeout_seconds', e.target.value)} />
        </Field>
      ) : null}
      <Field label="附加参数（JSON，可选）"
        hint="合法 JSON 将合并进 payload；非法 JSON 作为 raw 字段透传">
        <Textarea code rows={5} value={values.extra} placeholder='{"key": "value"}'
          onChange={e => set('extra', e.target.value)} />
      </Field>
      {PATH_TYPES.has(values.task_type) ? (
        <Alert tone="info">路径类任务的参数将写入 payload.path。</Alert>
      ) : null}
    </Drawer>
  );
}
