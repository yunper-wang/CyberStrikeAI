/**
 * 对话流式事件归约（从零实现，纯函数可测）。
 *
 * 协议（契约盘点 §6.1）：POST /agent/stream 或 /multi-agent/stream，
 * SSE 逐条推送 { type, message, data }，共 50+ 种 type，另有 pi_* 旧名
 * 与 piScope 旧字段需兼容归一。归约目标是可直接渲染的块列表：
 * reasoning（思考）/ tool（工具调用）/ note（状态提示）/ agent（子智能体
 * 回复）/ hitl（待审批）/ unknown（未识别事件，折叠展示原始 JSON，不丢弃）。
 * 任意畸形事件（null、字符串、data 非对象）都不得抛错。
 */

export const MAX_RAW_EVENTS = 200;
export const MAX_BLOCK_TEXT = 20000;
/**
 * 过程块上限：长任务 progress/tool/note 无上限累积时，每次重渲染都要
 * 遍历全部块（O(n²)）。超过上限折叠最早的块并留一条计数提示，
 * 正文（state.text）与用量不受影响。
 */
export const MAX_BLOCKS = 500;

const LEGACY_TYPES = {
  pi_pending_orphaned: 'agent_pending_orphaned',
  pi_model_retry: 'agent_model_retry',
  pi_model_failover: 'agent_model_failover',
  pi_stream_error: 'agent_stream_error'
};

/** 盘点 §6.1 事件 type 全集（归一后）。 */
export const KNOWN_EVENT_TYPES = new Set([
  'conversation', 'response_start', 'response_delta', 'response', 'done', 'usage',
  'error', 'cancelled', 'timeout', 'heartbeat',
  'thinking', 'thinking_stream_start', 'thinking_stream_delta',
  'reasoning_chain', 'reasoning_chain_stream_start', 'reasoning_chain_stream_delta',
  'tool_calls_detected', 'tool_call', 'tool_result', 'tool_result_delta',
  'iteration', 'iteration_limit_reached', 'planning', 'progress', 'message_saved',
  'agent_reply', 'agent_usage_summary', 'agent_empty_response_continue',
  'agent_run_retry', 'agent_model_retry', 'agent_model_failover',
  'agent_pending_orphaned', 'agent_stream_error',
  'finalization_check', 'finalization_auto_continue',
  'finalization_pending_tools_cancelled', 'user_interrupt_continue',
  'warning', 'hitl_interrupt', 'hitl_resumed', 'hitl_rejected',
  'hitl_audit_agent_started', 'hitl_audit_agent',
  'workflow_start', 'workflow_node_start', 'workflow_node_result',
  'workflow_branch_taken', 'workflow_branch_skipped', 'workflow_tool_start',
  'workflow_agent_output', 'workflow_hitl_waiting', 'workflow_hitl_checkpoint',
  'workflow_hitl_resumed', 'workflow_hitl_rejected', 'workflow_paused',
  'workflow_done'
]);

/** 事件 → 中文标题（状态提示块与原始事件列表共用）。 */
export const EVENT_LABELS = {
  conversation: '会话已绑定', response_start: '开始生成', response_delta: '生成中',
  response: '回复完成', done: '任务完成', error: '执行出错', usage: '用量更新',
  cancelled: '已停止生成', timeout: '执行超时', heartbeat: '心跳',
  thinking: '思考', reasoning_chain: '推理链',
  tool_calls_detected: '检测到工具调用', tool_call: '工具调用',
  tool_result: '工具结果', iteration: '执行轮次', planning: '规划中',
  progress: '执行进度', message_saved: '消息已保存',
  agent_reply: '子智能体回复', agent_usage_summary: '用量汇总',
  agent_empty_response_continue: '空回复，继续生成',
  agent_run_retry: '任务重试', agent_model_retry: '模型重试',
  agent_model_failover: '切换备用模型', agent_pending_orphaned: '待处理任务已回收',
  agent_stream_error: '流式连接出错', finalization_check: '收尾检查',
  finalization_auto_continue: '自动继续收尾',
  finalization_pending_tools_cancelled: '收尾时取消待执行工具',
  user_interrupt_continue: '中断后继续', warning: '警告',
  iteration_limit_reached: '已达轮次上限',
  hitl_interrupt: '等待人工审批', hitl_resumed: '审批通过，继续执行',
  hitl_rejected: '审批已拒绝', hitl_audit_agent_started: '审计智能体开始审核',
  hitl_audit_agent: '审计智能体审核结果',
  workflow_start: '工作流开始', workflow_node_start: '工作流节点开始',
  workflow_node_result: '工作流节点完成', workflow_branch_taken: '工作流分支命中',
  workflow_branch_skipped: '工作流分支跳过', workflow_tool_start: '工作流工具调用',
  workflow_agent_output: '工作流智能体输出', workflow_hitl_waiting: '工作流等待审批',
  workflow_hitl_checkpoint: '工作流审批检查点', workflow_hitl_resumed: '工作流审批通过',
  workflow_hitl_rejected: '工作流审批拒绝', workflow_paused: '工作流已暂停',
  workflow_done: '工作流完成'
};

