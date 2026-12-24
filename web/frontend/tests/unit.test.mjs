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
  formatElapsed,
  isRunPersisted,
  isTerminalRunStatus,
  normalizeEvent,
  normalizeEventType,
  prettyJson,
  reduceStreamEvents,
  terminalRunEvent,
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
import {
  allowedActions, filterOrders, groupByStatus, lineageSteps,
  parseDispatchers, validatePolicyForm
} from '../src/pages/projects/work-orders.js';
import {
  caseToIntent, coverageFromChecklist, describeEdge, groupNodes,
  validateConclusion
} from '../src/pages/projects/business-logic.js';
import {
  formatCents, reviewSupportsVerdict, routeCoverage, validateMarkerForm,
  validatePocForm, validateReviewForm, verdictGateMessage
} from '../src/pages/projects/engagement-lab.js';
import {
  describeReference, validateCapability, validateReview, validateRevise
} from '../src/pages/projects/evidence-graph.js';
import { chainStages } from '../src/lib/methodology.js';
import {
  allowedNodeTransitions, buildTree, checklistFor, ciGateText, coverageText,
  validateCheckForm, validateNodeForm
} from '../src/pages/projects/attack-tree.js';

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

/* ---------------- 目标与范围纪律（增强第二批） ---------------- */
import {
  disciplineFromAssessment, disciplineFromQueue, extractTargets,
  missingAcceptance, outOfScopeTargets, parseTargetsText, targetInScope,
  validateDisciplineForm
} from '../src/lib/scope-discipline.js';

describe('scope-discipline: 范围匹配与越界拦截', () => {
  test('裸域名只授权本身，通配含子域，CIDR 与端口/路径受限', () => {
    const authorized = ['example.com', '*.internal.example.org',
      'https://app.example.net:8443/admin', '10.0.0.0/24'];
    assert.equal(targetInScope('https://example.com/login', authorized), true);
    assert.equal(targetInScope('https://sub.example.com/', authorized), false);
    assert.equal(targetInScope('https://a.internal.example.org/', authorized), true);
    assert.equal(targetInScope('https://app.example.net:8443/admin/x', authorized), true);
    assert.equal(targetInScope('https://app.example.net:8443/public', authorized), false);
    assert.equal(targetInScope('10.0.0.9', authorized), true);
    assert.equal(targetInScope('10.0.1.9', authorized), false);
  });

  test('非法授权条目整体拒绝并指出条目', () => {
    assert.match(parseTargetsText('example.com\n*').error, /不接受全通配/);
    assert.match(parseTargetsText('ftp://example.com').error, /不支持的协议/);
    assert.deepEqual(parseTargetsText('EXAMPLE.com\nexample.com').targets, ['example.com']);
  });

  test('文本提取忽略邮箱与文件名，越界指出目标', () => {
    assert.deepEqual(
      extractTargets('查 https://example.com/a，联系 a@example.com，见 report.txt'),
      ['https://example.com/a']);
    assert.deepEqual(
      outOfScopeTargets(['访问 https://outside.example.org/x'], ['example.com']),
      ['https://outside.example.org/x']);
  });

  test('表单校验：缺授权人/验收/越界分别报错', () => {
    const { errors } = validateDisciplineForm({
      targetsText: 'example.com', authorizer: '', confirmed: true,
      acceptanceItems: [], timeBudgetMinutes: 0, costBudgetYuan: 0
    }, ['https://outside.example.org/']);
    assert.ok(errors.authorizer);
    assert.ok(errors.acceptanceItems);
    assert.match(errors.outside, /outside\.example\.org/);
  });

  test('存量默认未确认，验收缺项列明', () => {
    assert.equal(disciplineFromQueue({}).valid, false);
    assert.equal(disciplineFromQueue({}).legacy, true);
    const deep = disciplineFromAssessment({ criteria: '条目一\n条目二' });
    assert.equal(deep.valid, false);
    assert.deepEqual(missingAcceptance(deep.acceptanceItems), ['条目一', '条目二']);
  });
});

