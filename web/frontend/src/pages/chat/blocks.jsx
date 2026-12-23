import { useEffect, useRef, useState } from 'react';
import { api, errorMessage } from '../../lib/http.js';
import { formatDuration as formatDurationMs, formatRelative, formatTime } from '../../lib/format.js';
import {
  Alert, Button, copyToClipboard, Field, JsonView, MarkdownView, Tag, Textarea, useToast
} from '../../components/ui.jsx';
import { Icon } from '../../components/icons.jsx';
import { blocksFromProcessDetails, prettyJson, TOOL_STATUS_LABELS } from './stream.js';

/** 对话块渲染：思考 / 工具调用 / 状态提示 / 子智能体 / 未知事件。 */

const TOOL_TONES = {
  running: 'info', success: 'success', failed: 'danger',
  blocked: 'warning', cancelled: 'neutral'
};

/** 时长中文单位（与 lib/format 口径一致）；无值返回空串供条件渲染。 */
export function formatDuration(ms) {
  if (ms === null || ms === undefined || !Number.isFinite(Number(ms))) return '';
  return formatDurationMs(ms);
}

const copyText = (text, toast, okText) => copyToClipboard(String(text ?? ''), toast, okText);

function Fold({ title, extra, defaultOpen, tone, icon, mono, children }) {
  const ref = useRef(null);
  const touched = useRef(false); // 用户手动折叠/展开后，流式更新不再强制改状态
  useEffect(() => {
    if (!touched.current && defaultOpen && ref.current) ref.current.open = true;
  }, [defaultOpen]);
  return (
    <details ref={ref} className={icon ? 'tool-line' : 'fold-line'}>
      <summary onClick={() => { touched.current = true; }}>
        {icon ? <span className="tool-ic"><Icon name={icon} size={13} /></span> : null}
        <span className={mono ? 'tool-name' : undefined}>{title}</span>
        {extra}
        <span className="tool-chev" aria-hidden="true"><Icon name="chevronRight" size={14} /></span>
      </summary>
      <div className={icon ? 'tool-body' : 'fold-body'}>{children}</div>
    </details>
  );
}

function ToolBlock({ block }) {
  const toast = useToast();
  const [detail, setDetail] = useState(null);
  const [loadingDetail, setLoadingDetail] = useState(false);
  const deferred = (block.argsDeferred && block.args === null)
    || (block.resultDeferred && !block.result);
  const loadDetail = async () => {
    if (!block.detailId) return;
    setLoadingDetail(true);
    try {
      const payload = await api.get(`/process-details/${encodeURIComponent(block.detailId)}`);
      setDetail(payload?.processDetail || payload);
    } catch (err) {
      toast.error(errorMessage(err, '加载过程详情失败'));
    } finally {
      setLoadingDetail(false);
    }
  };
  return (
    <Fold icon="terminal" mono
      title={block.toolName || '未命名工具'}
      defaultOpen={block.status === 'running' || block.status === 'failed'}
      extra={(
        <>
          <span className={`tool-state tone-${TOOL_TONES[block.status] || 'neutral'}`}>
            <span className="dot" aria-hidden="true" />
            {TOOL_STATUS_LABELS[block.status] || block.status}
          </span>
          {block.agentName ? <Tag>{block.agentName}</Tag> : null}
          {block.agentScope ? <Tag tone="info">{block.agentScope}</Tag> : null}
          {formatDuration(block.durationMs)
            ? <span className="tool-dur">耗时 {formatDuration(block.durationMs)}</span>
            : block.status === 'running'
              ? <span className="tool-dur">执行中…</span> : null}
        </>
      )}>
      {block.args !== null && block.args !== undefined && block.args !== '' ? (
        <>
          <div className="tool-body-label">
            调用参数
            <Button variant="text" size="sm" icon="copy"
              onClick={() => copyText(typeof block.args === 'string' ? block.args : JSON.stringify(block.args, null, 2), toast, '参数已复制')}>
              复制
            </Button>
          </div>
          <JsonView value={block.args} maxHeight={220} />
        </>
      ) : null}
      {block.result ? (
        <>
          <div className="tool-body-label">
            执行结果
            <Button variant="text" size="sm" icon="copy"
              onClick={() => copyText(block.result, toast, '结果已复制')}>复制</Button>
          </div>
          <pre className="json-view" style={{ maxHeight: 260 }}>{block.result}</pre>
        </>
      ) : block.status === 'running' ? (
        <p className="muted small" style={{ margin: 0 }}>执行中，等待结果…</p>
      ) : null}
      {deferred && block.detailId && !detail ? (
        <Button size="sm" icon="eye" loading={loadingDetail} onClick={loadDetail}
          style={{ marginTop: 8 }}>
          加载完整参数/结果
        </Button>
      ) : null}
      {detail ? (
        <div style={{ marginTop: 8 }}>
          <div className="tool-body-label">过程详情</div>
          <JsonView value={detail} maxHeight={300} />
        </div>
      ) : null}
    </Fold>
  );
}