export const TOOL_STATUS_LABELS = {
  running: '执行中', success: '成功', failed: '失败',
  blocked: '已拦截', cancelled: '已取消'
};

function str(value) {
  return value === undefined || value === null ? '' : String(value);
}
function asObject(value) {
  return value && typeof value === 'object' && !Array.isArray(value) ? value : null;
}

export function normalizeEventType(value) {
  const type = str(value).trim();
  return LEGACY_TYPES[type] || type;
}

/** 递归归一旧字段：piScope→agentScope，eventType 值走旧名映射。 */
export function normalizeEventValue(value) {
  if (Array.isArray(value)) return value.map(normalizeEventValue);
  if (!value || typeof value !== 'object') return value;
  const out = {};
  for (const [key, item] of Object.entries(value)) {
    const nextKey = key === 'piScope' ? 'agentScope' : key;
    out[nextKey] = key === 'eventType' ? normalizeEventType(item) : normalizeEventValue(item);
  }
  return out;
}

export function normalizeEvent(raw) {
  if (!raw || typeof raw !== 'object') return null;
  const event = normalizeEventValue(raw);
  event.type = normalizeEventType(event.type || event.eventType);
  if (typeof event.data === 'string') {
    try { event.data = JSON.parse(event.data); } catch { event.data = { text: event.data }; }
  }
  if (!asObject(event.data)) event.data = {};
  event.message = str(event.message);
  return event;
}

export function truncateText(value, limit = MAX_BLOCK_TEXT) {
  const text = str(value);
  if (text.length <= limit) return text;
  return `${text.slice(0, limit)}\n…（已截断，共 ${text.length} 字符）`;
}

export function prettyJson(value, limit = 6000) {
  if (value === undefined || value === null || value === '') return '';
  if (typeof value === 'string') {
    try { return truncateText(JSON.stringify(JSON.parse(value), null, 2), limit); }
    catch { return truncateText(value, limit); }
  }
  try { return truncateText(JSON.stringify(value, null, 2), limit); }
  catch { return truncateText(String(value), limit); }
}

export function createStreamState({ conversationId = '' } = {}) {
  return {
    conversationId: str(conversationId),
    runId: '',
    status: 'streaming', // streaming | done | error | cancelled | timeout
    text: '',
    blocks: [],
    events: [],
    error: '',
    notice: '',
    statusText: '正在连接…',
    messageId: '',
    userMessageId: '',
    userText: '',
    usage: null,
    droppedBlocks: 0,
    hitlPending: false,
    startedAt: Date.now(),
    endedAt: 0,
    seq: 0
  };
}

function nextId(state, prefix) {
  state.seq += 1;
  return `${prefix}-${state.seq}`;
}

const SILENT_TYPES = new Set([
  'heartbeat', 'response_delta', 'thinking_stream_delta',
  'reasoning_chain_stream_delta', 'tool_result_delta',
  // usage 每轮必发且是累计值：静默更新 state.usage（用量行渲染），
  // 不进原始事件列表、不成块。
  'usage', 'agent_usage_summary'
]);

function recordRaw(state, event) {
  if (SILENT_TYPES.has(event.type)) return;
  state.events.push({
    at: Date.now(), type: event.type,
    message: event.message, data: event.data ?? null
  });
  if (state.events.length > MAX_RAW_EVENTS) {
    state.events.splice(0, state.events.length - MAX_RAW_EVENTS);
  }
}

const FOLDED_TITLE = '过程已折叠';

function pushBlock(state, block) {
  state.blocks.push(block);
  if (state.blocks.length > MAX_BLOCKS) {
    const excess = state.blocks.length - MAX_BLOCKS;
    // 保留首条折叠提示，折叠其后最早的块。
    const hasFolded = state.blocks[0]?.kind === 'note'
      && state.blocks[0]?.title === FOLDED_TITLE;
    state.blocks.splice(hasFolded ? 1 : 0, excess);
    state.droppedBlocks = (state.droppedBlocks || 0) + excess;
    const foldedMessage = `已折叠最早的 ${state.droppedBlocks} 条过程记录（上限 ${MAX_BLOCKS} 条），正文与用量不受影响`;
    if (hasFolded) state.blocks[0].message = foldedMessage;
    else {
      state.blocks.unshift({
        kind: 'note', id: nextId(state, 'note'),
        title: FOLDED_TITLE, message: foldedMessage, tone: 'info'
      });
    }
  }
  return block;
}

