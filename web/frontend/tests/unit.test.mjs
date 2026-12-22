/**
 * 纯函数单元测试（node --test tests/unit.test.mjs）。
 * 覆盖 chat stream.js 事件归约、settings yaml.js 解析/序列化、
 * lib/format.js 格式化与状态映射。只测纯函数，不连后端、不渲染。
 */
import { describe, test } from 'node:test';
import assert from 'node:assert/strict';

import {
  KNOWN_EVENT_TYPES,
  applyStreamEvent,
  blocksFromProcessDetails,
  createStreamState,
  isRunPersisted,
  normalizeEvent,
  normalizeEventType,
  prettyJson,
  reduceStreamEvents,
  truncateText
} from '../src/pages/chat/stream.js';
import { dumpYaml, parseYaml } from '../src/pages/settings/yaml.js';
import {
  displayValue,
  formatBytes,
  formatCount,
  formatDuration,
  formatShare,
  formatNumber,
  formatPercent,
  formatTime,
  severityMeta,
  statusMeta,
  truncate
} from '../src/lib/format.js';
import { GROUP1_STREAM_EVENTS } from './mock-group1.mjs';
import { ApiError, isKnowledgeDisabledError } from '../src/lib/http.js';

/* ---------------- chat stream 归约 ---------------- */

describe('stream: 事件归一', () => {
  test('旧 pi_* 类型名归一到新名', () => {
    assert.equal(normalizeEventType('pi_model_retry'), 'agent_model_retry');
    assert.equal(normalizeEventType('pi_stream_error'), 'agent_stream_error');
    assert.equal(normalizeEventType(' response_delta '), 'response_delta');
    assert.equal(normalizeEventType(undefined), '');
  });

  test('piScope 字段递归归一为 agentScope', () => {
    const event = normalizeEvent({
      type: 'tool_call',
      data: { piScope: 'sub', nested: [{ piScope: 'x', eventType: 'pi_model_failover' }] }
    });
    assert.equal(event.data.agentScope, 'sub');
    assert.equal(event.data.nested[0].agentScope, 'x');
    assert.equal(event.data.nested[0].eventType, 'agent_model_failover');
  });

  test('data 为 JSON 字符串时解析，坏 JSON 降级为 text', () => {
    assert.deepEqual(normalizeEvent({ type: 'done', data: '{"messageId":"m1"}' }).data,
      { messageId: 'm1' });
    assert.deepEqual(normalizeEvent({ type: 'done', data: 'oops' }).data, { text: 'oops' });
  });

  test('畸形事件不抛错', () => {
    assert.equal(normalizeEvent(null), null);
    assert.equal(normalizeEvent('x'), null);
    const state = createStreamState();
    for (const bad of [null, undefined, 42, 'x', {}, { type: 7 }, { type: 'done', data: [1] }]) {
      assert.doesNotThrow(() => applyStreamEvent(state, bad));
    }
  });
});

describe('stream: 正文与终态', () => {
  test('mock 流全程归约：正文、工具块、终态 done', () => {
    const state = reduceStreamEvents(GROUP1_STREAM_EVENTS);
    assert.equal(state.status, 'done');
    assert.equal(state.conversationId, 'conv-1');
    assert.equal(state.messageId, 'msg-2');
    assert.equal(state.text, '已完成初步探测，未发现高危问题。');
    const tool = state.blocks.find(b => b.kind === 'tool');
    assert.ok(tool, '应有工具块');
    assert.equal(tool.toolName, 'http_request');
    assert.equal(tool.status, 'success');
    assert.ok(state.blocks.some(b => b.kind === 'reasoning'));
  });

  test('response_delta accumulated 覆盖、delta 追加', () => {
    const state = reduceStreamEvents([
      { type: 'response_delta', data: { delta: '甲' } },
      { type: 'response_delta', data: { delta: '乙' } },
      { type: 'response_delta', data: { accumulated: '甲乙丙' } },
      { type: 'response_delta', data: { delta: '丁' } }
    ]);
    assert.equal(state.text, '甲乙丙丁');
  });

  test('error / cancelled / timeout 终态与提示块', () => {
    const err = reduceStreamEvents([{ type: 'error', data: { error: '连接失败' } }]);
    assert.equal(err.status, 'error');
    assert.equal(err.error, '连接失败');
    assert.equal(reduceStreamEvents([{ type: 'cancelled' }]).status, 'cancelled');
    assert.equal(reduceStreamEvents([{ type: 'timeout' }]).status, 'timeout');
  });

  test('done 携带 content 且正文为空时回填', () => {
    const state = reduceStreamEvents([{ type: 'done', data: { content: '最终回复' } }]);
    assert.equal(state.text, '最终回复');
    assert.equal(state.status, 'done');
  });
});

