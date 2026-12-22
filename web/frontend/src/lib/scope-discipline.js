/**
* 目标与范围纪律（增强第二批）纯函数：与后端 scope_guard 同口径。
* 授权条目：URL / 域名 / 域名:端口 / IPv4[:端口] / IPv4 CIDR / *.域名。
* 裸域名只授权本身；*.域名含子域与主域；带端口/路径只授权对应端口/路径前缀。
* 花费无真实计费源：只记录上限，实际花费标注未接入。
*/

const FILE_EXTENSIONS = new Set([
'txt', 'md', 'json', 'xml', 'html', 'htm', 'php', 'jsp', 'asp', 'aspx',
'js', 'css', 'png', 'jpg', 'jpeg', 'gif', 'svg', 'pdf', 'zip', 'tar',
'gz', 'log', 'csv', 'yaml', 'yml', 'toml', 'ini', 'conf', 'sql', 'py',
'rs', 'go', 'java', 'sh', 'exe', 'dll', 'doc', 'docx', 'xls', 'xlsx'
]);

export function parseIpv4(host) {
const parts = String(host || '').split('.');
if (parts.length!== 4) return null;
let value = 0;
for (const part of parts) {
if (!/^\d{1,3}$/.test(part)) return null;
const octet = Number(part);
if (octet > 255) return null;
value = value * 256 + octet;
}
return value;
}

export function validHost(host) {
if (parseIpv4(host)!== null) return true;
if (!host || host.length > 253 ||!host.includes('.')) return false;
const labels = host.split('.');
const tld = labels[labels.length - 1];
if (!/^[a-z]{2,}$/i.test(tld)) return false;
return labels.every(label => /^[a-z0-9]([a-z0-9-]*[a-z0-9])?$/i.test(label)
&& label.length <= 63);
}

/** 解析单个目标条目，非法返回 { error}。 */
export function parseTarget(rawEntry) {
const entry = String(rawEntry || '').trim();
if (!entry) return { error: '为空'};
if (/\s/.test(entry)) return { error: '包含空白字符'};
if (entry === '*' || entry === '*.*') return { error: '不接受全通配范围'};
if (!entry.includes('://') && entry.includes('/')) {
const parts = entry.split('/');
const [addr, prefix] = parts;
const ip = parseIpv4(addr);
if (ip!== null) {
if (parts.length!== 2) return { error: 'CIDR 前缀长度不合法'};
const bits = Number(prefix);
if (!Number.isInteger(bits) || bits < 0 || bits > 32) {
return { error: 'CIDR 前缀长度不合法'};
}
return { host: addr, port: null, scheme: '', pathPrefix: '', wildcard: false, cidr: [ip, bits]};
}
}
let scheme = '';
let rest = entry;
const schemeMatch = entry.match(/^([a-z][a-z0-9+.-]*):\/\/(.+)$/i);
if (schemeMatch) {
scheme = schemeMatch[1].toLowerCase();
if (scheme!== 'http' && scheme!== 'https') {
return { error: `不支持的协议 ${scheme}，仅接受 http/https`};
}
rest = schemeMatch[2];
}
if (rest.includes('@')) return { error: '不接受带凭据的目标'};
const slash = rest.indexOf('/');
const authority = slash >= 0? rest.slice(0, slash): rest;
const path = slash >= 0? rest.slice(slash): '';
let hostPart = authority;
let port = null;
const portMatch = authority.match(/^(.*):(\d+)$/);
if (portMatch) {
hostPart = portMatch[1];
port = Number(portMatch[2]);
if (port < 1 || port > 65535) return { error: '端口不合法'};
}
let wildcard = false;
let host = hostPart.toLowerCase();
if (host.startsWith('*.')) {
wildcard = true;
host = host.slice(2);
}
if (host.includes('*')) return { error: '通配只支持 *.域名 形式'};
if (!validHost(host)) return { error: '不是合法的域名或 IPv4 地址'};
if (wildcard && parseIpv4(host)!== null) return { error: 'IP 不支持通配'};
return {
host, port, scheme, wildcard, cidr: null,
pathPrefix: path === '/'? '': path.replace(/\/+$/, '')
};
}

export function normalizeEntry(entry) {
const text = String(entry || '').trim();
const match = text.match(/^([a-z][a-z0-9+.-]*):\/\/([^/]+)(\/.*)?$/i);
if (match) {
const path =!match[3] || match[3] === '/'? '': match[3].replace(/\/+$/, '');
return `${match[1].toLowerCase()}://${match[2].toLowerCase()}${path}`;
}
return text.toLowerCase().replace(/\/+$/, '');
}