// 高频状态类提示（进度/规划/轮次）只保留最新一条：逐条成块是
// 长任务块数爆炸的主要来源，历史值对用户无意义。
const COALESCING_NOTE_TITLES = new Set([
  EVENT_LABELS.progress, EVENT_LABELS.planning, EVENT_LABELS.iteration
]);

function pushNote(state, title, message, tone = 'info') {
  const text = truncateText(message);
  const last = state.blocks[state.blocks.length - 1];
  if (last?.kind === 'note' && last.title === title
    && (last.message === text || COALESCING_NOTE_TITLES.has(title))) {
    last.message = text;
    last.tone = tone;
    return last;
  }
  const block = { kind: 'note', id: nextId(state, 'note'), title, message: text, tone };
  return pushBlock(state, block);
}

function reasoningBlock(state, data, label) {
  const key = str(data.streamId || data.id);
  let block = key
    ? state.blocks.find(b => b.kind === 'reasoning' && b.key === key)
    : [...state.blocks].reverse().find(b => b.kind === 'reasoning' && b.open);
  if (!block) {
    block = {
      kind: 'reasoning', id: nextId(state, 'reason'), key,
      label, text: '', open: true
    };
    pushBlock(state, block);
  }
  return block;
}

function appendOrReplace(block, data) {
  const accumulated = data.accumulated ?? data.fullText;
  if (typeof accumulated === 'string' && accumulated) {
    block.text = truncateText(accumulated);
    return;
  }
  const delta = data.delta ?? data.text ?? data.content ?? '';
  if (delta) block.text = truncateText(block.text + str(delta));
}

function toolArgs(data) {
  const parsed = asObject(data.argumentsObj);
  if (parsed && Object.keys(parsed).length) return parsed;
  const args = data.arguments ?? data.argumentsObj ?? null;
  if (typeof args !== 'string') return args;
  if (!args.trim()) return null;
  try { return JSON.parse(args); } catch { return args; }
}

function toolStatus(data) {
  const explicit = str(data.displayStatus || data.status).toLowerCase();
  if (explicit === 'cancelled' || explicit === 'canceled') return 'cancelled';
  if (explicit === 'blocked') return 'blocked';
  if (explicit === 'background_running' || explicit === 'running') return 'running';
  if (data.isError === true || data.success === false) return 'failed';
  return 'success';
}

function findTool(state, { toolCallId, toolName, agentName }) {
  const sameAgent = b => !agentName || !b.agentName || b.agentName === agentName;
  if (toolCallId) {
    const byId = state.blocks.filter(
      b => b.kind === 'tool' && b.toolCallId === toolCallId && sameAgent(b));
    if (byId.length) return byId.find(b => !b.hasResult) || byId[byId.length - 1];
  }
  if (!toolName) return null;
  return state.blocks.find(b => b.kind === 'tool' && !b.hasResult
    && b.toolName === toolName && sameAgent(b) && (!toolCallId || !b.toolCallId)) || null;
}

