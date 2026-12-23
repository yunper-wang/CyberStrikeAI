import { useEffect, useMemo, useState } from 'react';
import { api, errorMessage } from '../../lib/http.js';
import { useAuth } from '../../lib/auth.jsx';
import { navigate } from '../../lib/router.js';
import { formatNumber, formatTime } from '../../lib/format.js';
import {
  Alert, Button, Confirm, Drawer, ErrorState, Field, Input, MarkdownView,
  Select, SkeletonRows, Switch, Table, Textarea, Toolbar, useToast
} from '../../components/ui.jsx';
import {
  AGENT_MODE_OPTIONS, CRON_PATTERN, HITL_POLICY_OPTIONS, ProgressBar,
  QueueStatusTag, SCHEDULE_MODE_OPTIONS, TaskStatusTag, agentModeLabel,
  hitlPolicyLabel, listOf, queueStats, scheduleModeLabel, useResource
} from './shared.jsx';
import { ScopeDisciplinePanel } from '../../components/ScopeDiscipline.jsx';
import {
  disciplineFromQueue, outOfScopeTargets
} from '../../lib/scope-discipline.js';

/**
 * 批量任务队列详情抽屉：子任务增删改/单条运行、队列启停/重跑/删除、
 * 元数据（metadata）与调度（schedule / schedule-enabled）编辑。
 * 运行中每 4 秒轮询刷新真实进度。
 */

const enc = encodeURIComponent;