describe('stream: 块归约', () => {
  test('thinking 流式增量合并为一个思考块并在 thinking 时关闭', () => {
    const state = reduceStreamEvents([
      { type: 'thinking_stream_start', data: { streamId: 't1' } },
      { type: 'thinking_stream_delta', data: { streamId: 't1', delta: '先' } },
      { type: 'thinking_stream_delta', data: { streamId: 't1', delta: '查' } },
      { type: 'thinking', data: { streamId: 't1', content: '先查资产' } }
    ]);
    const blocks = state.blocks.filter(b => b.kind === 'reasoning');
    assert.equal(blocks.length, 1);
    assert.equal(blocks[0].text, '先查资产');
    assert.equal(blocks[0].open, false);
  });

  test('tool_call + tool_result 按 toolCallId 合并，失败状态标记', () => {
    const state = reduceStreamEvents([
      { type: 'tool_call', data: { toolCallId: 'c1', toolName: 'nmap', argumentsObj: { target: 'x' } } },
      { type: 'tool_result', data: { toolCallId: 'c1', toolName: 'nmap', result: '超时', success: false } }
    ]);
    const tools = state.blocks.filter(b => b.kind === 'tool');
    assert.equal(tools.length, 1);
    assert.equal(tools[0].status, 'failed');
  });

  test('hitl_interrupt 置 pending，resumed 清除', () => {
    const state = createStreamState();
    applyStreamEvent(state, {
      type: 'hitl_interrupt',
      data: { interruptId: 'h1', toolName: 'shell_exec' },
      message: '需要审批'
    });
    assert.equal(state.hitlPending, true);
    assert.equal(state.blocks.at(-1).kind, 'hitl');
    applyStreamEvent(state, { type: 'hitl_resumed' });
    assert.equal(state.hitlPending, false);
  });

  test('未知事件收进 unknown 块不丢弃，已知类型全集非空', () => {
    const state = reduceStreamEvents([{ type: 'brand_new_event', data: { a: 1 } }]);
    assert.equal(state.blocks[0].kind, 'unknown');
    assert.equal(state.blocks[0].type, 'brand_new_event');
    assert.ok(KNOWN_EVENT_TYPES.size >= 50);
  });

  test('workflow 事件成提示块，agent_output 成子智能体块', () => {
    const state = reduceStreamEvents([
      { type: 'workflow_node_start', data: { nodeName: '扫描' } },
      { type: 'workflow_agent_output', data: { output: '发现开放端口' } },
      { type: 'workflow_done' }
    ]);
    assert.ok(state.blocks.some(b => b.kind === 'note'));
    assert.ok(state.blocks.some(b => b.kind === 'agent' && b.text === '发现开放端口'));
  });

  test('heartbeat 不进原始事件记录', () => {
    const state = reduceStreamEvents([
      { type: 'heartbeat' }, { type: 'heartbeat' }, { type: 'done' }
    ]);
    assert.equal(state.events.filter(e => e.type === 'heartbeat').length, 0);
  });
});