/* ---------------- 方法论覆盖与血缘（增强第三批） ---------------- */
import {
  lineageGaps, stageCountsText, stageStatusMeta, summarizeCoverage
} from '../src/lib/methodology.js';

describe('methodology: 覆盖汇总与血缘缺口', () => {
  test('汇总按 stages 实际状态计数，不适用不进分母', () => {
    const summary = summarizeCoverage({
      stages: [
        { status: 'tested' }, { status: 'tested' },
        { status: 'untested' }, { status: 'not_applicable' },
        { status: 'bogus' }
      ]
    });
    assert.deepEqual(summary, {
      total: 5, tested: 2, untested: 2, notApplicable: 1,
      applicable: 4, percent: 50
    });
    assert.equal(summarizeCoverage(null).percent, null);
    assert.equal(stageStatusMeta('tested').label, '测过');
    assert.equal(stageStatusMeta('bogus').label, '未测');
  });
  test('阶段计数文案：无记录明示，有记录分项计数', () => {
    assert.equal(stageCountsText({}), '无工具执行/漏洞/证据记录');
    assert.equal(stageCountsText({
      tool_execution_count: 2, vulnerability_count: 1, bound_evidence_count: 3
    }), '工具执行 2 · 漏洞 1 · 绑定证据 3');
  });
  test('血缘缺口逐项列明，不把无记录包装成已留痕', () => {
    assert.deepEqual(lineageGaps({
      conversation: null, project: { id: 'p1' }, assessment_source: null,
      bound_evidence: [], tool_executions: [{ id: 'e1' }],
      attack_chain_nodes: []
    }), ['来源会话无记录', '深度测评来源无记录', '未绑定流量/工具执行证据', '攻击链节点无记录']);
    assert.deepEqual(lineageGaps(null), []);
  });
});

/* ---------------- BUGFIX 第一批负向回归 ---------------- */
import { consumeEventStream, isValidExpiry } from '../src/lib/http.js';
import { PAGES } from '../src/lib/router.js';

describe('bugfix1: 会话过期校验 BUG-03', () => {
  test('缺失/非法/已过期均无效，未来时间有效', () => {
    assert.equal(isValidExpiry(null), false);
    assert.equal(isValidExpiry('not-a-date'), false);
    assert.equal(isValidExpiry(new Date(Date.now() - 1000).toISOString()), false);
    assert.equal(isValidExpiry(new Date(Date.now() + 60000).toISOString()), true);
  });
});

describe('bugfix1: 页面守卫 BUG-09', () => {
  test('21 页均有 anyPermission', () => {
    assert.equal(PAGES.length, 21);
    for (const page of PAGES) {
      assert.ok(Array.isArray(page.anyPermission) && page.anyPermission.length > 0, page.id);
    }
  });
});

describe('bugfix1: SSE idle 看门狗 BUG-12', () => {
  test('半开连接超时报错而非无限挂起', async () => {
    const stream = new ReadableStream({ start() { /* 永不发数据 */ } });
    await assert.rejects(
      consumeEventStream({ body: stream }, () => {}, 30),
      /长时间无数据/
    );
  });
});

/* ---------------- 第二批 BUG 负向回归 ---------------- */
import { assertUploadSize, uploadTimeoutMs, MAX_UPLOAD_BYTES } from '../src/lib/http.js';

describe('bugfix2: 上传上限与超时 (BUG-22)', () => {
  test('超限文件抛错，恰达上限放行', () => {
    assert.throws(() => assertUploadSize({ name: 'a.bin', size: MAX_UPLOAD_BYTES + 1 }), /超过上传上限/);
    assert.doesNotThrow(() => assertUploadSize({ name: 'a.bin', size: MAX_UPLOAD_BYTES }));
    assert.throws(() => assertUploadSize({ name: 'a.bin', size: 51 * 1024 * 1024 }, 50 * 1024 * 1024));
  });
  test('超时随大小放宽且有上限', () => {
    assert.equal(uploadTimeoutMs({ size: 0 }), 60000);
    assert.ok(uploadTimeoutMs({ size: 50 * 1024 * 1024 }) > 60000);
    assert.equal(uploadTimeoutMs({ size: 10 * 1024 * 1024 * 1024 }), 600000);
  });
});

