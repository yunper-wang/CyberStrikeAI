/**
 * 安全防护工作台：人机协同与工具调用拦截统一入口。
 */
import { lazy } from 'react';
import { useAuth } from '../../lib/auth';
import WorkspaceTabs from '../../components/workspace-tabs';

const HitlPage = lazy(() => import('../hitl'));
const ToolGuardPage = lazy(() => import('../tool-guard'));

const ITEMS = [
    { key: 'hitl', i18n: 'nav.hitl', fallback: '人机协同', Component: HitlPage, permission: 'hitl:read' },
    { key: 'tool-guard', i18n: 'nav.toolGuard', fallback: '调用拦截', Component: ToolGuardPage, permission: 'config:read' }
];

export default function SecurityWorkspacePage() {
    const { hasPermission } = useAuth();
    const items = ITEMS.filter(item => !item.permission || hasPermission(item.permission));
    return <WorkspaceTabs basePath="security" items={items} defaultKey="hitl" />;
}
