/** 任务页私有工具：状态字典、进度计算、错误文本归一化。 */

import { formatDateTime } from '../../lib/format.js';
import { errorMessage as errText, errorProp } from '../../lib/http.js';
import { translate } from '../../lib/messages.js';

export { errText, errorProp };

export const QUEUE_STATUS = {
    pending: { color: 'amber' },
    running: { color: 'blue' },
    paused: { color: 'grey' },
    completed: { color: 'green' },
    cancelled: { color: 'grey' }
};

export const TASK_STATUS = {
    pending: { color: 'amber' },
    running: { color: 'blue' },
    completed: { color: 'green' },
    failed: { color: 'red' },
    cancelled: { color: 'grey' },
    blocked: { color: 'orange' }
};

const AGENT_MODE_VALUES = ['single', 'deep', 'plan_execute', 'supervisor'];
const HITL_POLICY_VALUES = ['', 'off', 'human', 'audit_agent', 'review_edit'];
const SCHEDULE_MODE_VALUES = ['manual', 'cron'];

export const QUEUE_STATUS_FILTERS = [
    { value: 'all', key: 'common.allStatuses' },
    { value: 'pending', key: 'tasks.statusPending' },
    { value: 'running', key: 'tasks.statusRunning' },
    { value: 'paused', key: 'tasks.statusPaused' },
    { value: 'completed', key: 'tasks.statusCompleted' },
    { value: 'cancelled', key: 'tasks.statusCancelled' }
];

export function queueStats(queue) {
    const tasks = Array.isArray(queue?.tasks) ? queue.tasks : [];
    const total = tasks.length;
    const completed = tasks.filter(task => task.status === 'completed').length;
    const failed = tasks.filter(task => task.status === 'failed').length;
    const cancelled = tasks.filter(task => task.status === 'cancelled').length;
    const blocked = tasks.filter(task => task.status === 'blocked').length;
    const running = tasks.filter(task => task.status === 'running').length;
    const pending = tasks.filter(task => task.status === 'pending').length;
    const done = completed + failed + cancelled + blocked;
    const percent = total ? Math.round((done / total) * 100) : 0;
    return { total, completed, failed, cancelled, blocked, running, pending, done, percent };
}
export function agentModeLabel(mode, t = translate) {
    switch (String(mode || 'single')) {
        case 'single': return t('tasks.activity.mode.single', null, '单代理（Agent Runtime）');
        case 'deep': return t('tasks.activity.mode.deep', null, 'Deep（DeepAgent）');
        case 'plan_execute': return t('tasks.activity.mode.plan_execute', null, 'Plan-Execute');
        case 'supervisor': return t('tasks.activity.mode.supervisor', null, 'Supervisor（专家路由）');
        default: return mode;
    }
}

export function agentModeOptions(t = translate) {
    return AGENT_MODE_VALUES.map(value => ({ value, label: agentModeLabel(value, t) }));
}

export function hitlPolicyLabel(policy, t = translate) {
    switch (String(policy || '')) {
        case '': return t('batchImportModal.hitlInherit', null, '沿用全局设置');
        case 'off': return t('batchImportModal.hitlOff', null, '关闭审批');
        case 'human': return t('batchImportModal.hitlHuman', null, '人工审批');
        case 'audit_agent': return t('batchImportModal.hitlAgent', null, 'Agent 审批');
        case 'review_edit': return t('batchImportModal.hitlReviewEdit', null, 'Agent 审查编辑');
        default: return policy || '';
    }
}

export function hitlPolicyOptions(t = translate) {
    return HITL_POLICY_VALUES.map(value => ({ value, label: hitlPolicyLabel(value, t) }));
}

export function scheduleModeLabel(mode, t = translate) {
    switch (String(mode || 'manual')) {
        case 'cron': return t('tasks.scheduleModeCron', null, 'Cron 调度');
        default: return t('batchImportModal.scheduleModeManual', null, '手工执行');
    }
}

export function scheduleModeOptions(t = translate) {
    return SCHEDULE_MODE_VALUES.map(value => ({ value, label: scheduleModeLabel(value, t) }));
}

