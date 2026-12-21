/** 深度测评页面共用的状态文案、进度换算与动作可用性判断。 */
import { translate } from '../../lib/messages.js';

export const STATUS_LABEL = {
    draft: '草稿',
    running: '执行中',
    pending: '待执行',
    completed: '已完成',
    blocked: '受阻',
    failed: '失败',
    paused: '已暂停',
    pausing: '暂停中',
    cancelling: '停止中',
    cancelled: '已停止',
    stopped_no_yield: '无成果止损',
    recovering: '待恢复',
    waiting_retry: '等待模型恢复',
    waiting_input: '待答复',
    waiting_progress: '等待新进展',
    needs_review: '待核对',
    uncertain: '结果不明',
    interrupted: '已中断',
    cleanup_unconfirmed: '待确认资源停止',
    retired: '已撤下',
    reconciled: '已核对',
    yielded: '分段完成',
    archived: '已归档'
};

export const ACTIVE_STATUSES = ['running', 'pausing', 'cancelling'];
export const TERMINAL_STATUSES = ['completed', 'cancelled', 'stopped_no_yield'];
export const REVIEW_STATUSES = ['needs_review', 'uncertain', 'cleanup_unconfirmed'];

export const KIND_LABEL = {
    goal: '目标',
    step: '探索意图',
    observation: '观察',
    receipt: '执行回执',
    memory: 'Agent 摘要',
    digest: '历史归档',
    guidance: '人工线索',
    fact: '事实',
    finding: '漏洞',
    hypothesis: '规划假设',
    capability: '利用能力'
};

export const STATE_LABEL = {
    observed: '直接观察',
    inferred: '推断待证',
    reported: '待独立复核',
    confirmed: '复核确认',
    refuted: '复核否定',
    inconclusive: '复核未定',
    unreviewed: '历史记录待核对',
    summary: '压缩摘要',
    note: '观察记录',
    user: '用户提供',
    folded: '已折叠',
    superseded: '已替代的归档',
    completed: '已完成',
    running: '处理中',
    failed: '失败',
    uncertain: '结果待核对',
    cancelled: '已取消',
    reconciled: '已核对',
    interrupted: '已中断',
    error: '执行失败',
    missing: '缺证据',
    needs_review: '待复核',
    has_evidence: '已有证据',
    open: '开启中',
    closed: '已关闭',
    held: '已持有',
    required: '待获取',
    unverified: '持有待验证'
};

export const EVENT_LABEL = {
    started: '开始/继续测评',
    reopened: '原地重开/继续测评',
    runtime_config: '热更新运行配置',
    model_failover: '切换备用模型渠道',
    stopped_no_yield: '触发无成果止损',
    intent_added: '注入新探索意图',
    step_started: '意图开始执行',
    planning: '更新计划',
    plan_updated: '计划已更新',
    checkpoint: '已保存进展',
    step_result: '意图执行结果',
    settled: '调度已结束',
    stop_requested: '暂停/停止请求',
    intent_pause: '暂停此意图',
    intent_resume: '意图已恢复排队',
    intent_priority: '优先级已调整',
    intent_guidance: '收到定向补充',
    intent_unblock: '已解除前置阻塞',
    intent_retire: '意图已撤下',
    intent_unblocked: '一键解除阻塞并清理受阻分支',
    waiting_progress: '等待新进展',
    waiting_retry: '等待模型恢复',
    waiting_input: '等待答复',
    blocked: '执行受阻',
    guidance: '收到补充方向',
    retry_scheduled: '稍后重试模型',
    review_gap: '验收仍有缺口',
    shutdown: '保存进度并关闭',
    retry: '步骤已重新排队',
    reconciled: '已确认核对'
};

export const CONFIDENCE_LABEL = { observed: '已观察', inferred: '推断' };
export const CONFIDENCE_COLOR = { observed: 'green', inferred: 'amber' };

export const ACCEPTANCE_LABEL = {
    has_evidence: '已有证据',
    missing: '缺证据',
    needs_review: '待人工复核'
};
export const ACCEPTANCE_COLOR = {
    has_evidence: 'green',
    missing: 'red',
    needs_review: 'amber'
};

export const PERM_READ = 'assessments:read';
export const PERM_WRITE = 'assessments:write';
export const PERM_DELETE = 'assessments:delete';

export function statusText(t, status) {
    if (!status) return '—';
    return t(`deepAssessments.states.${status}`, null, STATUS_LABEL[status] || status);
}