/** 目标清单文本（每行一条）→ { targets, error}，任一条非法整体报错并指出。 */
export function parseTargetsText(text) {
const targets = [];
for (const line of String(text || '').split('\n')) {
const entry = line.trim().replace(/[，,；;]+$/, '');
if (!entry) continue;
const parsed = parseTarget(entry);
if (parsed.error) return { targets: [], error: `授权目标「${entry}」不合法：${parsed.error}`};
const normalized = normalizeEntry(entry);
if (!targets.includes(normalized)) targets.push(normalized);
}
return { targets, error: ''};
}

function targetMatches(candidate, authorized) {
if (authorized.cidr) {
const ip = parseIpv4(candidate.host);
if (ip === null) return false;
const [network, bits] = authorized.cidr;
const mask = bits === 0? 0: (0xffffffff << (32 - bits)) >>> 0;
return ((ip & mask) >>> 0) === ((network & mask) >>> 0);
}
if (candidate.cidr) return false;
const hostOk = authorized.wildcard
? candidate.host === authorized.host
|| candidate.host.endsWith(`.${authorized.host}`)
: candidate.host === authorized.host;
if (!hostOk) return false;
if (authorized.scheme && candidate.scheme && candidate.scheme!== authorized.scheme) {
return false;
}
if (authorized.port!== null) {
const candidatePort = candidate.port
?? (candidate.scheme === 'http'? 80: candidate.scheme === 'https'? 443: null);
if (candidatePort!== authorized.port) return false;
}
if (authorized.pathPrefix) {
const path = candidate.pathPrefix || '/';
if (path!== authorized.pathPrefix
&&!path.startsWith(`${authorized.pathPrefix}/`)) return false;
}
return true;
}

export function targetInScope(candidate, authorizedTargets) {
const parsed = parseTarget(candidate);
if (parsed.error) return false;
return (authorizedTargets || []).some(entry => {
const authorized = parseTarget(entry);
return!authorized.error && targetMatches(parsed, authorized);
});
}

