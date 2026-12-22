import { expect, test } from '@playwright/test';
import { installAllMocks } from './mock-all.mjs';

/**
 * 对话落库对账回归：延迟落库不误报、messageId 缺失内容命中、
 * 真未落库多次重试后警告+刷新确认、error 空结果显示真实错误。
 * 自定义路由在 installAllMocks 之后注册（后注册优先），其余 fallback。
 */

const now = new Date().toISOString();
const OLD_MESSAGES = [
  { id: 'msg-1', role: 'user', content: '探测 example.com 的开放服务', createdAt: now },
  { id: 'msg-2', role: 'assistant', content: '已完成初步探测，未发现高危问题。', createdAt: now }
];

function detailPayload(messages) {
  return {
    id: 'conv-1', title: '示例会话：资产探测', projectId: 'p1', pinned: true,
    createdAt: now, updatedAt: now, messages
  };
}

async function setup(page, { streamEvents, detailFor }) {
  await installAllMocks(page);
  let detailCalls = 0;
  await page.route('**/api/**', async route => {
    const request = route.request();
    const path = new URL(request.url()).pathname.replace(/^\/api/, '');
    if (request.method() === 'POST'
      && (path === '/agent/stream' || path === '/multi-agent/stream')) {
      const body = streamEvents
        .map(event => `data: ${JSON.stringify(event)}\n\n`).join('')
        + 'data: [DONE]\n\n';
      return route.fulfill({
        status: 200,
        contentType: 'text/event-stream; charset=utf-8',
        body
      });
    }
    if (request.method() === 'GET' && path === '/conversations/conv-1') {
      detailCalls += 1;
      return route.fulfill({
        status: 200,
        contentType: 'application/json; charset=utf-8',
        body: JSON.stringify(detailPayload(detailFor(detailCalls)))
      });
    }
    return route.fallback();
  });
  await page.goto('./#/chat?conversation=conv-1');
  await expect(page.locator('.nav-item.active')).toBeVisible();
  await expect(page.getByText('已完成初步探测，未发现高危问题。').first())
    .toBeVisible({ timeout: 15000 });
}

async function send(page, text) {
  await page.getByPlaceholder(/输入目标或问题/).fill(text);
  await page.getByRole('button', { name: '发送' }).click();
}

test('延迟落库：第二次回拉命中不警告，本地回复保留', async ({ page }) => {
  const reply = '延迟落库的回复内容，第二次回拉才出现。';
  await setup(page, {
    streamEvents: [
      { type: 'conversation', data: { conversationId: 'conv-1' } },
      { type: 'message_saved', data: { id: 'user-9', userMessageId: 'user-9' } },
      { type: 'response', message: reply, data: { conversationId: 'conv-1', finalizable: true } },
      { type: 'done', data: {} }
    ],
    // 调用序：1=进页详情，2=流后首次对账（未落库），3=0.8s 重试（已落库）
    detailFor: call => (call >= 3
      ? [...OLD_MESSAGES,
        { id: 'user-9', role: 'user', content: '新问题甲', createdAt: now },
        { id: 'asst-9', role: 'assistant', content: reply, createdAt: now }]
      : [...OLD_MESSAGES,
        { id: 'user-9', role: 'user', content: '新问题甲', createdAt: now }])
  });
  await send(page, '新问题甲');
  await expect(page.getByText(reply).first()).toBeVisible({ timeout: 15000 });
  await expect(page.getByText('正在确认结果…')).toHaveCount(0, { timeout: 15000 });
  await expect(page.getByText(/尚未确认/)).toHaveCount(0);
  await expect(page.locator('.chat-column .msg-prose p', { hasText: reply })).toHaveCount(1);
  expect(page.__unmocked).toEqual([]);
});

test('messageId 缺失但历史正文命中：直接确认不警告', async ({ page }) => {
  const reply = '没有消息编号但正文已经保存的回复。';
  await setup(page, {
    streamEvents: [
      { type: 'conversation', data: { conversationId: 'conv-1' } },
      { type: 'response_delta', data: { accumulated: reply } },
      { type: 'response', message: reply, data: { conversationId: 'conv-1' } },
      { type: 'done', data: {} }
    ],
    detailFor: call => (call >= 2
      ? [...OLD_MESSAGES,
        { id: 'user-10', role: 'user', content: '新问题乙', createdAt: now },
        { id: 'different-id', role: 'assistant', content: reply, createdAt: now }]
      : OLD_MESSAGES)
  });
  await send(page, '新问题乙');
  await expect(page.getByText(reply).first()).toBeVisible({ timeout: 15000 });
  await expect(page.getByText('正在确认结果…')).toHaveCount(0, { timeout: 15000 });
  await expect(page.getByText(/尚未确认/)).toHaveCount(0);
  await expect(page.locator('.chat-column .msg-prose p', { hasText: reply })).toHaveCount(1);
  expect(page.__unmocked).toEqual([]);
});

test('真未落库：重试后警告带刷新确认，刷新命中后消失', async ({ page }) => {
  const reply = '本地保留展示的回复，历史里暂时没有。';
  let persisted = false;
  await setup(page, {
    streamEvents: [
      { type: 'conversation', data: { conversationId: 'conv-1' } },
      { type: 'response', message: reply, data: { conversationId: 'conv-1' } },
      { type: 'done', data: {} }
    ],
    detailFor: () => (persisted
      ? [...OLD_MESSAGES,
        { id: 'user-11', role: 'user', content: '新问题丙', createdAt: now },
        { id: 'asst-11', role: 'assistant', content: reply, createdAt: now }]
      : [...OLD_MESSAGES,
        { id: 'user-11', role: 'user', content: '新问题丙', createdAt: now }])
  });
  await send(page, '新问题丙');
  await expect(page.getByText(reply).first()).toBeVisible({ timeout: 15000 });
  // 确认期间只有克制状态，不立即警告
  await expect(page.getByText(/本轮结果尚未确认/)).toHaveCount(0);
  const refresh = page.getByRole('button', { name: '刷新确认' });
  await expect(refresh).toBeVisible({ timeout: 20000 });
  await expect(page.getByText(/本地结果保留在上方/)).toBeVisible();
  await expect(page.getByText(reply).first()).toBeVisible();
  persisted = true;
  await refresh.click();
  await expect(page.getByText(/尚未确认/)).toHaveCount(0, { timeout: 15000 });
  await expect(page.locator('.chat-column .msg-prose p', { hasText: reply })).toHaveCount(1);
  expect(page.__unmocked).toEqual([]);
});

test('error 空结果：显示真实错误而非泛化未确认', async ({ page }) => {
  await setup(page, {
    streamEvents: [
      { type: 'conversation', data: { conversationId: 'conv-1' } },
      { type: 'error', message: '模型通道不可用 XYZ', data: {} }
    ],
    detailFor: () => [...OLD_MESSAGES,
      { id: 'user-12', role: 'user', content: '新问题丁', createdAt: now }]
  });
  await send(page, '新问题丁');
  await expect(page.getByText(/执行失败：模型通道不可用 XYZ/))
    .toBeVisible({ timeout: 20000 });
  await expect(page.getByText(/本轮结果尚未确认/)).toHaveCount(0);
  expect(page.__unmocked).toEqual([]);
});