export default function QueueDetail({ queueId, canWrite, canDelete, onClose, onChanged }) {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const [confirm, setConfirm] = useState(null);
  const [confirmLoading, setConfirmLoading] = useState(false);
  const [taskModal, setTaskModal] = useState(null); // {taskId, message}
  const [taskSaving, setTaskSaving] = useState(false);
  const [metaOpen, setMetaOpen] = useState(false);
  const [scheduleOpen, setScheduleOpen] = useState(false);
  const [resultTask, setResultTask] = useState(null);

  const detail = useResource(
    () => api.get(`/batch-tasks/${enc(queueId)}`), [queueId]);
  const queue = detail.data?.queue || detail.data;
  const running = queue?.status === 'running';

  useEffect(() => {
    if (!running) return undefined;
    const timer = setInterval(() => { if (!document.hidden) detail.reload(true); }, 4000); // BUG-44
    return () => clearInterval(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [running, queueId]);

  const stats = queueStats(queue);
  const tasks = Array.isArray(queue?.tasks) ? queue.tasks : [];

  const act = async (fn, successText) => {
    try {
      await fn();
      toast.success(successText);
      detail.reload(true);
      onChanged?.();
    } catch (err) {
      toast.error(errorMessage(err));
    }
  };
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

  const [taskError, setTaskError] = useState('');
  const saveTask = async () => {
    const message = taskModal.message.trim();
    if (!message) {
      setTaskError('请输入任务内容');
      toast.error('请修正标红的字段后再保存');
      document.getElementById('task-message')?.focus();
      return;
    }
    const outside = queue?.authorizedTargets?.length
      ? outOfScopeTargets([message], queue.authorizedTargets) : [];
    if (outside.length) {
      setTaskError(`目标不在授权范围内：${outside.join('、')}，已拦截`);
      toast.error('子任务包含授权范围外目标，已拦截');
      return;
    }
    setTaskError('');
    setTaskSaving(true);
    try {
      if (taskModal.taskId) {
        await api.put(`/batch-tasks/${enc(queueId)}/tasks/${enc(taskModal.taskId)}`,
          { message });
        toast.success('子任务已保存');
      } else {
        await api.post(`/batch-tasks/${enc(queueId)}/tasks`, { message });
        toast.success('子任务已添加');
      }
      setTaskModal(null);
      detail.reload(true);
      onChanged?.();
    } catch (err) {
      toast.error(errorMessage(err, '保存子任务失败'));
    } finally {
      setTaskSaving(false);
    }
  };

  const toggleScheduleEnabled = async enabled => {
    try {
      await api.put(`/batch-tasks/${enc(queueId)}/schedule-enabled`,
        { scheduleEnabled: Boolean(enabled) });
      toast.success(enabled ? '调度已启用' : '调度已暂停');
      detail.reload(true);
      onChanged?.();
    } catch (err) {
      toast.error(errorMessage(err, '更新调度开关失败'));
    }
  };

  return (
    <Drawer open wide title={queue?.title || '任务队列详情'} onClose={onClose}>
      {detail.error && !detail.loading ? (
        <ErrorState error={detail.error} onRetry={() => detail.reload()} />
      ) : detail.loading && !queue ? <SkeletonRows rows={6} /> : queue ? (
        <>
          <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', alignItems: 'center' }}>
            <QueueStatusTag queue={queue} />
            <span className="muted small">
              {agentModeLabel(queue.agentMode)} · 并发 {queue.concurrency ?? 1}
              {queue.role ? ` · 角色 ${queue.role}` : ''}
            </span>
            <span style={{ flex: 1 }} />
            <Button size="sm" icon="refresh" loading={detail.loading}
              onClick={() => detail.reload()}>刷新</Button>
          </div>

          <div style={{ margin: '14px 0' }}>
            <ProgressBar queue={queue} />
            <div className="muted small" style={{ marginTop: 6 }}>
              共 {formatNumber(stats.total)} 个子任务：完成 {formatNumber(stats.completed)}、失败 {formatNumber(stats.failed)}、
              受阻 {formatNumber(stats.blocked)}、取消 {formatNumber(stats.cancelled)}、运行中 {formatNumber(stats.running)}、
              待处理 {formatNumber(stats.pending)}
            </div>
          </div>

          <dl className="kv">
            <dt>队列 ID</dt><dd className="mono small">{queue.id}</dd>
            <dt>审批策略</dt><dd>{hitlPolicyLabel(queue.hitlPolicy)}</dd>
            <dt>调度方式</dt>
            <dd>
              {scheduleModeLabel(queue.scheduleMode)}
              {queue.scheduleMode === 'cron' && queue.cronExpr
                ? <span className="mono small"> · {queue.cronExpr}</span> : null}
              {queue.scheduleMode === 'cron' && queue.scheduleEnabled === false
                ? ' · 已暂停' : ''}
            </dd>
            {queue.nextRunAt ? (
              <><dt>下次运行</dt><dd>{formatTime(queue.nextRunAt)}</dd></>
            ) : null}
            {queue.lastScheduleTriggerAt ? (
              <><dt>上次触发</dt><dd>{formatTime(queue.lastScheduleTriggerAt)}</dd></>
            ) : null}
            <dt>创建时间</dt><dd>{formatTime(queue.createdAt)}</dd>
            {queue.completedAt ? (
              <><dt>完成时间</dt><dd>{formatTime(queue.completedAt)}</dd></>
            ) : null}
          </dl>
          {queue.lastRunError ? (
            <div style={{ marginTop: 12 }}>
              <Alert tone="warning">最近运行提示：{queue.lastRunError}</Alert>
            </div>
          ) : null}
          {queue.lastScheduleError ? (
            <div style={{ marginTop: 12 }}>
              <Alert tone="error">调度错误：{queue.lastScheduleError}</Alert>
            </div>
          ) : null}

          <div style={{ margin: '14px 0' }}>
            <ScopeDisciplinePanel discipline={disciplineFromQueue(queue)}
              canWrite={canWrite} status={queue.status}
              texts={tasks.map(task => task.message || '')}
              onSave={async payload => {
                await api.put(`/batch-tasks/${enc(queueId)}/scope-discipline`, payload);
                detail.reload(true);
                onChanged?.();
              }}
              onComplete={async () => {
                await api.post(`/batch-tasks/${enc(queueId)}/complete`);
                detail.reload(true);
                onChanged?.();
              }} />
          </div>

          <Toolbar>
            {canWrite && queue.status !== 'running' ? (
              <Button size="sm" variant="primary" icon="play"
                onClick={() => act(
                  () => api.post(`/batch-tasks/${enc(queueId)}/start`), '队列已启动')}>
                启动
              </Button>
            ) : null}
            {canWrite && queue.status === 'running' ? (
              <Button size="sm" icon="pause" onClick={() => setConfirm({
                title: '暂停队列', confirmLabel: '暂停',
                message: '确定暂停该队列吗？正在运行的子任务将等待收尾。',
                run: async () => {
                  await api.post(`/batch-tasks/${enc(queueId)}/pause`);
                  toast.success('队列已暂停');
                  detail.reload(true);
                  onChanged?.();
                }
              })}>暂停</Button>
            ) : null}
            {canWrite ? (
              <Button size="sm" icon="refresh" onClick={() => setConfirm({
                title: '重跑队列', confirmLabel: '重跑一轮',
                message: '确定要重跑一轮吗？所有子任务将被重置为待执行状态并重新开始执行。',
                run: async () => {
                  await api.post(`/batch-tasks/${enc(queueId)}/rerun`);
                  toast.success('队列已重跑');
                  detail.reload(true);
                  onChanged?.();
                }
              })}>重跑</Button>
            ) : null}
            {canWrite ? (
              <Button size="sm" onClick={() => setMetaOpen(true)}>编辑元数据</Button>
            ) : null}
            {canWrite ? (
              <Button size="sm" onClick={() => setScheduleOpen(true)}>调度设置</Button>
            ) : null}
            {canWrite && queue.scheduleMode === 'cron' ? (
              <Switch checked={queue.scheduleEnabled !== false}
                onChange={toggleScheduleEnabled} ariaLabel="调度启用" label="调度启用" />
            ) : null}
            <span style={{ flex: 1 }} />
            {canDelete ? (
              <Button size="sm" variant="danger" icon="trash" onClick={() => setConfirm({
                title: '删除队列', confirmLabel: '删除队列', danger: true,
                message: `确定删除队列「${queue.title || queue.id}」及其全部子任务吗？此操作不可恢复。`,
                run: async () => {
                  await api.del(`/batch-tasks/${enc(queueId)}`);
                  toast.success('队列已删除');
                  onChanged?.();
                  onClose();
                }
              })}>删除队列</Button>
            ) : null}
          </Toolbar>

          <div style={{ display: 'flex', alignItems: 'center', margin: '10px 0' }}>
            <h4 style={{ flex: 1 }}>子任务（{formatNumber(tasks.length)}）</h4>
            {canWrite ? (
              <Button size="sm" icon="plus"
                onClick={() => setTaskModal({ taskId: '', message: '' })}>
                添加子任务
              </Button>
            ) : null}
          </div>
          <Table
            columns={[
              {
                key: 'message', label: '任务内容', ellipsis: true, title: r => r.message || '',
                render: r => (
                  <span>
                    <span title={r.message}>{r.message || '—'}</span>
                    {r.error ? (
                      <div className="small ellipsis" style={{ color: 'var(--danger)' }}
                        title={r.error}>{r.error}</div>
                    ) : null}
                  </span>
                )
              },
              {
                key: 'status', label: '状态', width: 110,
                render: r => <TaskStatusTag status={r.status} />
              },
              {
                key: 'conversationId', label: '对话', width: 130,
                render: r => r.conversationId ? (
                  <Button variant="text" size="sm"
                    onClick={() => navigate('chat', { conversation: r.conversationId })}>
                    查看对话
                  </Button>
                ) : '—'
              }
            ]}
            rows={tasks} rowKey={r => r.id} loading={false}
            emptyTitle="暂无子任务" emptyDescription="添加子任务后启动队列即可批量执行。"
            actions={r => (
              <>
                {r.result ? (
                  <Button variant="text" size="sm" onClick={() => setResultTask(r)}>
                    结果
                  </Button>
                ) : null}
                {canWrite && r.status !== 'running' ? (
                  <Button variant="text" size="sm" onClick={() => setConfirm({
                    title: '单条执行', confirmLabel: '执行',
                    message: '确定单独执行该子任务吗？',
                    run: async () => {
                      await api.post(
                        `/batch-tasks/${enc(queueId)}/tasks/${enc(r.id)}/run`);
                      toast.success('子任务已开始执行');
                      detail.reload(true);
                      onChanged?.();
                    }
                  })}>运行</Button>
                ) : null}
                {canWrite && r.status !== 'running' ? (
                  <Button variant="text" size="sm"
                    onClick={() => setTaskModal({ taskId: r.id, message: r.message || '' })}>
                    编辑
                  </Button>
                ) : null}
                {canDelete && r.status !== 'running' ? (
                  <Button variant="text" size="sm" className="danger" onClick={() => setConfirm({
                    title: '删除子任务', confirmLabel: '删除', danger: true,
                    message: '确定删除该子任务吗？',
                    run: async () => {
                      await api.del(`/batch-tasks/${enc(queueId)}/tasks/${enc(r.id)}`);
                      toast.success('子任务已删除');
                      detail.reload(true);
                      onChanged?.();
                    }
                  })}>删除</Button>
                ) : null}
              </>
            )}
          />
        </>
      ) : null}

      {taskModal ? (
        <Drawer open title={taskModal.taskId ? '编辑子任务' : '添加子任务'}
          onClose={() => setTaskModal(null)}
          footer={(
            <>
              <Button onClick={() => setTaskModal(null)} disabled={taskSaving}>取消</Button>
              <Button variant="primary" loading={taskSaving} onClick={saveTask}>保存</Button>
            </>
          )}>
          <Field label="任务内容" required hint="发送给 Agent 执行的指令"
            error={taskError} htmlFor="task-message">
            <Textarea id="task-message" rows={6} value={taskModal.message} autoFocus
              invalid={Boolean(taskError)}
              onChange={e => {
                setTaskModal(prev => ({ ...prev, message: e.target.value }));
                setTaskError('');
              }} />
          </Field>
        </Drawer>
      ) : null}

      {resultTask ? (
        <Drawer open wide title="子任务结果" onClose={() => setResultTask(null)}>
          <p className="muted small" style={{ marginTop: 0 }}>{resultTask.message}</p>
          <div style={{ marginBottom: 12 }}>
            <TaskStatusTag status={resultTask.status} />
          </div>
          {resultTask.error ? <Alert tone="error">{resultTask.error}</Alert> : null}
          <MarkdownView source={resultTask.result} />
        </Drawer>
      ) : null}

      {metaOpen && queue ? (
        <MetadataDrawer queue={queue} canReadRoles={hasPermission('roles:read')}
          onClose={() => setMetaOpen(false)}
          onSaved={() => { setMetaOpen(false); detail.reload(true); onChanged?.(); }} />
      ) : null}
      {scheduleOpen && queue ? (
        <ScheduleDrawer queue={queue}
          onClose={() => setScheduleOpen(false)}
          onSaved={() => { setScheduleOpen(false); detail.reload(true); onChanged?.(); }} />
      ) : null}
      <Confirm open={Boolean(confirm)} title={confirm?.title} message={confirm?.message}
        danger={confirm?.danger} confirmLabel={confirm?.confirmLabel}
        loading={confirmLoading} onConfirm={runConfirm} onCancel={() => setConfirm(null)} />
    </Drawer>
  );
}

function MetadataDrawer({ queue, canReadRoles, onClose, onSaved }) {
  const toast = useToast();
  const [form, setForm] = useState({
    title: queue.title || '', role: queue.role || '',
    agentMode: queue.agentMode || 'single', hitlPolicy: queue.hitlPolicy || '',
    concurrency: queue.concurrency ?? 1
  });
  const [saving, setSaving] = useState(false);
  const [concurrencyError, setConcurrencyError] = useState('');
  const rolesRes = useResource(
    () => api.get('/roles').catch(() => ({ roles: [] })), [], { skip: !canReadRoles });
  const roleOptions = useMemo(() => {
    const names = new Set(['']);
    for (const role of listOf(rolesRes.data, 'roles')) {
      const key = role?.name || role;
      if (key) names.add(key);
    }
    if (form.role) names.add(form.role);
    return [...names].map(value => ({
      value, label: value || '默认角色'
    }));
  }, [rolesRes.data, form.role]);
  const update = patch => setForm(prev => ({ ...prev, ...patch }));

  return (
    <Drawer open title="编辑队列元数据" onClose={onClose}
      footer={(
        <>
          <Button onClick={onClose} disabled={saving}>取消</Button>
          <Button variant="primary" loading={saving} onClick={async () => {
            const raw = Number(form.concurrency);
            if (!Number.isFinite(raw) || raw < 1 || raw > 8) {
              update({ concurrency: Math.min(8, Math.max(1, raw || 1)) });
              setConcurrencyError('并发数需在 1–8 之间，已按范围钳制，请确认后再保存');
              toast.error('请修正标红的字段后再保存');
              document.getElementById('task-meta-concurrency')?.focus();
              return;
            }
            const concurrency = raw;
            setSaving(true);
            try {
              await api.put(`/batch-tasks/${enc(queue.id)}/metadata`, {
                title: form.title.trim(), role: form.role || '',
                agentMode: form.agentMode || 'single',
                hitlPolicy: form.hitlPolicy || '', concurrency
              });
              toast.success('队列元数据已保存');
              onSaved();
            } catch (err) {
              toast.error(errorMessage(err, '保存元数据失败'));
            } finally {
              setSaving(false);
            }
          }}>保存</Button>
        </>
      )}>
      <Field label="队列标题">
        <Input value={form.title} onChange={e => update({ title: e.target.value })} />
      </Field>
      <div className="form-grid">
        <Field label="角色">
          <Select value={form.role} options={roleOptions}
            onChange={e => update({ role: e.target.value })} />
        </Field>
        <Field label="代理模式">
          <Select value={form.agentMode} options={AGENT_MODE_OPTIONS}
            onChange={e => update({ agentMode: e.target.value })} />
        </Field>
        <Field label="审批策略">
          <Select value={form.hitlPolicy} options={HITL_POLICY_OPTIONS}
            onChange={e => update({ hitlPolicy: e.target.value })} />
        </Field>
        <Field label="并发数" hint="1–8" error={concurrencyError}
          htmlFor="task-meta-concurrency">
          <Input id="task-meta-concurrency" type="number" min={1} max={8}
            value={form.concurrency} invalid={Boolean(concurrencyError)}
            onChange={e => { update({ concurrency: e.target.value }); setConcurrencyError(''); }}
            onBlur={e => {
              const n = Number(e.target.value);
              if (Number.isFinite(n) && (n < 1 || n > 8)) {
                update({ concurrency: Math.min(8, Math.max(1, n)) });
                setConcurrencyError('并发数已钳制到 1–8 范围');
              }
            }} />
        </Field>
      </div>
    </Drawer>
  );
}

function ScheduleDrawer({ queue, onClose, onSaved }) {
  const toast = useToast();
  const isCron = queue.scheduleMode === 'cron';
  const [form, setForm] = useState({
    scheduleMode: isCron ? 'cron' : 'manual',
    cronExpr: queue.cronExpr || '',
    scheduleEnabled: isCron ? queue.scheduleEnabled !== false : true
  });
  const [saving, setSaving] = useState(false);
  const [cronError, setCronError] = useState('');
  const update = patch => setForm(prev => ({ ...prev, ...patch }));

  return (
    <Drawer open title="调度设置" onClose={onClose}
      footer={(
        <>
          <Button onClick={onClose} disabled={saving}>取消</Button>
          <Button variant="primary" loading={saving} onClick={async () => {
            const mode = form.scheduleMode === 'cron' ? 'cron' : 'manual';
            const cronExpr = form.cronExpr.trim();
            if (mode === 'cron' && !cronExpr) {
              setCronError('请选择 Cron 调度后填写 Cron 表达式');
              toast.error('请修正标红的字段后再保存');
              document.getElementById('task-schedule-cron')?.focus();
              return;
            }
            if (mode === 'cron' && !CRON_PATTERN.test(cronExpr)) {
              setCronError('Cron 表达式格式错误，需要 5 段（分 时 日 月 周）');
              toast.error('请修正标红的字段后再保存');
              document.getElementById('task-schedule-cron')?.focus();
              return;
            }
            setCronError('');
            setSaving(true);
            try {
              await api.put(`/batch-tasks/${enc(queue.id)}/schedule`, {
                scheduleMode: mode,
                cronExpr: mode === 'cron' ? cronExpr : '',
                ...(mode === 'cron'
                  ? { scheduleEnabled: Boolean(form.scheduleEnabled) } : {})
              });
              toast.success('调度设置已保存');
              onSaved();
            } catch (err) {
              toast.error(errorMessage(err, '保存调度设置失败'));
            } finally {
              setSaving(false);
            }
          }}>保存</Button>
        </>
      )}>
      <Field label="调度方式">
        <Select value={form.scheduleMode} options={SCHEDULE_MODE_OPTIONS}
          onChange={e => update({ scheduleMode: e.target.value })} />
      </Field>
      {form.scheduleMode === 'cron' ? (
        <>
          <Field label="Cron 表达式" required hint="5 段：分 时 日 月 周，如 0 2 * * *（每天 02:00）"
            error={cronError} htmlFor="task-schedule-cron">
            <Input id="task-schedule-cron" value={form.cronExpr} placeholder="0 2 * * *"
              invalid={Boolean(cronError)}
              onChange={e => { update({ cronExpr: e.target.value }); setCronError(''); }} />
          </Field>
          <Switch checked={form.scheduleEnabled}
            onChange={v => update({ scheduleEnabled: v })}
            ariaLabel="启用调度" label="启用调度" />
        </>
      ) : (
        <p className="muted small">手工执行模式下，队列仅在手动启动或重跑时运行。</p>
      )}
    </Drawer>
  );
}
