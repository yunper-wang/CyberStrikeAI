import { useState } from 'react';
import { api, errorMessage } from '../../lib/http.js';
import { useAuth } from '../../lib/auth.jsx';
import { navigate } from '../../lib/router.js';
import { formatNumber, formatTime } from '../../lib/format.js';
import {
  Alert, Button, Card, Confirm, Drawer, Empty, ErrorState, Field,
  JsonView, SkeletonRows, Table, Tag, Textarea, Toolbar, useToast
} from '../../components/ui.jsx';
import { RunStatusTag, listOf, nodeTypeLabel, useResource } from './shared.jsx';

/**
 * 工作流运行：待审批运行列表（GET /workflows/runs/pending）与运行详情
 * （节点运行表、步骤回放、HITL 审批通过/拒绝）。
 * 盘点无“发起运行”端点，执行由对话/角色绑定触发，此处只做观测与审批。
 */

const enc = encodeURIComponent;

export default function WorkflowRuns({ runId, patch }) {
  const runsRes = useResource(
    () => api.get('/workflows/runs/pending'), [], { pollMs: 10000 });
  const runs = listOf(runsRes.data, 'runs');

  return (
    <div>
      <Card title="待审批运行"
        extra={(
          <Toolbar>
            <span className="muted small">共 {formatNumber(runs.length)} 条 · 每 10 秒自动刷新</span>
            <Button size="sm" icon="refresh" loading={runsRes.loading}
              onClick={() => runsRes.reload()}>刷新</Button>
          </Toolbar>
        )}>
        {runsRes.error && !runsRes.loading ? (
          <ErrorState error={runsRes.error} onRetry={() => runsRes.reload()} />
        ) : (
          <Table
            columns={[
              {
                key: 'id', label: '运行 ID', ellipsis: true, title: r => r.id,
                render: r => <span className="mono small">{r.id}</span>
              },
              {
                key: 'workflow_id', label: '工作流', ellipsis: true,
                title: r => r.workflow_id || '',
                render: r => (
                  <span>
                    {r.workflow_id || '—'}
                    {r.workflow_version !== undefined
                      ? <span className="muted small"> · v{r.workflow_version}</span> : null}
                  </span>
                )
              },
              {
                key: 'status', label: '状态', width: 130,
                render: r => <RunStatusTag status={r.status} />
              },
              {
                key: 'pending_hitl_node_id', label: '待审批节点', width: 170, ellipsis: true,
                title: r => r.pending_hitl_node_id || '',
                render: r => r.pending_hitl_node_id || '—'
              },
              {
                key: 'project_id', label: '项目', ellipsis: true, title: r => r.project_id || '',
                render: r => r.project_id || '—'
              },
              {
                key: 'started_at', label: '开始时间', width: 165,
                sortValue: r => r.started_at,
                render: r => (
                  <span title={formatTime(r.started_at, { seconds: true })}>
                    {formatTime(r.started_at)}
                  </span>
                )
              }
            ]}
            rows={runs} rowKey={r => r.id} loading={runsRes.loading}
            emptyTitle="暂无待审批运行"
            emptyDescription="工作流运行进入人工审批节点后会显示在这里；运行本身由对话或角色绑定触发。"
            onRowClick={r => patch({ run: r.id })}
            actions={r => (
              <Button variant="text" size="sm" onClick={() => patch({ run: r.id })}>
                查看详情
              </Button>
            )}
          />
        )}
      </Card>
      {runId ? (
        <RunDetail runId={runId} onClose={() => patch({ run: null })}
          onChanged={() => runsRes.reload(true)} />
      ) : null}
    </div>
  );
}

