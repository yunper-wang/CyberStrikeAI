/** 左侧会话列表：搜索、项目过滤、分页与会话操作。 */
import { useEffect, useId, useMemo, useState } from 'react';
import {
    Button, Checkbox, Dropdown, Empty, Input, List, Pagination, Popconfirm, Select, Skeleton, Tooltip, Typography
} from '@douyinfe/semi-ui';
import { IconChevronDown, IconDelete, IconDownload, IconEdit, IconFolder, IconPlus, IconRefresh, IconSearch, IconStar } from '@douyinfe/semi-icons';
import { useNavigate } from 'react-router-dom';
import { useAuth } from '../../lib/auth';
import ConversationGraph from './ConversationGraph';
import { ErrorBanner, toastError } from '../../components/ui';
import { useI18n, useT } from '../../lib/i18n';
import { formatProjectOptionLabel } from '../../lib/project-options';
import { formatDateTime } from '../../lib/format';
import { downloadConversationMarkdown } from './conversation-markdown';
import { FINAL_TASK_STATUSES } from './ActiveTasksBar';

const { Text } = Typography;

// 已读基线：按浏览器本地保存每条会话最后打开的时间戳
const SEEN_KEY = 'csai-chat-seen';
const SEEN_AT_KEY = 'csai-chat-seen-at';

function readSeen() {
    try { return JSON.parse(localStorage.getItem(SEEN_KEY) || '{}') || {}; } catch (error) { return {}; }
}
function writeSeen(map) {
    try { localStorage.setItem(SEEN_KEY, JSON.stringify(map)); } catch (error) { /* 忽略配额异常 */ }
}
function readSeenAt() {
    try { return localStorage.getItem(SEEN_AT_KEY) || ''; } catch (error) { return ''; }
}
function isUnread(item, seen, baseline) {
    const at = item?.updatedAt || item?.createdAt;
    if (!at) return false;
    const last = seen[item.id] || baseline;
    if (!last) return false;
    return new Date(at).getTime() > new Date(last).getTime();
}
function isUnreadRow(item, active, running, seen, baseline) {
    if (active) return false;
    return running || isUnread(item, seen, baseline);
}

