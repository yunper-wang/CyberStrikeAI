import { useCallback, useEffect, useRef, useState } from 'react';
import { Tag } from '../../components/ui.jsx';

/** 资产页私有工具：资源加载、枚举字典、目标解析、CSV 导入导出。 */

export function useResource(loader, deps = [], { pollMs = 0, skip = false } = {}) {
  const [state, setState] = useState({ data: null, loading: !skip, error: null });
  const seq = useRef(0);
  const inFlight = useRef(false); // BUG-24 轮询不重叠
  const loaderRef = useRef(loader);
  loaderRef.current = loader;
  const reload = useCallback(async (silent = false) => {
    if (skip) { seq.current += 1; setState({ data: null, loading: false, error: null }); return null; } // BUG-24 skip 作废在途
    if (silent && inFlight.current) return null; // BUG-24 慢请求不叠加
    const mine = ++seq.current;
    inFlight.current = true;
    if (!silent) setState(s => ({ ...s, loading: true }));
    try {
      const data = await loaderRef.current();
      if (mine === seq.current) setState({ data, loading: false, error: null });
      return data;
    } catch (error) {
      if (mine === seq.current) setState(s => ({ ...s, loading: false, error }));
      return null;
    } finally {
      if (mine === seq.current) inFlight.current = false;
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [...deps, skip]);
  useEffect(() => { reload(); }, [reload]);
  useEffect(() => {
    if (!pollMs) return undefined;
    const timer = setInterval(() => { if (!document.hidden) reload(true); }, pollMs); // BUG-24 后台不轮询
    return () => clearInterval(timer);
  }, [pollMs, reload]);
  return { ...state, reload };
}

export function listOf(payload, key) {
  if (Array.isArray(payload)) return payload;
  if (!payload || typeof payload !== 'object') return [];
  if (key && Array.isArray(payload[key])) return payload[key];
  // BUG-25 不猜首个数组字段：契约变化显式空列表而非静默错数据
  return [];
}

/* ---------- 枚举字典 ---------- */
export const STATUS_OPTIONS = [
  { value: 'active', label: '活跃' }, { value: 'inactive', label: '停用' }
];
export const ENVIRONMENT_OPTIONS = [
  { value: 'production', label: '生产' }, { value: 'staging', label: '预发布' },
  { value: 'testing', label: '测试' }, { value: 'development', label: '开发' },
  { value: 'other', label: '其他' }
];
export const CRITICALITY_OPTIONS = [
  { value: 'critical', label: '核心' }, { value: 'high', label: '重要' },
  { value: 'medium', label: '一般' }, { value: 'low', label: '低' }
];
export const RISK_OPTIONS = [
  { value: 'critical', label: '严重' }, { value: 'high', label: '高危' },
  { value: 'medium', label: '中危' }, { value: 'low', label: '低危' },
  { value: 'info', label: '提示' }, { value: 'normal', label: '正常' },
  { value: 'unassessed', label: '未评估' }
];
export const PROTOCOL_OPTIONS = [
  'http', 'https', 'ssh', 'ftp', 'smtp', 'dns', 'ldap', 'smb',
  'telnet', 'rdp', 'mysql', 'postgresql', 'mssql', 'redis', 'mongodb'
].map(value => ({ value, label: value }));
export const SORT_OPTIONS = [
  { value: 'last_seen_at:desc', label: '最近发现（新到旧）' },
  { value: 'last_seen_at:asc', label: '最近发现（旧到新）' },
  { value: 'last_scan_at:asc', label: '最久未扫描优先' },
  { value: 'last_scan_at:desc', label: '最近扫描优先' },
  { value: 'risk_level:desc', label: '风险从高到低' },
  { value: 'vulnerability_count:desc', label: '漏洞数量从多到少' },
  { value: 'first_seen_at:desc', label: '首次发现（新到旧）' },
  { value: 'host:asc', label: '目标名称' },
  { value: 'port:asc', label: '端口' }
];
export const SCAN_STATE_OPTIONS = [
  { value: 'never', label: '从未扫描' },
  { value: 'scanned', label: '已扫描' },
  { value: 'overdue:30', label: '30 天未扫描' },
  { value: 'overdue:60', label: '60 天未扫描' },
  { value: 'overdue:90', label: '90 天未扫描' }
];

const labelOf = (options, value) =>
  options.find(o => o.value === String(value || '').toLowerCase())?.label || value || '';
export const statusLabel = v => labelOf(STATUS_OPTIONS, v);
export const environmentLabel = v => labelOf(ENVIRONMENT_OPTIONS, v);
export const criticalityLabel = v => labelOf(CRITICALITY_OPTIONS, v);
export const riskLabel = v => labelOf(RISK_OPTIONS, v || 'unassessed');

const SOURCE_LABELS = {
  'asm:arl': 'ASM · 灯塔', 'asm:xingrin': 'ASM · 星环',
  'asm:scopesentry': 'ASM · ScopeSentry', manual: '手动录入',
  'manual-import': '手动导入', fofa: 'FOFA', quake: 'Quake',
  zoomeye: 'ZoomEye', shodan: 'Shodan'
};
export const sourceLabel = v => SOURCE_LABELS[String(v || '').trim().toLowerCase()] || v || '';

const RISK_TONES = {
  critical: 'danger', high: 'warning', medium: 'warning', low: 'info',
  info: 'neutral', normal: 'success', unassessed: 'neutral'
};
export function RiskTag({ level }) {
  const key = RISK_OPTIONS.some(o => o.value === String(level || '').toLowerCase())
    ? String(level).toLowerCase() : 'unassessed';
  return <Tag tone={RISK_TONES[key]} dot>{riskLabel(key)}</Tag>;
}
export function AssetStatusTag({ status }) {
  return status === 'inactive'
    ? <Tag tone="neutral" dot>停用</Tag>
    : <Tag tone="success" dot>{statusLabel(status) || '活跃'}</Tag>;
}

/* ---------- 目标解析 ---------- */
const DEFAULT_PORTS = {
  http: 80, https: 443, ssh: 22, ftp: 21, smtp: 25, dns: 53, ldap: 389,
  smb: 445, telnet: 23, rdp: 3389, mysql: 3306, postgresql: 5432,
  mssql: 1433, redis: 6379, mongodb: 27017
};
const PROTOCOL_BY_PORT = Object.fromEntries(
  Object.entries(DEFAULT_PORTS).map(([proto, port]) => [port, proto]));

export const isIPv4 = v => /^(?:\d{1,3}\.){3}\d{1,3}$/.test(String(v || '').trim());
export const isIPv6 = v => String(v || '').includes(':') && /^[0-9a-fA-F:]+$/.test(String(v).trim());

export function splitAssetTargets(text) {
  return String(text || '').split(/[\n,，;；\s]+/).map(s => s.trim()).filter(Boolean);
}
export function splitTags(text) {
  if (Array.isArray(text)) return text.map(t => String(t).trim()).filter(Boolean);
  return String(text || '').split(/[,，;；\s]+/).map(s => s.trim()).filter(Boolean);
}

/** 解析单个目标（URL / host:port / IP / 域名）→ 资产字段。 */
export function parseAssetTarget(raw) {
  const text = String(raw || '').trim();
  const out = { host: '', ip: '', domain: '', port: 0, protocol: '' };
  if (!text) return out;
  let rest = text;
  const scheme = /^([a-zA-Z][a-zA-Z0-9+.-]*):\/\//.exec(rest);
  if (scheme) {
    out.protocol = scheme[1].toLowerCase();
    rest = rest.slice(scheme[0].length);
  }
  rest = rest.split(/[/?#]/)[0];
  const at = rest.lastIndexOf('@');
  if (at >= 0) rest = rest.slice(at + 1);
  let hostname = rest;
  if (rest.startsWith('[')) {
    const close = rest.indexOf(']');
    hostname = close > 0 ? rest.slice(1, close) : rest;
    const portPart = close > 0 ? rest.slice(close + 1) : '';
    if (/^:\d+$/.test(portPart)) out.port = Number(portPart.slice(1));
  } else {
    const colon = rest.lastIndexOf(':');
    if (colon > 0 && /^\d+$/.test(rest.slice(colon + 1)) && !isIPv6(rest)) {
      hostname = rest.slice(0, colon);
      out.port = Number(rest.slice(colon + 1));
    }
  }
  hostname = hostname.trim().toLowerCase();
  if (isIPv4(hostname) || isIPv6(hostname)) out.ip = hostname;
  else if (hostname) out.domain = hostname;
  if (!out.protocol && out.port && PROTOCOL_BY_PORT[out.port]) {
    out.protocol = PROTOCOL_BY_PORT[out.port];
  }
  if (!out.port && out.protocol && DEFAULT_PORTS[out.protocol]) {
    out.port = DEFAULT_PORTS[out.protocol];
  }
  out.host = out.protocol && hostname
    ? `${out.protocol}://${hostname}${out.port && DEFAULT_PORTS[out.protocol] !== out.port ? `:${out.port}` : ''}`
    : hostname;
  return out;
}

export function targetInputFromAsset(asset) {
  if (!asset) return '';
  return asset.host || asset.domain || asset.ip || '';
}
export const assetServiceLabel = asset =>
  [asset?.protocol, asset?.port].filter(Boolean).join(':') || '—';

/* ---------- CSV ---------- */
export const IMPORT_COLUMNS = [
  'target', 'project', 'tags', 'host', 'ip', 'domain', 'port', 'protocol', 'title',
  'server', 'country', 'province', 'city', 'responsible_person', 'department',
  'business_system', 'environment', 'criticality', 'status'
];
const HEADER_ALIASES = {
  target: ['target', 'asset', 'assetaddress', '目标', '资产', '资产地址'],
  project: ['project', 'projectname', 'projectid', '项目', '项目名称', '项目id', '所属项目'],
  tags: ['tags', 'tag', '标签'],
  host: ['host', 'url', '完整url', '完整urlhost', '主机'],
  ip: ['ip', 'ipaddress', 'ip地址'],
  domain: ['domain', '域名'],
  port: ['port', '端口'],
  protocol: ['protocol', 'scheme', '协议'],
  title: ['title', 'pagetitle', '标题', '页面标题', '标题指纹'],
  server: ['server', 'service', 'product', '服务', '产品', '服务指纹'],
  country: ['country', 'countryregion', '国家', '国家地区'],
  province: ['province', 'state', '省份', '省份州', '州'],
  city: ['city', '城市'],
  responsible_person: ['responsibleperson', 'owner', '负责人', '责任人'],
  department: ['department', '部门'],
  business_system: ['businesssystem', 'system', '业务系统', '系统'],
  environment: ['environment', 'env', '环境'],
  source: ['source', '来源'],
  criticality: ['criticality', 'importance', '重要性', '重要等级'],
  status: ['status', '状态']
};
const normalizeHeader = v => String(v || '').trim().toLowerCase().replace(/[\s_\-()/]/g, '');
const HEADER_MAP = new Map();
for (const [column, aliases] of Object.entries(HEADER_ALIASES)) {
  for (const alias of aliases) HEADER_MAP.set(normalizeHeader(alias), column);
}

export function parseCsv(text) {
  const rows = [];
  let row = [];
  let cell = '';
  let quoted = false;
  const src = String(text || '').replace(/^\uFEFF/, '');
  for (let i = 0; i < src.length; i += 1) {
    const ch = src[i];
    if (quoted) {
      if (ch === '"') {
        if (src[i + 1] === '"') { cell += '"'; i += 1; } else quoted = false;
      } else cell += ch;
    } else if (ch === '"') quoted = true;
    else if (ch === ',') { row.push(cell); cell = ''; }
    else if (ch === '\n' || ch === '\r') {
      if (ch === '\r' && src[i + 1] === '\n') i += 1;
      row.push(cell); cell = '';
      if (row.some(c => c.trim() !== '')) rows.push(row);
      row = [];
    } else cell += ch;
  }
  row.push(cell);
  if (row.some(c => c.trim() !== '')) rows.push(row);
  return rows;
}

function enumValue(raw, options) {
  const text = String(raw || '').trim();
  if (!text) return '';
  const hit = options.find(o => o.value === text.toLowerCase() || o.label === text);
  return hit ? hit.value : text.toLowerCase();
}

/**
 * 导入文本 → 记录列表 [{rowNumber, values, asset, error}]。
 * projects 用于把 project 列（名称或 id）解析为 project_id。
 */
export function recordsFromText(text, format, { projects = [], projectId = '', source = 'manual-import' } = {}) {
  let rawRows;
  if (format === 'json') {
    const parsed = JSON.parse(text);
    const arr = Array.isArray(parsed) ? parsed : parsed?.assets;
    if (!Array.isArray(arr)) throw new Error('JSON 需为资产数组，或包含 assets 数组的对象');
    rawRows = arr.map(item => {
      const values = {};
      for (const [k, v] of Object.entries(item || {})) {
        const column = HEADER_MAP.get(normalizeHeader(k)) || k;
        values[column] = Array.isArray(v) ? v.join(',') : v;
      }
      return values;
    });
  } else {
    const matrix = parseCsv(text);
    if (!matrix.length) return [];
    const headers = matrix[0].map(h => HEADER_MAP.get(normalizeHeader(h)) || '');
    const hasHeader = headers.some(Boolean);
    const body = hasHeader ? matrix.slice(1) : matrix;
    rawRows = body.map(cells => {
      const values = {};
      cells.forEach((cell, i) => {
        const column = hasHeader ? headers[i] : IMPORT_COLUMNS[i];
        if (column) values[column] = cell.trim();
      });
      return values;
    });
  }
  const seen = new Set();
  return rawRows.map((values, index) => {
    const parsed = parseAssetTarget(values.target || values.host || '');
    const projectRaw = String(values.project || '').trim();
    const project = projects.find(p => p.id === projectRaw || p.name === projectRaw);
    const asset = {
      host: String(values.host || '').trim() || parsed.host,
      ip: String(values.ip || '').trim().toLowerCase() || parsed.ip,
      domain: String(values.domain || '').trim().toLowerCase() || parsed.domain,
      port: Number(values.port || 0) || parsed.port || 0,
      protocol: String(values.protocol || '').trim().toLowerCase() || parsed.protocol,
      title: String(values.title || '').trim(),
      server: String(values.server || '').trim(),
      country: String(values.country || '').trim(),
      province: String(values.province || '').trim(),
      city: String(values.city || '').trim(),
      responsible_person: String(values.responsible_person || '').trim(),
      department: String(values.department || '').trim(),
      business_system: String(values.business_system || '').trim(),
      environment: enumValue(values.environment, ENVIRONMENT_OPTIONS),
      criticality: enumValue(values.criticality, CRITICALITY_OPTIONS),
      status: enumValue(values.status, STATUS_OPTIONS) || 'active',
      source: String(values.source || '').trim() || source,
      project_id: project?.id || (projectRaw && !project ? '' : projectId || ''),
      tags: splitTags(values.tags)
    };
    let error = '';
    if (!asset.host && !asset.ip && !asset.domain) error = '缺少目标（target/host/ip/domain）';
    else if (projectRaw && !project) error = `项目「${projectRaw}」不存在`;
    const dedupKey = `${asset.host}|${asset.ip}|${asset.domain}|${asset.port}|${asset.project_id}`;
    if (!error && seen.has(dedupKey)) error = '与前面行重复';
    seen.add(dedupKey);
    return {
      rowNumber: index + 1, values, asset, error,
      projectName: project?.name || projectRaw
    };
  });
}

export const csvTemplate = () => `${IMPORT_COLUMNS.join(',')}\nhttps://example.com,,web,https://example.com,,example.com,443,https,示例站点,nginx,中国,,,,,production,high,active\n`;

const EXPORT_COLUMNS = [
  ['target', '目标'], ['host', '完整 URL / Host'], ['ip', 'IP 地址'], ['domain', '域名'],
  ['port', '端口'], ['protocol', '协议'], ['title', '标题/指纹'], ['server', '服务指纹'],
  ['project', '所属项目'], ['responsible_person', '负责人'], ['department', '部门'],
  ['business_system', '业务系统'], ['environment', '环境'], ['criticality', '重要性'],
  ['country', '国家/地区'], ['province', '省份/州'], ['city', '城市'], ['source', '来源'],
  ['status', '状态'], ['tags', '标签'], ['risk_level', '风险等级'],
  ['vulnerability_count', '漏洞数量'], ['first_seen_at', '首次发现'],
  ['last_seen_at', '最近发现'], ['last_scan_at', '上次扫描']
];

function exportValue(asset, key) {
  switch (key) {
    case 'target': return asset.host || asset.domain || asset.ip || '';
    case 'project': return asset.project_name || asset.project_id || '';
    case 'environment': return environmentLabel(asset.environment);
    case 'criticality': return criticalityLabel(asset.criticality);
    case 'status': return statusLabel(asset.status);
    case 'source': return sourceLabel(asset.source);
    case 'risk_level': return riskLabel(asset.risk_level);
    case 'tags': return Array.isArray(asset.tags) ? asset.tags.join(',') : asset.tags || '';
    default: return asset[key] ?? '';
  }
}

const csvCell = v => {
  const text = String(v ?? '');
  return /[",\n]/.test(text) ? `"${text.replace(/"/g, '""')}"` : text;
};

export function assetsToCsv(assets) {
  const lines = [EXPORT_COLUMNS.map(([, label]) => csvCell(label)).join(',')];
  for (const asset of assets) {
    lines.push(EXPORT_COLUMNS.map(([key]) => csvCell(exportValue(asset, key))).join(','));
  }
  return `\uFEFF${lines.join('\n')}\n`;
}

export function downloadTextFile(filename, text, mime = 'text/csv;charset=utf-8') {
  const url = URL.createObjectURL(new Blob([text], { type: mime }));
  const a = document.createElement('a');
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

/* ---------- XLSX 导出（真 OOXML，无第三方依赖） ----------
 * .xlsx 本质是 ZIP 包裹的 XML。此处用 store（不压缩）方式写 ZIP，
 * 单元格用 inlineStr / 数值类型，Excel/WPS/LibreOffice 均可直接打开。
 * 不引入 xlsx 库（体积数百 KB），生成逻辑约百行且可单测校验结构。 */

const CRC_TABLE = (() => {
  const table = new Int32Array(256);
  for (let n = 0; n < 256; n += 1) {
    let c = n;
    for (let k = 0; k < 8; k += 1) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    table[n] = c;
  }
  return table;
})();

function crc32(bytes) {
  let crc = -1;
  for (let i = 0; i < bytes.length; i += 1) {
    crc = (crc >>> 8) ^ CRC_TABLE[(crc ^ bytes[i]) & 0xff];
  }
  return (crc ^ -1) >>> 0;
}

function zipStore(files) {
  const encoder = new TextEncoder();
  const chunks = [];
  const central = [];
  let offset = 0;
  for (const { name, text } of files) {
    const nameBytes = encoder.encode(name);
    const data = encoder.encode(text);
    const crc = crc32(data);
    const local = new DataView(new ArrayBuffer(30));
    local.setUint32(0, 0x04034b50, true);
    local.setUint16(4, 20, true);
    local.setUint16(6, 0x0800, true); // UTF-8 文件名
    local.setUint16(8, 0, true); // store
    local.setUint32(14, crc, true);
    local.setUint32(18, data.length, true);
    local.setUint32(22, data.length, true);
    local.setUint16(26, nameBytes.length, true);
    chunks.push(new Uint8Array(local.buffer), nameBytes, data);

    const header = new DataView(new ArrayBuffer(46));
    header.setUint32(0, 0x02014b50, true);
    header.setUint16(4, 20, true);
    header.setUint16(6, 20, true);
    header.setUint16(8, 0x0800, true);
    header.setUint16(10, 0, true);
    header.setUint32(16, crc, true);
    header.setUint32(20, data.length, true);
    header.setUint32(24, data.length, true);
    header.setUint16(28, nameBytes.length, true);
    header.setUint32(42, offset, true);
    central.push(new Uint8Array(header.buffer), nameBytes);
    offset += 30 + nameBytes.length + data.length;
  }
  const centralSize = central.reduce((sum, c) => sum + c.length, 0);
  const end = new DataView(new ArrayBuffer(22));
  end.setUint32(0, 0x06054b50, true);
  end.setUint16(8, files.length, true);
  end.setUint16(10, files.length, true);
  end.setUint32(12, centralSize, true);
  end.setUint32(16, offset, true);
  return new Blob([...chunks, ...central, new Uint8Array(end.buffer)],
    { type: 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet' });
}

const xmlEscape = value => String(value ?? '')
  .replace(/[\u0000-\u0008\u000b\u000c\u000e-\u001f]/g, '')
  .replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;')
  .replace(/"/g, '&quot;');

const columnName = index => {
  let name = '';
  let n = index + 1;
  while (n > 0) {
    const rem = (n - 1) % 26;
    name = String.fromCharCode(65 + rem) + name;
    n = Math.floor((n - 1) / 26);
  }
  return name;
};

function sheetXml(rows) {
  const body = rows.map((cells, rowIndex) => {
    const rendered = cells.map((value, colIndex) => {
      const ref = `${columnName(colIndex)}${rowIndex + 1}`;
      if (typeof value === 'number' && Number.isFinite(value)) {
        return `<c r="${ref}"><v>${value}</v></c>`;
      }
      const text = String(value ?? '');
      if (!text) return `<c r="${ref}"/>`;
      return `<c r="${ref}" t="inlineStr"><is><t xml:space="preserve">${xmlEscape(text)}</t></is></c>`;
    }).join('');
    return `<row r="${rowIndex + 1}">${rendered}</row>`;
  }).join('');
  return '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
    + '<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">'
    + `<sheetData>${body}</sheetData></worksheet>`;
}

/** 资产列表 → 真正的 .xlsx Blob（与 CSV 导出同列同口径）。 */
export function assetsToXlsxBlob(assets) {
  const rows = [EXPORT_COLUMNS.map(([, label]) => label)];
  for (const asset of assets) {
    rows.push(EXPORT_COLUMNS.map(([key]) => {
      const value = exportValue(asset, key);
      return key === 'port' || key === 'vulnerability_count'
        ? (Number(value) || 0) : value;
    }));
  }
  return zipStore([
    {
      name: '[Content_Types].xml',
      text: '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        + '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
        + '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
        + '<Default Extension="xml" ContentType="application/xml"/>'
        + '<Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>'
        + '<Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>'
        + '</Types>'
    },
    {
      name: '_rels/.rels',
      text: '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        + '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
        + '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>'
        + '</Relationships>'
    },
    {
      name: 'xl/workbook.xml',
      text: '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        + '<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" '
        + 'xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">'
        + '<sheets><sheet name="资产" sheetId="1" r:id="rId1"/></sheets></workbook>'
    },
    {
      name: 'xl/_rels/workbook.xml.rels',
      text: '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        + '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
        + '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>'
        + '</Relationships>'
    },
    { name: 'xl/worksheets/sheet1.xml', text: sheetXml(rows) }
  ]);
}

export function downloadBlobFile(filename, blob) {
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}
