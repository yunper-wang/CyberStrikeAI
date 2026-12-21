/** 对话工作台：会话列表、消息区、流式发送、审批和执行计划。 */
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { useSearchParams } from 'react-router-dom';
import { Button, Collapse, Progress, SideSheet, Typography } from '@douyinfe/semi-ui';

import { api } from '../../lib/http';
import { useAuth } from '../../lib/auth';
import { useT } from '../../lib/i18n';
import { consumeRetestAutosend, peekRetestAutosend } from '../../lib/retest';
import { consumeAgentHandoff, peekAgentHandoff } from '../../lib/agent-handoff';
import { useDebounced, useInterval, useLocalStorage, useResource } from '../../components/hooks';
import { toastError, toastSuccess, toastWarning } from '../../components/ui';
import ProjectFormModal from '../projects/project-form';
import ActiveTasksBar, { FINAL_TASK_STATUSES } from './ActiveTasksBar';
import ChatHeader from './ChatHeader';
import ChatSettings from './ChatSettings';
import ConversationList from './ConversationList';
import MessageList from './MessageList';
import Composer, { AGENT_MODES } from './Composer';
import HitlDock from './HitlDock';
import PlanTasksSheet from './PlanTasksSheet';
import { useAgentRun } from './useAgentRun';
import { useConversationActions } from './useConversationActions';
import { useModelPreferences } from './useModelPreferences';
import './page.css';

const { Text } = Typography;

const PAGE_SIZE = 20;
const DEFAULT_WORKSPACE = '__unassigned__';
const MODE_STORAGE_KEY = 'csai-chat-agent-mode';
const ROLE_STORAGE_KEY = 'csai-chat-role';

function chatRoleValue(value) {
    const name = typeof value === 'string' ? value.trim() : '';
    return !name || name === '默认' ? '' : name;
}
const EMPTY_PLAN = { tasks: [], total: 0, completed: 0, activeStep: 0, running: false };
const EMPTY_DETAIL = { conversation: null, messages: [], loading: false, error: null };

function useMediaQuery(query) {
    const [matches, setMatches] = useState(() => (
        typeof window !== 'undefined' && typeof window.matchMedia === 'function'
            ? window.matchMedia(query).matches
            : false
    ));
    useEffect(() => {
        if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return undefined;
        const mql = window.matchMedia(query);
        const handler = event => setMatches(event.matches);
        setMatches(mql.matches);
        mql.addEventListener('change', handler);
        return () => mql.removeEventListener('change', handler);
    }, [query]);
    return matches;
}

