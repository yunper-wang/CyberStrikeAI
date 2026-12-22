import { expect, test } from '@playwright/test';
import { installAllMocks } from './mock-all.mjs';

/**
 * 发送链与旧契约一致回归：深度探索+推理组合请求体、通道锁定推理时
 * 不带 reasoning、失效存储通道不带 aiChannelId。
 */

const now = new Date().toISOString();
const OLD_MESSAGES = [
  { id: 'msg-1', role: 'user', content: '探测 example.com 的开放服务', createdAt: now },
  { id: 'msg-2', role: 'assistant', content: '已完成初步探测，未发现高危问题。', createdAt: now }
];

async function setup(page, { channels, storedChannel, roles }) {
  await page.addInitScript(value => {
    if (value) localStorage.setItem('cyberstrike-chat-ai-channel', value);
  }, storedChannel || '');
  await installAllMocks(page);
  const captured = { path: '', body: null };
  await page.route('**/api/**', async route => {
    const request = route.request();
    const path = new URL(request.url()).pathname.replace(/^\/api/, '');
    if (request.method() === 'GET' && path === '/roles' && roles) {
      return route.fulfill({
        status: 200,
        contentType: 'application/json; charset=utf-8',
        body: JSON.stringify({ roles })
      });
    }
    if (request.method() === 'GET' && path === '/config') {
      return route.fulfill({
        status: 200,
        contentType: 'application/json; charset=utf-8',
        body: JSON.stringify({
          ai: { default_channel: 'channel-1', channels },
          openai: {}
        })
      });
    }
    if (request.method() === 'POST'
      && (path === '/agent/stream' || path === '/multi-agent/stream')) {
      captured.path = path;
      captured.body = JSON.parse(request.postData() || '{}');
      const reply = '发送链回归回复。';
      const events = [
        { type: 'conversation', data: { conversationId: 'conv-1' } },
        { type: 'response', message: reply, data: { conversationId: 'conv-1' } },
        { type: 'done', data: {} }
      ];
      return route.fulfill({
        status: 200,
        contentType: 'text/event-stream; charset=utf-8',
        body: events.map(e => `data: ${JSON.stringify(e)}\n\n`).join('')
          + 'data: [DONE]\n\n'
      });
    }
    if (request.method() === 'GET' && path === '/conversations/conv-1') {
      return route.fulfill({
        status: 200,
        contentType: 'application/json; charset=utf-8',
        body: JSON.stringify({
          id: 'conv-1', title: '示例会话：资产探测', projectId: 'p1',
          createdAt: now, updatedAt: now,
          messages: [...OLD_MESSAGES,
            { id: 'u-new', role: 'user', content: captured.body?.message || '新问题', createdAt: now },
            { id: 'a-new', role: 'assistant', content: '发送链回归回复。', createdAt: now }]
        })
      });
    }
    return route.fallback();
  });
  await page.goto('./#/chat?conversation=conv-1');
  await expect(page.getByText('已完成初步探测，未发现高危问题。').first())
    .toBeVisible({ timeout: 15000 });
  return captured;
}

async function choose(page, label, value) {
  await page.getByLabel(label, { exact: true }).selectOption(value);
}

async function send(page, text) {
  await page.getByPlaceholder(/输入目标或问题/).fill(text);
  await page.getByRole('button', { name: '发送' }).click();
  await expect(page.getByText('发送链回归回复。').first())
    .toBeVisible({ timeout: 15000 });
}

test('深度探索+推理auto/high：请求体与旧契约一致', async ({ page }) => {
  const captured = await setup(page, {
    channels: {
      'channel-1': { name: 'group/never-stuck', model: 'group/never-stuck' }
    },
    storedChannel: 'channel-1'
  });
  await choose(page, '执行模式', 'deep');
  await choose(page, '推理模式', 'auto');
  await choose(page, '推理强度', 'high');
  await send(page, '梳理资产');
  expect(captured.path).toBe('/multi-agent/stream');
  expect(captured.body).toEqual({
    message: '梳理资产',
    conversationId: 'conv-1',
    aiChannelId: 'channel-1',
    reasoning: { mode: 'auto', effort: 'high' },
    orchestration: 'deep'
  });
  expect(page.__unmocked).toEqual([]);
});

