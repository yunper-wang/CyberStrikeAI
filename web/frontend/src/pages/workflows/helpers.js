/** 工作流页私有工具：图解析、节点字典、运行状态、工作流包错误码映射。 */

import { errorMessage as errText, errorProp } from '../../lib/http.js';
import { translate } from '../../lib/messages.js';

export { errText, errorProp };

const NODE_TYPE_VALUES = ['start', 'tool', 'agent', 'condition', 'hitl', 'output', 'end'];

export function nodeTypeLabel(type, t = translate) {
    switch (String(type || '')) {
        case 'start': return t('workflows.nodes.start', null, '开始');
        case 'tool': return t('workflows.nodes.tool', null, '工具');
        case 'agent': return t('workflows.nodes.agent', null, 'Agent');
        case 'condition': return t('workflows.nodes.condition', null, '条件');
        case 'hitl': return t('workflows.nodes.hitl', null, '审批');
        case 'output': return t('workflows.nodes.output', null, '输出');
        case 'end': return t('workflows.nodes.end', null, '结束');
        default: return '';
    }
}

export function nodeTypeOptions(t = translate) {
    return NODE_TYPE_VALUES.map(value => ({ value, label: nodeTypeLabel(value, t) }));
}

export const RUN_STATUS = {
    running: { color: 'blue' },
    awaiting_hitl: { color: 'amber' },
    completed: { color: 'green' },
    failed: { color: 'red' },
    cancelled: { color: 'grey' },
    pending: { color: 'amber' }
};

export function runStatusLabel(status, t = translate) {
    switch (String(status || '')) {
        case 'running': return t('tasks.statusRunning', null, '执行中');
        case 'awaiting_hitl': return t('workflows.run.statusAwaitingHitl', null, '等待审批');
        case 'completed': return t('tasks.statusCompleted', null, '已完成');
        case 'failed': return t('tasks.failedLabel', null, '失败');
        case 'cancelled': return t('tasks.statusCancelled', null, '已取消');
        case 'pending': return t('tasks.statusPending', null, '待执行');
        default: return status || '—';
    }
}

export function runStatusView(status, t = translate) {
    const meta = RUN_STATUS[String(status || '')];
    return { label: runStatusLabel(status, t), color: meta ? meta.color : 'grey' };
}

export function graphTemplate(t = translate) {
    return {
        nodes: [
            { id: 'start', type: 'start', label: t('workflows.nodes.start', null, '开始'), position: { x: 80, y: 140 }, config: {} },
            { id: 'out', type: 'output', label: t('workflows.nodes.output', null, '输出'), position: { x: 380, y: 140 }, config: { output_key: 'result' } }
        ],
        edges: [{ id: 'e1', source: 'start', target: 'out', label: '' }],
        config: {}
    };
}

export const PACKAGE_ERROR_KEYS = {
    WFPKG_FILE_REQUIRED: 'workflows.package.errors.fileRequired',
    WFPKG_FILE_TOO_LARGE: 'workflows.package.errors.fileTooLarge',
    WFPKG_UNSUPPORTED_FORMAT: 'workflows.package.errors.unsupportedFormat',
    WFPKG_INVALID_ARCHIVE: 'workflows.package.errors.invalidArchive',
    WFPKG_INVALID_MANIFEST: 'workflows.package.errors.invalidManifest',
    WFPKG_CHECKSUM_MISMATCH: 'workflows.package.errors.checksumMismatch',
    WFPKG_MULTIPLE_WORKFLOWS: 'workflows.package.errors.multipleWorkflows',
    WFPKG_WORKFLOW_INVALID: 'workflows.package.errors.workflowInvalid',
    WFPKG_INSPECTION_NOT_FOUND: 'workflows.package.errors.inspectionNotFound',
    WFPKG_INSPECTION_EXPIRED: 'workflows.package.errors.inspectionExpired',
    WFPKG_INSPECTION_CONSUMED: 'workflows.package.errors.inspectionConsumed',
    WFPKG_CONFLICT_CHANGED: 'workflows.package.errors.conflictChanged',
    WFPKG_ID_CONFLICT: 'workflows.package.errors.idConflict',
    WFPKG_INVALID_ACTION: 'workflows.package.errors.invalidAction',
    WFPKG_INVALID_RENAME_ID: 'workflows.package.errors.invalidRenameId',
    WFPKG_OVERWRITE_CONFIRMATION_REQUIRED: 'workflows.package.errors.overwriteConfirmationRequired',
    WFPKG_IDEMPOTENCY_KEY_REQUIRED: 'workflows.package.errors.idempotencyKeyRequired',
    WFPKG_IDEMPOTENCY_KEY_REUSED: 'workflows.package.errors.idempotencyKeyReused',
    WFPKG_IMPORT_FAILED: 'workflows.package.errors.importFailed'
};

