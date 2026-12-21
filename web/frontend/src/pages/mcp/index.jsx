/**
 * MCP 工作台：状态监控、服务管理与证据诊断统一入口。
 */
import { lazy } from 'react';
import { useAuth } from '../../lib/auth';
import WorkspaceTabs from '../../components/workspace-tabs';

const McpMonitorPage = lazy(() => import('../mcp-monitor'));
const McpManagementPage = lazy(() => import('../mcp-management'));
const EvidencePage = lazy(() => import('../evidence'));

const ITEMS = [
    { key: 'monitor', i18n: 'nav.mcpMonitor', fallback: 'MCP状态监控', Component: McpMonitorPage },
    { key: 'management', i18n: 'nav.mcpManagement', fallback: 'MCP管理', Component: McpManagementPage },
    { key: 'evidence', i18n: 'nav.evidence', fallback: '证据与诊断', Component: EvidencePage, permission: 'monitor:read' }
];

export default function McpWorkspacePage() {
    const { hasPermission } = useAuth();
    const items = ITEMS.filter(item => !item.permission || hasPermission(item.permission));
    return <WorkspaceTabs basePath="mcp" items={items} defaultKey="monitor" />;
}
