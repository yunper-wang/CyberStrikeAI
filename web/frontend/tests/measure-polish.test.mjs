/**
 * measure-polish.mjs 纯函数单测（node --test tests/measure-polish.test.mjs）。
 * 只测颜色解析 / WCAG 对比度 / 参数解析，不启动浏览器、不连后端。
 * 主题偏好解析、命令面板过滤等 src 纯函数目前不存在（v2 并行实现中），
 * 不臆造导入——那部分行为由 tests/polish.spec.mjs 在浏览器里覆盖。
 */
import { describe, test } from 'node:test';
import assert from 'node:assert/strict';
import {
  CONTRAST_PAIRS,
  contrastRatio,
  parseArgs,
  parseColor,
  relativeLuminance
} from './measure-polish.mjs';

describe('parseColor', () => {
  test('hex 三种长度', () => {
    assert.deepEqual(parseColor('#fff'), { r: 255, g: 255, b: 255, a: 1 });
    assert.deepEqual(parseColor('#0f766e'), { r: 15, g: 118, b: 110, a: 1 });
    const withAlpha = parseColor('#0f766e80');
    assert.equal(withAlpha.r, 15);
    assert.ok(Math.abs(withAlpha.a - 0.502) < 0.01);
  });

  test('rgb() 逗号与空格/斜杠两种写法', () => {
    assert.deepEqual(parseColor('rgb(15, 118, 110)'), { r: 15, g: 118, b: 110, a: 1 });
    const modern = parseColor('rgb(15 118 110 / 50%)');
    assert.equal(modern.g, 118);
    assert.equal(modern.a, 0.5);
    assert.equal(parseColor('rgba(0, 0, 0, 0.25)').a, 0.25);
  });

  test('hsl() 与 oklch()', () => {
    const red = parseColor('hsl(0, 100%, 50%)');
    assert.ok(Math.abs(red.r - 255) < 1 && red.g < 1 && red.b < 1);
    const white = parseColor('oklch(1 0 0)');
    assert.ok(white.r > 254 && white.g > 254 && white.b > 254);
    const black = parseColor('oklch(0% 0 0)');
    assert.ok(black.r < 1 && black.g < 1 && black.b < 1);
  });

  test('关键字与非法输入', () => {
    assert.deepEqual(parseColor('white'), { r: 255, g: 255, b: 255, a: 1 });
    assert.equal(parseColor('transparent').a, 0);
    assert.equal(parseColor('not-a-color'), null);
    assert.equal(parseColor(''), null);
    assert.equal(parseColor(null), null);
    assert.equal(parseColor('#12'), null);
  });
});

describe('contrastRatio / relativeLuminance', () => {
  test('黑白为 21、同色为 1、与顺序无关', () => {
    assert.ok(Math.abs(contrastRatio('#000000', '#ffffff') - 21) < 0.01);
    assert.ok(Math.abs(contrastRatio('#ffffff', '#000000') - 21) < 0.01);
    assert.ok(Math.abs(contrastRatio('#0f766e', '#0f766e') - 1) < 1e-9);
  });

  test('已知参照：#767676 on white ≈ 4.54（AA 临界灰）', () => {
    const ratio = contrastRatio('#767676', '#ffffff');
    assert.ok(Math.abs(ratio - 4.54) < 0.02, `实际 ${ratio}`);
    assert.ok(ratio >= 4.5);
    assert.ok(contrastRatio('#777777', '#ffffff') < 4.5);
  });

  test('半透明前景先与背景合成', () => {
    // 50% 黑 on 白 ≈ #808080 on 白
    const alpha = contrastRatio('rgba(0, 0, 0, 0.5)', '#ffffff');
    const solid = contrastRatio('#808080', '#ffffff');
    assert.ok(Math.abs(alpha - solid) < 0.05, `${alpha} vs ${solid}`);
  });

  test('亮度单调与非法输入', () => {
    assert.ok(relativeLuminance(parseColor('#ffffff'))
      > relativeLuminance(parseColor('#808080')));
    assert.ok(relativeLuminance(parseColor('#808080'))
      > relativeLuminance(parseColor('#000000')));
    assert.equal(contrastRatio('junk', '#fff'), null);
  });

  test('令牌色对清单形状：变量名 + kind 合法、无重复', () => {
    const seen = new Set();
    for (const [fg, bg, kind] of CONTRAST_PAIRS) {
      assert.match(fg, /^--/);
      assert.match(bg, /^--/);
      assert.ok(['text', 'ui'].includes(kind));
      const key = `${fg}|${bg}`;
      assert.ok(!seen.has(key), `重复色对 ${key}`);
      seen.add(key);
    }
    assert.ok(CONTRAST_PAIRS.length >= 20);
  });
});

describe('parseArgs', () => {
  test('默认值：5199 baseURL、21 页、自启服务', () => {
    const opts = parseArgs([]);
    assert.equal(opts.baseUrl, 'http://127.0.0.1:5199/static/app/');
    assert.equal(opts.pages.length, 21);
    assert.equal(opts.serve, true);
    assert.equal(opts.strict, false);
  });

  test('--flag=value 与 --flag value 两种写法，baseURL 补斜杠', () => {
    const opts = parseArgs([
      '--base-url', 'http://127.0.0.1:6000/static/app',
      '--out=/tmp/m.json', '--no-serve', '--strict',
      '--pages=dashboard,vulnerabilities', '--timeout', '5000'
    ]);
    assert.equal(opts.baseUrl, 'http://127.0.0.1:6000/static/app/');
    assert.equal(opts.out, '/tmp/m.json');
    assert.equal(opts.serve, false);
    assert.equal(opts.strict, true);
    assert.deepEqual(opts.pages, ['dashboard', 'vulnerabilities']);
    assert.equal(opts.timeoutMs, 5000);
  });

  test('非法参数抛错（未知 flag / 未知页面 / 坏 URL / 坏 timeout）', () => {
    assert.throws(() => parseArgs(['--nope']), /未知参数/);
    assert.throws(() => parseArgs(['--pages=dashboard,nope']), /未知页面/);
    assert.throws(() => parseArgs(['--base-url', 'not a url']), /合法 URL/);
    assert.throws(() => parseArgs(['--timeout', '10']), /timeout/);
    assert.throws(() => parseArgs(['--out']), /缺少取值/);
  });
});