export function packageActionLabel(action, t = translate) {
    switch (String(action || '')) {
        case 'create': return t('workflows.package.action.create', null, '创建导入');
        case 'keep_existing': return t('workflows.package.resolution.keepExisting', null, '保留本地版本');
        case 'overwrite': return t('workflows.package.resolution.overwrite', null, '覆盖本地版本');
        case 'rename': return t('workflows.package.resolution.rename', null, '另存为新 ID');
        default: return action || '';
    }
}

export function packageActionHint(action, t = translate) {
    switch (String(action || '')) {
        case 'create': return t('workflows.package.resolution.createHint', null, '导入后会创建一个新的本地工作流。');
        case 'keep_existing': return t('workflows.package.resolution.keepExistingHint', null, '不修改当前本地工作流；导入记录会保留。');
        case 'overwrite': return t('workflows.package.resolution.overwriteHint', null, '替换名称、描述、图定义和启用状态；需要再次确认。');
        case 'rename': return t('workflows.package.resolution.renameHint', null, '保留当前本地工作流，并以新的 ID 创建副本。');
        default: return '';
    }
}

export const CONFLICT_ACTIONS = {
    none: ['create'],
    identical: ['keep_existing'],
    id_conflict: ['keep_existing', 'overwrite', 'rename']
};

export function allowedActions(conflictState) {
    return (CONFLICT_ACTIONS[conflictState] || []).slice();
}

export function parseGraph(raw) {
    if (!raw || !String(raw).trim()) {
        return { graph: null, error: translate('workflows.graph.empty', null, '图定义不能为空') };
    }
    try {
        const parsed = JSON.parse(raw);
        if (!parsed || typeof parsed !== 'object') {
            return { graph: null, error: translate('workflows.graph.notObject', null, '图定义必须是 JSON 对象') };
        }
        return {
            graph: {
                nodes: Array.isArray(parsed.nodes) ? parsed.nodes : [],
                edges: Array.isArray(parsed.edges) ? parsed.edges : [],
                config: parsed.config || {}
            },
            error: null
        };
    } catch (error) {
        return { graph: null, error: error.message || translate('workflows.graph.parseFailed', null, 'JSON 解析失败') };
    }
}

export function graphSummary(raw) {
    const { graph, error } = parseGraph(raw);
    if (!graph) return { nodes: [], edges: [], error };
    return { nodes: graph.nodes, edges: graph.edges, error: null };
}

export function shortHash(value, size = 12) {
    const text = String(value || '');
    if (!text) return '—';
    const body = text.startsWith('sha256:') ? text.slice(7) : text;
    return body.length > size ? `${body.slice(0, size)}…` : body;
}


export function packageErrorCode(error) {
    const body = error?.payload?.error;
    if (body && typeof body === 'object' && typeof body.code === 'string') return body.code;
    return '';
}

/** 工作流包接口用 {error:{code,message}}，优先按 code 取本地化提示。 */
export function packageErrorText(error, t) {
    const code = packageErrorCode(error);
    if (code && PACKAGE_ERROR_KEYS[code]) {
        const text = t?.(PACKAGE_ERROR_KEYS[code], null, '');
        if (text) return text;
    }
    return errText(error, translate('workflows.package.errors.generic', null, '操作未完成，请稍后重试。'));
}

export function createIdempotencyKey() {
    const cryptoApi = typeof globalThis !== 'undefined' ? globalThis.crypto : null;
    if (!cryptoApi || typeof cryptoApi.randomUUID !== 'function') return '';
    return cryptoApi.randomUUID();
}