describe('stream: 历史回放与落库对账', () => {
  test('blocksFromProcessDetails 跳过正文类事件', () => {
    const blocks = blocksFromProcessDetails([
      { eventType: 'response', data: { content: '正文' } },
      { eventType: 'tool_call', id: 'pd1', data: { toolCallId: 'c1', toolName: 'http_request' } },
      { eventType: 'tool_result', data: { toolCallId: 'c1', result: '200', success: true } },
      null,
      'junk'
    ]);
    assert.equal(blocks.length, 1);
    assert.equal(blocks[0].kind, 'tool');
    assert.equal(blocks[0].status, 'success');
  });

  test('isRunPersisted：messageId 命中且正文非空', () => {
    const payload = { messages: [{ id: 'm2', content: '回复' }] };
    assert.equal(isRunPersisted(payload, { messageId: 'm2' }), true);
    assert.equal(isRunPersisted(payload, { messageId: 'nope' }), false);
    assert.equal(isRunPersisted({ messages: [{ id: 'm2', content: ' ' }] },
      { messageId: 'm2' }), false);
  });

  test('isRunPersisted：processDetails 含终态错误也算落库', () => {
    const payload = {
      messages: [{ id: 'm3', content: '', processDetails: [{ eventType: 'cancelled' }] }]
    };
    assert.equal(isRunPersisted(payload, { messageId: '' }), true);
    assert.equal(isRunPersisted(null, { messageId: 'm3' }), false);
    assert.equal(isRunPersisted(payload, null), false);
  });

  test('response 正文在 event.message 也能取到（旧契约形状）', () => {
    const state = reduceStreamEvents([
      { type: 'conversation', data: { conversationId: 'c1' } },
      { type: 'response', message: '最终回复正文', data: { conversationId: 'c1', messageId: 'm9', finalizable: true } },
      { type: 'done', data: { messageId: 'm9' } }
    ]);
    assert.equal(state.text, '最终回复正文');
    assert.equal(state.messageId, 'm9');
    assert.equal(state.status, 'done');
  });

  test('message_saved 只回 userMessageId 时不冒充助手 messageId', () => {
    const state = reduceStreamEvents([
      { type: 'message_saved', data: { id: 'user-1', userMessageId: 'user-1' } }
    ]);
    assert.equal(state.userMessageId, 'user-1');
    assert.equal(state.messageId, '');
  });

  test('isRunPersisted：messageId 缺失但正文命中', () => {
    const payload = { messages: [
      { id: 'u1', role: 'user', content: '你好' },
      { id: 'a1', role: 'assistant', content: '已完成初步探测，未发现高危问题。' }
    ] };
    assert.equal(isRunPersisted(payload,
      { messageId: '', text: '已完成初步探测，未发现高危问题。' }), true);
    assert.equal(isRunPersisted(payload,
      { messageId: '', text: '完全不同的回复内容啊啊啊' }), false);
  });

  test('isRunPersisted：本轮用户文本定位其后助手消息', () => {
    const payload = { messages: [
      { id: 'u0', role: 'user', content: '旧问题' },
      { id: 'a0', role: 'assistant', content: '', processDetails: [{ eventType: 'error' }] },
      { id: 'u1', role: 'user', content: '新问题' }
    ] };
    // 旧轮次 error 不冒充本轮落库
    assert.equal(isRunPersisted(payload,
      { userText: '新问题', text: '新回复' }), false);
    payload.messages.push({ id: 'a1', role: 'assistant', content: '新回复' });
    assert.equal(isRunPersisted(payload,
      { userText: '新问题', text: '新回复' }), true);
  });

  test('isRunPersisted：正文在 processDetails response 事件里', () => {
    const payload = { messages: [
      { id: 'u1', role: 'user', content: '问题' },
      { id: 'a1', role: 'assistant', content: '', processDetails: [
        { eventType: 'response', message: '藏在过程详情里的正文内容' }
      ] }
    ] };
    assert.equal(isRunPersisted(payload,
      { userText: '问题', text: '藏在过程详情里的正文内容' }), true);
  });

  test('truncateText / prettyJson 边界', () => {
    assert.equal(truncateText('abc', 5), 'abc');
    assert.match(truncateText('abcdef', 3), /已截断/);
    assert.equal(prettyJson('{"a":1}'), '{\n  "a": 1\n}');
    assert.equal(prettyJson('plain'), 'plain');
    assert.equal(prettyJson(null), '');
  });
});

/* ---------------- settings YAML ---------------- */

