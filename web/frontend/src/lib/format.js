/** 展示格式化工具：时间/字节/数字/截断/状态中文映射。原始英文枚举不直出。 */

export function isEmpty(v) { return v === undefined || v === null || v === ''; }

function toDate(value) {
  if (isEmpty(value)) return null;
  const d = value instanceof Date ? value : new Date(value);
  return Number.isNaN(d.getTime()) ? null : d;
}

const pad = n => String(n).padStart(2, '0');

/** 2026-12-22 09:48（本地时区）；无效/空 → '—' */
export function formatTime(value, { seconds = false } = {}) {
  const d = toDate(value);
  if (!d) return '—';
  const base = `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
  return seconds ? `${base}:${pad(d.getSeconds())}` : base;
}

export function formatDate(value) {
  const d = toDate(value);
  if (!d) return '—';
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
}

/** 相对时间：刚刚 / x 分钟前 / x 小时前 / x 天前，超过 30 天回落日期。 */
export function formatRelative(value) {
  const d = toDate(value);
  if (!d) return '—';
  const diff = Date.now() - d.getTime();
  if (diff < 60_000) return '刚刚';
  if (diff < 3_600_000) return `${Math.floor(diff / 60_000)} 分钟前`;
  if (diff < 86_400_000) return `${Math.floor(diff / 3_600_000)} 小时前`;
  if (diff < 30 * 86_400_000) return `${Math.floor(diff / 86_400_000)} 天前`;
  return formatDate(d);
}

/** 毫秒时长 → 中文单位：850 毫秒 / 3.2 秒 / 2 分 05 秒 / 1 小时 03 分 */
export function formatDuration(ms) {
  if (isEmpty(ms) || Number.isNaN(Number(ms))) return '—';
  const n = Number(ms);
  if (n < 1000) return `${Math.round(n)} 毫秒`;
  if (n < 60_000) return `${(n / 1000).toFixed(1)} 秒`;
  if (n < 3_600_000) return `${Math.floor(n / 60_000)} 分 ${pad(Math.floor(n / 1000) % 60)} 秒`;
  return `${Math.floor(n / 3_600_000)} 小时 ${pad(Math.floor(n / 60_000) % 60)} 分`;
}

/** 秒数时长 → 中文单位（审核超时等以秒计的字段）。0/空按调用方语义处理时传 fallback。 */
export function formatDurationSeconds(seconds, { fallback = '—' } = {}) {
  if (isEmpty(seconds) || Number.isNaN(Number(seconds))) return fallback;
  return formatDuration(Number(seconds) * 1000);
}

/**
 * 计数口径：空/非法 → '—'（不把未知显示成 0）；千分位整数。
 * unit 可选单位后缀（如 formatCount(3, { unit: '个' }) → '3 个'）。
 * compact=true 时 ≥1 万收敛为 x.x 万（KPI 大数），title 应保留 formatCount 全文。
 */
export function formatCount(value, { unit = '', compact = false } = {}) {
  if (isEmpty(value) || Number.isNaN(Number(value))) return '—';
  const n = Number(value);
  const text = compact && Math.abs(n) >= 10_000
    ? `${(n / 10_000).toFixed(Math.abs(n) >= 100_000 ? 0 : 1)} 万`
    : Math.round(n).toLocaleString('zh-CN');
  return unit ? `${text} ${unit}` : text;
}

/**
 * 占比口径：part/total → 一位小数百分比；total 为 0/空/非法或 part 非法 → '—'
 * （不臆造 0%）。页面条宽另设最小宽度，文案口径统一走这里。
 */
export function formatShare(part, total, { digits = 1 } = {}) {
  if (isEmpty(part) || isEmpty(total)) return '—';
  const p = Number(part); const t = Number(total);
  if (Number.isNaN(p) || Number.isNaN(t) || t === 0) return '—';
  return `${((p / t) * 100).toFixed(digits)}%`;
}

/** 占比数值（0–100，未四舍五入到整数）；不可计算 → null。供条宽计算。 */
export function sharePercent(part, total) {
  if (isEmpty(part) || isEmpty(total)) return null;
  const p = Number(part); const t = Number(total);
  if (Number.isNaN(p) || Number.isNaN(t) || t === 0) return null;
  return (p / t) * 100;
}

export function formatBytes(bytes) {
  if (isEmpty(bytes) || Number.isNaN(Number(bytes))) return '—';
  let n = Number(bytes);
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  let i = 0;
  while (n >= 1024 && i < units.length - 1) { n /= 1024; i += 1; }
  return `${i === 0 ? n : n.toFixed(n >= 100 ? 0 : 1)} ${units[i]}`;
}

export function formatNumber(value, { digits } = {}) {
  if (isEmpty(value) || Number.isNaN(Number(value))) return '—';
  const n = Number(value);
  return digits === undefined
    ? n.toLocaleString('zh-CN')
    : n.toLocaleString('zh-CN', { minimumFractionDigits: digits, maximumFractionDigits: digits });
}

export function formatPercent(value, { digits = 1, ratio = false } = {}) {
  if (isEmpty(value) || Number.isNaN(Number(value))) return '—';
  const n = ratio ? Number(value) * 100 : Number(value);
  return `${n.toFixed(digits)}%`;
}

/** 超长截断加省略号（title 属性应保留全文）。 */
export function truncate(text, max = 60) {
  if (isEmpty(text)) return '—';
  const s = String(text);
  return s.length > max ? `${s.slice(0, max)}…` : s;
}

export function displayValue(value) {
  if (isEmpty(value)) return '—';
  if (typeof value === 'boolean') return value ? '是' : '否';
  if (Array.isArray(value)) return value.length ? value.join('、') : '—';
  if (typeof value === 'object') return JSON.stringify(value);
  return String(value);
}

/** 通用状态 → {label, tone}；tone 对应 Tag 的 success/warning/danger/info/neutral。 */
const STATUS_MAP = {
  active: ['进行中', 'info'], running: ['运行中', 'info'], executing: ['执行中', 'info'],
  pending: ['待处理', 'warning'], queued: ['排队中', 'warning'], waiting: ['等待中', 'warning'],
  paused: ['已暂停', 'warning'], stopped: ['已停止', 'neutral'], cancelled: ['已取消', 'neutral'],
  canceled: ['已取消', 'neutral'], completed: ['已完成', 'success'], complete: ['已完成', 'success'],
  success: ['成功', 'success'], succeeded: ['成功', 'success'], done: ['已完成', 'success'],
  failed: ['失败', 'danger'], error: ['异常', 'danger'], timeout: ['超时', 'danger'],
  enabled: ['已启用', 'success'], disabled: ['已禁用', 'neutral'],
  online: ['在线', 'success'], offline: ['离线', 'neutral'],
  connected: ['已连接', 'success'], disconnected: ['已断开', 'neutral'],
  open: ['待处理', 'warning'], closed: ['已关闭', 'neutral'],
  fixed: ['已修复', 'success'], resolved: ['已解决', 'success'],
  confirmed: ['已确认', 'info'], unconfirmed: ['未确认', 'warning'],
  ignored: ['已忽略', 'neutral'], archived: ['已归档', 'neutral'],
  draft: ['草稿', 'neutral'], published: ['已发布', 'success'],
  healthy: ['健康', 'success'], unhealthy: ['不健康', 'danger'], unknown: ['未知', 'neutral'],
  true: ['是', 'success'], false: ['否', 'neutral']
};

export function statusMeta(status) {
  if (isEmpty(status)) return { label: '—', tone: 'neutral' };
  const hit = STATUS_MAP[String(status).toLowerCase()];
  return hit ? { label: hit[0], tone: hit[1] } : { label: String(status), tone: 'neutral' };
}

export const SEVERITY_MAP = {
  critical: '严重', high: '高危', medium: '中危', low: '低危', info: '信息',
  informational: '信息', none: '无'
};

export function severityMeta(severity) {
  if (isEmpty(severity)) return { label: '未评估', key: 'info' };
  const key = String(severity).toLowerCase();
  const normalized = key === 'informational' || key === 'none' ? 'info' : key;
  return { label: SEVERITY_MAP[key] || String(severity), key: SEVERITY_MAP[normalized] ? normalized : 'info' };
}