function upsertTool(state, data, message, { isResult = false, isDelta = false } = {}) {
  const identity = {
    toolCallId: str(data.toolCallId || data.id),
    toolName: str(data.toolName || data.name),
    agentName: str(data.agentName)
  };
  let tool = findTool(state, identity);
  if (!tool) {
    tool = {
      kind: 'tool', id: nextId(state, 'tool'),
      toolCallId: identity.toolCallId, toolName: identity.toolName,
      agentName: identity.agentName, agentScope: str(data.agentScope),
      args: null, result: '', status: 'running', hasResult: false,
      startedAt: Date.now(), endedAt: 0, durationMs: null,
      detailId: str(data.processDetailId || data.detailId),
      argsDeferred: false, resultDeferred: false
    };
    pushBlock(state, tool);
  }
  tool.toolName = tool.toolName || identity.toolName;
  tool.agentName = tool.agentName || identity.agentName;
  if (data.processDetailId || data.detailId) {
    tool.detailId = str(data.processDetailId || data.detailId);
  }
  const args = toolArgs(data);
  if (args !== null && (tool.args === null
    || (asObject(tool.args) && !Object.keys(tool.args).length))) {
    tool.args = args;
    tool.argsDeferred = false;
  }
  if (data._argsDeferred) tool.argsDeferred = true;

  if (!isResult && !isDelta) {
    state.statusText = identity.toolName
      ? `正在调用工具 ${identity.toolName}…` : '正在调用工具…';
    return tool;
  }
  const rawResult = data.resultPreview ?? data.result ?? data.error
    ?? data.delta ?? data.text ?? (message?.trim() ? message : undefined);
  if (isDelta) {
    if (rawResult !== undefined && rawResult !== null) {
      tool.result = truncateText(tool.result + str(rawResult), 8000);
    }
    return tool;
  }
  tool.hasResult = true;
  tool.status = toolStatus(data);
  tool.endedAt = Date.now();
  const explicitMs = Number(data.durationMs ?? data.duration_ms ?? data.elapsedMs);
  tool.durationExplicit = Number.isFinite(explicitMs) && explicitMs >= 0;
  tool.durationMs = tool.durationExplicit
    ? explicitMs
    : (tool.startedAt ? Math.max(0, tool.endedAt - tool.startedAt) : null);
  if (rawResult !== undefined && rawResult !== null && str(rawResult) !== '') {
    tool.result = prettyJson(rawResult, 8000);
    tool.resultDeferred = false;
  } else if (data._payloadDeferred) {
    tool.resultDeferred = true;
  }
  state.statusText = tool.status === 'failed' ? '工具执行失败，继续处理…'
    : tool.status === 'blocked' ? '工具调用被拦截，继续处理…' : '工具执行完成，继续生成…';
  return tool;
}

function finish(state, status, notice) {
  state.status = status;
  state.endedAt = Date.now();
  state.statusText = '';
  if (notice) state.notice = notice;
  for (const block of state.blocks) {
    if (block.kind === 'reasoning') block.open = false;
    if (block.kind === 'tool' && block.status === 'running' && status !== 'done') {
      block.endedAt = Date.now();
      if (block.startedAt && block.durationMs == null) {
        block.durationMs = Math.max(0, block.endedAt - block.startedAt);
      }
      block.status = status === 'cancelled' ? 'cancelled' : block.status;
    }
  }
}

const NOTE_TYPES = {
  warning: 'warning', iteration_limit_reached: 'warning',
  agent_pending_orphaned: 'warning', agent_empty_response_continue: 'info',
  agent_run_retry: 'warning', agent_model_retry: 'warning',
  agent_model_failover: 'warning', finalization_check: 'info',
  finalization_auto_continue: 'info',
  finalization_pending_tools_cancelled: 'warning',
  user_interrupt_continue: 'info', hitl_audit_agent_started: 'info',
  hitl_audit_agent: 'info'
};

const TERMINAL_STREAM_STATUSES = new Set(['done', 'error', 'cancelled', 'timeout']);

/**
 * 归约单个事件（原地修改 state 并返回，调用方负责触发重渲染）。
 * 未知 type 收进 unknown 块；畸形输入原样返回，绝不抛错。
 */