describe('bugfix2: 验收缺项明细 (R6)', () => {
  test('空文本条目回退未命名，字段别名可用', () => {
    assert.deepEqual(missingAcceptance([{ achieved: false, text: '' }]), ['未命名验收条目']);
    assert.deepEqual(missingAcceptance([{ achieved: false, criterion: '标准A' }]), ['标准A']);
    assert.deepEqual(missingAcceptance([{ achieved: true, text: 'x' }]), []);
  });
});

/* ---------------- 第三批 BUG（低）负向回归 ---------------- */
import { readFileSync } from 'node:fs';
import { errorMessage } from '../src/lib/http.js';

describe('bugfix3: 英文框架报错中文化 (R11)', () => {
  test('deserialize/route not found 不裸露英文', () => {
    assert.match(errorMessage(new Error(
      'Failed to deserialize query string: pageSize: invalid digit found in string')),
      /请求参数格式不正确/);
    assert.match(errorMessage(new Error('API route not found')), /接口不存在/);
    assert.equal(errorMessage(new Error('目标不在授权范围内')), '目标不在授权范围内');
  });
});

describe('bugfix3: 源码级回归（菜单/轮询/耗时单位）', () => {
  const read = rel => readFileSync(new URL(`../src/${rel}`, import.meta.url), 'utf8');
  test('BUG-37 无 onClick 菜单项禁用', () => {
    assert.match(read('components/ui.jsx'), /typeof item\.onClick !== 'function'/);
  });
  test('BUG-44 轮询避后台', () => {
    for (const rel of ['pages/chat/index.jsx', 'pages/c2/Events.jsx',
      'pages/security/hitl.jsx', 'pages/tasks/detail.jsx']) {
      assert.match(read(rel), /document\.hidden/, rel);
    }
  });
  test('R11 MCP duration 为毫秒不除 1e6', () => {
    const src = read('pages/mcp/index.jsx');
    assert.doesNotMatch(src, /raw \/ 1e6/);
    assert.match(src, /duration_ms（毫秒）/);
  });
  test('BUG-46 audit 脚本可配置后端路径', () => {
    const src = readFileSync(new URL('./api-contract.mjs', import.meta.url), 'utf8');
    assert.match(src, /CSAI_RUST_SRC/);
    assert.match(src, /process\.exit\(2\)/);
  });
});


describe('business-logic: 业务逻辑挖洞纯函数', () => {
  test('节点分组与关系描述', () => {
    const flow = {
      nodes: [
        { id: 'n1', kind: 'endpoint', name: '支付' },
        { id: 'n2', kind: 'role', name: '普通用户' },
        { id: 'n3', kind: 'state', name: '待支付' }
      ],
      edges: []
    };
    const groups = groupNodes(flow);
    assert.equal(groups.endpoint.length, 1);
    assert.equal(groups.role.length, 1);
    assert.equal(groups.step.length, 0);
    assert.equal(
      describeEdge(
        { source_node_id: 'n2', target_node_id: 'n1', relation: 'allows', condition_text: '订单归属本人' },
        flow),
      '普通用户 —允许访问→ 支付（条件：订单归属本人）');
  });

  test('覆盖统计：未测不计、不适用剔除分母', () => {
    const coverage = coverageFromChecklist([{
      items: [
        { status: 'tested' }, { status: 'issue_found' },
        { status: 'not_applicable' }, { status: 'untested' }
      ]
    }]);
    assert.deepEqual(coverage, {
      total_items: 4, applicable_items: 3, covered_items: 2,
      untested_items: 1, not_applicable_items: 1, issue_found_items: 1,
      coverage_percent: 67
    });
  });

  test('转意图文本含假设/预期/回填要求，结论须有实际结果', () => {
    const intent = caseToIntent({
      title: '跳步支付', scenario_name: '流程绕过',
      hypothesis: '可跳过支付', expected: '拒绝直达完成'
    });
    assert.match(intent.intent_title, /业务逻辑验证：跳步支付/);
    assert.match(intent.intent_instruction, /假设：可跳过支付/);
    assert.match(intent.intent_instruction, /无实际证据不得下确认结论/);
    assert.equal(validateConclusion('confirmed', ''), '给出结论前必须填写实际结果');
    assert.equal(validateConclusion('confirmed', '返回 200'), '');
    assert.equal(validateConclusion('pending', ''), '');
  });
});