function ConversationRow({
    item, active, editing, editingTitle, onStartEdit, onEditingTitle, onCommitEdit, onCancelEdit,
    onSelect, onPin, onDelete, canWrite, canDelete, selected, onToggleSelect, batchMode,
    running, unread
}) {
    const navigate = useNavigate();
    const { hasPermission } = useAuth();
    const [graphOpen, setGraphOpen] = useState(false);
    const { t, lang } = useI18n();
    const [downloadMenuOpen, setDownloadMenuOpen] = useState(false);
    const [downloading, setDownloading] = useState(false);
    const title = String(item.title || t('chat.untitled', null, '未命名对话'));
    const downloadLabel = t('contextMenu.downloadMarkdown', null, '下载 Markdown');

    async function download(includeToolDetails) {
        setDownloadMenuOpen(false);
        setDownloading(true);
        try {
            await downloadConversationMarkdown(item.id, includeToolDetails, lang);
        } catch (error) {
            toastError(error, t('chat.downloadConversationFailed', null, '下载对话失败'));
        } finally {
            setDownloading(false);
        }
    }
    return (
        <div className={`chat-conv-item ${active ? 'is-active' : ''}`}>
            {graphOpen && <ConversationGraph item={item} onClose={() => setGraphOpen(false)} />}
            {batchMode && (
                <Checkbox
                    className="chat-conv-check"
                    aria-label={`${t('chat.selectConversation', null, '选择对话')}：${title}`}
                    checked={selected}
                    onChange={event => onToggleSelect(item.id, event.target.checked)}
                />
            )}
            {editing ? (
                <div className="chat-conv-edit">
                    <Input
                        size="small"
                        aria-label={t('chat.renameConversationTitle', null, '重命名')}
                        value={editingTitle}
                        autoFocus
                        onChange={onEditingTitle}
                        onEnterPress={onCommitEdit}
                        onKeyDown={event => {
                            if (event.key === 'Escape') onCancelEdit();
                        }}
                    />
                    <div className="chat-conv-edit-actions">
                        <Button size="small" theme="solid" onClick={onCommitEdit}>{t('common.save', null, '保存')}</Button>
                        <Button size="small" theme="borderless" onClick={onCancelEdit}>{t('common.cancel', null, '取消')}</Button>
                    </div>
                </div>
            ) : (
                <>
                    <button
                        type="button" className="chat-conv-main" aria-current={active ? 'true' : undefined}
                        title={title} onClick={() => onSelect(item.id)}
                        onContextMenu={event => {
                            if (batchMode || downloading) return;
                            event.preventDefault();
                            setDownloadMenuOpen(true);
                        }}
                    >
                        <span className="chat-conv-title">
                            {item.pinned && <IconStar size="small" className="chat-conv-pin" />}
                            <span className="chat-conv-title-text">{title}</span>
                        </span>
                        <span className="chat-conv-meta">
                            {formatDateTime(item.updatedAt || item.createdAt)}
                            {(running || unread) && (
                                <span className="chat-conv-badges" aria-hidden="true">
                                    {running && (
                                        <span className="chat-conv-badge chat-conv-badge--running" title={t('chat.runningBadge', null, '正在运行')}>
                                            {t('chat.runningShort', null, '运行中')}
                                        </span>
                                    )}
                                    {unread && !running && (
                                        <span className="chat-conv-badge chat-conv-badge--unread" title={t('chat.unreadBadge', null, '有未读更新')}>
                                            {t('chat.unreadShort', null, '未读')}
                                        </span>
                                    )}
                                </span>
                            )}
                        </span>
                    </button>
                    {!batchMode && (
                        <div className="chat-conv-actions">
                            <Dropdown
                                trigger="click"
                                visible={downloadMenuOpen}
                                onVisibleChange={setDownloadMenuOpen}
                                menu={[
                                    ...(hasPermission('vulnerability:read') ? [{ node: 'item', name: t('contextMenu.viewVulnerabilities'), onClick: () => {
                                        setDownloadMenuOpen(false);
                                        navigate('/vulnerabilities?conversation_id=' + encodeURIComponent(item.id));
                                    } }] : []),
                                    ...(hasPermission('attackchain:read') ? [{ node: 'item', name: t('contextMenu.viewAttackChain'), onClick: () => {
                                        setDownloadMenuOpen(false);
                                        setGraphOpen(true);
                                    } }] : []),
                                    { node: 'title', name: downloadLabel },
                                    { node: 'item', name: t('contextMenu.downloadMarkdownSummary', null, '简版'), onClick: () => download(false) },
                                    { node: 'item', name: t('contextMenu.downloadMarkdownFull', null, '完整版'), onClick: () => download(true) }
                                ]}
                            >
                                <Button size="small" theme="borderless" aria-label={downloadLabel} title={downloadLabel}
                                    icon={<IconDownload />} loading={downloading} />
                            </Dropdown>
                            {canWrite && (
                                <Tooltip content={t('chat.renameConversationTitle', null, '重命名')}>
                                    <Button size="small" theme="borderless" aria-label={t('chat.renameConversationTitle', null, '重命名')} icon={<IconEdit />} onClick={() => onStartEdit(item)} />
                                </Tooltip>
                            )}
                            {canWrite && (
                                <Tooltip content={item.pinned ? t('chat.unpin', null, '取消置顶') : t('chat.pin', null, '置顶')}>
                                    <Button
                                        size="small"
                                        theme="borderless"
                                        icon={<IconStar />}
                                        aria-label={item.pinned ? t('chat.unpin', null, '取消置顶') : t('chat.pin', null, '置顶')}
                                        type={item.pinned ? 'warning' : 'tertiary'}
                                        onClick={() => onPin(item)}
                                    />
                                </Tooltip>
                            )}
                            {canDelete && (
                                <Popconfirm
                                    title={t('chat.deleteConversationConfirm', null, '确认删除该对话？删除后不可恢复。')}
                                    onConfirm={() => onDelete(item)}
                                >
                                    <Button size="small" theme="borderless" type="danger" aria-label={t('chat.deleteConversationTitle', null, '删除对话')} icon={<IconDelete />} />
                                </Popconfirm>
                            )}
                        </div>
                    )}
                </>
            )}
        </div>
    );
}