export function applyStreamEvent(state, rawEvent) {
  if (!state || typeof state !== 'object') return state;
  let event;
  try { event = normalizeEvent(rawEvent); } catch { return state; }
  if (!event || !event.type) return state;
  const { type, message, data } = event;
  try {
    // 终态吸收（幂等）：已进入 done/error/cancelled/timeout 后，
    // 后续事件不得翻转状态或重复成终态 note。后端终态序列是
    // 「cancelled/error/timeout + done(status=…)」，done 必须被吸收
    // 而不是把已取消/出错翻成完成。仅允许补齐标识、终态正文
    // （优先于部分文本）与用量。
    if (TERMINAL_STREAM_STATUSES.has(state.status)) {
      if (data.messageId) state.messageId = str(data.messageId);
      if (data.conversationId) state.conversationId = str(data.conversationId);
      if (type === 'usage' || type === 'agent_usage_summary') {
        state.usage = data;
      } else if (TERMINAL_STREAM_STATUSES.has(type) || type === 'response') {
        const finalText = data.content ?? data.text ?? data.accumulated
          ?? (type === 'done' || type === 'response' ? message : '');
        if (typeof finalText === 'string' && finalText) {
          state.text = truncateText(finalText, 100000);
        }
        if (data.usage) state.usage = data.usage;
      }
      return state;
    }
    recordRaw(state, event);
    if (data.runId) state.runId = str(data.runId);
    switch (type) {
      case 'heartbeat':
        break;
      case 'conversation':
        if (data.conversationId || data.id) {
          state.conversationId = str(data.conversationId || data.id);
        }
        if (data.runId) state.runId = str(data.runId);
        state.statusText = '已连接，正在生成…';
        break;
      case 'message_saved':
        // 旧契约：message_saved 只回传 userMessageId；data.id 可能是用户消息，
        // 不能当助手 messageId，否则对账永远命中不了。助手 ID 只认显式字段。
        if (data.assistantMessageId) state.messageId = str(data.assistantMessageId);
        else if (data.messageId && data.messageId !== data.userMessageId) {
          state.messageId = str(data.messageId);
        }
        if (data.userMessageId) state.userMessageId = str(data.userMessageId);
        break;
      case 'response_start':
        state.status = 'streaming';
        state.statusText = '正在生成回复…';
        break;
      case 'response_delta': {
        const accumulated = data.accumulated ?? data.fullText;
        if (typeof accumulated === 'string' && accumulated) {
          state.text = truncateText(accumulated, 100000);
        } else {
          const delta = data.delta ?? data.text ?? data.content ?? message;
          if (delta) state.text = truncateText(state.text + str(delta), 100000);
        }
        state.statusText = '正在生成回复…';
        break;
      }
      case 'response': {
        // 旧契约正文在 event.message，data 只带 conversationId/messageId；
        // 只读 data 会丢正文（回复区空白）。两处都认，data 优先。
        const finalText = data.content ?? data.text ?? data.accumulated ?? message;
        if (typeof finalText === 'string' && finalText) {
          state.text = truncateText(finalText, 100000);
        }
        if (data.conversationId) state.conversationId = str(data.conversationId);
        if (data.messageId) state.messageId = str(data.messageId);
        if (data.finalizable !== undefined) state.finalizable = data.finalizable;
        if (data.usage) state.usage = data.usage;
        break;
      }
      case 'thinking_stream_start':
      case 'reasoning_chain_stream_start':
        reasoningBlock(state, data, type.startsWith('reasoning') ? '推理链' : '思考');
        state.statusText = '正在思考…';
        break;
      case 'thinking_stream_delta':
      case 'reasoning_chain_stream_delta': {
        const block = reasoningBlock(
          state, data, type.startsWith('reasoning') ? '推理链' : '思考');
        appendOrReplace(block, data);
        state.statusText = '正在思考…';
        break;
      }
      case 'thinking':
      case 'reasoning_chain': {
        const block = reasoningBlock(state, data, type === 'reasoning_chain' ? '推理链' : '思考');
        const text = data.content ?? data.text ?? data.accumulated ?? message;
        if (text) block.text = truncateText(text);
        block.open = false;
        break;
      }
      case 'tool_calls_detected': {
        const calls = Array.isArray(data.toolCalls) ? data.toolCalls
          : Array.isArray(data.tools) ? data.tools : [];
        if (calls.length) {
          calls.forEach(call => upsertTool(state, asObject(call) || { toolName: str(call) }, ''));
        } else {
          pushNote(state, EVENT_LABELS[type], message || '模型决定调用工具');
        }
        state.statusText = '准备调用工具…';
        break;
      }
      case 'tool_call':
        upsertTool(state, data, message);
        break;
      case 'tool_result':
        upsertTool(state, data, message, { isResult: true });
        break;
      case 'tool_result_delta':
        upsertTool(state, data, message, { isDelta: true });
        break;
      case 'iteration': {
        const current = data.iteration ?? data.current ?? data.round;
        const max = data.maxIterations ?? data.max ?? data.limit;
        const label = current !== undefined
          ? `第 ${current}${max !== undefined ? ` / ${max}` : ''} 轮执行`
          : (message || '继续执行');
        state.statusText = label;
        pushNote(state, EVENT_LABELS[type], label);
        break;
      }
      case 'planning':
        state.statusText = message || '正在规划…';
        pushNote(state, EVENT_LABELS[type], message || str(data.plan ?? data.text));
        break;
      case 'progress': {
        state.statusText = message || str(data.text ?? data.stage) || '执行中…';
        if (data.runId) state.runId = str(data.runId);
        // 阶段/周期进度只更新状态行，不逐条成块，避免长任务刷屏；
        // 其余 progress（重试、切换模型等）保留为提示块。
        const transient = data.progress === true
          || ['run_started', 'turn_started', 'tool_call_delta',
            'turn_finished', 'run_finished', 'segment_wrapup']
            .includes(str(data.stage));
        if (message && !transient) pushNote(state, EVENT_LABELS[type], message);
        break;
      }
      case 'agent_reply': {
        const text = data.content ?? data.text ?? message;
        pushBlock(state, {
          kind: 'agent', id: nextId(state, 'agent'),
          agentName: str(data.agentName || data.name) || '子智能体',
          text: truncateText(text)
        });
        break;
      }
      case 'usage':
      case 'agent_usage_summary':
        // 累计用量：静默更新，用量行（live.usage）渲染，不成块。
        state.usage = data;
        break;
      case 'hitl_interrupt':
        state.hitlPending = true;
        state.statusText = '等待人工审批…';
        pushBlock(state, {
          kind: 'hitl', id: nextId(state, 'hitl'),
          interruptId: str(data.interruptId || data.id),
          toolName: str(data.toolName),
          args: toolArgs(data),
          message: truncateText(message)
        });
        break;
      case 'hitl_resumed':
        state.hitlPending = false;
        pushNote(state, EVENT_LABELS[type], message || '审批已通过', 'success');
        break;
      case 'hitl_rejected':
        state.hitlPending = false;
        pushNote(state, EVENT_LABELS[type], message || '审批已被拒绝', 'warning');
        break;
      case 'done': {
        // 终态正文优先于流式部分文本（部分文本可能被截断/改写）。
        const finalText = data.content ?? data.text ?? message;
        if (typeof finalText === 'string' && finalText) {
          state.text = truncateText(finalText, 100000);
        }
        if (data.messageId) state.messageId = str(data.messageId);
        if (data.conversationId) state.conversationId = str(data.conversationId);
        // done 只是流结束标记，真实终态看 data.status：取消/失败/
        // 超时不得被 done 误报为完成（旧后端取消也发 done）。
        const doneStatus = str(data.status).toLowerCase();
        if (doneStatus === 'cancelled' || doneStatus === 'canceled') {
          finish(state, 'cancelled', '已停止生成');
          pushNote(state, EVENT_LABELS.cancelled, '生成已被停止', 'warning');
        } else if (doneStatus === 'failed' || doneStatus === 'error') {
          state.error = state.error || message || '执行出错';
          finish(state, 'error', state.error);
          pushNote(state, EVENT_LABELS.error, state.error, 'error');
        } else if (doneStatus === 'timeout') {
          finish(state, 'timeout', message || '执行超时');
          pushNote(state, EVENT_LABELS.timeout, message || '执行超时', 'error');
        } else {
          finish(state, 'done');
        }
        break;
      }
      case 'cancelled': {
        const finalText = data.content ?? data.text;
        if (typeof finalText === 'string' && finalText) {
          state.text = truncateText(finalText, 100000);
        }
        if (data.messageId) state.messageId = str(data.messageId);
        if (data.conversationId) state.conversationId = str(data.conversationId);
        finish(state, 'cancelled', message || '已停止生成');
        pushNote(state, EVENT_LABELS[type], message || '生成已被停止', 'warning');
        break;
      }
      case 'timeout':
        if (data.messageId) state.messageId = str(data.messageId);
        if (data.conversationId) state.conversationId = str(data.conversationId);
        finish(state, 'timeout', message || '执行超时');
        pushNote(state, EVENT_LABELS[type], message || '执行超时', 'error');
        break;
      case 'error':
      case 'agent_stream_error': {
        const text = str(data.error?.message || data.error || data.message || message)
          || '执行出错';
        if (data.messageId) state.messageId = str(data.messageId);
        if (data.conversationId) state.conversationId = str(data.conversationId);
        state.error = text;
        finish(state, 'error', text);
        pushNote(state, EVENT_LABELS[type], text, 'error');
        break;
      }
      default:
        if (type.startsWith('workflow_')) {
          const tone = type === 'workflow_done' ? 'success'
            : type.includes('rejected') || type === 'workflow_paused' ? 'warning' : 'info';
          const detail = message || str(data.nodeName ?? data.node ?? data.text ?? data.output);
          pushNote(state, EVENT_LABELS[type] || '工作流事件', detail, tone);
          state.statusText = EVENT_LABELS[type] || '工作流执行中…';
          if (type === 'workflow_agent_output' && (data.output || data.text)) {
            pushBlock(state, {
              kind: 'agent', id: nextId(state, 'agent'),
              agentName: str(data.agentName) || '工作流智能体',
              text: truncateText(data.output ?? data.text)
            });
          }
        } else if (type in NOTE_TYPES) {
          const text = message || str(data.text ?? data.reason ?? data.detail);
          pushNote(state, EVENT_LABELS[type] || type, text, NOTE_TYPES[type]);
          if (text) state.statusText = text;
        } else {
          pushBlock(state, {
            kind: 'unknown', id: nextId(state, 'unknown'),
            type, message: truncateText(message), data
          });
        }
        break;
    }
  } catch {
    // 单个事件归约失败不影响整条流：收进未知块保留原始信息。
    try {
      pushBlock(state, {
        kind: 'unknown', id: nextId(state, 'unknown'),
        type, message: truncateText(message), data
      });
    } catch { /* 状态已损坏时放弃该事件 */ }
  }
  return state;
}