describe('evidence-graph: 证据图与独立复核纯函数', () => {
  const facts = [
    { id: 'f-base', fact_key: 'auth/baseline', related_vulnerability_id: '' },
    { id: 'f-neg', fact_key: 'auth/negative', related_vulnerability_id: '' },
    { id: 'f-self', fact_key: 'finding/x', related_vulnerability_id: 'v1' }
  ];
  test('复核强制负对照且原始发现不能自证', () => {
    const base = {
      vulnerability_id: 'v1', verdict: 'verified',
      baseline_fact_id: 'f-base', negative_control_fact_id: 'f-neg',
      note: '基线正常、负对照拒绝、目标复现'
    };
    assert.equal(validateReview(base, facts), '');
    assert.match(validateReview({ ...base, negative_control_fact_id: '' }, facts),
      /负对照/);
    assert.match(validateReview(
      { ...base, negative_control_fact_id: 'f-base' }, facts), /同一条/);
    assert.match(validateReview({ ...base, baseline_fact_id: 'f-self' }, facts),
      /不能自证/);
    assert.match(validateReview({ ...base, baseline_fact_id: 'v1' }, facts),
      /不能自证/);
    assert.match(validateReview({ ...base, note: ' ' }, facts), /复核说明/);
  });

  test('能力登记须证据引用，事实修订须原因与影响范围', () => {
    assert.match(validateCapability({ name: '会话', evidence_refs: [] }), /证据引用/);
    assert.equal(validateCapability({
      name: '会话', evidence_refs: [{ kind: 'fact', id: 'f-base' }]
    }), '');
    assert.match(validateRevise({ summary: 'x' }), /修订原因/);
    assert.match(validateRevise({ summary: 'x', change_reason: 'y' }), /影响范围/);
    assert.equal(validateRevise({
      summary: 'x', change_reason: 'y', impact_scope: 'z'
    }), '');
    assert.equal(
      describeReference({
        ref_kind: 'deep_assessment', ref_label: '测评一', capability_version: 2
      }),
      '深度测评「测评一」引用前提 v2');
  });

  test('全链阶段顺序与缺口明示', () => {
    const lineage = {
      vulnerability: { id: 'v1' }, conversation: null, project: { id: 'p1' },
      assessment_source: { assessment_id: 'da1' },
      bound_evidence: [], tool_executions: [{ id: 'e1' }],
      attack_chain_nodes: [], intents: [{ step_id: 's1' }], logic_cases: [],
      related_facts: [{ id: 'f1' }], capabilities: [],
      reports: [{ id: 'r1', has_report_markdown: false }],
      chain: [
        { key: 'vulnerability', label: '漏洞', found: true, count: 1 },
        { key: 'intent_case', label: '意图/用例', found: true, count: 1 },
        { key: 'fact_capability', label: '事实/能力', found: true, count: 1 },
        { key: 'tool_execution', label: '工具执行', found: true, count: 1 },
        { key: 'conversation', label: '会话', found: false, count: 0 },
        { key: 'report', label: '报告', found: false, count: 1 }
      ]
    };
    const stages = chainStages(lineage);
    assert.deepEqual(stages.map(s => s.key), [
      'vulnerability', 'intent_case', 'fact_capability',
      'tool_execution', 'conversation', 'report'
    ]);
    assert.equal(stages[5].found, false);
    const gaps = lineageGaps(lineage);
    assert.ok(gaps.includes('会话环节无记录'));
    assert.ok(gaps.includes('报告环节无记录'));
  });
});