export function kindText(t, kind) {
    return t(`deepAssessments.graphKinds.${kind}`, null, KIND_LABEL[kind] || kind || '节点');
}

export function stateText(t, state) {
    if (!state) return '—';
    return t(`deepAssessments.graphStates.${state}`, null, STATE_LABEL[state] || statusText(t, state));
}

export function eventText(t, kind) {
    if (!kind) return t('deepAssessments.workbench.eventFallback', null, '事件');
    return t(`deepAssessments.workbench.events.${kind}`, null, EVENT_LABEL[kind] || kind);
}

export function confidenceText(t, value) {
    return t(`deepAssessments.confidence.${value}`, null, CONFIDENCE_LABEL[value] || value || '—');
}

export function acceptanceText(t, value) {
    return t(`deepAssessments.acceptanceStatus.${value}`, null, ACCEPTANCE_LABEL[value] || value || '—');
}

export function isActive(task) {
    return ACTIVE_STATUSES.includes(task?.status);
}

export function isTerminal(task) {
    return TERMINAL_STATUSES.includes(task?.status);
}

export function needsReview(task) {
    if (!task) return false;
    if (Number(task.review_count) > 0) return true;
    if (REVIEW_STATUSES.includes(task.status)) return true;
    return (task.steps || []).some(step => REVIEW_STATUSES.includes(step.status));
}

export function canStart(task) {
    return Boolean(task) && !task.archived && !isTerminal(task) && !isActive(task)
        && !task.question && task.status !== 'waiting_input';
}

export function canPause(task) {
    return Boolean(task) && !task.archived
        && ['running', 'recovering', 'waiting_retry', 'waiting_progress'].includes(task.status);
}

export function canCancel(task) {
    return Boolean(task) && !task.archived && !isTerminal(task);
}

export function canContinueStopped(task) {
    return Boolean(task) && ['cancelled', 'stopped_no_yield'].includes(task.status) && !task.archived;
}

export function canReopen(task) {
    return Boolean(task) && ['completed', 'cancelled', 'stopped_no_yield'].includes(task.status) && !task.archived;
}

export function canArchive(task) {
    return Boolean(task) && !task.archived && !isActive(task) && !needsReview(task)
        && !['recovering', 'needs_review', 'uncertain', 'cleanup_unconfirmed'].includes(task.status);
}

export function canRestore(task) {
    return Boolean(task?.archived);
}

export function canDeleteTask(task) {
    return Boolean(task) && !isActive(task);
}

/** 把步骤状态统计换算成完成度；retired 表示已撤下，同样不再占用进度。 */
export function countsProgress(counts, total) {
    const safeCounts = counts || {};
    const done = (safeCounts.completed || 0) + (safeCounts.retired || 0);
    const size = Number.isFinite(total) && total > 0 ? total : Object.values(safeCounts).reduce((sum, value) => sum + Number(value || 0), 0);
    const percent = size > 0 ? Math.round((done / size) * 100) : 0;
    return { done, total: size, percent: Math.min(100, Math.max(0, percent)) };
}

export function formatElapsed(seconds, t) {
    if (typeof t !== 'function') t = translate;
    const value = Math.floor(Number(seconds));
    if (!Number.isFinite(value) || value < 0) return '—';
    if (value < 60) return t('deepAssessments.elapsedFormat.seconds', { value }, `${value} 秒`);
    const minutes = Math.floor(value / 60) % 60;
    const rest = value % 60;
    const remainder = t('deepAssessments.elapsedFormat.minutes', { minutes, seconds: rest }, `${minutes} 分 ${rest} 秒`);
    if (value < 3600) return remainder;
    const hours = Math.floor(value / 3600);
    return t('deepAssessments.elapsedFormat.hours', { hours, minutes, seconds: rest }, `${hours} 小时 ${minutes} 分 ${rest} 秒`);
}

export function truncateText(value, max = 80) {
    const text = String(value ?? '');
    return text.length > max ? `${text.slice(0, max)}…` : text;
}

/** 回执参数与结果是字符串形式的 JSON；解析失败时按原文展示。 */
export function parseMaybeJson(value) {
    if (typeof value !== 'string') return value;
    const text = value.trim();
    if (!text || (text[0] !== '{' && text[0] !== '[')) return value;
    try {
        return JSON.parse(text);
    } catch (error) {
        return value;
    }
}

export const GRAPH_KIND_COLOR = {
    goal: '#0066ff',
    step: '#13a8a8',
    fact: '#00b42a',
    finding: '#f53f3f',
    observation: '#722ed1',
    receipt: '#86909c',
    memory: '#ff7d00',
    digest: '#c9cdd4',
    guidance: '#eb2f96',
    hypothesis: '#3491fa',
    capability: '#9fdb1d'
};