/** 批量归约（测试与历史回放用）。 */
export function reduceStreamEvents(events, init) {
  const state = createStreamState(init);
  for (const event of Array.isArray(events) ? events : []) applyStreamEvent(state, event);
  return state;
}

/**
 * 历史消息 processDetails[] → 块列表。条目形状兼容
 * { eventType|type, message, data, id }；正文类事件不重复成块。
 */
export function blocksFromProcessDetails(details) {
  const state = createStreamState();
  // 不能预设终态：终态吸收会吞掉全部历史事件。回放完再标记 done。
  for (const item of Array.isArray(details) ? details : []) {
    if (!item || typeof item !== 'object') continue;
    const type = normalizeEventType(item.eventType || item.type);
    if (['response', 'response_delta', 'response_start', 'done', 'conversation',
      'heartbeat', 'message_saved'].includes(type)) continue;
    const data = { ...(asObject(item.data) || {}) };
    if (item.id && !data.processDetailId) data.processDetailId = item.id;
    applyStreamEvent(state, { type, message: item.message, data });
  }
  state.status = 'done';
  // 历史重建的本地计时无意义：无后端显式耗时则不展示，避免假耗时。
  for (const block of state.blocks) {
    if (block.kind === 'tool' && !block.durationExplicit) block.durationMs = null;
  }
  return state.blocks;
}