describe('engagement lab batch3', () => {
  test('待运行评审不能支撑裁决，双视角齐全才放行', () => {
    const candidate = { reviews: [
      { perspective: 'advocate', author_kind: 'human', run_status: 'manual' },
      { perspective: 'skeptic', author_kind: 'agent', run_status: 'pending_run' }
    ] };
    assert.match(verdictGateMessage(candidate), /待运行/);
    assert.equal(reviewSupportsVerdict(candidate.reviews[1]), false);
    candidate.reviews.push(
      { perspective: 'skeptic', author_kind: 'skill', run_status: 'completed' });
    assert.equal(verdictGateMessage(candidate), '');
    assert.match(validateReviewForm({
      perspective: 'skeptic', author_kind: 'agent', author_ref: 'a1',
      run_status: 'completed', model_name: '', argument: 'x'
    }), /实际运行模型/);
    assert.equal(validateReviewForm({
      perspective: 'skeptic', author_kind: 'agent', author_ref: 'a1',
      run_status: 'pending_run', argument: ''
    }), '');
  });

  test('PoC 判定与标记值校验', () => {
    assert.match(validatePocForm({
      title: 't', mode: 'with_without', verdict: 'fixed',
      control_result: 'a', experiment_result: 'b', verdict_note: 'c'
    }), /修复前后/);
    assert.match(validatePocForm({
      title: 't', mode: 'before_after', verdict: 'fixed',
      control_result: '', experiment_result: 'b', verdict_note: 'c'
    }), /对照组与实验组/);
    assert.equal(validatePocForm({
      title: 't', mode: 'before_after', verdict: 'pending'
    }), '');
    assert.match(validateMarkerForm({ marker_value: 'my-secret-token' }), /凭据/);
    assert.equal(validateMarkerForm({
      marker_value: 'csai-engagement-p1-ab12', header_name: 'X-CyberStrike-Engagement'
    }), '');
    assert.match(validateMarkerForm({ header_name: 'Authorization' }), /敏感头/);
  });

  test('路由覆盖口径与花费文案', () => {
    const coverage = routeCoverage([
      { tested_status: 'tested' }, { tested_status: 'finding' },
      { tested_status: 'untested' }, { tested_status: 'not_applicable' }
    ]);
    assert.deepEqual(coverage, {
      total: 4, covered: 2, notApplicable: 1, untested: 1, percent: 67
    });
    assert.equal(formatCents(600, 'CNY'), 'CNY 6.00');
    assert.equal(formatCents(null), '未定价');
  });
});

describe('queuefix: 已删队列英文报错中文化', () => {
  test('batch queue/task not found 不裸露英文', () => {
    assert.match(errorMessage(new Error('batch queue not found')),
      /任务队列已删除或不存在/);
    assert.match(errorMessage(new Error(
      'batch task not found or currently running')), /子任务已删除或不存在/);
    assert.doesNotMatch(errorMessage(new Error('batch queue not found')),
      /batch queue/);
  });
});

describe('work-orders: 工单状态机与看板纯函数', () => {
  test('合法动作与后端状态机同口径，终态无动作', () => {
    assert.deepEqual(allowedActions('pending_approval'), ['approve', 'reject', 'route']);
    assert.deepEqual(allowedActions('ready'), ['start', 'reject', 'route']);
    assert.deepEqual(allowedActions('running'), ['submit_review']);
    assert.deepEqual(allowedActions('pending_review'), ['complete', 'return']);
    assert.deepEqual(allowedActions('completed'), []);
    assert.deepEqual(allowedActions('rejected'), []);
  });

  test('看板分组与筛选（状态/角色/来源/主动）', () => {
    const orders = [
      { id: '1', status: 'pending_approval', worker_role: 'auth', source_kind: 'logic_case', proactive: true, title: '越权', intent: '', source_label: '用例', target_ref: '' },
      { id: '2', status: 'running', worker_role: 'web', source_kind: 'manual', proactive: false, title: '注入', intent: '', source_label: '', target_ref: '' },
      { id: '3', status: 'pending_approval', worker_role: 'web', source_kind: 'manual', proactive: false, title: '上传', intent: '', source_label: '', target_ref: '' }
    ];
    const groups = groupByStatus(orders);
    assert.equal(groups.pending_approval.length, 2);
    assert.equal(groups.running.length, 1);
    assert.equal(groups.completed.length, 0);
    assert.deepEqual(filterOrders(orders, { worker_role: 'web' }).map(o => o.id), ['2', '3']);
    assert.deepEqual(filterOrders(orders, { proactive_only: true }).map(o => o.id), ['1']);
    assert.deepEqual(filterOrders(orders, { keyword: '越权' }).map(o => o.id), ['1']);
  });

  test('授权分级校验与血缘缺失明示', () => {
    assert.match(validatePolicyForm({ accept_mode: 'auto_execute', dispatchers_text: '' }),
      /授权名单/);
    assert.equal(validatePolicyForm({
      accept_mode: 'auto_execute', dispatchers_text: 'admin\noperator-a'
    }), '');
    assert.deepEqual(parseDispatchers('admin, Admin；operator-a'), ['admin', 'operator-a']);
    const steps = lineageSteps({
      title: 't', status: 'ready', source_kind: 'manual', source_label: '', sessions: []
    });
    assert.match(steps[2].value, /无记录/);
    assert.match(steps[3].value, /无记录/);
  });
});

