import { useState } from 'react';
import { Button, SideSheet, Space, Tag, Typography } from '@douyinfe/semi-ui';
import { IconArticle, IconFolder, IconMenu, IconRefresh } from '@douyinfe/semi-icons';
import { useAuth } from '../../lib/auth';
import { useT } from '../../lib/i18n';
import { EvidencePanel } from '../evidence';

const { Text, Title } = Typography;

const MODE_TAG = {
    single: { key: 'chat.agentModeRuntimeSingle', label: '单代理', color: 'blue' },
    deep: { key: 'chat.agentModeDeep', label: 'Deep', color: 'purple' },
    plan_execute: { key: 'chat.agentModePlanExecuteLabel', label: 'Plan-Execute', color: 'orange' },
    supervisor: { key: 'chat.agentModeSupervisorLabel', label: 'Supervisor', color: 'green' }
};

export default function ChatHeader({
    conversation, mode, hitlCount, conversationId, narrow, onToggleSidebar, onRefresh, projectName
}) {
    const t = useT();
    const { hasPermission } = useAuth();
    const [evidenceOpen, setEvidenceOpen] = useState(false);
    const modeTag = MODE_TAG[mode] || MODE_TAG.single;
    const title = conversation?.title || t('chat.newChat', null, '新对话');

    return (
        <header className="chat-header">
            <div className="chat-header-main">
                <div className="chat-header-heading">
                    <div className="chat-header-path" title={`${projectName ? `${projectName} / ` : ''}${title}`}>
                        <IconFolder aria-hidden="true" className="chat-header-path-icon" />
                        {projectName && (
                            <>
                                <span className="chat-header-project">{projectName}</span>
                                <span className="chat-header-sep" aria-hidden="true">/</span>
                            </>
                        )}
                        <Title heading={3} className="chat-header-title chat-header-title-text" title={title}>{title}</Title>
                    </div>
                    <Space spacing={6} wrap className="chat-header-tags">
                        {conversation?.pinned && <Tag size="small" color="amber">{t('chat.pinned', null, '已置顶')}</Tag>}
                        <Tag size="small" color={modeTag.color}>{t(modeTag.key, null, modeTag.label)}</Tag>
                        {hitlCount > 0 && (
                            <Tag size="small" color="orange">
                                {t('chat.pendingApprovals', { count: hitlCount }, `待审批 ${hitlCount}`)}
                            </Tag>
                        )}
                    </Space>
                </div>
            </div>
            <Space spacing={8} wrap className="chat-header-actions">
                {narrow && (
                    <Button icon={<IconMenu />} onClick={onToggleSidebar}>
                        {t('chat.conversations', null, '会话')}
                    </Button>
                )}
                {conversationId && hasPermission('monitor:read') && (
                    <Button
                        theme="borderless"
                        type="tertiary"
                        icon={<IconArticle aria-hidden="true" />}
                        onClick={() => setEvidenceOpen(true)}
                    >
                        {t('evidence.conversationDrawerBtn', null, '会话证据')}
                    </Button>
                )}
                {conversationId && (
                    <Button
                        theme="borderless"
                        type="tertiary"
                        icon={<IconRefresh aria-hidden="true" />}
                        title={t('chat.refreshConversationHint', null, '重新读取会话列表、消息、待审批项和执行计划')}
                        onClick={onRefresh}
                    >
                        {t('chat.refreshConversation', null, '刷新对话')}
                    </Button>
                )}
            </Space>
            <SideSheet
                visible={evidenceOpen && Boolean(conversationId)}
                title={t('evidence.conversationDrawerTitle', null, '当前会话证据与诊断')}
                width="min(920px, 100vw)"
                onCancel={() => setEvidenceOpen(false)}
            >
                {evidenceOpen && conversationId && <EvidencePanel conversationId={conversationId} />}
            </SideSheet>
        </header>
    );
}