/** 从自由文本提取 URL 与主机样 token；邮箱与文件名不算目标。 */
export function extractTargets(text) {
const out = [];
const push = candidate => {
const normalized = normalizeEntry(candidate);
if (!parseTarget(normalized).error &&!out.includes(normalized)) out.push(normalized);
};
for (const raw of String(text || '').split(/[\s"'`<>[\]{}()|，。；：、（）【】]+/)) {
const token = raw.replace(/^[,;:!?…·]+/, '').replace(/[.,;:!?]+$/, '');
if (!token || token.includes('@')) continue;
if (token.includes('://')) { push(token); continue;}
const authority = token.split('/')[0];
const host = authority.replace(/:\d+$/, '').replace(/^\*\./, '');
if (!validHost(host.toLowerCase())) continue;
const tld = host.split('.').pop().toLowerCase();
if (parseIpv4(host) === null && FILE_EXTENSIONS.has(tld)) continue;
push(token);
}
return out;
}

export function outOfScopeTargets(texts, authorizedTargets) {
const out = [];
for (const text of texts || []) {
for (const candidate of extractTargets(text)) {
if (!targetInScope(candidate, authorizedTargets) &&!out.includes(candidate)) {
out.push(candidate);
}
}
}
return out;
}

export function missingAcceptance(items) {
if (!items?.length) return ['尚未设置目标验收标准'];
return items.filter(item =>!item.achieved).map(item => item.text);
}

export function emptyDiscipline() {
return {
authorizedTargets: [], authorizer: '', authorizationConfirmed: false,
confirmedBy: '', confirmedAt: '', scopeHash: '', valid: false, legacy: false,
acceptanceItems: [], timeBudgetMinutes: 0, costBudgetCents: 0,
costCurrency: 'CNY'
};
}

function normalizeItems(items) {
return (Array.isArray(items)? items: []).map((item, index) => (
typeof item === 'string'
? { id: `a${index + 1}`, text: item, achieved: false, evidenceNote: ''}
: {
id: item.id || `a${index + 1}`,
text: item.text || '',
achieved: Boolean(item.achieved),
evidenceNote: item.evidenceNote?? item.evidence_note?? '',
achievedBy: item.achievedBy?? item.achieved_by?? '',
achievedAt: item.achievedAt?? item.achieved_at?? ''
}
));
}

/** 批量队列对象 → 归一化纪律（旧后端无字段时默认未确认）。 */
export function disciplineFromQueue(queue) {
if (!queue) return emptyDiscipline();
return {
authorizedTargets: queue.authorizedTargets || [],
authorizer: queue.authorizer || '',
authorizationConfirmed: Boolean(queue.authorizationConfirmed),
confirmedBy: queue.authorizationConfirmedBy || '',
confirmedAt: queue.authorizationConfirmedAt || '',
scopeHash: queue.scopeHash || '',
valid: Boolean(queue.authorizationConfirmed)
&& Boolean(queue.scopeHash)
&& queue.scopeHash === queue.currentScopeHash,
legacy:!queue.authorizedTargets?.length &&!queue.authorizationConfirmed,
acceptanceItems: normalizeItems(queue.acceptanceItems),
timeBudgetMinutes: Number(queue.timeBudgetMinutes) || 0,
costBudgetCents: Number(queue.costBudgetCents) || 0,
costCurrency: queue.costCurrency || 'CNY'
};
}

/** 深度测评对象 → 归一化纪律（存量无 authorization 时标注未确认）。 */
export function disciplineFromAssessment(task) {
if (!task) return emptyDiscipline();
const auth = task.authorization || {};
let items = normalizeItems(task.acceptance_items);
if (!items.length && task.criteria) {
items = String(task.criteria).split('\n').map(s => s.trim()).filter(Boolean)
.map((text, index) => ({ id: `a${index + 1}`, text, achieved: false, evidenceNote: ''}));
}
return {
authorizedTargets: auth.authorized_targets || [],
authorizer: auth.authorizer || '',
authorizationConfirmed: Boolean(auth.confirmed),
confirmedBy: auth.confirmed_by || '',
confirmedAt: auth.confirmed_at || '',
scopeHash: auth.scope_hash || '',
valid: Boolean(auth.valid),
legacy: Boolean(auth.legacy_unconfirmed) ||!task.authorization,
acceptanceItems: items,
timeBudgetMinutes: Number(task.time_budget_minutes) || 0,
costBudgetCents: Number(task.cost_budget_cents) || 0,
costCurrency: task.cost_currency || 'CNY'
};
}

/**
* 表单校验：form = { targetsText, authorizer, confirmed, acceptanceItems,
* timeBudgetMinutes, costBudgetYuan}，texts 为需做越界检查的任务文本。
* 返回 { errors, targets, outside}。
*/
export function validateDisciplineForm(form, texts = []) {
const errors = {};
const { targets, error} = parseTargetsText(form.targetsText);
if (error) errors.targetsText = error;
else if (!targets.length) errors.targetsText = '请填写授权目标清单（每行一条）';
if (!String(form.authorizer || '').trim()) errors.authorizer = '请填写授权人';
const items = (form.acceptanceItems || []).filter(item => item.text?.trim());
if (!items.length) errors.acceptanceItems = '请至少填写一条可核验的验收标准';
const time = Number(form.timeBudgetMinutes);
if (!Number.isFinite(time) || time < 0 || time > 43200) {
errors.timeBudgetMinutes = '时间预算需在 0–43200 分钟之间（0 表示未设置）';
}
const cost = Number(form.costBudgetYuan);
if (!Number.isFinite(cost) || cost < 0 || cost > 100000000) {
  errors.costBudgetYuan = '花费预算需在 0–100000000 元之间（0 表示未设置）';
}
const outside = targets.length? outOfScopeTargets(texts, targets): [];
if (outside.length) {
errors.outside = `任务包含授权范围外目标：${outside.join('、')}，已拦截`;
}
return { errors, targets, outside};
}

export function formFromDiscipline(discipline) {
return {
targetsText: (discipline.authorizedTargets || []).join('\n'),
authorizer: discipline.authorizer || '',
confirmed: false,
acceptanceItems: (discipline.acceptanceItems || []).map(item => ({...item})),
timeBudgetMinutes: discipline.timeBudgetMinutes || 0,
costBudgetYuan: discipline.costBudgetCents
? discipline.costBudgetCents / 100: 0
};
}

export function payloadFromForm(form, targets) {
return {
authorizedTargets: targets,
authorizer: String(form.authorizer || '').trim(),
authorizationConfirmed: Boolean(form.confirmed),
acceptanceItems: (form.acceptanceItems || [])
.filter(item => item.text?.trim())
.map((item, index) => ({
id: item.id || `a${index + 1}`,
text: item.text.trim(),
achieved: Boolean(item.achieved),
evidenceNote: String(item.evidenceNote || '').trim()
})),
timeBudgetMinutes: Math.max(0, Math.round(Number(form.timeBudgetMinutes) || 0)),
costBudgetCents: Math.max(0, Math.round((Number(form.costBudgetYuan) || 0) * 100)),
costCurrency: 'CNY'
};
}

export function budgetSummary(discipline) {
const parts = [];
parts.push(discipline.timeBudgetMinutes
? `时间上限 ${discipline.timeBudgetMinutes} 分钟（超限暂停并提示）`
: '时间预算未设置');
parts.push(discipline.costBudgetCents
? `花费上限 ¥${(discipline.costBudgetCents / 100).toFixed(2)}（无真实计费源，实际花费未接入，仅记录上限）`
: '花费预算未设置（无真实计费源）');
return parts.join(' · ');
}