describe('attack-tree: 任务树/实证门/执行纪律纯函数', () => {
  test('节点流转与后端同口径，终态改写须重开', () => {
    assert.deepEqual(allowedNodeTransitions('unexplored'),
      ['in_progress', 'disproven', 'not_applicable']);
    assert.deepEqual(allowedNodeTransitions('completed'), ['in_progress']);
    assert.ok(!allowedNodeTransitions('unexplored').includes('completed'));
  });

  test('建树父子层级与孤儿不丢弃，覆盖诚实口径', () => {
    const tree = buildTree([
      { id: 'r', parent_id: '', title: '根' },
      { id: 'c', parent_id: 'r', title: '子' },
      { id: 'o', parent_id: 'missing', title: '孤儿' }
    ]);
    assert.equal(tree.length, 2);
    assert.equal(tree[0].children[0].id, 'c');
    assert.equal(tree[1].orphan, true);
    assert.match(coverageText({ denominator: 0 }), /不显示覆盖率/);
    assert.match(coverageText({
      denominator: 3, coverage_percent: 66.7, concluded: 2, not_applicable: 1
    }), /66\.7%/);
  });

  test('八阶段清单缺失补待验证，结论须证据，CI 未完成不报通过', () => {
    const list = checklistFor(
      [{ subject_kind: 'vulnerability', subject_id: 'v1', stage: 'discovered', status: 'passed' }],
      'vulnerability', 'v1');
    assert.equal(list.length, 8);
    assert.equal(list[0].status, 'passed');
    assert.equal(list[1].status, 'pending');
    assert.match(validateNodeForm({ title: 'x' }), /objective/);
    assert.match(validateCheckForm({ subject_id: 'v1', status: 'passed' }), /证据/);
    assert.match(ciGateText({
      result: 'incomplete', suggested_exit_code: 2, explanation: '评估未完成'
    }), /评估未完成/);
  });
});

