#!/usr/bin/env node
/**
 * measure-polish —— v2 打磨量测脚本（独立脚本，非 Playwright spec）。
 *
 * 量测内容（输出单个 JSON 到 stdout，进度/警告走 stderr）：
 *  1. 登录页 + 21 页 @1440：文档级横向溢出、表格超视口像素、操作列
 *     （末列含「操作」）首屏可见性、console/page error、未 mock 请求、加载耗时；
 *  2. 关键页 @1024 / @390：同上溢出量测；
 *  3. 主要令牌色对对比度：读 CSS 变量（探针元素解析 var() 后的计算色），
 *     按 WCAG 2.x 相对亮度算比值，浅/深两套（切 html[data-theme] 后复测）；
 *  4. 构建产物：dist 目录文件清单/大小/gzip 大小、index.html 引用的首屏
 *     资源、浏览器实测首屏资源清单（Resource Timing）。
 *
 * 复用现有 fixture：installAllMocks + PAGE_IDS（mock-all.mjs / mock.mjs），
 * 登录态注入与 /api/** 拦截与冒烟测试完全一致，不连真实后端。
 *
 * 用法：
 *   node tests/measure-polish.mjs                     # baseURL 不可达时自动起 dev server
 *   node tests/measure-polish.mjs --out /tmp/m.json   # 同时写文件
 *   node tests/measure-polish.mjs --base-url http://127.0.0.1:5199/static/app/ --no-serve
 *   node tests/measure-polish.mjs --dist ../static/app --strict
 * 参数：--base-url --out --dist --timeout(ms) --pages=a,b --narrow-pages=a,b
 *       --no-serve --skip-narrow --skip-contrast --skip-build --strict --help
 * 退出码：0 量测完成；1 --strict 下有溢出/报错/对比度不达 AA；2 致命错误
 *        （服务器起不来、浏览器启动失败、参数非法），stderr 给出原因与下一步。
 */
import { spawn } from 'node:child_process';
import { readdir, readFile, stat, writeFile } from 'node:fs/promises';
import { extname, join, relative } from 'node:path';
import { fileURLToPath } from 'node:url';
import { gzipSync } from 'node:zlib';
import { chromium } from '@playwright/test';
import { PAGE_IDS } from './mock.mjs';
import { installAllMocks } from './mock-all.mjs';

const FRONTEND_DIR = fileURLToPath(new URL('..', import.meta.url));
const DEFAULT_BASE_URL = 'http://127.0.0.1:5199/static/app/';
const DEFAULT_NARROW_PAGES = [
  'dashboard', 'chat', 'projects', 'vulnerabilities', 'webshell', 'c2', 'settings'
];

/* ================= 纯函数：颜色解析与 WCAG 对比度（可单测） ================= */