/**
 * 流结束后回拉会话对账：本轮回复是否已落库。
 *
 * 假阴性路径（曾误报「尚未确认」）：后端落库延迟回拉太早；messageId
 * 未回传或形状不同（message_saved 只回 userMessageId）；正文在
 * processDetails 的 response 事件里而非 content；content 字段别名。
 * 因此判定放宽为多路命中，任一成立即落库：
 * 1. messageId 命中且该消息有正文/过程详情（本地有正文时历史须有正文）；
 * 2. userMessageId 或本轮用户文本命中，其后存在助手消息（正文或终态详情）；
 * 3. 历史助手正文（content 或 processDetails response 文本）与本地流文本
 *    互相包含/前缀重合；
 * 4. 无任何标识时，末条助手消息含终态详情（error/cancelled/timeout/done）。
 * 终态详情只在上述作用域内认，不拿旧轮次的 error 冒充本轮落库。
 */
const TERMINAL_DETAIL_TYPES = new Set(['error', 'cancelled', 'timeout', 'done']);

function messageText(m) {
  return str(m?.content ?? m?.text ?? m?.message).trim();
}
function detailText(d) {
  const data = asObject(d?.data) || {};
  return str(data.content ?? data.text ?? data.accumulated ?? d?.message).trim();
}
function normalizeForMatch(text) {
  return str(text).replace(/\s+/g, ' ').trim();
}
function textsMatch(a, b) {
  const x = normalizeForMatch(a);
  const y = normalizeForMatch(b);
  if (!x || !y) return false;
  if (x === y) return true;
  const [short, long] = x.length <= y.length ? [x, y] : [y, x];
  if (short.length >= 12 && long.includes(short)) return true;
  // 前缀重合：一方被截断/续写时，前 60 字一致即视为同一回复。
  const head = Math.min(60, short.length);
  return head >= 20 && x.slice(0, head) === y.slice(0, head);
}
function assistantPersisted(m, liveText) {
  if (!m || typeof m !== 'object') return false;
  const text = messageText(m);
  const details = Array.isArray(m.processDetails) ? m.processDetails : [];
  if (text) return true;
  if (details.some(d => TERMINAL_DETAIL_TYPES
    .has(normalizeEventType(d?.eventType || d?.type)))) return true;
  if (liveText && details.some(d => textsMatch(detailText(d), liveText))) return true;
  // 本地无正文（纯工具轮次）且历史已有过程详情：算落库。
  if (!liveText && details.length) return true;
  return false;
}

