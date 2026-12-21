/**
 * 资产共用常量：枚举文案、筛选项、导入表头别名。
 * 仅被 asset-overview / asset-library / info-collect 三个页面目录引用。
 */
import { translate } from '../../lib/messages.js';

const STATUS_VALUES = ['active', 'inactive'];
const ENVIRONMENT_VALUES = ['production', 'staging', 'testing', 'development', 'other'];
const CRITICALITY_VALUES = ['critical', 'high', 'medium', 'low'];
const RISK_VALUES = ['critical', 'high', 'medium', 'low', 'info', 'normal', 'unassessed'];
const PRODUCT_SOURCE_LABELS = {
    'asm:scopesentry': 'ASM · ScopeSentry',
    fofa: 'FOFA',
    quake: 'Quake',
    zoomeye: 'ZoomEye',
    shodan: 'Shodan'
};

export function statusLabel(value, t = translate) {
    if (value === 'active') return t('assets.statusActive', null, '活跃');
    if (value === 'inactive') return t('assets.statusInactive', null, '停用');
    return value || '';
}

export function statusOptions(t = translate) {
    return STATUS_VALUES.map(value => ({ value, label: statusLabel(value, t) }));
}

export function environmentLabel(value, t = translate) {
    if (value === 'production') return t('assets.environmentProduction', null, '生产');
    if (value === 'staging') return t('assets.environmentStaging', null, '预发布');
    if (value === 'testing') return t('assets.environmentTesting', null, '测试');
    if (value === 'development') return t('assets.environmentDevelopment', null, '开发');
    if (value === 'other') return t('assets.environmentOther', null, '其他');
    return value || '';
}

export function environmentOptions(t = translate) {
    return ENVIRONMENT_VALUES.map(value => ({ value, label: environmentLabel(value, t) }));
}

export function criticalityLabel(value, t = translate) {
    if (value === 'critical') return t('assets.criticalityCritical', null, '核心');
    if (value === 'high') return t('assets.criticalityHigh', null, '重要');
    if (value === 'medium') return t('assets.criticalityMedium', null, '一般');
    if (value === 'low') return t('assets.criticalityLow', null, '低');
    return value || '';
}

export function criticalityOptions(t = translate) {
    return CRITICALITY_VALUES.map(value => ({ value, label: criticalityLabel(value, t) }));
}

export const RISK_COLORS = {
    critical: 'red',
    high: 'orange',
    medium: 'amber',
    low: 'blue',
    info: 'grey',
    normal: 'green',
    unassessed: 'grey'
};

export function riskLevelOf(asset) {
    const level = String(asset?.risk_level || '').toLowerCase();
    return RISK_VALUES.includes(level) ? level : 'unassessed';
}

export function riskLabel(level, t = translate) {
    const key = String(level || '').toLowerCase();
    if (key === 'critical') return t('assets.riskCritical', null, '严重');
    if (key === 'high') return t('assets.riskHigh', null, '高危');
    if (key === 'medium') return t('assets.riskMedium', null, '中危');
    if (key === 'low') return t('assets.riskLow', null, '低危');
    if (key === 'info') return t('assets.riskInfo', null, '提示');
    if (key === 'normal') return t('assets.riskNormal', null, '正常');
    return t('assets.riskUnassessed', null, '未评估');
}

export function riskOptions(t = translate) {
    return RISK_VALUES.map(value => ({ value, label: riskLabel(value, t) }));
}

/** 常见协议（FOFA/资产库里的 protocol 字段值）。 */
export const PROTOCOL_OPTIONS = [
    'http', 'https', 'ssh', 'ftp', 'smtp', 'dns', 'ldap', 'smb',
    'telnet', 'rdp', 'mysql', 'postgresql', 'mssql', 'redis', 'mongodb'
].map(value => ({ value, label: value }));