export function taskStatusLabel(status, t = translate) {
    switch (String(status || '')) {
        case 'pending': return t('tasks.statusPending', null, '待执行');
        case 'running': return t('tasks.statusRunning', null, '执行中');
        case 'completed': return t('tasks.statusCompleted', null, '已完成');
        case 'failed': return t('tasks.failedLabel', null, '失败');
        case 'cancelled': return t('tasks.statusCancelled', null, '已取消');
        case 'blocked': return t('deepAssessments.states.blocked', null, '受阻');
        default: return status || '—';
    }
}

export function taskStatusView(status, t = translate) {
    const meta = TASK_STATUS[String(status || '')];
    return { label: taskStatusLabel(status, t), color: meta ? meta.color : 'grey' };
}

/** 状态展示：Cron 队列在「本轮完成」时强调循环调度，底层 status 不变。 */
export function queueStatusView(queue, t) {
    const status = queue?.status;
    const option = QUEUE_STATUS_FILTERS.find(item => item.value === status);
    const base = option && QUEUE_STATUS[status]
        ? { color: QUEUE_STATUS[status].color, label: t(option.key) }
        : { label: status || '—', color: 'grey' };
    const cronOn = queue?.scheduleMode === 'cron' && queue?.scheduleEnabled !== false;
    const nextRun = queue?.nextRunAt ? new Date(queue.nextRunAt) : null;
    const nextText = nextRun && Number.isFinite(nextRun.getTime()) ? formatDateTime(nextRun) : '';
    const stats = queueStats(queue);
    const blockedNote = stats.blocked > 0 ? (queue?.lastRunError || t('tasks.activity.blocked', { count: stats.blocked })) : '';
    if (stats.blocked > 0 && stats.completed === 0 && stats.failed === 0) {
        return { ...base, label: t('tasks.activity.blocked', { count: stats.blocked }), color: 'orange', sublabel: blockedNote };
    }
    if (cronOn && queue?.status === 'completed') {
        const unfinished = stats.failed > 0 || stats.blocked > 0;
        return {
            ...base,
            label: unfinished ? t('tasks.activity.partial') : t('tasks.activity.done'),
            color: stats.failed > 0 ? 'red' : (stats.blocked > 0 ? 'orange' : base.color),
            sublabel: blockedNote || (nextText ? t('tasks.activity.next', { date: nextText }) : ''),
            note: t('tasks.activity.recurring')
        };
    }
    if (cronOn && queue?.status === 'pending' && nextText) {
        return { ...base, sublabel: t('tasks.activity.next', { date: nextText }) };
    }
    if (queue?.status === 'completed' && stats.failed > 0) {
        const label = stats.blocked > 0
            ? t('tasks.activity.issues', { failed: stats.failed, blocked: stats.blocked })
            : t('tasks.activity.failed', { count: stats.failed });
        return { ...base, label, color: 'red', sublabel: blockedNote };
    }
    if (queue?.status === 'completed' && stats.blocked > 0) {
        return { ...base, label: t('tasks.activity.partialBlock', { count: stats.blocked }), color: 'orange', sublabel: blockedNote };
    }
    return { ...base, sublabel: '' };
}

export function durationText(start, end, t = translate) {
    if (!start) return '—';
    const from = new Date(start).getTime();
    const to = end ? new Date(end).getTime() : Date.now();
    if (!Number.isFinite(from) || !Number.isFinite(to) || to < from) return '—';
    const seconds = Math.round((to - from) / 1000);
    if (seconds < 60) {
        return t('mcpMonitor.durationSeconds', { n: seconds }, `${seconds} 秒`);
    }
    if (seconds < 3600) {
        const minutes = Math.floor(seconds / 60);
        return t('mcpMonitor.durationMinutes', { minutes, seconds: seconds % 60 }, `${minutes} 分 ${seconds % 60} 秒`);
    }
    const hours = Math.floor(seconds / 3600);
    const minutes = Math.floor((seconds % 3600) / 60);
    return t('mcpMonitor.durationHours', { hours, minutes }, `${hours} 小时 ${minutes} 分`);
}
