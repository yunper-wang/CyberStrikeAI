/** 页面注册表：路由 id → 页面组件（按需加载）。 */
import { lazy } from 'react';

export const PAGES = {
    dashboard: lazy(() => import('./dashboard')),
    chat: lazy(() => import('./chat')),
    'deep-assessments': lazy(() => import('./deep-assessments')),
    security: lazy(() => import('./security')),
    projects: lazy(() => import('./projects')),
    assets: lazy(() => import('./assets')),
    vulnerabilities: lazy(() => import('./vulnerabilities')),
    tasks: lazy(() => import('./tasks')),
    workflows: lazy(() => import('./workflows')),
    webshell: lazy(() => import('./webshell')),
    c2: lazy(() => import('./c2')),
    'chat-files': lazy(() => import('./chat-files')),
    'plugin-hub': lazy(() => import('./plugin-hub')),
    mcp: lazy(() => import('./mcp')),
    knowledge: lazy(() => import('./knowledge')),
    skills: lazy(() => import('./skills')),
    agents: lazy(() => import('./agents')),
    'roles-management': lazy(() => import('./roles-management')),
    'platform-rbac': lazy(() => import('./platform-rbac')),
    settings: lazy(() => import('./settings')),
    'api-docs': lazy(() => import('./api-docs'))
};
