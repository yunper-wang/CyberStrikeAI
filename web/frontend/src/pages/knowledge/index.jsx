/**
 * 知识工作台：知识库管理与检索历史共用同一入口。
 */
import { lazy } from 'react';
import WorkspaceTabs from '../../components/workspace-tabs';

const KnowledgeManagementPage = lazy(() => import('../knowledge-management'));
const KnowledgeRetrievalLogsPage = lazy(() => import('../knowledge-retrieval-logs'));

const ITEMS = [
    { key: 'management', i18n: 'nav.knowledgeManagement', fallback: '知识管理', Component: KnowledgeManagementPage },
    { key: 'retrieval-logs', i18n: 'nav.knowledgeRetrievalLogs', fallback: '检索历史', Component: KnowledgeRetrievalLogsPage }
];

export default function KnowledgeWorkspacePage() {
    return <WorkspaceTabs basePath="knowledge" items={ITEMS} defaultKey="management" />;
}