function RunDetail({ runId, onClose, onChanged }) {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const canResume = hasPermission('workflow:execute');
  const [comment, setComment] = useState('');
  const [confirm, setConfirm] = useState(null);
  const [busy, setBusy] = useState(false);

  const detailRes = useResource(
    () => api.get(`/workflows/runs/${enc(runId)}`), [runId], { pollMs: 8000 });
  const run = detailRes.data?.run || detailRes.data || null;
  const nodeRuns = listOf(detailRes.data, 'nodeRuns');
  const replayRes = useResource(
    () => api.get(`/workflows/runs/${enc(runId)}/replay`).catch(() => ({ steps: [] })),
    [runId]);
  const steps = listOf(replayRes.data, 'steps');
  const awaiting = String(run?.status || '').toLowerCase() === 'awaiting_hitl';

  const resume = async approved => {
    setBusy(true);
    try {
      await api.post(`/workflows/runs/${enc(runId)}/resume`,
        { approved, comment: comment.trim() });
      toast.success(approved ? '审批已通过，运行继续' : '审批已拒绝');
      setComment('');
      detailRes.reload(true);
      onChanged?.();
    } catch (err) {
      toast.error(errorMessage(err, '审批提交失败'));
    } finally {
      setBusy(false);
      setConfirm(null);
    }
  };

  return (
    <Drawer open wide title="工作流运行详情" onClose={onClose}>
      {detailRes.error && !detailRes.loading ? (
        <ErrorState error={detailRes.error} onRetry={() => detailRes.reload()} />
      ) : !run ? (
        <SkeletonRows rows={6} />
      ) : (
        <div>
          <Toolbar>
            <RunStatusTag status={run.status} />
            <span className="mono small">{run.id}</span>
            <Toolbar.Spacer />
            <Button size="sm" icon="refresh" loading={detailRes.loading}
              onClick={() => { detailRes.reload(); replayRes.reload(true); }}>刷新</Button>
            {run.conversation_id ? (
              <Button size="sm" onClick={() => navigate('chat',
                { conversation: run.conversation_id })}>查看对话</Button>
            ) : null}
          </Toolbar>

          <dl className="kv">
            <dt>工作流</dt>
            <dd>{run.workflow_id || '—'}
              {run.workflow_version !== undefined
                ? ` · v${run.workflow_version}` : ''}</dd>
            <dt>项目</dt><dd>{run.project_id || '—'}</dd>
            <dt>对话 ID</dt><dd className="mono small">{run.conversation_id || '—'}</dd>
            <dt>开始时间</dt><dd>{formatTime(run.started_at)}</dd>
            <dt>结束时间</dt><dd>{run.finished_at ? formatTime(run.finished_at) : '—'}</dd>
            {run.pending_hitl_node_id
              ? (<><dt>待审批节点</dt><dd>{run.pending_hitl_node_id}</dd></>) : null}
          </dl>
          {run.error ? (
            <div style={{ margin: '12px 0' }}>
              <Alert tone="error">{String(run.error)}</Alert>
            </div>
          ) : null}

          {awaiting ? (
            <Card pad title="人工审批">
              {canResume ? (
                <div>
                  <Field label="审批意见（可选）">
                    <Textarea rows={2} value={comment}
                      placeholder="填写通过或拒绝的理由…"
                      onChange={e => setComment(e.target.value)} />
                  </Field>
                  <div style={{ display: 'flex', gap: 8 }}>
                    <Button variant="primary" loading={busy}
                      onClick={() => resume(true)}>通过并继续</Button>
                    <Button variant="danger" disabled={busy}
                      onClick={() => setConfirm(true)}>拒绝</Button>
                  </div>
                </div>
              ) : (
                <p className="muted small">当前账号没有 workflow:execute 权限，无法审批。</p>
              )}
            </Card>
          ) : null}

          <h4 style={{ margin: '20px 0 10px' }}>节点运行（{formatNumber(nodeRuns.length)}）</h4>
          {nodeRuns.length ? (
            <Table
              columns={[
                {
                  key: 'node_id', label: '节点', ellipsis: true,
                  title: r => r.node_id || r.nodeId || '',
                  render: r => (
                    <span>{r.node_id || r.nodeId || '—'}
                      {r.type
                        ? <span className="muted small"> · {nodeTypeLabel(r.type)}</span>
                        : null}
                    </span>
                  )
                },
                {
                  key: 'status', label: '状态', width: 120,
                  render: r => <RunStatusTag status={r.status} />
                },
                {
                  key: 'started_at', label: '开始时间', width: 165,
                  render: r => formatTime(r.started_at || r.startedAt)
                },
                {
                  key: 'error', label: '错误', ellipsis: true,
                  title: r => (r.error ? String(r.error) : ''),
                  render: r => r.error
                    ? <span className="small" title={String(r.error)}>{String(r.error)}</span>
                    : '—'
                }
              ]}
              rows={nodeRuns} rowKey={r => r.id || r.node_id} loading={false}
              emptyTitle="暂无节点运行"
            />
          ) : <Empty title="暂无节点运行记录" />}

          <h4 style={{ margin: '20px 0 10px' }}>步骤回放（{formatNumber(steps.length)}）</h4>
          {steps.length ? (
            <div>
              {steps.map((step, i) => (
                <Card key={step.nodeRunId || step.step || i} pad
                  title={(
                    <span>
                      步骤 {step.step ?? i + 1} · {step.nodeId || step.node_id || '—'}
                      {' '}<RunStatusTag status={step.status} />
                    </span>
                  )}>
                  <p className="muted small" style={{ marginTop: 0 }}>
                    {formatTime(step.startedAt || step.started_at)}
                  </p>
                  {step.error ? (
                    <div style={{ marginBottom: 10 }}>
                      <Alert tone="error">{String(step.error)}</Alert>
                    </div>
                  ) : null}
                  {step.input !== undefined && step.input !== null ? (
                    <div style={{ marginBottom: 10 }}>
                      <p className="muted small">输入</p>
                      <JsonView value={step.input} maxHeight={180} />
                    </div>
                  ) : null}
                  {step.output !== undefined && step.output !== null ? (
                    <div>
                      <p className="muted small">输出</p>
                      <JsonView value={step.output} maxHeight={180} />
                    </div>
                  ) : null}
                </Card>
              ))}
            </div>
          ) : (
            <Empty title="暂无回放步骤"
              description="运行产生节点轨迹后可在此逐步回看输入与输出。" />
          )}
        </div>
      )}
      <Confirm open={Boolean(confirm)} title="拒绝审批" danger
        confirmLabel="拒绝" loading={busy}
        message="确定拒绝该审批节点吗？工作流将按拒绝路径处理或终止。"
        onConfirm={() => resume(false)} onCancel={() => setConfirm(null)} />
    </Drawer>
  );
}
