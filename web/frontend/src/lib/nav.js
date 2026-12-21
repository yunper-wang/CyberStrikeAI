/**
 * 导航配置：id 即路由段（#/<id>），与后端页面和权限键保持一致。
 */
import {
    IconApps, IconArticle, IconBolt, IconBook, IconBranch, IconBriefcase, IconCheckList,
    IconComment, IconFlag, IconFolder, IconHome, IconLock, IconPuzzle,
    IconServer, IconSetting, IconShield, IconTerminal, IconUser, IconUserGroup
} from '@douyinfe/semi-icons';

export const NAV_TREE = [
    { id: 'dashboard', i18n: 'nav.dashboard', fallback: '仪表盘', icon: IconHome },
    { id: 'chat', i18n: 'nav.chat', fallback: '对话', icon: IconComment },
    { id: 'deep-assessments', i18n: 'nav.deepAssessments', fallback: '深度测评', icon: IconArticle },
    { id: 'security', i18n: 'nav.security', fallback: '安全防护', icon: IconShield, anyPermission: ['hitl:read', 'config:read'] },
    { id: 'projects', i18n: 'nav.projects', fallback: '项目管理', icon: IconBriefcase },
    { id: 'assets', i18n: 'nav.assets', fallback: '资产管理', icon: IconFlag, anyPermission: ['asset:read', 'fofa:execute', 'mcp:read'] },
    { id: 'vulnerabilities', i18n: 'nav.vulnerabilities', fallback: '漏洞管理', icon: IconShield },
    { id: 'tasks', i18n: 'nav.tasks', fallback: '任务管理', icon: IconCheckList },
    { id: 'workflows', i18n: 'nav.workflows', fallback: '工作流', icon: IconBranch },
    { id: 'webshell', i18n: 'nav.webshell', fallback: 'WebShell管理', icon: IconTerminal },
    { id: 'c2', i18n: 'nav.c2', fallback: 'C2', icon: IconBolt },
    { id: 'chat-files', i18n: 'nav.chatFiles', fallback: '文件管理', icon: IconFolder },
    { id: 'plugin-hub', i18n: 'nav.pluginHub', fallback: '能力平台', icon: IconApps, permission: 'plugins:read' },
    { id: 'mcp', i18n: 'nav.mcp', fallback: 'MCP', icon: IconServer },
    { id: 'knowledge', i18n: 'nav.knowledge', fallback: '知识', icon: IconBook },
    { id: 'skills', i18n: 'nav.skills', fallback: '技能', icon: IconPuzzle },
    { id: 'agents', i18n: 'nav.agents', fallback: '智能体', icon: IconUserGroup },
    { id: 'roles-management', i18n: 'nav.rolesManagement', fallback: '角色管理', icon: IconUser },
    { id: 'platform-rbac', i18n: 'nav.platformRbac', fallback: '平台权限', icon: IconLock },
    { id: 'settings', i18n: 'nav.settings', fallback: '系统设置', icon: IconSetting },
    { id: 'api-docs', i18n: 'apiDocs.title', fallback: 'API 文档', icon: IconArticle }
];

export const NAV_SECTIONS = [
    { id: 'workspace', i18n: 'navGroups.workbench', fallback: '工作台', pages: ['dashboard', 'chat', 'deep-assessments', 'security'] },
    { id: 'operations', i18n: 'navGroups.operations', fallback: '安全作业', pages: ['projects', 'assets', 'vulnerabilities', 'tasks', 'workflows', 'webshell', 'c2', 'chat-files'] },
    { id: 'capabilities', i18n: 'navGroups.capabilities', fallback: '能力中心', pages: ['plugin-hub', 'mcp', 'knowledge', 'skills', 'agents', 'roles-management'] },
    { id: 'platform', i18n: 'navGroups.administration', fallback: '平台管理', pages: ['platform-rbac', 'settings', 'api-docs'] }
];

/** 扁平页面列表，用于标题解析和导航高亮。 */
export const NAV_PAGES = NAV_TREE;

export function findPage(id) {
    return NAV_PAGES.find(item => item.id === id) || NAV_TREE.find(item => item.id === id) || null;
}