test('通道锁定客户端推理：不带 reasoning 且选择器禁用', async ({ page }) => {
  const captured = await setup(page, {
    channels: {
      'channel-1': {
        name: 'group/never-stuck', model: 'group/never-stuck',
        reasoning: { allow_client_reasoning: false }
      }
    },
    storedChannel: 'channel-1'
  });
  await expect(page.getByLabel('推理模式', { exact: true })).toBeDisabled();
  await expect(page.getByText('通道锁定推理')).toBeVisible();
  await choose(page, '执行模式', 'deep');
  await send(page, '梳理资产');
  expect(captured.path).toBe('/multi-agent/stream');
  expect(captured.body.aiChannelId).toBe('channel-1');
  expect(captured.body.orchestration).toBe('deep');
  expect('reasoning' in captured.body).toBe(false);
  expect(page.__unmocked).toEqual([]);
});

test('失效存储通道：不带 aiChannelId 走默认通道', async ({ page }) => {
  const captured = await setup(page, {
    channels: {
      'channel-1': { name: '默认通道模型', model: 'm1' }
    },
    storedChannel: 'stale/channel-x'
  });
  await send(page, '你好');
  expect(captured.path).toBe('/agent/stream');
  expect('aiChannelId' in captured.body).toBe(false);
  expect('orchestration' in captured.body).toBe(false);
  expect('reasoning' in captured.body).toBe(false);
  expect(page.__unmocked).toEqual([]);
});

test('新建草稿首发：conversationId 为空串且不预建会话，引号存储 mode 被解码', async ({ page }) => {
  await page.addInitScript(() => {
    // 旧版 useLocalStorage 的 JSON 编码形态
    localStorage.setItem('csai-chat-agent-mode', JSON.stringify('deep'));
    localStorage.setItem('csai-chat-role', JSON.stringify(''));
  });
  const captured = await setup(page, {
    channels: { 'channel-1': { name: 'group/never-stuck', model: 'group/never-stuck' } },
    storedChannel: 'channel-1'
  });
  let created = 0;
  await page.route('**/api/conversations', async route => {
    if (route.request().method() === 'POST') created += 1;
    return route.fallback();
  });
  await page.goto('./#/chat');
  await page.getByRole('button', { name: /新建对话/ }).click();
  await expect(page.getByLabel('执行模式', { exact: true })).toHaveValue('deep');
  await send(page, '首条消息');
  expect(created).toBe(0);
  expect(captured.path).toBe('/multi-agent/stream');
  expect(captured.body.conversationId).toBe('');
  expect(captured.body.orchestration).toBe('deep');
  expect('role' in captured.body).toBe(false);
});

test('已存角色不存在：加载后重置默认，发送不带旧 role', async ({ page }) => {
  await page.addInitScript(() => {
    localStorage.setItem('csai-chat-role', JSON.stringify('Web应用扫描'));
  });
  const captured = await setup(page, {
    channels: { 'channel-1': { name: 'group/never-stuck', model: 'group/never-stuck' } },
    storedChannel: 'channel-1',
    roles: [{ name: '渗透测试' }, { name: '信息收集' }]
  });
  await expect(page.getByLabel('角色', { exact: true })).toHaveValue('');
  await expect.poll(() => page.evaluate(
    () => localStorage.getItem('csai-chat-role'))).toBe('');
  await choose(page, '执行模式', 'deep');
  await send(page, '你好，请只回复一句话确认收到。');
  expect(captured.path).toBe('/multi-agent/stream');
  expect('role' in captured.body).toBe(false);
  expect(page.__unmocked).toEqual([]);
});