export function BlockView({ block }) {
  switch (block.kind) {
    case 'reasoning':
      return (
        <Fold title={block.label || '思考'} defaultOpen={block.open}
          extra={block.open ? (
            <span className="tool-state tone-info"><span className="dot" aria-hidden="true" />思考中</span>
          ) : null}>
          <div style={{ whiteSpace: 'pre-wrap' }}>
            {block.text || '（思考内容为空）'}
          </div>
        </Fold>
      );
    case 'tool':
      return <ToolBlock block={block} />;
    case 'agent':
      return (
        <Fold title={block.agentName || '子智能体回复'} defaultOpen>
          <MarkdownView source={block.text} />
        </Fold>
      );
    case 'hitl':
      return (
        <div style={{ margin: '8px 0' }}>
          <Alert tone="warning">
            等待人工审批{block.toolName ? `：工具 ${block.toolName}` : ''}
            {block.message ? `。${block.message}` : ''}审批卡见下方待审批区。
          </Alert>
        </div>
      );
    case 'unknown':
      return (
        <Fold title={`未识别事件 ${block.type}`}
          extra={<Tag tone="warning">已保留原始数据</Tag>}>
          {block.message ? <p style={{ marginTop: 0 }}>{block.message}</p> : null}
          <JsonView value={block.data} maxHeight={220} />
        </Fold>
      );
    case 'note':
    default:
      return (
        <div style={{ margin: '8px 0' }}>
          <Alert tone={block.tone === 'error' ? 'error' : block.tone}>
            <strong>{block.title}</strong>
            {block.message ? <span>：{block.message}</span> : null}
          </Alert>
        </div>
      );
  }
}

export function BlocksView({ blocks }) {
  if (!blocks?.length) return null;
  return <div>{blocks.map(block => <BlockView key={block.id} block={block} />)}</div>;
}

/** 历史消息：用户克制浅块 / 智能体无气泡文本流 + processDetails 块。 */
export function MessageView({ message, canWrite, onDeleteTurn }) {
  const toast = useToast();
  const isUser = message.role === 'user';
  const blocks = isUser ? [] : blocksFromProcessDetails(message.processDetails);
  const copy = () => copyText(message.content || '', toast, '已复制消息内容');
  const actions = (
    <div className="msg-actions">
      <Button variant="text" size="sm" icon="copy" onClick={copy}>复制</Button>
      {canWrite && message.id ? (
        <Button variant="text" size="sm" icon="trash" className="danger"
          onClick={() => onDeleteTurn(message)}>删除本轮</Button>
      ) : null}
      {message.createdAt ? <span className="msg-time">{formatTime(message.createdAt)}</span> : null}
    </div>
  );
  if (isUser) {
    return (
      <div className="msg msg-user">
        <div className="msg-user-bubble">{String(message.content || '')}</div>
        {actions}
      </div>
    );
  }
  return (
    <div className="msg">
      <div className="msg-head">
        <span className="msg-agent-mark" aria-hidden="true">
          <Icon name="shield" size={13} strokeWidth={2.2} />
        </span>
        <span className="msg-agent-name">
          {message.role === 'assistant' ? '智能体' : message.role || '消息'}
        </span>
        {message.createdAt ? <span className="msg-time">{formatTime(message.createdAt)}</span> : null}
      </div>
      <div className="msg-prose">
        <MarkdownView source={message.content} />
        <BlocksView blocks={blocks} />
      </div>
      {actions}
    </div>
  );
}