export default function Page() {
    const t = useT();
    const { hasPermission } = useAuth();
    const canWrite = hasPermission('chat:write');
    const canCreateProject = hasPermission('project:write');
    const canExecute = hasPermission('agent:execute');
    const canDelete = hasPermission('chat:delete');
    const canReadTasks = hasPermission('tasks:read');
    const canStop = hasPermission('tasks:write');
    const canReadHitl = hasPermission('hitl:read');
    const canDecideHitl = hasPermission('hitl:write');
    const canReadConfig = hasPermission('config:read');
    const canReadRoles = hasPermission('roles:read');

    const [searchParams, setSearchParams] = useSearchParams();
    const conversationId = searchParams.get('conversation') || '';
    const conversationRef = useRef(conversationId);
    const boundByRun = useRef(null);
    useLayoutEffect(() => { conversationRef.current = conversationId; }, [conversationId]);

    const [search, setSearch] = useState('');
    const debouncedSearch = useDebounced(search, 350);
    const [projectFilter, setProjectFilter] = useState('');
    const [projectGroup, setProjectGroup] = useState(DEFAULT_WORKSPACE);
    const [groupOpen, setGroupOpen] = useState(true);
    const [page, setPage] = useState(1);
    const [newProjectId, setNewProjectId] = useState('');
    const [projectSaving, setProjectSaving] = useState(false);
    const [projectFormOpen, setProjectFormOpen] = useState(false);
    const [storedMode, setStoredMode] = useLocalStorage(MODE_STORAGE_KEY, 'single');
    const mode = AGENT_MODES.includes(storedMode) ? storedMode : 'single';
    const [storedRole, setStoredRole] = useLocalStorage(ROLE_STORAGE_KEY, '');
    const [roleDrafts, setRoleDrafts] = useState(() => new Map());
    const pendingRoleRef = useRef('');
    const model = useModelPreferences(canReadConfig);
    const [hitlOpen, setHitlOpen] = useState(false);
    const [draftHitl, setDraftHitl] = useState(null);

    const [detail, setDetail] = useState(EMPTY_DETAIL);
    const [composers, setComposers] = useState(() => new Map());
    const { draft = '', attachments = [] } = composers.get(conversationId) || {};
    const updateComposer = useCallback((id, change) => {
        setComposers(previous => {
            const next = new Map(previous);
            next.set(id, change(previous.get(id) || {}));
            return next;
        });
    }, []);
    const setDraft = value => updateComposer(conversationId, current => ({ ...current, draft: value }));
    const [approvalSnapshot, setApprovalSnapshot] = useState(null);
    const hitlPending = canReadHitl && approvalSnapshot?.id === conversationId ? approvalSnapshot.items : [];
    const [hitlBusy, setHitlBusy] = useState('');
    const [plan, setPlan] = useState(EMPTY_PLAN);
    const [planLoading, setPlanLoading] = useState(false);
    const [planOpen, setPlanOpen] = useState(false);
    const [sidebarOpen, setSidebarOpen] = useState(false);
    const narrow = useMediaQuery('(max-width: 900px)');

    const detailSeq = useRef(0);
    const detailAbortRef = useRef(null);
    const detailInFlightRef = useRef({ id: '', active: false });
    const hitlSeq = useRef(0);
    const planSeq = useRef(0);
    const [stoppingIds, setStoppingIds] = useState(() => new Set());
    const activeTask = useResource(async ({ signal } = {}) => {
        const payload = await api.get('/agent-loop/tasks', null, { signal });
        const tasks = Array.isArray(payload?.tasks) ? payload.tasks.filter(Boolean) : [];
        return { checkedId: conversationId, tasks };
    }, [conversationId, canReadTasks], { skip: !canReadTasks });
    const reloadActiveTasks = useRef(activeTask.reload);
    useEffect(() => { reloadActiveTasks.current = activeTask.reload; }, [activeTask.reload]);
    const activeTasks = useMemo(
        () => (canReadTasks && Array.isArray(activeTask.data?.tasks) ? activeTask.data.tasks : []),
        [activeTask.data, canReadTasks]
    );
    const backgroundRunning = Boolean(
        canReadTasks
        && conversationId
        && activeTasks.some(task => (
            task.conversationId === conversationId
            && !FINAL_TASK_STATUSES.has(String(task.status || '').toLowerCase())
        ))
    );
    const checkingRun = Boolean(canReadTasks && conversationId && activeTask.data?.checkedId !== conversationId && !activeTask.error);
    const lastActive = useRef(null);

    const conversations = useResource(
        async ({ signal } = {}) => ({
            ...(await api.get('/conversations', {
                limit: PAGE_SIZE,
                offset: (page - 1) * PAGE_SIZE,
                search: debouncedSearch || undefined,
                project_id: projectGroup === DEFAULT_WORKSPACE ? undefined : projectGroup,
                project_unassigned: projectGroup === DEFAULT_WORKSPACE ? true : undefined,
                group_by_project: 1
            }, { signal })),
            projectGroup, page, search: debouncedSearch
        }),
        [page, debouncedSearch, projectGroup]
    );

    const reloadConversations = useRef(conversations.reload);
    useEffect(() => { reloadConversations.current = conversations.reload; }, [conversations.reload]);

    const projectsResource = useResource(({ signal } = {}) => api.get('/projects', { limit: 200 }, { signal }), []);
    const rolesResource = useResource(({ signal } = {}) => api.get('/roles', null, { signal }), [canReadRoles], { skip: !canReadRoles });
    const projects = useMemo(() => (
        Array.isArray(projectsResource.data?.projects) ? projectsResource.data.projects : []
    ), [projectsResource.data]);
    const roles = useMemo(() => (
        (Array.isArray(rolesResource.data?.roles) ? rolesResource.data.roles : [])
            .filter(item => item && String(item.name || '').trim())
            .map(item => ({
                name: String(item.name).trim(),
                description: String(item.description || ''),
                icon: String(item.icon || ''),
                enabled: item.enabled !== false
            }))
    ), [rolesResource.data]);
    const handleProjectCreated = project => {
        setProjectFormOpen(false);
        if (!project?.id) return;
        projectsResource.setData(previous => ({
            ...previous,
            projects: [project, ...(previous?.projects || [])]
        }));
        void changeProject(project.id);
    };

    const groups = Array.isArray(conversations.data?.projectGroups) ? conversations.data.projectGroups : [];
    const currentGroup = conversations.data?.projectGroup === projectGroup && conversations.data?.search === debouncedSearch;
    const currentPage = currentGroup && conversations.data?.page === page;
    const listItems = currentPage && Array.isArray(conversations.data.conversations) ? conversations.data.conversations : [];
    const groupTotal = currentGroup ? conversations.data.total || 0 : 0;

    useEffect(() => {
        if (!currentPage) return;
        const lastPage = Math.max(1, Math.ceil(groupTotal / PAGE_SIZE));
        if (page > lastPage) setPage(lastPage);
    }, [currentPage, groupTotal, page]);

    const openGroup = useCallback(id => {
        setProjectGroup(id);
        setGroupOpen(true);
        setPage(1);
    }, []);

    const loadDetail = useCallback(async (id, { silent = false, force = false } = {}) => {
        if (!id) {
            detailAbortRef.current?.abort();
            detailAbortRef.current = null;
            detailInFlightRef.current = { id: '', active: false };
            setDetail(EMPTY_DETAIL);
            return null;
        }
        // 后台任务轮询期间，若同会话已有请求在途则跳过，避免慢网/大历史场景下 detailSeq 互相作废导致无限转圈。
        if (silent && !force && detailInFlightRef.current.active && detailInFlightRef.current.id === id) {
            return null;
        }
        detailAbortRef.current?.abort();
        const controller = new AbortController();
        detailAbortRef.current = controller;
        detailInFlightRef.current = { id, active: true };
        const seq = ++detailSeq.current;
        if (!silent) setDetail(prev => ({ ...prev, loading: true, error: null }));
        try {
            const payload = await api.get(
                `/conversations/${encodeURIComponent(id)}`,
                { include_process_details: 'summary' },
                { signal: controller.signal }
            );
            if (controller.signal.aborted || seq !== detailSeq.current || conversationRef.current !== id) return null;
            setDetail({
                conversation: payload || null,
                messages: Array.isArray(payload?.messages) ? payload.messages : [],
                loading: false,
                error: null
            });
            return payload;
        } catch (error) {
            if (controller.signal.aborted) return null;
            if (seq === detailSeq.current && conversationRef.current === id) {
                setDetail(prev => ({ ...prev, loading: false, error }));
            }
            return null;
        } finally {
            if (detailAbortRef.current === controller) {
                detailAbortRef.current = null;
                detailInFlightRef.current = { id: '', active: false };
            }
        }
    }, []);

    useEffect(() => () => {
        detailAbortRef.current?.abort();
        detailAbortRef.current = null;
        detailInFlightRef.current = { id: '', active: false };
    }, []);

    const refreshHitl = useCallback(async () => {
        const id = conversationRef.current;
        const seq = ++hitlSeq.current;
        if (!id || !canReadHitl) return;
        try {
            const payload = await api.get('/hitl/pending', { conversationId: id, pageSize: 50 });
            if (seq !== hitlSeq.current || conversationRef.current !== id) return;
            const items = (Array.isArray(payload?.items) ? payload.items : []).filter(item =>
                !item.conversationId || item.conversationId === id
            );
            setApprovalSnapshot({ id, items });
        } catch (error) {
            /* 审批轮询失败不打断对话 */
        }
    }, [canReadHitl]);

    const refreshPlan = useCallback(async () => {
        const id = conversationRef.current;
        if (!id) {
            setPlan(EMPTY_PLAN);
            return;
        }
        const seq = ++planSeq.current;
        setPlanLoading(true);
        try {
            const payload = await api.get(`/conversations/${encodeURIComponent(id)}/plan-tasks`);
            if (seq === planSeq.current && conversationRef.current === id) setPlan(payload && typeof payload === 'object' ? payload : EMPTY_PLAN);
        } catch (error) {
            /* 计划看板按需刷新，失败静默 */
        } finally {
            if (seq === planSeq.current && conversationRef.current === id) setPlanLoading(false);
        }
    }, []);

    const bindConversation = useCallback(id => {
        setDraftHitl(null);
        boundByRun.current = id;
        conversationRef.current = id;
        setRoleDrafts(previous => {
            if (previous.has(id)) return previous;
            const next = new Map(previous);
            next.set(id, pendingRoleRef.current);
            return next;
        });
        setSearchParams({ conversation: id }, { replace: true });
        reloadConversations.current?.({ silent: true });
    }, [setSearchParams]);

    const syncActiveTasks = useCallback(() => {
        reloadActiveTasks.current?.({ silent: true, force: true });
    }, []);

    const settleRun = useCallback(() => {
        reloadActiveTasks.current?.({ silent: true, force: true });
        reloadConversations.current?.({ silent: true });
        refreshHitl();
        refreshPlan();
    }, [refreshHitl, refreshPlan]);

    const run = useAgentRun({
        conversationRef,
        bindConversation,
        requestDetailReload: loadDetail,
        onTaskStarted: syncActiveTasks,
        onSettled: settleRun,
        onHitlEvent: refreshHitl,
        onPlanTool: refreshPlan,
        t
    });
    const { live, sending, lastEvents, reset: resetRun, isStreaming } = run;

    // 会话切换：清空流式状态并按需加载历史
    useEffect(() => {
        // 极速回复可能先于路由提交完成，绑定会话时仍须保留最终事件。
        const newlyBound = conversationId && boundByRun.current === conversationId;
        boundByRun.current = null;
        if (newlyBound || isStreaming(conversationId)) return;
        resetRun();
        detailAbortRef.current?.abort();
        detailAbortRef.current = null;
        detailInFlightRef.current = { id: '', active: false };
        detailSeq.current++;
        hitlSeq.current++;
        planSeq.current++;
        setDetail(EMPTY_DETAIL);
        setApprovalSnapshot(null);
        setHitlBusy('');
        setPlan(EMPTY_PLAN);
        setPlanLoading(false);
        setPlanOpen(false);
        if (!conversationId) return;
        loadDetail(conversationId);
        refreshHitl();
        refreshPlan();
    }, [conversationId, isStreaming, resetRun, loadDetail, refreshHitl, refreshPlan]);

    useInterval(() => {
        if (typeof document !== 'undefined' && document.hidden) return;
        if (sending || backgroundRunning) {
            refreshHitl();
            refreshPlan();
        }
        if (canReadTasks) {
            reloadActiveTasks.current?.({ silent: true });
        }
        if (backgroundRunning && !sending && conversationRef.current) {
            loadDetail(conversationRef.current, { silent: true });
        }
    }, sending || backgroundRunning || activeTasks.length > 0 ? 4000 : (canReadTasks ? 6000 : 0));

    useEffect(() => {
        if (!canReadTasks || typeof document === 'undefined') return undefined;
        const handleVisibility = () => {
            if (!document.hidden) reloadActiveTasks.current?.({ silent: true });
        };
        document.addEventListener('visibilitychange', handleVisibility);
        return () => document.removeEventListener('visibilitychange', handleVisibility);
    }, [canReadTasks]);

    useEffect(() => {
        if (lastActive.current === conversationId && !backgroundRunning) {
            loadDetail(conversationId, { silent: true, force: true });
            reloadConversations.current?.({ silent: true });
            refreshHitl();
            refreshPlan();
        }
        lastActive.current = backgroundRunning ? conversationId : null;
    }, [backgroundRunning, conversationId, loadDetail, refreshHitl, refreshPlan]);

    const stopTask = useCallback(async (targetId = '') => {
        if (!canStop) return;
        const requested = typeof targetId === 'string' ? targetId.trim() : '';
        const effectiveId = requested || conversationRef.current || live?.conversationId || '';
        if (effectiveId) {
            setStoppingIds(previous => {
                const next = new Set(previous);
                next.add(effectiveId);
                return next;
            });
        }
        try {
            await run.stop(requested);
            await reloadActiveTasks.current?.({ silent: true, force: true });
            reloadConversations.current?.({ silent: true });
            refreshHitl();
            refreshPlan();
            setTimeout(() => {
                reloadActiveTasks.current?.({ silent: true, force: true });
                reloadConversations.current?.({ silent: true });
                refreshHitl();
                refreshPlan();
            }, 950);
        } finally {
            if (effectiveId) {
                setStoppingIds(previous => {
                    if (!previous.has(effectiveId)) return previous;
                    const next = new Set(previous);
                    next.delete(effectiveId);
                    return next;
                });
            }
        }
    }, [canStop, live?.conversationId, refreshHitl, refreshPlan, run]);

    const selectConversation = useCallback(id => {
        if (!id) return;
        if (id !== conversationRef.current) setSearchParams({ conversation: id });
        setSidebarOpen(false);
    }, [setSearchParams]);

    const reloadList = useCallback(() => {
        reloadConversations.current?.({ silent: true });
    }, []);

    const changeProject = async value => {
        if (!canWrite || sending || backgroundRunning || checkingRun || projectSaving) return;
        const projectId = value || '';
        const id = conversationRef.current;
        if (!id) {
            setNewProjectId(projectId);
            return;
        }
        if (detail.conversation?.id !== id || detail.loading || detail.error) return;
        setProjectSaving(true);
        try {
            await api.put(`/conversations/${encodeURIComponent(id)}/project`, { projectId });
            setDetail(previous => previous.conversation?.id === id
                ? { ...previous, conversation: { ...previous.conversation, projectId } }
                : previous);
            if (!projectFilter || projectFilter === projectId) openGroup(projectId || DEFAULT_WORKSPACE);
            reloadList();
        } catch (error) {
            toastError(error, t('chat.projectChangeFailed', null, '更新对话所属项目失败'));
        } finally {
            setProjectSaving(false);
        }
    };

    const clearSelection = useCallback(() => setDetail(EMPTY_DETAIL), []);

    // 新建对话默认先进入本地草稿态，发出第一条消息时再由后端创建会话，避免残留空会话。
    const startNewChat = useCallback(() => {
        clearSelection();
        setSearchParams({}, { replace: true });
        setSidebarOpen(false);
    }, [clearSelection, setSearchParams]);

    const [knownConversations, setKnownConversations] = useState(() => new Map());
    useEffect(() => {
        const incoming = [];
        if (Array.isArray(conversations.data?.conversations)) incoming.push(...conversations.data.conversations);
        if (detail.conversation?.id) incoming.push(detail.conversation);
        if (!incoming.length) return;
        setKnownConversations(previous => {
            let next = null;
            for (const item of incoming) {
                if (!item?.id) continue;
                const entry = {
                    title: item.title || '',
                    projectId: item.projectId || '',
                    updatedAt: item.updatedAt || item.createdAt || ''
                };
                const existing = (next || previous).get(item.id);
                if (!existing
                    || existing.title !== entry.title
                    || existing.projectId !== entry.projectId
                    || (entry.updatedAt && existing.updatedAt !== entry.updatedAt)) {
                    if (!next) next = new Map(previous);
                    next.set(item.id, {
                        ...entry,
                        updatedAt: entry.updatedAt || existing?.updatedAt || ''
                    });
                }
            }
            return next || previous;
        });
    }, [conversations.data, detail.conversation]);

    const {
        createConversation, renameConversation, togglePin, deleteConversation, batchDelete, deleteTurn
    } = useConversationActions({
        t,
        conversationRef,
        newProjectId,
        canWrite,
        reloadList,
        requestDetailReload: loadDetail,
        navigate: setSearchParams,
        onSelectionCleared: clearSelection
    });

    const decideHitl = useCallback(async (item, decision, comment) => {
        const id = conversationRef.current;
        if (!canDecideHitl || !item?.interruptId || approvalSnapshot?.id !== id ||
            !approvalSnapshot.items.some(row => String(row.id || row.interruptId) === item.interruptId)) return;
        setHitlBusy(item.interruptId);
        try {
            await api.post('/hitl/decision', {
                interruptId: item.interruptId,
                decision,
                comment: comment || ''
            });
            toastSuccess(decision === 'approve'
                ? t('chat.hitlApproved', null, '已批准本次调用')
                : t('chat.hitlRejected', null, '已拒绝本次调用'));
            setApprovalSnapshot(previous => previous?.id === id
                ? { id, items: previous.items.filter(row => String(row.id || row.interruptId) !== item.interruptId) }
                : previous);
        } catch (error) {
            toastError(error, t('chat.hitlDecisionFailed', null, '提交审批失败'));
        } finally {
            if (conversationRef.current === id) {
                setHitlBusy('');
                refreshHitl();
            }
        }
    }, [approvalSnapshot, canDecideHitl, refreshHitl, t]);

    const dismissHitl = useCallback(async item => {
        const id = conversationRef.current;
        if (!canDecideHitl || !item?.interruptId || approvalSnapshot?.id !== id ||
            !approvalSnapshot.items.some(row => String(row.id || row.interruptId) === item.interruptId)) return;
        setHitlBusy(item.interruptId);
        try {
            await api.post('/hitl/dismiss', { interruptId: item.interruptId });
            toastSuccess(t('chat.hitlDismissed', null, '已忽略该审批'));
            setApprovalSnapshot(previous => previous?.id === id
                ? { id, items: previous.items.filter(row => String(row.id || row.interruptId) !== item.interruptId) }
                : previous);
        } catch (error) {
            toastError(error, t('chat.hitlDismissFailed', null, '忽略审批失败'));
        } finally {
            if (conversationRef.current === id) {
                setHitlBusy('');
                refreshHitl();
            }
        }
    }, [approvalSnapshot, canDecideHitl, refreshHitl, t]);

    const uploadFiles = useCallback(async files => {
        const id = conversationRef.current;
        const updateAttachments = change => updateComposer(id, current => ({
            ...current, attachments: change(current.attachments || [])
        }));
        const entries = files.map((file, index) => ({
            id: `att-${Date.now()}-${index}`,
            fileName: file.name,
            mimeType: file.type || '',
            serverPath: '',
            uploading: true,
            error: false
        }));
        updateAttachments(prev => [...prev, ...entries]);
        await Promise.all(entries.map(async (entry, index) => {
            const form = new FormData();
            form.append('file', files[index]);
            if (id) form.append('conversationId', id);
            try {
                const payload = await api.post('/chat-uploads', form);
                const absolutePath = String(payload?.absolutePath || '').trim();
                if (!absolutePath) throw new Error(t('chat.missingPath'));
                updateAttachments(prev => prev.map(item => (
                    item.id === entry.id ? { ...item, serverPath: absolutePath, uploading: false, error: false } : item
                )));
            } catch (error) {
                updateAttachments(prev => prev.map(item => (
                    item.id === entry.id ? { ...item, uploading: false, error: true } : item
                )));
                toastError(error, t('chat.attachmentUploadFailed', { name: entry.fileName }, `附件 ${entry.fileName} 上传失败`));
            }
        }));
    }, [updateComposer, t]);

    const removeAttachment = useCallback(id => {
        updateComposer(conversationId, current => ({
            ...current, attachments: (current.attachments || []).filter(item => item.id !== id)
        }));
    }, [conversationId, updateComposer]);

    const hasRoleDraft = roleDrafts.has(conversationId);
    const savedConversation = detail.conversation?.id === conversationId ? detail.conversation : null;
    const roleResolved = !conversationId || hasRoleDraft || Boolean(savedConversation);
    const role = hasRoleDraft
        ? chatRoleValue(roleDrafts.get(conversationId))
        : (savedConversation
            ? chatRoleValue(savedConversation.roleName)
            : (conversationId ? '' : chatRoleValue(storedRole)));
    const changeRole = useCallback(value => {
        const next = chatRoleValue(value);
        setStoredRole(next);
        setRoleDrafts(previous => {
            const drafts = new Map(previous);
            drafts.set(conversationId, next);
            return drafts;
        });
    }, [conversationId, setStoredRole]);

    const submit = useCallback(() => {
        if (!canWrite || !canExecute || sending || backgroundRunning || checkingRun || projectSaving || model.waitingForChannel || !roleResolved) return;
        const text = draft.trim();
        if (!text && !attachments.length) {
            toastWarning(t('chat.emptyMessage', null, '请输入内容或添加附件'));
            return;
        }
        if (attachments.some(item => item.uploading)) {
            toastWarning(t('chat.waitingAttachmentsUpload', null, '附件仍在上传，请稍候'));
            return;
        }
        const ready = attachments.filter(item => item.serverPath && !item.error);
        if (attachments.length && ready.length !== attachments.length) {
            toastWarning(t('chat.attachmentsUploadIncomplete', null, '存在上传失败的附件，请移除后再发送'));
            return;
        }

        const message = text || t('chat.filePrompt', null, '请解析我上传的附件。');
        const displayContent = ready.length
            ? `${message}\n${ready.map(item => `📎 ${item.fileName}`).join('\n')}`
            : message;
        setDetail(prev => ({
            ...prev,
            messages: [
                ...(prev.messages || []),
                { id: `local-${Date.now()}`, role: 'user', content: displayContent, createdAt: new Date().toISOString() }
            ]
        }));
        resetRun();
        updateComposer(conversationId, () => ({ draft: '', attachments: [] }));
        pendingRoleRef.current = role;
        run.send({
            message,
            attachments: ready,
            mode,
            projectId: newProjectId,
            role,
            ...model.request,
            hitl: !conversationId && canDecideHitl ? draftHitl || undefined : undefined
        });
    }, [attachments, backgroundRunning, canWrite, canExecute, canDecideHitl, checkingRun, conversationId, draft, draftHitl, mode, model, newProjectId, projectSaving, resetRun, role, roleResolved, run, sending, t, updateComposer]);

    // 漏洞页创建复测分支后跳转过来：自动发出服务端已解析的复测提示词（一键执行）。
    const retestAutoSentRef = useRef(new Set());
    const retestNotifiedRef = useRef('');
    const retestDraftRestoredRef = useRef('');
    useEffect(() => {
        if (!conversationId) return;
        const entry = peekRetestAutosend(conversationId);
        if (!entry) return;
        const message = String(entry.prompt || '').trim();
        if (!message) {
            consumeRetestAutosend(conversationId);
            return;
        }
        if (detail.error || !canWrite || !canExecute) {
            // 无法发送时提示并放弃自动执行；服务端仍保存 pending_prompt，回填输入框供手动续发。
            if (retestNotifiedRef.current !== conversationId) {
                retestNotifiedRef.current = conversationId;
                consumeRetestAutosend(conversationId);
                toastWarning(t('vulnerabilityRetest.startFailed', null, '复测尚未成功发送，提示词已保存在分支中，请返回该分支继续。'));
            }
            return;
        }
        if (sending || backgroundRunning || checkingRun || !roleResolved) return;
        // 等分支详情加载完成再发送：角色/审批配置继承自原始对话。
        if (detail.conversation?.id !== conversationId) return;
        consumeRetestAutosend(conversationId);
        const id = conversationRef.current;
        retestAutoSentRef.current.add(id);
        updateComposer(id, current => ({ ...current, draft: '', attachments: [] }));
        setDetail(prev => prev.conversation?.id === id ? {
            ...prev,
            messages: [
                ...(prev.messages || []),
                { id: `local-${Date.now()}`, role: 'user', content: message, createdAt: new Date().toISOString() }
            ]
        } : prev);
        resetRun();
        run.send({ message, mode, role, ...model.request });
    }, [conversationId, detail.conversation, detail.error, sending, backgroundRunning, checkingRun,
        roleResolved, canWrite, canExecute, mode, model, resetRun, role, run, t, updateComposer]);

    // 插件平台等功能页一键交接给 CSAI Agent：打开新对话时自动发出或回填任务提示词。
    useEffect(() => {
        if (conversationId) return;
        const entry = peekAgentHandoff();
        if (!entry) return;
        const message = String(entry.prompt || '').trim();
        if (!message) {
            consumeAgentHandoff();
            return;
        }
        if (sending || backgroundRunning || checkingRun || model.waitingForChannel || !roleResolved) return;
        consumeAgentHandoff();
        if (canWrite && canExecute && entry.autoSend !== false) {
            setDetail(prev => ({
                ...prev,
                messages: [
                    ...(prev.messages || []),
                    { id: `local-${Date.now()}`, role: 'user', content: message, createdAt: new Date().toISOString() }
                ]
            }));
            resetRun();
            updateComposer('', () => ({ draft: '', attachments: [] }));
            pendingRoleRef.current = role;
            run.send({
                message,
                mode,
                projectId: newProjectId,
                role,
                ...model.request,
                hitl: canDecideHitl ? draftHitl || undefined : undefined
            });
            return;
        }
        updateComposer('', current => ({ ...current, draft: message }));
    }, [conversationId, sending, backgroundRunning, checkingRun, model, roleResolved,
        canWrite, canExecute, canDecideHitl, draftHitl, mode, newProjectId, resetRun, role, run, updateComposer]);

    // 手动打开复测分支或自动发送被中断时：把服务端保存的 pending_prompt 回填输入框。
    useEffect(() => {
        const conversation = detail.conversation;
        const pendingPrompt = String(conversation?.retest?.pending_prompt || '').trim();
        if (!conversationId || conversation?.id !== conversationId || !pendingPrompt) return;
        if (retestAutoSentRef.current.has(conversationId)) return;
        // 一键执行还在等前置条件时不回填，避免发送时输入框残留提示词。
        if (peekRetestAutosend(conversationId)) return;
        if (sending || backgroundRunning) return;
        if (String(draft || '').trim()) return;
        // 只回填一次：用户清空后不再覆盖。
        if (retestDraftRestoredRef.current !== conversationId) {
            retestDraftRestoredRef.current = conversationId;
            updateComposer(conversationId, current => ({ ...current, draft: pendingPrompt }));
        }
    }, [conversationId, detail.conversation, draft, sending, backgroundRunning, updateComposer]);

    const conversation = detail.conversation;
    const revealedConversation = useRef('');
    useEffect(() => {
        if (!conversationId) {
            revealedConversation.current = '';
            return;
        }
        if (conversation?.id !== conversationId || revealedConversation.current === conversationId) return;
        revealedConversation.current = conversationId;
        const id = conversation.projectId || DEFAULT_WORKSPACE;
        if ((!projectFilter || projectFilter === id) && (projectGroup !== id || !groupOpen)) openGroup(id);
    }, [conversation, conversationId, groupOpen, openGroup, projectFilter, projectGroup]);

    const defaultTotal = groups.find(group => !group.projectId)?.total || 0;
    // 分组顺序沿用后端按组内最新活跃时间 MAX(updated_at) 倒序返回的结果；默认工作区为空时隐藏。
    const workspaceGroups = groups.map(group => (group.projectId ? {
        id: group.projectId,
        title: projects.find(project => project.id === group.projectId)?.name || t('chat.boundProject', null, '已绑定项目'),
        total: group.total,
        projectId: group.projectId
    } : {
        id: DEFAULT_WORKSPACE,
        title: t('chat.defaultWorkspace', null, '默认工作区'),
        total: group.total
    }));
    if (!groups.some(group => !group.projectId)) {
        workspaceGroups.unshift({ id: DEFAULT_WORKSPACE, title: t('chat.defaultWorkspace', null, '默认工作区'), total: defaultTotal });
    }
    const visibleGroups = workspaceGroups.filter(group => group.id !== DEFAULT_WORKSPACE || group.total > 0);

    useEffect(() => {
        if (conversations.loading || conversationId || projectFilter) return;
        if (projectGroup === DEFAULT_WORKSPACE && defaultTotal === 0 && visibleGroups.length > 0) {
            openGroup(visibleGroups[0].id);
        }
    }, [conversationId, conversations.loading, defaultTotal, openGroup, projectFilter, projectGroup, visibleGroups]);

    const sidebar = (
        <ConversationList
            items={groupOpen ? listItems : []}
            groups={visibleGroups.filter(group => !projectFilter || group.id === projectFilter)}
            expandedGroup={groupOpen ? projectGroup : ''}
            groupTotal={groupTotal}
            onToggleGroup={id => {
                if (id === projectGroup && groupOpen) setGroupOpen(false);
                else if (id === projectGroup) setGroupOpen(true);
                else openGroup(id);
            }}
            loading={conversations.loading || (!currentPage && !conversations.error)}
            error={conversations.error}
            onRetry={() => conversations.reload()}
            search={search}
            onSearch={value => { setSearch(value); setPage(1); }}
            projectId={projectFilter}
            onProjectChange={value => { setProjectFilter(value || ''); openGroup(value || DEFAULT_WORKSPACE); }}
            projects={projects}
            page={page}
            pageSize={PAGE_SIZE}
            onPageChange={setPage}
            selectedId={conversationId}
            onSelect={selectConversation}
            onCreate={startNewChat}
            onRename={renameConversation}
            onPin={togglePin}
            onDelete={deleteConversation}
            onBatchDelete={batchDelete}
            canWrite={canWrite}
            canDelete={canDelete}
            activeTasks={activeTasks}
            knownConversations={knownConversations}
        />
    );

    const activeProjectId = conversationId ? (conversation?.projectId || '') : newProjectId;
    const conversationProjectName = activeProjectId
        ? (projects.find(project => project.id === activeProjectId)?.name || '')
        : '';

    const retryDetail = useCallback(() => (
        conversationId ? loadDetail(conversationId, { force: true }) : null
    ), [conversationId, loadDetail]);

    return (
        <div className="chat-page">
            {!narrow && <aside className="chat-sidebar">{sidebar}</aside>}
            <section className="chat-main">
                <ChatHeader
                    projectName={conversationProjectName}
                    conversation={conversation}
                    mode={mode}
                    hitlCount={hitlPending.length}
                    conversationId={conversationId}
                    narrow={narrow}
                    onToggleSidebar={() => setSidebarOpen(true)}
                    onRefresh={() => {
                        reloadActiveTasks.current?.({ silent: true, force: true });
                        reloadConversations.current?.();
                        if (conversationId) loadDetail(conversationId);
                        refreshHitl();
                        refreshPlan();
                    }}
                />
                <div className="chat-panel">
                    <ActiveTasksBar
                        tasks={activeTasks}
                        currentConversationId={conversationId}
                        currentConversationTitle={conversation?.id === conversationId ? conversation?.title : ''}
                        canStop={canStop}
                        stoppingIds={stoppingIds}
                        onSelect={selectConversation}
                        onStop={stopTask}
                    />
                    <MessageList
                        conversationId={conversationId}
                        messages={detail.messages}
                        live={live}
                        loading={detail.loading || Boolean(conversationId && !detail.conversation && !detail.error)}
                        error={detail.error}
                        onRetry={retryDetail}
                        canDelete={canDelete}
                        onDeleteTurn={deleteTurn}
                    />
                    {plan.running && plan.total > 0 && (
                        <div className="chat-plan-strip">
                            <div className="chat-plan-pill">
                                <span className="chat-plan-dot" aria-hidden="true" />
                                <span className="chat-plan-text" title={plan.activeExecutions?.[0]?.partialOutput || ''}>
                                    {t('chat.planTasks', null, '执行计划')} {plan.completed}/{plan.total}
                                    {plan.activeStep ? ` · ${t('chat.planStep', { step: plan.activeStep }, `第 ${plan.activeStep} 步`)}` : ''}
                                    {plan.activeExecutions?.[0]?.partialOutput ? ` · ${plan.activeExecutions[0].partialOutput}` : ''}
                                </span>
                                <Progress
                                    percent={Math.round((Number(plan.completed || 0) / Math.max(1, Number(plan.total))) * 100)}
                                    showInfo={false}
                                    size="small"
                                    className="chat-plan-strip-bar"
                                />
                                <button
                                    type="button"
                                    className="chat-plan-detail"
                                    onClick={() => {
                                        refreshPlan();
                                        setPlanOpen(true);
                                    }}
                                >
                                    {t('chat.planDetails', null, '详情')}
                                </button>
                            </div>
                        </div>
                    )}
                    {lastEvents.length > 0 && !live && (
                        <Collapse className="chat-events-strip">
                            <Collapse.Panel itemKey="1" header={`${t('chat.rawEvents', null, '本轮原始事件')} · ${lastEvents.length}`}>
                                <pre className="chat-pre">
                                    {lastEvents.map((event, index) => `${index + 1}. ${JSON.stringify(event)}`).join('\n')}
                                </pre>
                            </Collapse.Panel>
                        </Collapse>
                    )}
                    <HitlDock
                        items={hitlPending}
                        readOnly={!canDecideHitl}
                        busyId={hitlBusy}
                        onRefresh={refreshHitl}
                        onDecide={decideHitl}
                        onDismiss={dismissHitl}
                    />
                    <Composer
                        value={draft}
                        onChange={setDraft}
                        onSend={submit}
                        onStop={() => stopTask()}
                        canStop={canStop}
                        sending={sending || backgroundRunning}
                        checkingRun={checkingRun || projectSaving || model.waitingForChannel}
                        canWrite={canWrite}
                        canExecute={canExecute}
                        mode={mode}
                        onModeChange={value => setStoredMode(AGENT_MODES.includes(value) ? value : 'single')}
                        projectId={conversationId ? conversation?.projectId || '' : newProjectId}
                        onProjectChange={changeProject}
                        onCreateProject={canCreateProject && canWrite && !projectsResource.loading
                            ? () => setProjectFormOpen(true) : undefined}
                        projects={projects}
                        projectDisabled={projectsResource.loading || Boolean(conversationId && (detail.loading || !conversation || detail.error))}
                        role={role}
                        onRoleChange={changeRole}
                        roles={roles}
                        roleDisabled={!roleResolved}
                        model={model}
                        canReadConfig={canReadConfig}
                        onOpenHitl={canReadHitl ? () => setHitlOpen(true) : undefined}
                        attachments={attachments}
                        onPickFiles={uploadFiles}
                        onRemoveAttachment={removeAttachment}
                        uploading={attachments.filter(item => item.uploading).length}
                    />
                </div>
            </section>
            {projectFormOpen && (
                <ProjectFormModal
                    visible
                    onCancel={() => setProjectFormOpen(false)}
                    onSaved={handleProjectCreated}
                />
            )}
            {hitlOpen && canReadHitl && (
                <ChatSettings
                    key={conversationId}
                    onClose={() => setHitlOpen(false)}
                    narrow={narrow}
                    canEnableHitl={canDecideHitl}
                    conversationId={conversationId}
                    draftHitl={!conversationId ? draftHitl : null}
                    onDraftHitlChange={setDraftHitl}
                />
            )}
            <SideSheet
                visible={narrow && sidebarOpen}
                placement="left"
                width={300}
                onCancel={() => setSidebarOpen(false)}
                title={t('chat.conversations', null, '会话列表')}
                bodyStyle={{ padding: 0 }}
            >
                {sidebar}
            </SideSheet>
            <PlanTasksSheet
                visible={planOpen}
                onClose={() => setPlanOpen(false)}
                plan={plan}
                loading={planLoading}
                onRefresh={refreshPlan}
            />
        </div>
    );
}
