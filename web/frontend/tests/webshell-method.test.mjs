/**
 * WebShell 密码不进 URL：前端只提供 POST，exec/file 请求体方法恒为 post。
 * 运行：node --test tests/webshell-method.test.mjs
 */
import { describe, test } from 'node:test';
import assert from 'node:assert/strict';

import { METHOD_OPTIONS } from '../src/pages/webshell/api.js';

describe('webshell method options', () => {
  test('only POST is offered (password travels in request body)', () => {
    assert.deepEqual(METHOD_OPTIONS.map(option => option.value), ['post']);
  });
});