describe('yaml: parse', () => {
  test('嵌套映射与标量类型', () => {
    const obj = parseYaml([
      'ai:',
      '  default_channel: main',
      '  channels:',
      '    main:',
      '      model: gpt-x',
      '      temperature: 0.7',
      '      max_tokens: 4096',
      '      enabled: true',
      '      note: null'
    ].join('\n'));
    assert.equal(obj.ai.default_channel, 'main');
    assert.equal(obj.ai.channels.main.temperature, 0.7);
    assert.equal(obj.ai.channels.main.max_tokens, 4096);
    assert.equal(obj.ai.channels.main.enabled, true);
    assert.equal(obj.ai.channels.main.note, null);
  });

  test('列表：标量、映射、嵌套', () => {
    const obj = parseYaml([
      'tools:',
      '  - http_request',
      '  - name: nmap',
      '    enabled: false',
      '  - - nested',
      '    - list'
    ].join('\n'));
    assert.equal(obj.tools[0], 'http_request');
    assert.deepEqual(obj.tools[1], { name: 'nmap', enabled: false });
    assert.deepEqual(obj.tools[2], ['nested', 'list']);
  });

  test('引号、注释、行内集合、块标量', () => {
    const obj = parseYaml([
      '# 顶部注释',
      'title: "带: 冒号" # 行尾注释',
      "single: 'it''s'",
      'inline: {x: 1, y: [a, b]}',
      'prompt: |',
      '  第一行',
      '  第二行',
      'folded: >',
      '  甲',
      '  乙'
    ].join('\n'));
    assert.equal(obj.title, '带: 冒号');
    assert.equal(obj.single, "it's");
    assert.deepEqual(obj.inline, { x: 1, y: ['a', 'b'] });
    assert.equal(obj.prompt, '第一行\n第二行');
    assert.equal(obj.folded, '甲 乙');
  });

  test('空文档与文档标记', () => {
    assert.equal(parseYaml(''), null);
    assert.deepEqual(parseYaml('---\na: 1\n...\nb: 2'), { a: 1 });
  });

  test('非法输入抛错：制表符、锚点、坏行', () => {
    assert.throws(() => parseYaml('a:\n\tb: 1'), /制表符/);
    assert.throws(() => parseYaml('a: &anchor 1'), /锚点/);
    assert.throws(() => parseYaml('a: 1\njust words here'), /无法解析/);
  });

  test('大整数不丢精度（保持字符串）', () => {
    assert.equal(parseYaml('id: 9007199254740993').id, '9007199254740993');
  });
});