/** 解析 CSS 颜色 → {r,g,b:0-255, a:0-1}；支持 hex/rgb()/hsl()/oklch()/white/black/transparent。 */
export function parseColor(raw) {
  if (typeof raw !== 'string') return null;
  const s = raw.trim().toLowerCase();
  if (!s) return null;
  if (s === 'transparent') return { r: 0, g: 0, b: 0, a: 0 };
  if (s === 'white') return { r: 255, g: 255, b: 255, a: 1 };
  if (s === 'black') return { r: 0, g: 0, b: 0, a: 1 };

  const hex = /^#([0-9a-f]{3,8})$/.exec(s);
  if (hex) {
    const h = hex[1];
    if (h.length === 3 || h.length === 4) {
      const [r, g, b, a] = [...h].map(c => parseInt(c + c, 16));
      return { r, g, b, a: h.length === 4 ? a / 255 : 1 };
    }
    if (h.length === 6 || h.length === 8) {
      return {
        r: parseInt(h.slice(0, 2), 16),
        g: parseInt(h.slice(2, 4), 16),
        b: parseInt(h.slice(4, 6), 16),
        a: h.length === 8 ? parseInt(h.slice(6, 8), 16) / 255 : 1
      };
    }
    return null;
  }

  const fn = /^(rgba?|hsla?|oklch)\(([^)]+)\)$/.exec(s);
  if (!fn) return null;
  const parts = fn[2].replace('/', ' / ').split(/[\s,]+/).filter(Boolean);
  const num = (v, scale = 1) => (v.endsWith('%')
    ? (Number.parseFloat(v) / 100) * scale
    : Number.parseFloat(v));
  const alpha = parts.includes('/')
    ? num(parts[parts.indexOf('/') + 1])
    : (parts.length > 3 ? num(parts[3]) : 1);
  if (!Number.isFinite(alpha)) return null;

  if (fn[1].startsWith('rgb')) {
    const [r, g, b] = parts.slice(0, 3).map(v => num(v, 255));
    if (![r, g, b].every(Number.isFinite)) return null;
    return { r, g, b, a: alpha };
  }
  if (fn[1].startsWith('hsl')) {
    const h = ((Number.parseFloat(parts[0]) % 360) + 360) % 360;
    const sat = num(parts[1]);
    const lig = num(parts[2]);
    if (![h, sat, lig].every(Number.isFinite)) return null;
    const c = (1 - Math.abs(2 * lig - 1)) * sat;
    const x = c * (1 - Math.abs(((h / 60) % 2) - 1));
    const m = lig - c / 2;
    const seg = [[c, x, 0], [x, c, 0], [0, c, x], [0, x, c], [x, 0, c], [c, 0, x]];
    const [r, g, b] = seg[Math.floor(h / 60) % 6].map(v => (v + m) * 255);
    return { r, g, b, a: alpha };
  }
  // oklch(L C H)：经 Oklab 转线性 sRGB 再做 gamma 编码（Ottosson 矩阵）
  const L = num(parts[0]);
  const C = Number.parseFloat(parts[1]);
  const H = (Number.parseFloat(parts[2]) * Math.PI) / 180;
  if (![L, C, H].every(Number.isFinite)) return null;
  const aLab = C * Math.cos(H);
  const bLab = C * Math.sin(H);
  const l = (L + 0.3963377774 * aLab + 0.2158037573 * bLab) ** 3;
  const m = (L - 0.1055613458 * aLab - 0.0638541728 * bLab) ** 3;
  const sCube = (L - 0.0894841775 * aLab - 1.2914855480 * bLab) ** 3;
  const linear = [
    4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * sCube,
    -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * sCube,
    -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * sCube
  ];
  const [r, g, b] = linear.map(v => {
    const clamped = Math.min(1, Math.max(0, v));
    const gamma = clamped <= 0.0031308
      ? 12.92 * clamped
      : 1.055 * clamped ** (1 / 2.4) - 0.055;
    return gamma * 255;
  });
  return { r, g, b, a: alpha };
}

function compositeOver(fg, bg) {
  if (fg.a >= 1) return fg;
  return {
    r: fg.r * fg.a + bg.r * (1 - fg.a),
    g: fg.g * fg.a + bg.g * (1 - fg.a),
    b: fg.b * fg.a + bg.b * (1 - fg.a),
    a: 1
  };
}

