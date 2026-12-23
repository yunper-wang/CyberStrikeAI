#!/usr/bin/env node
/**
 * audit:api —— 前端 API 调用与 Rust Router 路由契约自检。
 *
 * 提取范围：
 *   直接调用  api.get/post/put/patch/del/raw、downloadFile、postStream
 *             （字面量/模板路径，${...} 归一为 {param}；raw/downloadFile
 *              方法从 options.method 读取缺省 GET；postStream 三元两分支都计）
 *   间接声明  ResourcePage 的 listEndpoint(GET)/deleteEndpoint(DELETE)/
 *             batchDelete 与 actions 的 {endpoint, method}；
 *             settings 的 runProbe(key,path,body)=POST、check(key,path,setter)=GET；
 *             常量路径与三元赋值路径的变量引用。
 *   动态调用  api.request(变量)（api-docs Try-it-out，盘点记动态 ANY，单列）；
 *             其余无法静态解析的变量调用逐条列出，避免静默漏检。
 */
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { readdir, readFile } from 'node:fs/promises';
import { join, relative } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('../../..', import.meta.url));
const srcRoot = fileURLToPath(new URL('../src/', import.meta.url));
// BUG-46: 后端源码位置可配置（CSAI_RUST_SRC 指向 crates/csai-server/src 或
// rust 根），并依次探测完整仓库/VM 精简布局；找不到时明确报错退出，
// 不再 ENOENT 崩栈或静默假绿。
function resolveRustSrc() {
  const candidates = [];
  if (process.env.CSAI_RUST_SRC) {
    candidates.push(process.env.CSAI_RUST_SRC);
    candidates.push(join(process.env.CSAI_RUST_SRC, 'crates/csai-server/src'));
  }
  candidates.push(join(root, 'rust/crates/csai-server/src'));
  candidates.push(join(root, '../backend-workspace/rust/crates/csai-server/src'));
  candidates.push(join(root, '../../backend-workspace/rust/crates/csai-server/src'));
  return candidates.find(dir => existsSync(join(dir, 'server.rs'))) || null;
}
const rustSrc = resolveRustSrc();
if (!rustSrc) {
  console.error('audit:api 无法定位后端源码（csai-server/src/server.rs）。'
    + '请设置 CSAI_RUST_SRC 指向 rust 根目录或 crates/csai-server/src 后重试。');
  process.exit(2);
}
const strict = process.argv.includes('--strict');
const verbose = process.argv.includes('--verbose');

function normalizePath(raw) {
  let path = String(raw).trim();
  path = path.replace(/\$\{[^}]*\}/g, '{param}'); // 先归一模板，避免 ${a ?? b} 的 ? 截断
  path = path.split('?')[0];
  path = path.replace(/\{[^}]*\}/g, '{param}');
  path = path.replace(/\/:[A-Za-z_][\w]*/g, '/{param}');
  if (path.length > 1) path = path.replace(/\/+$/, '');
  return path;
}

function normalizeApiPath(raw) {
  let path = normalizePath(raw);
  if (path.startsWith('/api/')) path = path.slice(4);
  else if (path === '/api') path = '/';
  return path;
}

function matchesPath(route, call) {
  const routeParts = route.split('/');
  const callParts = call.split('/');
  if (routeParts.length !== callParts.length) return false;
  return routeParts.every((part, index) =>
    part === '{param}' || callParts[index] === '{param}' || part === callParts[index]);
}

function walkSync(directory, extensions) {
  return readdirSync(directory, { withFileTypes: true }).flatMap(entry => {
    const path = join(directory, entry.name);
    if (entry.isDirectory()) return walkSync(path, extensions);
    return extensions.some(extension => entry.name.endsWith(extension)) ? [path] : [];
  });
}

