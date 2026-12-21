/**
 * 智能体工作台：目录管理与运行任务验收共用同一入口。
 */
import { lazy } from 'react';
import { useAuth } from '../../lib/auth';
import WorkspaceTabs from '../../components/workspace-tabs';

const AgentsManagementPage = lazy(() => import('../agents-management'));
const RuntimeMissionsPage = lazy(() => import('../runtime-missions'));

const ITEMS = [
    { key: 'catalog', i18n: 'nav.agentsManagement', fallback: '智能体管理', Component: AgentsManagementPage },
    { key: 'missions', i18n: 'nav.runtimeMissions', fallback: '任务验收', Component: RuntimeMissionsPage, permission: 'agent:execute' }
];

export default function AgentsWorkspacePage() {
    const { hasPermission } = useAuth();
    const items = ITEMS.filter(item => !item.permission || hasPermission(item.permission));
    return <WorkspaceTabs basePath="agents" items={items} defaultKey="catalog" />;
}