describe('stream: 进度显示与断线续看', () => {
  test('conversation 事件捕获 runId 供断线轮询', () => {
    const state = reduceStreamEvents([
      { type: 'conversation', data: { conversationId: 'c1', runId: 'run-9' } },
      { type: 'progress', message: '第 2 轮：正在思考…', data: { turn: 2, stage: 'turn_started' } }
    ]);
    assert.equal(state.runId, 'run-9');
    assert.equal(state.statusText, '第 2 轮：正在思考…');
  });

  test('阶段/周期 progress 只更新状态行不成块，其余 progress 成块', () => {
    const state = reduceStreamEvents([
      { type: 'progress', message: '正在生成工具调用 execute…', data: { stage: 'tool_call_delta' } },
      { type: 'progress', message: 'executing execute，已用 15s', data: { progress: true, toolName: 'execute' } },
      { type: 'progress', message: 'executing execute，已用 30s', data: { progress: true, toolName: 'execute' } }
    ]);
    assert.equal(state.blocks.length, 0);
    assert.equal(state.statusText, 'executing execute，已用 30s');
    applyStreamEvent(state, { type: 'progress', message: 'model retry 1/5', data: {} });
    assert.equal(state.blocks.filter(b => b.kind === 'note').length, 1);
  });

  test('formatElapsed 秒/分/时', () => {
    const start = 1_000_000;
    assert.equal(formatElapsed(start, start + 45_000), '45s');
    assert.equal(formatElapsed(start, start + 200_000), '3m20s');
    assert.equal(formatElapsed(start, start + 3_900_000), '1h05m');
    assert.equal(formatElapsed(0, start), '');
  });

  test('terminalRunEvent 终态映射与非终态返回 null', () => {
    assert.equal(isTerminalRunStatus('running'), false);
    assert.equal(terminalRunEvent({ status: 'running' }), null);
    assert.equal(terminalRunEvent(null), null);
    const done = terminalRunEvent({
      status: 'completed', runId: 'r1', conversationId: 'c1',
      response: {
        conversation_id: 'c1',
        assistant_message: { id: 'm1', content: '最终回复' }
      }
    });
    assert.equal(done.type, 'done');
    const state = createStreamState({ conversationId: 'c1' });
    applyStreamEvent(state, done);
    assert.equal(state.status, 'done');
    assert.equal(state.text, '最终回复');
    assert.equal(state.messageId, 'm1');
    const failed = terminalRunEvent({ status: 'failed', error: 'boom' });
    assert.equal(failed.type, 'error');
    assert.equal(failed.message, 'boom');
    assert.equal(terminalRunEvent({ status: 'timeout' }).type, 'timeout');
  });
});

/* ---------------- 模型故障切换配置读取 ---------------- */
import { failoverConfig } from '../src/pages/settings/failover.js';

describe('failoverConfig: 两个历史配置位置', () => {
  test('设置页位置 multi_agent.*', () => {
    assert.deepEqual(
      failoverConfig({ multi_agent: { model_failover_channels: ['backup'], model_failover_max_retries: 1 } }),
      { list: ['backup'], retries: '1' });
  });

  test('示例配置位置 multi_agent.runtime.*', () => {
    assert.deepEqual(
      failoverConfig({ multi_agent: { runtime: { model_failover_channels: ['nested'], model_failover_max_retries: 2 } } }),
      { list: ['nested'], retries: '2' });
  });

  test('顶层空列表优先于嵌套（清空备用链生效）', () => {
    assert.deepEqual(
      failoverConfig({ multi_agent: { model_failover_channels: [], runtime: { model_failover_channels: ['nested'] } } }),
      { list: [], retries: '0' });
  });

  test('无配置时为空链', () => {
    assert.deepEqual(failoverConfig({}), { list: [], retries: '0' });
    assert.deepEqual(failoverConfig(undefined), { list: [], retries: '0' });
  });
});

/* ---------------- usage / 终态吸收 / blocks 上限（round10 低级组） ---------------- */
import { MAX_BLOCKS } from '../src/pages/chat/stream.js';

describe('stream: usage 事件', () => {
  test('usage 静默更新用量，不成未识别块、不进原始事件', () => {
    const state = reduceStreamEvents([
      { type: 'response_delta', data: { delta: 'hi' } },
      { type: 'usage', data: { input_tokens: 10, output_tokens: 5 } },
      { type: 'usage', data: { input_tokens: 20, output_tokens: 9 } },
      { type: 'done', data: { status: 'completed' } }
    ]);
    assert.equal(KNOWN_EVENT_TYPES.has('usage'), true);
    assert.deepEqual(state.usage, { input_tokens: 20, output_tokens: 9 });
    assert.equal(state.blocks.filter(b => b.kind === 'unknown').length, 0);
    assert.equal(state.events.some(e => e.type === 'usage'), false);
    assert.equal(state.status, 'done');
  });
});