export function isRunPersisted(conversationPayload, live) {
  const messages = conversationPayload?.messages
    || conversationPayload?.items
    || conversationPayload?.conversation?.messages || [];
  if (!Array.isArray(messages) || !live) return false;
  const liveText = str(live.text).trim();

  // 1) messageId 直达
  if (live.messageId) {
    const hit = messages.find(m => m && str(m.id) === str(live.messageId));
    if (hit && assistantPersisted(hit, liveText)) return true;
    if (hit && !liveText && messageText(hit)) return true;
  }

  // 2) 本轮用户消息定位 → 其后助手消息
  let userIdx = -1;
  if (live.userMessageId) {
    userIdx = messages.findIndex(m => m && str(m.id) === str(live.userMessageId));
  }
  if (userIdx < 0 && live.userText) {
    const wanted = normalizeForMatch(live.userText);
    for (let i = messages.length - 1; i >= 0; i -= 1) {
      const m = messages[i];
      if (m?.role === 'user' && normalizeForMatch(messageText(m)) === wanted) {
        userIdx = i;
        break;
      }
    }
  }
  if (userIdx >= 0) {
    const after = messages.slice(userIdx + 1)
      .filter(m => m && m.role !== 'user');
    if (after.some(m => assistantPersisted(m, liveText))) return true;
    // 本轮用户消息已定位但助手未落库：未确认，不拿旧轮次正文冒充。
    return false;
  }

  // 3) 正文相似命中（messageId 缺失/形状不同时的兜底）
  if (liveText) {
    for (const m of messages) {
      if (!m || m.role === 'user') continue;
      if (textsMatch(messageText(m), liveText)) return true;
      const details = Array.isArray(m.processDetails) ? m.processDetails : [];
      if (details.some(d => textsMatch(detailText(d), liveText))) return true;
    }
  }

  // 4) 无标识兜底：末条助手终态详情
  if (!live.messageId && !live.userMessageId && !live.userText) {
    const last = [...messages].reverse().find(m => m && m.role !== 'user');
    const details = Array.isArray(last?.processDetails) ? last.processDetails : [];
    if (details.some(d => TERMINAL_DETAIL_TYPES
      .has(normalizeEventType(d?.eventType || d?.type)))) return true;
  }
  return false;
}

/** 已用时文案：45s / 3m20s / 1h05m。startedAt 为毫秒时间戳。 */
export function formatElapsed(startedAt, now = Date.now()) {
  const start = Number(startedAt) || 0;
  if (!start) return '';
  const totalSec = Math.max(0, Math.floor((now - start) / 1000));
  if (totalSec < 60) return `${totalSec}s`;
  const minutes = Math.floor(totalSec / 60);
  if (minutes < 60) return `${minutes}m${String(totalSec % 60).padStart(2, '0')}s`;
  const hours = Math.floor(minutes / 60);
  return `${hours}h${String(minutes % 60).padStart(2, '0')}m`;
}

const TERMINAL_RUN_STATUSES = new Set([
  'completed', 'failed', 'timeout', 'cancelled', 'interrupted'
]);

export function isTerminalRunStatus(status) {
  return TERMINAL_RUN_STATUSES.has(str(status).toLowerCase());
}

/**
 * GET /api/agent/runs/{id} 终态 → 可喂给 applyStreamEvent 的合成事件；
 * 非终态返回 null。response 形状兼容
 * { assistant_message: { content, id }, conversation_id } 与
 * { assistantMessage: { content, id }, conversationId }。
 */
export function terminalRunEvent(payload) {
  if (!payload || typeof payload !== 'object') return null;
  const status = str(payload.status).toLowerCase();
  if (!isTerminalRunStatus(status)) return null;
  const runId = str(payload.runId || payload.run_id);
  const conversationId = str(payload.conversationId || payload.conversation_id);
  if (status === 'completed' || status === 'cancelled') {
    const response = asObject(payload.response) || {};
    const assistant = asObject(response.assistant_message)
      || asObject(response.assistantMessage) || {};
    const content = str(assistant.content ?? response.content ?? response.text);
    return {
      type: status === 'cancelled' ? 'cancelled' : 'done',
      message: content,
      data: {
        runId,
        conversationId: conversationId
          || str(response.conversation_id || response.conversationId),
        messageId: str(assistant.id || response.messageId),
        content
      }
    };
  }
  if (status === 'timeout') {
    return {
      type: 'timeout',
      message: str(payload.error) || '执行超时',
      data: { runId, conversationId }
    };
  }
  return {
    type: 'error',
    message: str(payload.error) || '执行失败',
    data: { runId, conversationId, error: str(payload.error) }
  };
}