const DIRECT_DEADLOCK_STATUSES = new Set(['blocked', 'failed', 'retired', 'interrupted']);

function computeStepDeadlocked(stepMap, id, memo = new Map()) {
    if (memo.has(id)) return memo.get(id) === 'dead';
    const st = stepMap.get(id);
    if (!st) {
        memo.set(id, 'dead');
        return true;
    }
    if (st.status === 'completed') {
        memo.set(id, 'ok');
        return false;
    }
    if (DIRECT_DEADLOCK_STATUSES.has(st.status)) {
        memo.set(id, 'dead');
        return true;
    }
    if (st.status !== 'pending' || st.user_paused) {
        memo.set(id, 'ok');
        return false;
    }
    memo.set(id, 'dead'); // cycle guard
    const deps = Array.isArray(st.depends_on) ? st.depends_on : [];
    for (const dep of deps) {
        if (computeStepDeadlocked(stepMap, dep, memo)) {
            memo.set(id, 'dead');
            return true;
        }
    }
    memo.set(id, 'ok');
    return false;
}

/** 为单条意图补齐就绪状态、未满足前置与阻塞下游列表（服务端已返回时直接复用）。 */
export function enrichIntentRecord(record, allSteps = []) {
    if (!record) return record;
    const steps = Array.isArray(allSteps) && allSteps.length ? allSteps : [];
    const stepMap = new Map(steps.map(s => [s.id, s]));
    if (!stepMap.has(record.id)) stepMap.set(record.id, record);

    const hasServerFields = typeof record.ready === 'boolean'
        && (record.status !== 'pending' || Array.isArray(record.unmet_depends_on) || !(record.depends_on || []).length);
    let ready = Boolean(record.ready);
    let unmet = Array.isArray(record.unmet_depends_on) ? record.unmet_depends_on : [];
    let deadlocked = Boolean(record.dependency_deadlocked);

    if (!hasServerFields && steps.length) {
        if (record.status === 'pending' && !record.user_paused) {
            const deps = Array.isArray(record.depends_on) ? record.depends_on : [];
            const memo = new Map();
            unmet = [];
            deadlocked = false;
            for (const depId of deps) {
                const parent = stepMap.get(depId);
                if (parent && parent.status === 'completed') continue;
                const depDead = computeStepDeadlocked(stepMap, depId, memo);
                if (depDead) deadlocked = true;
                unmet.push({ id: depId, status: parent ? parent.status : 'missing', deadlocked: depDead });
            }
            ready = unmet.length === 0;
        } else {
            ready = false;
        }
    }

    let dependedBy = Array.isArray(record.depended_by) ? record.depended_by : null;
    if (!dependedBy && steps.length) {
        dependedBy = steps
            .filter(s => s.status === 'pending' && Array.isArray(s.depends_on) && s.depends_on.includes(record.id))
            .map(s => s.id);
    }

    const directDeadDeps = unmet.filter(u => u.status === 'missing' || DIRECT_DEADLOCK_STATUSES.has(u.status));
    return {
        ...record,
        ready,
        unmet_depends_on: unmet,
        dependency_deadlocked: deadlocked,
        direct_dead_depends_on: directDeadDeps,
        depended_by: dependedBy || []
    };
}

