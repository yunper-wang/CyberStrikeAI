/**
 * 项目页私有工具：分类/置信度字典、错误文本归一化、图谱配色。
 * 仅本项目目录内使用，不进入公共模块。
 */
import { errorMessage, errorProp } from '../../lib/http.js';
import { translate } from '../../lib/messages.js';

export { errorProp };

export const FACT_CATEGORIES = [
    { value: 'target' },
    { value: 'auth' },
    { value: 'infra' },
    { value: 'business' },
    { value: 'finding' },
    { value: 'chain' },
    { value: 'exploit' },
    { value: 'poc' },
    { value: 'note' }
];

const CATEGORY_IDS = new Set([
    'target', 'auth', 'infra', 'business', 'finding', 'chain', 'exploit', 'poc', 'note', 'vuln', 'missing'
]);

export const CONFIDENCE_OPTIONS = [
    { value: 'tentative' },
    { value: 'confirmed' },
    { value: 'deprecated' }
];

export const CONFIDENCE_META = {
    confirmed: { color: 'green' },
    tentative: { color: 'amber' },
    deprecated: { color: 'grey' }
};

export function categoryLabel(t, value) {
    const id = String(value || '').toLowerCase();
    switch (id) {
        case 'target': return t('projects.graphNodeTypes.target', null, '目标');
        case 'auth': return t('projects.graphNodeTypes.auth', null, '认证');
        case 'infra': return t('projects.graphNodeTypes.infra', null, '基础设施');
        case 'business': return t('projects.graphNodeTypes.business', null, '业务');
        case 'finding': return t('projects.graphNodeTypes.finding', null, '发现');
        case 'chain': return t('projects.graphNodeTypes.chain', null, '攻击链');
        case 'exploit': return t('projects.graphNodeTypes.exploit', null, '利用');
        case 'poc': return 'POC';
        case 'note': return t('projects.graphNodeTypes.note', null, '备注');
        case 'vuln': return t('projects.graphNodeTypes.vulnerability', null, '漏洞');
        case 'missing': return t('projects.graphNodeTypes.missing', null, '缺失');
        default: return value || '—';
    }
}

export function categoryOptionsFor(t, options = FACT_CATEGORIES) {
    return options.map(({ value }) => ({
        value,
        label: CATEGORY_IDS.has(value)
            ? t('projects.categoryWithCode', { code: value, label: categoryLabel(t, value) })
            : t('projects.customCategory', { category: value })
    }));
}

export function confidenceLabel(t, value) {
    const id = String(value || '').toLowerCase();
    switch (id) {
        case 'confirmed': return t('projects.graphConfidence.confirmed', null, '已确认');
        case 'tentative': return t('projects.graphConfidence.tentative', null, '待确认');
        case 'deprecated': return t('projects.graphConfidence.deprecated', null, '已废弃');
        default: return value || '—';
    }
}

export function confidenceOptionsFor(t) {
    return CONFIDENCE_OPTIONS.map(({ value }) => ({ value, label: confidenceLabel(t, value) }));
}

export function projectStatusOptions(t) {
    return [
        { value: 'active', label: t('projects.statusActive', null, '进行中') },
        { value: 'archived', label: t('projects.statusArchived', null, '已归档') }
    ];
}

/** 图谱节点配色：与后端 GraphNodeType 对齐。 */
export const NODE_COLORS = {
    target: '#2563eb',
    auth: '#0891b2',
    infra: '#0d9488',
    finding: '#d97706',
    chain: '#db2777',
    exploit: '#7c3aed',
    poc: '#7c3aed',
    vulnerability: '#dc2626',
    note: '#64748b',
    missing: '#94a3b8'
};

export function nodeTypeLabel(t, type) {
    switch (type) {
        case 'target': return t('projects.graphNodeTypes.target', null, '目标');
        case 'auth': return t('projects.graphNodeTypes.auth', null, '认证');
        case 'infra': return t('projects.graphNodeTypes.infra', null, '基础设施');
        case 'business': return t('projects.graphNodeTypes.business', null, '业务');
        case 'finding': return t('projects.graphNodeTypes.finding', null, '发现');
        case 'chain': return t('projects.graphNodeTypes.chain', null, '攻击链');
        case 'exploit': return t('projects.graphNodeTypes.exploit', null, '利用');
        case 'poc': return t('projects.graphNodeTypes.poc', null, '验证');
        case 'vulnerability': return t('projects.graphNodeTypes.vulnerability', null, '漏洞');
        case 'note': return t('projects.graphNodeTypes.note', null, '备注');
        case 'missing': return t('projects.graphNodeTypes.missing', null, '缺失');
        default: return type || '';
    }
}

export const EDGE_TYPE_HINTS = ['discovered_on', 'depends_on', 'leads_to', 'enables', 'exploits'];

export function errText(error, fallback = translate('projects.operationFailed', null, '操作失败')) {
    return errorMessage(
        error,
        fallback,
        (message, code) => code
            ? translate('projects.errorWithCode', { message, code }, '{{message}}（{{code}}）')
            : message
    );
}

/** 关系边（入边）文本框：每行 `type: source_fact_key`。 */
export function formatIncomingLinks(links) {
    if (!Array.isArray(links) || !links.length) return '';
    return links
        .map(edge => `${edge.edge_type || edge.type || ''}: ${edge.source_fact_key || edge.from || ''}`.trim())
        .join('\n');
}