/** WCAG 2.x 相对亮度（sRGB 线性化后 0.2126/0.7152/0.0722 加权）。 */
export function relativeLuminance(color) {
  const linear = [color.r, color.g, color.b].map(v => {
    const c = v / 255;
    return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * linear[0] + 0.7152 * linear[1] + 0.0722 * linear[2];
}

/** WCAG 对比度比值（1–21）；半透明前景先与背景合成，背景半透明按白底合成。 */
export function contrastRatio(fgRaw, bgRaw) {
  const fgParsed = typeof fgRaw === 'string' ? parseColor(fgRaw) : fgRaw;
  const bgParsed = typeof bgRaw === 'string' ? parseColor(bgRaw) : bgRaw;
  if (!fgParsed || !bgParsed) return null;
  const bg = compositeOver(bgParsed, { r: 255, g: 255, b: 255, a: 1 });
  const fg = compositeOver(fgParsed, bg);
  const [hi, lo] = [relativeLuminance(fg), relativeLuminance(bg)]
    .sort((x, y) => y - x);
  return (hi + 0.05) / (lo + 0.05);
}

/** 主要令牌色对：[前景变量, 背景变量, 用途]；kind=text 按 AA 4.5，ui 按 3.0。 */
export const CONTRAST_PAIRS = [
  ['--text', '--surface', 'text'], ['--text', '--bg', 'text'],
  ['--text-2', '--surface', 'text'], ['--text-2', '--bg', 'text'],
  ['--text-3', '--surface', 'text'], ['--text-3', '--bg', 'text'],
  ['--brand-ink', '--brand', 'text'], ['--brand', '--surface', 'text'],
  ['--brand', '--brand-soft', 'text'], ['--accent', '--surface', 'text'],
  ['--sidebar-text', '--sidebar-bg', 'text'],
  ['--sidebar-text-strong', '--sidebar-bg', 'text'],
  ['--sidebar-muted', '--sidebar-bg', 'text'],
  ['--success', '--success-soft', 'text'], ['--warning', '--warning-soft', 'text'],
  ['--danger', '--danger-soft', 'text'], ['--info', '--info-soft', 'text'],
  ['--neutral', '--neutral-soft', 'text'],
  ['--sev-critical', '--sev-critical-soft', 'text'],
  ['--sev-high', '--sev-high-soft', 'text'],
  ['--sev-medium', '--sev-medium-soft', 'text'],
  ['--sev-low', '--sev-low-soft', 'text'],
  ['--sev-info', '--sev-info-soft', 'text'],
  ['--border-strong', '--surface', 'ui'], ['--brand', '--bg', 'ui']
];

/* ================= 参数 ================= */

export function parseArgs(argv) {
  const opts = {
    baseUrl: process.env.CSAI_BASE_URL || DEFAULT_BASE_URL,
    out: null,
    dist: fileURLToPath(new URL('../../static/app/', import.meta.url)),
    timeoutMs: 30000,
    pages: [...PAGE_IDS],
    narrowPages: [...DEFAULT_NARROW_PAGES],
    serve: true,
    skipNarrow: false,
    skipContrast: false,
    skipBuild: false,
    strict: false,
    help: false
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const [flag, inline] = arg.split(/=(.*)/s).filter((v, idx) => idx === 0 || v !== undefined);
    const value = () => {
      if (inline !== undefined && inline !== '') return inline;
      i += 1;
      if (i >= argv.length) throw new Error(`参数 ${flag} 缺少取值`);
      return argv[i];
    };
    switch (flag) {
      case '--base-url': opts.baseUrl = value(); break;
      case '--out': opts.out = value(); break;
      case '--dist': opts.dist = value(); break;
      case '--timeout': opts.timeoutMs = Number(value()); break;
      case '--pages': opts.pages = value().split(',').map(s => s.trim()).filter(Boolean); break;
      case '--narrow-pages':
        opts.narrowPages = value().split(',').map(s => s.trim()).filter(Boolean); break;
      case '--no-serve': opts.serve = false; break;
      case '--skip-narrow': opts.skipNarrow = true; break;
      case '--skip-contrast': opts.skipContrast = true; break;
      case '--skip-build': opts.skipBuild = true; break;
      case '--strict': opts.strict = true; break;
      case '--help': case '-h': opts.help = true; break;
      default: throw new Error(`未知参数：${arg}（--help 查看用法）`);
    }
  }
  if (!opts.baseUrl.endsWith('/')) opts.baseUrl += '/';
  try { new URL(opts.baseUrl); } catch {
    throw new Error(`--base-url 不是合法 URL：${opts.baseUrl}`);
  }
  if (!Number.isFinite(opts.timeoutMs) || opts.timeoutMs < 1000) {
    throw new Error(`--timeout 应为 >=1000 的毫秒数，实际：${opts.timeoutMs}`);
  }
  const unknown = opts.pages.filter(p => !PAGE_IDS.includes(p));
  if (unknown.length) {
    throw new Error(`--pages 含未知页面：${unknown.join(', ')}；可选：${PAGE_IDS.join(', ')}`);
  }
  return opts;
}

const HELP = `用法：node tests/measure-polish.mjs [参数]
  --base-url <url>    目标地址（默认 ${DEFAULT_BASE_URL}，或环境变量 CSAI_BASE_URL）
  --out <path>        JSON 同时写入文件（默认只打 stdout）
  --dist <dir>        构建产物目录（默认 ../static/app，即 vite build 的 outDir）
  --timeout <ms>      单页等待上限（默认 30000）
  --pages=a,b         只量测指定页（默认全部 21 页）
  --narrow-pages=a,b  窄屏量测页（默认 ${DEFAULT_NARROW_PAGES.join(',')}）
  --no-serve          baseURL 不可达时不自动起 dev server，直接报错
  --skip-narrow / --skip-contrast / --skip-build
  --strict            有溢出/页面报错/未mock/对比度不达 AA 时退出码 1
退出码：0 完成；1 strict 不达标；2 致命错误。`;

/* ================= dev server（按需自启） ================= */

const log = msg => process.stderr.write(`[measure-polish] ${msg}\n`);

async function reachable(url) {
  try {
    const res = await fetch(url, { signal: AbortSignal.timeout(3000) });
    return res.status < 500;
  } catch { return false; }
}

async function ensureServer(opts) {
  if (await reachable(opts.baseUrl)) {
    log(`复用已运行的服务：${opts.baseUrl}`);
    return null;
  }
  const url = new URL(opts.baseUrl);
  const isLocal = ['127.0.0.1', 'localhost', '::1'].includes(url.hostname);
  if (!opts.serve || !isLocal) {
    throw new Error(`无法访问 ${opts.baseUrl}。`
      + (isLocal
        ? '请先启动 dev server（npm run dev -- --host 127.0.0.1 --port 5199），或去掉 --no-serve 让脚本自启。'
        : '非本地地址不自启服务，请确认目标已部署且可达。'));
  }
  const port = url.port || '5199';
  log(`自启 dev server：npm run dev -- --host 127.0.0.1 --port ${port} --strictPort`);
  const child = spawn('npm',
    ['run', 'dev', '--', '--host', '127.0.0.1', '--port', port, '--strictPort'],
    {
      cwd: FRONTEND_DIR,
      // 与 playwright.config.mjs 一致：API 指向不可达地址，全部请求由 mock 拦截
      env: { ...process.env, CSAI_API_ORIGIN: 'http://127.0.0.1:9' },
      stdio: ['ignore', 'pipe', 'pipe'],
      // 独立进程组：结束时整组杀，避免 npm 退出后 vite 子进程残留占端口
      detached: true
    });
  let serverLog = '';
  child.stdout.on('data', d => { serverLog += d; });
  child.stderr.on('data', d => { serverLog += d; });
  const deadline = Date.now() + 60000;
  while (Date.now() < deadline) {
    if (child.exitCode !== null) {
      throw new Error(`dev server 启动失败（退出码 ${child.exitCode}）。输出尾部：\n`
        + serverLog.slice(-1500));
    }
    if (await reachable(opts.baseUrl)) return child;
    await new Promise(r => setTimeout(r, 500));
  }
  stopServer(child);
  throw new Error(`dev server 60s 内未就绪（${opts.baseUrl}）。输出尾部：\n`
    + serverLog.slice(-1500));
}

function stopServer(child) {
  try { process.kill(-child.pid, 'SIGTERM'); } catch { child.kill('SIGTERM'); }
}

/* ================= 页面量测（与 smoke.spec 的 measure 同口径） ================= */

async function measurePage(page) {
  return page.evaluate(() => {
    const docOverflowPx = Math.max(0,
      document.documentElement.scrollWidth - window.innerWidth);
    const tables = [...document.querySelectorAll('table')].map(table => {
      const rect = table.getBoundingClientRect();
      const wrap = table.closest('.table-wrap');
      const lastHeader = table.querySelector('thead th:last-child');
      const lastRect = lastHeader?.getBoundingClientRect();
      return {
        beyondViewportPx: Math.max(0, Math.round(rect.right - window.innerWidth)),
        wrapScrollable: wrap ? wrap.scrollWidth > wrap.clientWidth + 1 : false,
        lastColumnLabel: lastHeader?.textContent?.trim() || '',
        lastColumnVisible: lastRect
          ? lastRect.left < window.innerWidth && lastRect.right <= window.innerWidth + 1
          : null
      };
    });
    return {
      docOverflowPx,
      tableCount: tables.length,
      maxTableBeyondViewportPx: tables.reduce(
        (max, t) => Math.max(max, t.beyondViewportPx), 0),
      scrollableTables: tables.filter(t => t.wrapScrollable).length,
      actionColumns: tables
        .filter(t => t.lastColumnLabel.includes('操作'))
        .map(t => ({ label: t.lastColumnLabel, visible: t.lastColumnVisible })),
      h1: document.querySelector('.page-head h1')?.textContent?.trim() || '',
      dataTheme: document.documentElement.dataset.theme || null
    };
  });
}

async function visit(page, url, { timeoutMs, waitNav }) {
  const errors = [];
  const onConsole = msg => {
    if (msg.type() === 'error') errors.push(`console: ${msg.text()}`);
  };
  const onPageError = err => errors.push(`pageerror: ${err.message}`);
  page.on('console', onConsole);
  page.on('pageerror', onPageError);
  const started = Date.now();
  try {
    await page.goto(url, { waitUntil: 'domcontentloaded', timeout: timeoutMs });
    if (waitNav) {
      await page.locator('.nav-item.active').waitFor({ state: 'visible', timeout: timeoutMs });
    }
    await page.waitForFunction(
      () => document.querySelectorAll('.skeleton-rows').length === 0,
      null, { timeout: timeoutMs }).catch(() => {
        errors.push('骨架屏未在超时内消失（数据可能未落地）');
      });
    await page.waitForTimeout(350);
    return {
      loadMs: Date.now() - started,
      errors,
      unmocked: [...(page.__unmocked || [])],
      ...(await measurePage(page))
    };
  } finally {
    page.off('console', onConsole);
    page.off('pageerror', onPageError);
  }
}

/* ================= 对比度量测 ================= */

async function readTokenColors(page, theme) {
  return page.evaluate(({ themeName, names }) => {
    const root = document.documentElement;
    const previous = root.dataset.theme;
    root.dataset.theme = themeName;
    // 强制重排，确保变量按新主题重新解析
    void root.offsetHeight;
    const rootStyle = getComputedStyle(root);
    const probe = document.createElement('span');
    probe.style.display = 'none';
    document.body.appendChild(probe);
    const colors = {};
    for (const name of names) {
      const raw = rootStyle.getPropertyValue(name).trim();
      probe.style.color = '';
      probe.style.color = `var(${name})`;
      const computed = getComputedStyle(probe).color;
      colors[name] = { raw: raw || null, computed: raw ? computed : null };
    }
    probe.remove();
    if (previous === undefined) delete root.dataset.theme;
    else root.dataset.theme = previous;
    return colors;
  }, { themeName: theme, names: [...new Set(CONTRAST_PAIRS.flatMap(p => [p[0], p[1]]))] });
}

async function measureContrast(page) {
  const result = {};
  for (const theme of ['light', 'dark']) {
    const colors = await readTokenColors(page, theme);
    const pairs = CONTRAST_PAIRS.map(([fg, bg, kind]) => {
      const fgColor = colors[fg]?.computed;
      const bgColor = colors[bg]?.computed;
      const ratio = fgColor && bgColor ? contrastRatio(fgColor, bgColor) : null;
      const threshold = kind === 'ui' ? 3.0 : 4.5;
      return {
        fg, bg, kind,
        fgValue: colors[fg]?.raw ?? null, bgValue: colors[bg]?.raw ?? null,
        fgComputed: fgColor, bgComputed: bgColor,
        ratio: ratio === null ? null : Math.round(ratio * 100) / 100,
        aaThreshold: threshold,
        aaPass: ratio === null ? null : ratio >= threshold,
        aaaPass: ratio === null ? null : ratio >= (kind === 'ui' ? 4.5 : 7.0)
      };
    });
    result[theme] = {
      pairs,
      missingTokens: [...new Set(pairs.flatMap(p => [
        ...(p.fgValue === null ? [p.fg] : []),
        ...(p.bgValue === null ? [p.bg] : [])
      ]))],
      aaFailures: pairs.filter(p => p.aaPass === false)
        .map(p => `${p.fg} on ${p.bg} = ${p.ratio} (< ${p.aaThreshold})`)
    };
  }
  const sameEverywhere = CONTRAST_PAIRS.every(([fg, bg]) => {
    const l = result.light.pairs.find(p => p.fg === fg && p.bg === bg);
    const d = result.dark.pairs.find(p => p.fg === fg && p.bg === bg);
    return l?.fgComputed === d?.fgComputed && l?.bgComputed === d?.bgComputed;
  });
  if (sameEverywhere) {
    result.warning = '深/浅两套令牌色完全一致：html[data-theme] 可能尚未驱动 CSS 变量，'
      + '或深色令牌未落地。';
  }
  return result;
}

/* ================= 构建产物 ================= */

async function walkFiles(dir) {
  const out = [];
  for (const entry of await readdir(dir, { withFileTypes: true })) {
    const p = join(dir, entry.name);
    if (entry.isDirectory()) out.push(...await walkFiles(p));
    else if (entry.isFile()) out.push(p);
  }
  return out.sort();
}

async function measureBuild(distDir) {
  let info;
  try {
    info = await stat(distDir);
  } catch {
    return {
      distDir, exists: false,
      error: `构建产物目录不存在：${distDir}（先跑 npm run build，或用 --dist 指定）`
    };
  }
  if (!info.isDirectory()) {
    return { distDir, exists: false, error: `--dist 不是目录：${distDir}` };
  }
  const files = [];
  for (const file of await walkFiles(distDir)) {
    const data = await readFile(file);
    files.push({
      path: relative(distDir, file),
      ext: extname(file).toLowerCase() || '(none)',
      bytes: data.length,
      gzipBytes: gzipSync(data).length
    });
  }
  files.sort((a, b) => b.bytes - a.bytes);
  const indexFile = files.find(f => f.path === 'index.html');
  let indexRefs = [];
  if (indexFile) {
    const html = await readFile(join(distDir, 'index.html'), 'utf8');
    indexRefs = [...html.matchAll(/(?:src|href)="([^"]+)"/g)]
      .map(m => m[1])
      .filter(ref => !ref.startsWith('data:') && !ref.startsWith('http'));
  }
  const sum = key => files.reduce((acc, f) => acc + f[key], 0);
  return {
    distDir,
    exists: true,
    fileCount: files.length,
    totalBytes: sum('bytes'),
    totalGzipBytes: sum('gzipBytes'),
    jsBytes: files.filter(f => f.ext === '.js').reduce((a, f) => a + f.bytes, 0),
    cssBytes: files.filter(f => f.ext === '.css').reduce((a, f) => a + f.bytes, 0),
    largest: files.slice(0, 10),
    files,
    indexRefs
  };
}

async function firstScreenResources(page) {
  return page.evaluate(() => {
    const nav = performance.getEntriesByType('navigation')[0];
    const resources = performance.getEntriesByType('resource').map(r => ({
      name: (() => { try { return new URL(r.name).pathname; } catch { return r.name; } })(),
      initiatorType: r.initiatorType,
      transferSize: r.transferSize,
      encodedBodySize: r.encodedBodySize,
      decodedBodySize: r.decodedBodySize,
      durationMs: Math.round(r.duration)
    })).sort((a, b) => b.decodedBodySize - a.decodedBodySize);
    return {
      navigation: nav ? {
        transferSize: nav.transferSize,
        decodedBodySize: nav.decodedBodySize,
        domContentLoadedMs: Math.round(nav.domContentLoadedEventEnd),
        loadMs: Math.round(nav.loadEventEnd)
      } : null,
      resourceCount: resources.length,
      totalTransferSize: resources.reduce((a, r) => a + (r.transferSize || 0), 0),
      totalDecodedBodySize: resources.reduce((a, r) => a + (r.decodedBodySize || 0), 0),
      resources
    };
  });
}

/* ================= 主流程 ================= */

async function main() {
  let opts;
  try {
    opts = parseArgs(process.argv.slice(2));
  } catch (err) {
    process.stderr.write(`[measure-polish] 参数错误：${err.message}\n${HELP}\n`);
    process.exit(2);
  }
  if (opts.help) {
    process.stdout.write(`${HELP}\n`);
    return;
  }

  let server = null;
  let browser = null;
  const report = {
    generatedAt: new Date().toISOString(),
    baseUrl: opts.baseUrl,
    viewport: { width: 1440, height: 1000 },
    login: null,
    pages: {},
    narrow: {},
    contrast: null,
    build: null,
    firstScreen: null,
    summary: null
  };
  try {
    server = await ensureServer(opts);
    browser = await chromium.launch({ headless: true }).catch(err => {
      throw new Error(`Chromium 启动失败：${err.message}。`
        + '请确认已安装 Playwright 浏览器（npx playwright install chromium）。');
    });
    const context = await browser.newContext({
      viewport: report.viewport,
      locale: 'zh-CN',
      timezoneId: 'Asia/Shanghai',
      colorScheme: 'light',
      serviceWorkers: 'block'
    });

    // 登录页（未注入登录态）
    {
      const page = await context.newPage();
      await installAllMocks(page, {}, { authenticated: false });
      report.login = await visit(page, opts.baseUrl,
        { timeoutMs: opts.timeoutMs, waitNav: false })
        .catch(err => ({ error: String(err.message || err) }));
      await page.close();
    }

    // 21 页 @1440（同一 page 复用 mock；每页量测前清未 mock 记录）
    const page = await context.newPage();
    await installAllMocks(page);
    for (const pageId of opts.pages) {
      page.__unmocked = [];
      log(`量测 ${pageId} @1440`);
      report.pages[pageId] = await visit(page, `${opts.baseUrl}#/${pageId}`,
        { timeoutMs: opts.timeoutMs, waitNav: true })
        .catch(err => ({ error: String(err.message || err) }));
      if (pageId === 'dashboard' && !report.pages[pageId].error) {
        report.firstScreen = await firstScreenResources(page).catch(() => null);
      }
    }

    if (!opts.skipContrast) {
      log('量测令牌色对比度（light/dark）');
      report.contrast = await measureContrast(page)
        .catch(err => ({ error: String(err.message || err) }));
    }

    if (!opts.skipNarrow) {
      for (const pageId of opts.narrowPages) {
        for (const width of [1024, 390]) {
          await page.setViewportSize({ width, height: width === 390 ? 844 : 900 });
          page.__unmocked = [];
          log(`量测 ${pageId} @${width}`);
          report.narrow[`${pageId}-${width}`] = await visit(
            page, `${opts.baseUrl}#/${pageId}`,
            { timeoutMs: opts.timeoutMs, waitNav: true })
            .catch(err => ({ error: String(err.message || err) }));
        }
      }
      await page.setViewportSize(report.viewport);
    }
    await page.close();
    await context.close();

    if (!opts.skipBuild) {
      log(`量测构建产物：${opts.dist}`);
      report.build = await measureBuild(opts.dist);
    }
  } catch (err) {
    process.stderr.write(`[measure-polish] 致命错误：${err.message}\n`);
    process.exitCode = 2;
    return;
  } finally {
    if (browser) await browser.close().catch(() => {});
    if (server) stopServer(server);
  }

  const entries = [
    ...(report.login ? [['login', report.login]] : []),
    ...Object.entries(report.pages),
    ...Object.entries(report.narrow)
  ];
  const overflowPages = entries
    .filter(([, m]) => (m.docOverflowPx || 0) > 0).map(([k]) => k);
  const errorPages = entries
    .filter(([, m]) => m.error || (m.errors && m.errors.length)).map(([k]) => k);
  const unmockedPages = entries
    .filter(([, m]) => m.unmocked && m.unmocked.length).map(([k]) => k);
  const hiddenActionColumns = entries
    .filter(([, m]) => (m.actionColumns || []).some(c => c.visible === false))
    .map(([k]) => k);
  const contrastFailures = report.contrast && !report.contrast.error
    ? [...(report.contrast.light?.aaFailures || []).map(s => `light: ${s}`),
      ...(report.contrast.dark?.aaFailures || []).map(s => `dark: ${s}`)]
    : [];
  report.summary = {
    measuredPages: entries.length,
    overflowPages,
    errorPages,
    unmockedPages,
    hiddenActionColumns,
    contrastAaFailures: contrastFailures,
    buildExists: report.build ? report.build.exists : null,
    buildTotalBytes: report.build?.totalBytes ?? null,
    buildTotalGzipBytes: report.build?.totalGzipBytes ?? null
  };

  const json = `${JSON.stringify(report, null, 2)}\n`;
  if (opts.out) {
    await writeFile(opts.out, json);
    log(`已写入 ${opts.out}`);
  }
  process.stdout.write(json);
  log(`完成：量测 ${entries.length} 个页面视图，溢出 ${overflowPages.length}，`
    + `报错 ${errorPages.length}，未mock ${unmockedPages.length}，`
    + `对比度 AA 不达标 ${contrastFailures.length} 对。`);

  if (opts.strict && (overflowPages.length || errorPages.length
    || unmockedPages.length || hiddenActionColumns.length
    || contrastFailures.length)) {
    process.exitCode = 1;
  }
}

// 仅直接运行时执行主流程；被单测 import 时只暴露纯函数
if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  await main();
}