/** 汇总任务停滞与前置依赖死锁诊断（优先使用后端 stall 字段，兼容纯前端步骤推导）。 */
export function analyzeTaskStall(task, serverStall, t) {
    if (serverStall && typeof serverStall === 'object') return serverStall;
    if (typeof t !== 'function') t = translate;
    const steps = Array.isArray(task?.steps) ? task.steps : [];
    if (!steps.length) return null;

    let readyCount = 0;
    let runningCount = 0;
    let completedCount = 0;
    const blockedIds = [];
    const failedIds = [];
    const interruptedIds = [];
    const pausedIds = [];
    const reviewIds = [];
    const deadlockedPending = [];
    const waitingPending = [];

    for (const raw of steps) {
        const st = enrichIntentRecord(raw, steps);
        if (st.status === 'completed') completedCount += 1;
        else if (st.status === 'running' || st.status === 'pausing') runningCount += 1;
        else if (st.status === 'blocked') blockedIds.push(st.id);
        else if (st.status === 'failed') failedIds.push(st.id);
        else if (st.status === 'interrupted') interruptedIds.push(st.id);
        else if (st.status === 'paused') pausedIds.push(st.id);
        else if (st.status === 'uncertain' || st.status === 'cleanup_unconfirmed') reviewIds.push(st.id);
        else if (st.status === 'pending') {
            if (st.user_paused) {
                pausedIds.push(st.id);
            } else if (st.ready) {
                readyCount += 1;
            } else if (st.dependency_deadlocked) {
                deadlockedPending.push({ id: st.id, title: st.title, unmet_depends_on: st.unmet_depends_on, deadlocked: true });
            } else if (st.unmet_depends_on.length) {
                waitingPending.push({ id: st.id, title: st.title, unmet_depends_on: st.unmet_depends_on, deadlocked: false });
            }
        }
    }

    const unretiredDead = blockedIds.length + failedIds.length + interruptedIds.length;
    const canAutoResolve = deadlockedPending.length > 0
        || (runningCount === 0 && unretiredDead > 0 && (completedCount > 0 || readyCount > 0) && reviewIds.length === 0);

    const listSep = t('deepAssessments.stall.listSep', null, '、');
    let summary = '';
    if (runningCount === 0 && readyCount > 0 && unretiredDead > 0) {
        summary = t('deepAssessments.stall.readySummary', { ready: readyCount, dead: unretiredDead }, `已有 ${readyCount} 条待执行意图前置已就绪；队列另有 ${unretiredDead} 条受阻/失败意图未撤下，可一键清理受阻分支并立即继续执行。`);
    } else if (runningCount === 0 && readyCount === 0) {
        const parts = [];
        if (deadlockedPending.length) {
            const previews = deadlockedPending.slice(0, 3).map(item => {
                const deps = (item.unmet_depends_on || []).map(u => `${u.id}:${statusText(t, u.status)}`).join(', ');
                return t('deepAssessments.stall.deadlockedPreview', { id: item.id, deps }, `${item.id}（等待 ${deps}）`);
            }).join(listSep);
            const suffix = deadlockedPending.length > 3
                ? t('deepAssessments.stall.moreCount', { count: deadlockedPending.length }, ` 等 ${deadlockedPending.length} 条`)
                : '';
            parts.push(t('deepAssessments.stall.deadlockedPart', { previews, suffix }, `待执行意图 ${previews}${suffix} 因前置未完成无法启动`));
        }
        if (blockedIds.length) {
            const preview = blockedIds.length <= 3
                ? blockedIds.join(listSep)
                : t('deepAssessments.stall.previewMore', { first: blockedIds.slice(0, 3).join(listSep), count: blockedIds.length }, `${blockedIds.slice(0, 3).join('、')} 等 ${blockedIds.length} 项`);
            parts.push(t('deepAssessments.stall.blockedPart', { count: blockedIds.length, preview }, `${blockedIds.length} 条受阻意图（${preview}）未撤下`));
        }
        if (failedIds.length) {
            const preview = failedIds.length <= 3
                ? failedIds.join(listSep)
                : t('deepAssessments.stall.previewMore', { first: failedIds.slice(0, 3).join(listSep), count: failedIds.length }, `${failedIds.slice(0, 3).join('、')} 等 ${failedIds.length} 项`);
            parts.push(t('deepAssessments.stall.failedPart', { count: failedIds.length, preview }, `${failedIds.length} 条失败意图（${preview}）未处理`));
        }
        if (pausedIds.length) {
            parts.push(t('deepAssessments.stall.pausedPart', { ids: pausedIds.slice(0, 3).join(listSep) }, `存在手动暂停意图（${pausedIds.slice(0, 3).join('、')}）`));
        }
        if (parts.length) {
            const hint = canAutoResolve
                ? t('deepAssessments.stall.hintAuto', null, '可一键解除阻塞并继续，或在意图队列中逐项处理。')
                : t('deepAssessments.stall.hintManual', null, '可在意图队列中调整状态，或补充新方向后继续。');
            summary = t('deepAssessments.stall.noReady', { parts: parts.join(t('deepAssessments.stall.sentenceSep', null, '；')), hint }, `当前无就绪意图可执行：${parts.join('；')}。${hint}`);
        }
    }

    return {
        ready_count: readyCount,
        running_count: runningCount,
        completed_count: completedCount,
        deadlocked_pending: deadlockedPending,
        waiting_pending: waitingPending,
        blocked_ids: blockedIds,
        failed_ids: failedIds,
        interrupted_ids: interruptedIds,
        paused_ids: pausedIds,
        review_ids: reviewIds,
        can_auto_resolve: canAutoResolve,
        summary
    };
}