export function sortOptions(t = translate) {
    return [
        { value: 'last_seen_at:desc', label: t('assets.sortLastSeenDesc', null, '最近发现（新到旧）') },
        { value: 'last_seen_at:asc', label: t('assets.sortLastSeenAsc', null, '最近发现（旧到新）') },
        { value: 'last_scan_at:asc', label: t('assets.sortLastScanAsc', null, '最久未扫描优先') },
        { value: 'last_scan_at:desc', label: t('assets.sortLastScanDesc', null, '最近扫描优先') },
        { value: 'risk_level:desc', label: t('assets.sortRiskDesc', null, '风险从高到低') },
        { value: 'vulnerability_count:desc', label: t('assets.sortVulnerabilityDesc', null, '漏洞数量从多到少') },
        { value: 'first_seen_at:desc', label: t('assets.sortFirstSeenDesc', null, '首次发现（新到旧）') },
        { value: 'host:asc', label: t('assets.sortHostAsc', null, '目标名称') },
        { value: 'port:asc', label: t('assets.sortPortAsc', null, '端口') }
    ];
}

/** 扫描状态筛选：never / scanned / overdue:N，对应 handler 的 scan_state 与 scan_overdue_days。 */
export function scanStateOptions(t = translate) {
    return [
        { value: '', label: t('assets.allScanStates', null, '全部') },
        { value: 'never', label: t('assets.neverScannedFilter', null, '从未扫描') },
        { value: 'scanned', label: t('assets.scannedFilter', null, '已扫描') },
        { value: 'overdue:30', label: t('assets.overdue30', null, '30 天未扫描') },
        { value: 'overdue:60', label: t('assets.overdue60', null, '60 天未扫描') },
        { value: 'overdue:90', label: t('assets.overdue90', null, '90 天未扫描') }
    ];
}

export function applyScanStateParam(query, value) {
    const raw = String(value || '');
    if (!raw) return query;
    const overdue = raw.match(/^overdue:(\d+)$/);
    if (overdue) return { ...query, scan_overdue_days: overdue[1] };
    return { ...query, scan_state: raw };
}

/** 批量导入列（与旧版模板一致）。 */
export const IMPORT_COLUMNS = [
    'target', 'project', 'tags', 'host', 'ip', 'domain', 'port', 'protocol', 'title',
    'server', 'country', 'province', 'city', 'responsible_person', 'department',
    'business_system', 'environment', 'criticality', 'status'
];

export const IMPORT_HEADER_ALIASES = {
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

export const MAX_IMPORT_ROWS = 100000;

export function exportColumns(t = translate) {
    return [
        ['target', t('assets.target', null, '目标')],
        ['host', t('assets.hostUrl', null, '完整 URL / Host')],
        ['ip', t('assets.exportIP', null, 'IP 地址')],
        ['domain', t('assets.domain', null, '域名')],
        ['port', t('assets.port', null, '端口')],
        ['protocol', t('assets.protocol', null, '协议')],
        ['title', t('assets.title', null, '标题/指纹')],
        ['server', t('assets.server', null, '服务指纹')],
        ['project', t('assets.project', null, '所属项目')],
        ['responsible_person', t('assets.responsiblePerson', null, '负责人')],
        ['department', t('assets.department', null, '部门')],
        ['business_system', t('assets.businessSystem', null, '业务系统')],
        ['environment', t('assets.environment', null, '环境')],
        ['criticality', t('assets.criticality', null, '重要性')],
        ['country', t('assets.country', null, '国家/地区')],
        ['province', t('assets.province', null, '省份/州')],
        ['city', t('assets.city', null, '城市')],
        ['source', t('assets.source', null, '来源')],
        ['status', t('assets.status', null, '状态')],
        ['tags', t('assets.tagsLabel', null, '标签')],
        ['risk_level', t('assets.riskLevel', null, '风险等级')],
        ['vulnerability_count', t('assets.exportVulnerabilityCount', null, '漏洞数量')],
        ['first_seen_at', t('assets.firstSeen', null, '首次发现')],
        ['last_seen_at', t('assets.lastSeen', null, '最近发现')],
        ['last_scan_at', t('assets.lastScan', null, '上次扫描')]
    ];
}

export function sourceLabel(value, t = translate) {
    const raw = String(value || '').trim();
    if (!raw) return '';
    const key = raw.toLowerCase();
    if (key === 'asm:arl') return t('assets.sourceAsmArl', null, 'ASM · 灯塔');
    if (key === 'asm:xingrin') return t('assets.sourceAsmXingrin', null, 'ASM · 星环');
    if (key === 'manual') return t('assets.sourceManual', null, '手动录入');
    return PRODUCT_SOURCE_LABELS[key] || raw;
}