/**
 * HITL 待审批卡：批准 / 拒绝（可改参数）/ 忽略。
 * POST /hitl/decision {interruptId, decision, comment, editedArguments?}，
 * POST /hitl/dismiss {interruptId}。409 时自动 dismiss 对账（旧行为）。
 */
export function HitlCard({ item, canDecide, onDone }) {
  const toast = useToast();
  const payload = item.payload && typeof item.payload === 'object' ? item.payload : item;
  const interruptId = String(item.id || item.interruptId || payload.interruptId || '');
  const toolName = item.toolName || payload.toolName || '';
  const args = payload.argumentsObj && typeof payload.argumentsObj === 'object'
    ? payload.argumentsObj : payload.arguments ?? item.arguments ?? null;
  const [comment, setComment] = useState('');
  const [argsText, setArgsText] = useState(() => (args ? prettyJson(args) : ''));
  const [busy, setBusy] = useState('');

  const decide = async decision => {
    let editedArguments;
    if (decision === 'approve' && argsText.trim() && argsText.trim() !== prettyJson(args).trim()) {
      try {
        editedArguments = JSON.parse(argsText);
      } catch {
        toast.error('修改后的参数不是合法 JSON');
        return;
      }
      if (!editedArguments || typeof editedArguments !== 'object' || Array.isArray(editedArguments)) {
        toast.error('修改后的参数必须是 JSON 对象');
        return;
      }
    }
    setBusy(decision);
    try {
      await api.post('/hitl/decision', {
        interruptId, decision, comment: comment.trim(), editedArguments
      });
      toast.success(decision === 'approve' ? '已批准，继续执行' : '已拒绝该工具调用');
      onDone?.();
    } catch (err) {
      if (err?.status === 409) {
        try {
          await api.post('/hitl/dismiss', { interruptId });
          toast.warning('该审批已失效，已自动清理');
          onDone?.();
        } catch (dismissErr) {
          // BUG-34 清理失败不假装已处理，卡片保留可重试
          toast.error(errorMessage(dismissErr, '审批已失效但清理失败，请刷新后重试'));
        }
      } else {
        toast.error(errorMessage(err, '审批操作失败'));
      }
    } finally {
      setBusy('');
    }
  };

  const dismiss = async () => {
    setBusy('dismiss');
    try {
      await api.post('/hitl/dismiss', { interruptId });
      toast.success('已忽略该审批提醒');
      onDone?.();
    } catch (err) {
      toast.error(errorMessage(err, '忽略失败'));
    } finally {
      setBusy('');
    }
  };

  return (
    <div className="hitl-card">
      <div className="hitl-head">
        <Icon name="shield" size={17} />
        <strong>工具调用待审批</strong>
        {toolName ? <Tag tone="warning">{toolName}</Tag> : null}
        {item.createdAt ? (
          <span className="muted small">{formatRelative(item.createdAt)}</span>
        ) : null}
      </div>
      {args ? (
        <Field label="调用参数（批准前可修改，须为 JSON 对象）">
          <Textarea code rows={4} value={argsText} disabled={!canDecide || Boolean(busy)}
            onChange={e => setArgsText(e.target.value)} />
        </Field>
      ) : null}
      <Field label="审批备注（选填）">
        <Textarea rows={2} value={comment} disabled={!canDecide || Boolean(busy)}
          placeholder="批准或拒绝的理由" onChange={e => setComment(e.target.value)} />
      </Field>
      <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
        <Button variant="primary" icon="check" loading={busy === 'approve'}
          disabled={!canDecide || !interruptId || Boolean(busy)}
          onClick={() => decide('approve')}>批准</Button>
        <Button variant="danger" icon="x" loading={busy === 'reject'}
          disabled={!canDecide || !interruptId || Boolean(busy)}
          onClick={() => decide('reject')}>拒绝</Button>
        <Button loading={busy === 'dismiss'}
          disabled={!canDecide || !interruptId || Boolean(busy)}
          onClick={dismiss}>忽略</Button>
        {!canDecide ? <span className="muted small">当前账号无审批权限（hitl:write）</span> : null}
      </div>
    </div>
  );
}