describe('stream: 终态吸收与终态正文优先', () => {
  test('error 后 done 不翻转、不重复终态 note', () => {
    const state = reduceStreamEvents([
      { type: 'response_delta', data: { delta: 'partial' } },
      { type: 'error', message: 'boom', data: {} },
      { type: 'done', data: { status: 'failed' } },
      { type: 'done', data: { status: 'completed' } }
    ]);
    assert.equal(state.status, 'error');
    assert.equal(state.blocks.filter(b => b.title === '执行出错').length, 1);
  });

  test('cancelled 后 done(status=cancelled) 保持 cancelled 且只一条 note', () => {
    const state = reduceStreamEvents([
      { type: 'cancelled', message: '已停止生成', data: { content: 'partial-final' } },
      { type: 'done', data: { status: 'cancelled' } }
    ]);
    assert.equal(state.status, 'cancelled');
    assert.equal(state.text, 'partial-final');
    assert.equal(state.blocks.filter(b => b.title === '已停止生成').length, 1);
  });

  test('只有 done(status=cancelled) 也识别为取消而非完成', () => {
    const state = reduceStreamEvents([
      { type: 'response_delta', data: { delta: 'x' } },
      { type: 'done', data: { status: 'cancelled' } }
    ]);
    assert.equal(state.status, 'cancelled');
  });

  test('终态正文覆盖部分文本；终态后普通事件被吸收', () => {
    const state = reduceStreamEvents([
      { type: 'response_delta', data: { delta: 'partial…' } },
      { type: 'done', data: { status: 'completed', content: '完整终态正文' } },
      { type: 'progress', message: 'late', data: {} },
      { type: 'error', message: 'late error', data: {} }
    ]);
    assert.equal(state.status, 'done');
    assert.equal(state.text, '完整终态正文');
    assert.equal(state.blocks.length, 0);
  });
});

describe('stream: blocks 上限与进度合并', () => {
  test('5000 条 progress 合并为一条，不再产生 5000 blocks', () => {
    const events = Array.from({ length: 5000 }, (_, i) => ({
      type: 'progress', message: `step ${i}`, data: {}
    }));
    const state = reduceStreamEvents(events);
    assert.ok(state.blocks.length <= 2, `blocks=${state.blocks.length}`);
    assert.equal(state.blocks.at(-1).message, 'step 4999');
  });

  test('异类块超过上限时折叠最早块并计数', () => {
    const events = Array.from({ length: MAX_BLOCKS + 200 }, (_, i) => ({
      type: 'warning', message: `w${i}`, data: {}
    }));
    const state = reduceStreamEvents(events);
    assert.ok(state.blocks.length <= MAX_BLOCKS + 1, `blocks=${state.blocks.length}`);
    assert.ok(state.droppedBlocks >= 200, `dropped=${state.droppedBlocks}`);
    assert.equal(state.blocks[0].title, '过程已折叠');
    assert.equal(state.blocks.at(-1).message, `w${MAX_BLOCKS + 199}`);
  });
});

/* ---------------- i18n 纯函数 ---------------- */
import { normalizeLocale, translate } from '../src/lib/i18n.js';

describe('i18n: locale 归一与翻译回退', () => {
  test('normalizeLocale', () => {
    assert.equal(normalizeLocale('en-GB'), 'en-US');
    assert.equal(normalizeLocale('ru'), 'ru-RU');
    assert.equal(normalizeLocale('ar-EG'), 'ar-SA');
    assert.equal(normalizeLocale('zh-TW'), 'zh-CN');
    assert.equal(normalizeLocale(''), 'zh-CN');
    assert.equal(normalizeLocale('en-US'), 'en-US');
  });
  test('translate 命中/缺键回退/插值', () => {
    const messages = { nav: { chat: 'Chat' }, header: { userMenuFor: 'User menu: {{name}}' } };
    assert.equal(translate(messages, 'nav.chat', '对话'), 'Chat');
    assert.equal(translate(messages, 'nav.missing', '回退'), '回退');
    assert.equal(translate(null, 'nav.chat', '对话'), '对话');
    assert.equal(
      translate(messages, 'header.userMenuFor', '用户菜单', { name: 'admin' }),
      'User menu: admin'
    );
  });
});