describe('yaml: dump 与往返', () => {
  test('dump → parse 往返一致', () => {
    const value = {
      ai: {
        default_channel: 'main',
        channels: {
          main: { model: 'gpt-x', base_url: 'https://example.com/v1', enabled: true }
        }
      },
      tools: ['http_request', { name: 'nmap', timeout: 30 }],
      empty_list: [],
      empty_map: {},
      tricky: 'true',
      numeric_string: '123',
      with_colon: 'a: b'
    };
    assert.deepEqual(parseYaml(dumpYaml(value)), value);
  });

  test('dump 带注释头，空值与特殊字符串加引号', () => {
    const text = dumpYaml({ a: '', b: 'yes' }, '配置说明');
    assert.match(text, /^# 配置说明/);
    assert.deepEqual(parseYaml(text), { a: '', b: 'yes' });
  });
});

/* ---------------- format ---------------- */

describe('format: 格式化与映射', () => {
  test('formatBytes / formatDuration / formatNumber / formatPercent', () => {
    assert.equal(formatBytes(0), '0 B');
    assert.match(formatBytes(1536), /1\.5\s?KB/);
    assert.equal(formatDuration(65000), '1 分 05 秒');
    assert.equal(formatCount(null), '—');
    assert.equal(formatCount(1234, { unit: '个' }), '1,234 个');
    assert.equal(formatShare(1, 3), '33.3%');
    assert.equal(formatShare(1, 0), '—');
    assert.equal(formatNumber(1234567), '1,234,567');
    assert.match(formatPercent(0.856, { ratio: true }), /85\.6%/);
  });

  test('formatTime 非法值降级，truncate 截断', () => {
    assert.equal(formatTime('not-a-date'), '—');
    assert.equal(formatTime(null), '—');
    assert.equal(truncate('abcdef', 3), 'abc…');
    assert.equal(truncate('ab', 3), 'ab');
  });

  test('displayValue 空值占位', () => {
    assert.equal(displayValue(null), '—');
    assert.equal(displayValue(''), '—');
    assert.equal(displayValue(0), '0');
  });

  test('statusMeta / severityMeta 中文映射与未知值保留', () => {
    assert.equal(statusMeta('running').label, '运行中');
    assert.equal(statusMeta('active').label, '进行中');
    assert.equal(statusMeta('weird_status').label, 'weird_status');
    assert.equal(severityMeta('critical').label, '严重');
    assert.equal(severityMeta('high').label, '高危');
  });
});


describe('http: 知识库未启用识别', () => {
  test('后端 disabled 错误文案识别为未启用', () => {
    const err = new ApiError('knowledge is disabled; enable knowledge in settings', {
      status: 400, payload: { error: 'knowledge is disabled; enable knowledge in settings' }
    });
    assert.equal(isKnowledgeDisabledError(err), true);
    assert.equal(isKnowledgeDisabledError(new ApiError('x', {
      payload: { enabled: false }
    })), true);
    assert.equal(isKnowledgeDisabledError(new ApiError('x', {
      payload: { error: { message: 'Knowledge is disabled', code: 'KB_OFF' } }
    })), true);
  });

  test('其他错误不吞成未启用', () => {
    assert.equal(isKnowledgeDisabledError(new ApiError('database unavailable', {
      status: 500, payload: { error: 'database unavailable' }
    })), false);
    assert.equal(isKnowledgeDisabledError(new ApiError('请求超时，请稍后重试')), false);
    assert.equal(isKnowledgeDisabledError(null), false);
    assert.equal(isKnowledgeDisabledError(undefined), false);
  });
});

/* ---------------- 漏洞验证与证据等级（增强第一批） ---------------- */
import {
  buildFixTaskText, evidenceInsufficient, evidenceLevelOf, verificationOf
} from '../src/pages/vulnerabilities/verification.js';

describe('vuln verification: 存量兜底与证据不足', () => {
  test('缺失/未知字段默认待验证与 L1', () => {
    assert.equal(verificationOf({}), 'pending');
    assert.equal(verificationOf({ verification_status: 'bogus' }), 'pending');
    assert.equal(verificationOf({ verification_status: 'CONFIRMED' }), 'confirmed');
    assert.equal(evidenceLevelOf({}), 'L1');
    assert.equal(evidenceLevelOf({ evidence_level: 'l3' }), 'L3');
    assert.equal(evidenceLevelOf({ evidence_level: 'L9' }), 'L1');
  });
  test('严重/高危未达 L3 证据不足，中危不标', () => {
    assert.equal(evidenceInsufficient({ severity: 'critical', evidence_level: 'L2' }), true);
    assert.equal(evidenceInsufficient({ severity: 'high' }), true);
    assert.equal(evidenceInsufficient({ severity: 'high', evidence_level: 'L3' }), false);
    assert.equal(evidenceInsufficient({ severity: 'critical', evidence_level: 'L4' }), false);
    assert.equal(evidenceInsufficient({ severity: 'medium', evidence_level: 'L1' }), false);
  });
  test('Copy for agent 文本含标题/严重度/证据/复现/修复建议', () => {
    const text = buildFixTaskText({
      id: 'v1', title: '示例漏洞', severity: 'high', target: 'https://example.com/x',
      verification_status: 'pending', evidence_level: 'L2',
      reproduction_steps: '1. 打开页面', evidence: '证据概述',
      poc_script: 'curl example', request_evidence: 'GET /x',
      response_evidence: 'HTTP/1.1 200', recommendation: '参数化查询'
    });
    for (const needle of ['修复任务：示例漏洞', '严重度：高危', '待验证',
      '证据不足', '复现步骤', 'curl example', 'GET /x', 'HTTP/1.1 200',
      '修复建议', '参数化查询']) {
      assert.ok(text.includes(needle), `missing: ${needle}`);
    }
  });
});