function findClosingDelimiter(source, openIndex, openChar, closeChar) {
  let depth = 0;
  let quote = null;
  let lineComment = false;
  let blockComment = false;
  for (let index = openIndex; index < source.length; index += 1) {
    const char = source[index];
    const next = source[index + 1];
    if (lineComment) {
      if (char === '\n') lineComment = false;
      continue;
    }
    if (blockComment) {
      if (char === '*' && next === '/') {
        blockComment = false;
        index += 1;
      }
      continue;
    }
    if (quote) {
      if (char === '\\') index += 1;
      else if (char === quote) quote = null;
      continue;
    }
    if (char === '/' && next === '/') {
      lineComment = true;
      index += 1;
      continue;
    }
    if (char === '/' && next === '*') {
      blockComment = true;
      index += 1;
      continue;
    }
    if (char === '"' || char === '\'' || char === '`') {
      quote = char;
      continue;
    }
    if (char === openChar) depth += 1;
    if (char === closeChar) {
      depth -= 1;
      if (depth === 0) return index;
    }
  }
  return -1;
}

function stripTestModules(source) {
  let result = source;
  let cursor = 0;
  while ((cursor = result.indexOf('#[cfg(test)]', cursor)) !== -1) {
    const rest = result.slice(cursor);
    const header = rest.match(/^#\[cfg\(test\)\][\s\S]{0,300}?\bmod\s+[A-Za-z_]\w*\s*\{/);
    if (!header) {
      cursor += '#[cfg(test)]'.length;
      continue;
    }
    const open = cursor + header[0].length - 1;
    const close = findClosingDelimiter(result, open, '{', '}');
    if (close === -1) break;
    result = `${result.slice(0, cursor)}${result.slice(cursor, close + 1).replace(/[^\n]/g, ' ')}${result.slice(close + 1)}`;
    cursor = close + 1;
  }
  return result;
}

function topLevelMethods(expression) {
  const depths = new Array(expression.length).fill(0);
  let depth = 0;
  let quote = null;
  for (let index = 0; index < expression.length; index += 1) {
    depths[index] = depth;
    const char = expression[index];
    if (quote) {
      if (char === '\\') index += 1;
      else if (char === quote) quote = null;
      continue;
    }
    if (char === '"' || char === '\'' || char === '`') {
      quote = char;
      continue;
    }
    if (char === '(') depth += 1;
    if (char === ')') depth = Math.max(0, depth - 1);
  }
  const methods = new Set();
  for (const match of expression.matchAll(/\b(get|post|put|delete|patch|head|options|any)\s*\(/g)) {
    if (depths[match.index] === 0) {
      methods.add(match[1] === 'any' ? '*' : match[1].toUpperCase());
    }
  }
  return methods;
}

const backend = new Map();
for (const file of walkSync(rustSrc, ['.rs'])) {
  const source = stripTestModules(readFileSync(file, 'utf8'));
  let cursor = 0;
  while ((cursor = source.indexOf('.route(', cursor)) !== -1) {
    const open = cursor + '.route('.length - 1;
    const close = findClosingDelimiter(source, open, '(', ')');
    if (close === -1) break;
    const parsed = source.slice(open + 1, close).match(/^\s*"([^"]+)"\s*,\s*([\s\S]+)$/);
    if (parsed && !parsed[1].includes('*')) {
      const route = normalizeApiPath(parsed[1]);
      const methods = topLevelMethods(parsed[2]);
      if (methods.size) {
        if (!backend.has(route)) backend.set(route, new Set());
        for (const method of methods) backend.get(route).add(method);
      }
    }
    cursor = close + 1;
  }
}
const backendRouteMethods = [...backend.values()].reduce((total, methods) => total + methods.size, 0);

async function walk(dir) {
  const out = [];
  for (const entry of await readdir(dir, { withFileTypes: true })) {
    const p = join(dir, entry.name);
    if (entry.isDirectory()) out.push(...await walk(p));
    else if (/\.jsx?$/.test(entry.name)) out.push(p);
  }
  return out.sort();
}

/** 去掉注释，避免文档示例端点误计（字符串里的 https:// 不受影响）。 */
function stripComments(text) {
  // 只剥行首块注释与 JSX {/* */}：代码中正则字面量/accept="image/*" 里的
  // /* 若全量剥离会跨段吞掉真实代码。
  return text
    .replace(/^\s*\/\*[\s\S]*?\*\//gm, match => match.replace(/[^\n]/g, ' '))
    .replace(/\{\/\*[\s\S]*?\*\/\}/g, match => match.replace(/[^\n]/g, ' '))
    .replace(/(^|[\s;{}()])\/\/[^\n]*/gm, '$1');
}

const calls = new Map();
const dynamic = [];
let callSites = 0;

function record(method, rawPath, where) {
  const path = normalizeApiPath(rawPath);
  if (!path.startsWith('/')) return;
  const key = `${method} ${path}`;
  if (!calls.has(key)) calls.set(key, new Set());
  calls.get(key).add(where);
  callSites += 1;
}

const METHOD_OF = { get: 'GET', post: 'POST', put: 'PUT', patch: 'PATCH', del: 'DELETE' };
// 命名组：各调用处前置捕获组数量不一，不能用数字回指引号组
const LITERAL = String.raw`(?<q>['"\`])(?<p>\/[^'"\`]*)\k<q>`;

for (const file of await walk(srcRoot)) {
  const rel = relative(srcRoot, file);
  const text = stripComments(await readFile(file, 'utf8'));
  const where = index => `${rel}:${text.slice(0, index).split('\n').length}`;

  const pathVars = new Map();
  for (const m of text.matchAll(new RegExp(String.raw`const\s+(\w+)\s*=\s*${LITERAL}`, 'g'))) {
    pathVars.set(m[1], [m.groups.p]);
  }
  for (const m of text.matchAll(/const\s+(\w+)\s*=\s*(?:\([^)]*\)|\w+)\s*=>\s*`([^`]+)`/g)) {
    let template = m[2];
    for (const [name, paths] of pathVars) {
      template = template.replaceAll(`\${${name}}`, paths[0]);
    }
    if (template.startsWith('/')) pathVars.set(m[1], [template]);
  }
  for (const m of text.matchAll(
    /const\s+(\w+)\s*=\s*[^;\n]*\?\s*(['"`])(\/[^'"`]*)\2\s*:\s*(['"`])(\/[^'"`]*)\4/g)) {
    pathVars.set(m[1], [m[3], m[5]]);
  }

  const segmentVars = new Map();
  for (const m of text.matchAll(
    /const\s+(\w+)\s*=\s*[^;\n]*\?\s*'([a-z][\w-]*)'\s*:\s*'([a-z][\w-]*)'/g)) {
    segmentVars.set(m[1], [m[2], m[3]]);
  }
  for (const m of text.matchAll(
    new RegExp(String.raw`\bapi\.(get|post|put|patch|del)\s*\(\s*${LITERAL}`, 'g'))) {
    // 模板段变量展开：`/deep-assessments/${id}/${path}`，path 为三元段名
    const seg = /\$\{(\w+)\}/.exec(m.groups.p.split('/').pop() || '');
    const values = seg && segmentVars.get(seg[1]);
    if (values) {
      for (const v of values) {
        record(METHOD_OF[m[1]], m.groups.p.replace(`\${${seg[1]}}`, v), where(m.index));
      }
    } else {
      record(METHOD_OF[m[1]], m.groups.p, where(m.index));
    }
  }
  for (const m of text.matchAll(/\bapi\.(get|post|put|patch|del)\s*\(\s*(\w+)\s*(\(|[,)])/g)) {
    const paths = pathVars.get(m[2]);
    if (paths) {
      for (const p of paths) record(METHOD_OF[m[1]], p, where(m.index));
    } else if (rel === 'components/ResourcePage.jsx') {
      // 引擎变量调用由页面 props 声明覆盖
    } else if (m[2] === 'path' && rel.startsWith('pages/settings/')) {
      dynamic.push(`${where(m.index)} api.${m[1]}(path…) —— settings helper，`
        + '已由 runProbe/check 调用点计入');
    } else {
      dynamic.push(`${where(m.index)} api.${m[1]}(${m[2]}…)`);
    }
  }
  for (const m of text.matchAll(
    new RegExp(String.raw`\b(?:api\.raw|downloadFile)\s*\(\s*${LITERAL}`, 'g'))) {
    const tail = text.slice(m.index, m.index + 400);
    const method = /method:\s*'(GET|POST|PUT|DELETE|PATCH)'/.exec(tail)?.[1] || 'GET';
    record(method, m.groups.p, where(m.index));
  }
  for (const m of text.matchAll(/(?<!function )\bpostStream\s*\(/g)) {
    const segment = text.slice(m.index, m.index + 200);
    const literals = [...segment.matchAll(/(['"`])(\/[^'"`]*)\1/g)]
      .map(x => x[2])
      .filter(p => p.includes('-') || p.split('/').length > 2);
    if (literals.length) {
      for (const p of literals) record('POST', p, where(m.index));
    } else {
      dynamic.push(`${where(m.index)} postStream(…)`);
    }
  }
  for (const m of text.matchAll(/\bapi\.request\s*\(/g)) {
    dynamic.push(`${where(m.index)} api.request(…) —— 动态 ANY（Try-it-out）`);
  }

  for (const m of text.matchAll(new RegExp(String.raw`\blistEndpoint\s*=\s*${LITERAL}`, 'g'))) {
    record('GET', m.groups.p, where(m.index));
    // 引擎 form 默认：create=POST listEndpoint，update=PUT listEndpoint/{rowKey}
    // （ResourcePage.jsx submitForm）；同块内出现 form={{ 才推断，
    // 窗口内若先出现下一个 listEndpoint 则属下一块。
    const window = text.slice(m.index, m.index + 8000);
    const formAt = window.indexOf('form={{');
    const nextListAt = window.indexOf('listEndpoint', 10);
    if (formAt >= 0 && (nextListAt < 0 || formAt < nextListAt)) {
      record('POST', m.groups.p, where(m.index));
      record('PUT', `${m.groups.p}/{param}`, where(m.index));
    }
  }
  for (const m of text.matchAll(new RegExp(String.raw`\bdeleteEndpoint\s*=\s*${LITERAL}`, 'g'))) {
    record('DELETE', m.groups.p, where(m.index));
  }
  for (const m of text.matchAll(
    /endpoint:\s*(['"`])(\/[^'"`]*)\1[^}]{0,160}?method:\s*'(GET|POST|PUT|DELETE|PATCH)'/g)) {
    record(m[3], m[2], where(m.index));
  }
  for (const m of text.matchAll(
    /method:\s*'(GET|POST|PUT|DELETE|PATCH)'[^}]{0,160}?endpoint:\s*(['"`])(\/[^'"`]*)\2/g)) {
    record(m[1], m[3], where(m.index));
  }
  for (const m of text.matchAll(
    new RegExp(String.raw`\brunProbe\(\s*'[^']*',\s*${LITERAL}`, 'g'))) {
    record('POST', m.groups.p, where(m.index));
  }
  for (const m of text.matchAll(
    new RegExp(String.raw`\bcheck\(\s*'[^']*',\s*${LITERAL}`, 'g'))) {
    record('GET', m.groups.p, where(m.index));
  }
}

const called = [...calls.keys()].sort();
const hit = [];
const novel = [];
const novelPathOnly = [];
for (const key of called) {
  const [method, path] = key.split(' ');
  const matching = [...backend.keys()].filter(route => matchesPath(route, path));
  if (!matching.length) {
    novel.push(key);
    continue;
  }
  if (matching.some(route => backend.get(route).has('*') || backend.get(route).has(method))) {
    hit.push(key);
  } else {
    novel.push(key);
    novelPathOnly.push(key);
  }
}

console.log('[audit:api] 前端调用 vs Rust Router::route');
console.log(`  Rust 路由数        ${backend.size}`);
console.log(`  Rust 路由方法数    ${backendRouteMethods}`);
console.log(`  静态调用点         ${callSites}`);
console.log(`  前端调用端点数     ${called.length}（方法+路径去重）`);
console.log(`  命中路由数         ${hit.length}`);
console.log(`  未匹配端点数       ${novel.length}`
  + (novelPathOnly.length ? `（其中 ${novelPathOnly.length} 个路径在盘点内、方法不同）` : ''));
console.log(`  动态/未解析调用    ${dynamic.length}`);

if (novel.length) {
  console.log('\n未匹配 Rust 路由的端点（应为 0，或逐个说明）：');
  for (const key of novel) {
    console.log(`  ${key}  ← ${[...calls.get(key)].join(', ')}`);
  }
}
if (dynamic.length) {
  console.log('\n动态/未静态解析调用：');
  for (const d of dynamic) console.log(`  ${d}`);
}
console.log('\n注：本自检比对 Rust 路由方法+路径，不校验请求/响应字段。');

if (strict && novel.length) {
  console.error(`\n[audit:api] --strict 失败：${novel.length} 个端点未匹配 Rust 路由。`);
  process.exit(1);
}