export default function ConversationList({
    items, groups, expandedGroup, groupTotal, onToggleGroup, loading, error, onRetry,
    search, onSearch, projectId, onProjectChange, projects,
    page, pageSize, onPageChange,
    selectedId, onSelect, onCreate,
    onRename, onPin, onDelete, onBatchDelete,
    canWrite, canDelete,
    activeTasks = [], knownConversations
}) {
    const t = useT();
    const list = items;
    const groupContentId = useId();
    const filterProjectLabelId = useId();
    const [editingId, setEditingId] = useState('');
    const [editingTitle, setEditingTitle] = useState('');
    const [batchMode, setBatchMode] = useState(false);
    const [selectedIds, setSelectedIds] = useState([]);
    const [seen, setSeen] = useState(readSeen);
    const [seenAt, setSeenAt] = useState(readSeenAt);
    const allSelected = list.length > 0 && list.every(item => selectedIds.includes(item.id));
    const partiallySelected = !allSelected && list.some(item => selectedIds.includes(item.id));

    const runningSet = useMemo(() => {
        const set = new Set();
        (Array.isArray(activeTasks) ? activeTasks : []).forEach(task => {
            const id = String(task?.conversationId || '').trim();
            if (!id) return;
            if (!FINAL_TASK_STATUSES.has(String(task?.status || '').toLowerCase())) set.add(id);
        });
        return set;
    }, [activeTasks]);

    // 首次使用打基线，避免历史会话全标未读
    useEffect(() => {
        if (!list.length) return;
        if (readSeenAt()) return;
        const now = new Date().toISOString();
        try { localStorage.setItem(SEEN_AT_KEY, now); } catch (error) { /* 忽略 */ }
        setSeenAt(now);
        const seed = {};
        list.forEach(item => {
            if (item?.id) seed[item.id] = item.updatedAt || item.createdAt || now;
        });
        writeSeen(seed);
        setSeen(seed);
    }, [list]);

    // 打开某个会话即标记为已读
    useEffect(() => {
        if (!selectedId) return;
        const current = list.find(item => item.id === selectedId) || knownConversations?.get?.(selectedId);
        const at = current?.updatedAt || current?.createdAt || '';
        const now = new Date().toISOString();
        const stamp = at && new Date(at).getTime() > new Date(now).getTime() ? at : now;
        const stored = readSeen();
        if (stored[selectedId] === stamp) return;
        const next = { ...stored, [selectedId]: stamp };
        writeSeen(next);
        setSeen(next);
    }, [knownConversations, list, selectedId]);

    const groupStats = useMemo(() => {
        const stats = new Map();
        const visitEntry = (id, meta) => {
            if (!id) return;
            const key = meta?.projectId || '__unassigned__';
            const entry = stats.get(key) || { running: 0, unread: 0 };
            const running = runningSet.has(id);
            if (running) entry.running += 1;
            const last = seen[id] || seenAt;
            const newer = Boolean(last && meta?.updatedAt && new Date(meta.updatedAt).getTime() > new Date(last).getTime());
            if (id !== selectedId && (running || newer)) entry.unread += 1;
            stats.set(key, entry);
        };
        if (knownConversations?.forEach) {
            knownConversations.forEach((meta, id) => visitEntry(id, meta));
        } else {
            list.forEach(item => visitEntry(item?.id, item));
        }
        // 运行中的后台会话若尚未出现在当前分页，仍归入已知项目或默认组提示
        runningSet.forEach(id => {
            if (knownConversations?.has?.(id)) return;
            const entry = stats.get('__unassigned__') || { running: 0, unread: 0 };
            entry.running += 1;
            if (id !== selectedId) entry.unread += 1;
            stats.set('__unassigned__', entry);
        });
        return stats;
    }, [knownConversations, list, runningSet, seen, seenAt, selectedId]);

    useEffect(() => {
        setSelectedIds([]);
        setBatchMode(false);
    }, [page, projectId, search, expandedGroup]);

    const projectOptions = useMemo(() => ([
        { value: '', label: t('chat.filterAllProjects', null, '全部项目') },
        ...(Array.isArray(projects) ? projects : []).map(project => ({
            value: project.id,
            label: formatProjectOptionLabel(project, t)
        }))
    ]), [projects, t]);

    const toggleSelect = (id, checked) => {
        setSelectedIds(prev => (checked ? [...new Set([...prev, id])] : prev.filter(item => item !== id)));
    };

    const startEdit = item => {
        setEditingId(item.id);
        setEditingTitle(String(item.title || ''));
    };

    const commitEdit = () => {
        const id = editingId;
        const title = editingTitle.trim();
        setEditingId('');
        if (!id || !title) return;
        onRename(id, title);
    };

    const groupContents = (
        <>
            {loading && !list.length && <Skeleton placeholder={<Skeleton.Paragraph rows={6} />} loading />}
            {!loading && !error && !list.length && (
                <Empty
                    title={t('chat.noHistoryConversations', null, '暂无历史对话')}
                    description={null}
                    className="chat-sidebar-empty"
                />
            )}
            <List
                dataSource={list}
                split={false}
                renderItem={item => (
                    <ConversationRow
                        key={item.id}
                        item={item}
                        active={item.id === selectedId}
                        running={runningSet.has(item.id)}
                        unread={isUnreadRow(item, item.id === selectedId, runningSet.has(item.id), seen, seenAt)}
                        editing={editingId === item.id}
                        editingTitle={editingTitle}
                        onStartEdit={startEdit}
                        onEditingTitle={setEditingTitle}
                        onCommitEdit={commitEdit}
                        onCancelEdit={() => setEditingId('')}
                        onSelect={onSelect}
                        onPin={onPin}
                        onDelete={onDelete}
                        canWrite={canWrite}
                        canDelete={canDelete}
                        batchMode={batchMode}
                        selected={selectedIds.includes(item.id)}
                        onToggleSelect={toggleSelect}
                    />
                )}
            />
        </>
    );

    return (
        <div className="chat-sidebar-inner">
            <div className="chat-sidebar-head">
                <Text strong className="chat-sidebar-title">{t('chat.conversations', null, '会话')}</Text>
                <Button icon={<IconPlus />} theme="borderless" className="chat-new-chat" onClick={onCreate} disabled={!canWrite}>
                    {t('chat.newChat', null, '新建对话')}
                </Button>
            </div>
            <div className="chat-sidebar-filters">
                <Input
                    prefix={<IconSearch />}
                    aria-label={t('chat.searchHistory', null, '搜索历史对话')}
                    placeholder={t('chat.searchHistory', null, '搜索历史对话')}
                    value={search}
                    onChange={onSearch}
                    showClear
                />
                <span id={filterProjectLabelId} hidden>{t('chat.filterByProject', null, '按项目过滤')}</span>
                <Select
                    value={projectId}
                    optionList={projectOptions}
                    onChange={onProjectChange}
                    className="chat-sidebar-project"
                    aria-labelledby={filterProjectLabelId}
                    placeholder={t('chat.filterByProject', null, '按项目过滤')}
                />
            </div>
            <div className="chat-sidebar-tools">
                <Text type="tertiary" size="small">{t('chat.recentConversations', null, '最近对话')} · {groups.reduce((total, group) => total + group.total, 0)}</Text>
                <div className="chat-sidebar-tools-actions">
                    {canDelete && list.length > 0 && (
                        <Button
                            size="small"
                            theme={batchMode ? 'solid' : 'borderless'}
                            onClick={() => {
                                setBatchMode(!batchMode);
                                setSelectedIds([]);
                            }}
                        >
                            {batchMode ? t('common.cancel', null, '取消') : t('chat.batchManage', null, '批量管理')}
                        </Button>
                    )}
                    <Button
                        size="small"
                        theme="borderless"
                        aria-label={t('chat.refreshConversationList', null, '刷新会话列表')}
                        title={t('chat.refreshConversationList', null, '刷新会话列表')}
                        icon={<IconRefresh />}
                        onClick={onRetry}
                    />
                </div>
            </div>
            {batchMode && (
                <div className="chat-batch-bar">
                    <Checkbox
                        className="chat-batch-select-all"
                        checked={allSelected}
                        indeterminate={partiallySelected}
                        disabled={loading || !list.length}
                        onChange={event => setSelectedIds(event.target.checked ? list.map(item => item.id) : [])}
                    >
                        {t('chat.selectPage', null, '全选本页')}
                    </Checkbox>
                    <Text size="small">{t('chat.selectedCount', null, '已选')} {selectedIds.length}</Text>
                    <Button
                        size="small"
                        type="danger"
                        disabled={!selectedIds.length}
                        onClick={async () => {
                            await onBatchDelete(selectedIds);
                            setSelectedIds([]);
                            setBatchMode(false);
                        }}
                    >
                        {t('chat.batchDelete', null, '批量删除')}
                    </Button>
                </div>
            )}
            <div className="chat-conv-list">
                <ErrorBanner error={error} onRetry={onRetry} />
                {!groups.length && !loading && !error && (
                    <Empty title={t('chat.noHistoryConversations', null, '暂无历史对话')} description={null} className="chat-sidebar-empty" />
                )}
                {groups.map(group => {
                    const expanded = group.id === expandedGroup;
                    const contentId = groupContentId + '-' + group.id;
                    return (
                        <div className="chat-conv-group" key={group.id}>
                            <button
                                type="button"
                                className="chat-conv-group-toggle"
                                aria-expanded={expanded}
                                aria-controls={contentId}
                                title={group.projectId ? group.title + ' · ' + group.projectId : group.title}
                                onClick={() => onToggleGroup(group.id)}
                            >
                                <IconFolder aria-hidden="true" />
                                <span className="chat-conv-group-name">{group.title}</span>
                                {(() => {
                                    const stat = groupStats.get(group.projectId || '__unassigned__');
                                    if (!stat || (!stat.running && !stat.unread)) return null;
                                    const unreadOnly = Math.max(0, stat.unread - stat.running);
                                    const summary = [
                                        stat.running > 0 ? `${t('chat.runningShort', null, '运行中')} ${stat.running}` : '',
                                        unreadOnly > 0 ? `${t('chat.unreadShort', null, '未读')} ${unreadOnly}` : ''
                                    ].filter(Boolean).join(' · ');
                                    return (
                                        <span className="chat-conv-badges chat-conv-badges--group" aria-hidden="true" title={summary}>
                                            {stat.running > 0 && (
                                                <span className="chat-conv-group-pill chat-conv-group-pill--running">{stat.running}</span>
                                            )}
                                            {unreadOnly > 0 && (
                                                <span className="chat-conv-group-pill chat-conv-group-pill--unread">{unreadOnly}</span>
                                            )}
                                        </span>
                                    );
                                })()}
                                <span className="chat-conv-group-count">{group.total}</span>
                                <IconChevronDown aria-hidden="true" className="chat-conv-group-chevron" />
                            </button>
                            <div id={contentId} className="chat-conv-group-content" hidden={!expanded}>
                                {expanded && groupContents}
                            </div>
                        </div>
                    );
                })}
            </div>
            {expandedGroup && groupTotal > pageSize && (
                <div className="chat-sidebar-pager">
                    <Pagination
                        size="small"
                        total={groupTotal}
                        pageSize={pageSize}
                        currentPage={page}
                        onPageChange={onPageChange}
                        showSizeChanger={false}
                    />
                </div>
            )}
        </div>
    );
}
