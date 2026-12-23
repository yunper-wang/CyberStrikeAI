import { useCallback, useEffect, useMemo, useState } from 'react';

/**
 * 自实现 hash 路由（无 react-router）：单段 `#/<pageId>?query`，
 * 与旧深链接兼容（chat?conversation=、assets?tab= 等 query 全量透传）。
 */

export const NAV_GROUPS = [
  { id: 'workbench', label: '工作台', pages: ['dashboard', 'chat', 'deep-assessments', 'security'] },
  { id: 'operations', label: '安全作业', pages: ['projects', 'assets', 'vulnerabilities', 'tasks', 'workflows', 'webshell', 'c2', 'chat-files'] },
  { id: 'capabilities', label: '能力中心', pages: ['plugin-hub', 'mcp', 'knowledge', 'skills', 'agents', 'roles-management'] },
  { id: 'platform', label: '平台管理', pages: ['platform-rbac', 'settings', 'api-docs'] }
];

/**
 * 21 页注册表：id 即路由段。anyPermission 为页面级守卫（与旧契约一致，
 * 21 页均有守卫，无权限显示 403 且导航过滤（BUG-09））。
 * icon 为 components/icons.jsx 中的图标名。
 */
export const PAGES = [
  { id: 'dashboard', label: '仪表盘', icon: 'home', anyPermission: ['dashboard:read'], anyPermission: ['dashboard:read'] },
  { id: 'chat', label: '对话', icon: 'chat', anyPermission: ['chat:read'], anyPermission: ['chat:read'] },
  { id: 'deep-assessments', label: '深度测评', icon: 'target', anyPermission: ['assessments:read'], anyPermission: ['assessments:read'] },
  { id: 'security', label: '安全防护', icon: 'shield', anyPermission: ['hitl:read', 'config:read'] },
  { id: 'projects', label: '项目管理', icon: 'briefcase', anyPermission: ['project:read'], anyPermission: ['project:read'] },
  { id: 'assets', label: '资产管理', icon: 'flag', anyPermission: ['asset:read', 'fofa:execute', 'mcp:read'] },
  { id: 'vulnerabilities', label: '漏洞管理', icon: 'bug', anyPermission: ['vulnerability:read'], anyPermission: ['vulnerability:read'] },
  { id: 'tasks', label: '任务管理', icon: 'checklist', anyPermission: ['tasks:read'], anyPermission: ['tasks:read'] },
  { id: 'workflows', label: '工作流', icon: 'branch', anyPermission: ['workflow:read'], anyPermission: ['workflow:read'] },
  { id: 'webshell', label: 'WebShell 管理', icon: 'terminal', anyPermission: ['webshell:read'], anyPermission: ['webshell:read'] },
  { id: 'c2', label: 'C2', icon: 'bolt', anyPermission: ['c2:read'], anyPermission: ['c2:read'] },
  { id: 'chat-files', label: '文件管理', icon: 'folder', anyPermission: ['files:read'], anyPermission: ['files:read'] },
  { id: 'plugin-hub', label: '能力平台', icon: 'grid', anyPermission: ['plugins:read'] },
  { id: 'mcp', label: 'MCP', icon: 'server', anyPermission: ['mcp:read'], anyPermission: ['mcp:read'] },
  { id: 'knowledge', label: '知识', icon: 'book', anyPermission: ['knowledge:read'], anyPermission: ['knowledge:read'] },
  { id: 'skills', label: '技能', icon: 'puzzle', anyPermission: ['skills:read'], anyPermission: ['skills:read'] },
  { id: 'agents', label: '智能体', icon: 'users', anyPermission: ['agents:read'], anyPermission: ['agents:read'] },
  { id: 'roles-management', label: '角色管理', icon: 'user', anyPermission: ['roles:read'], anyPermission: ['roles:read'] },
  { id: 'platform-rbac', label: '平台权限', icon: 'lock', anyPermission: ['rbac:read'], anyPermission: ['rbac:read'] },
  { id: 'settings', label: '系统设置', icon: 'settings', anyPermission: ['config:read'], anyPermission: ['config:read'] },
  { id: 'api-docs', label: 'API 文档', icon: 'doc', anyPermission: ['openapi:read'] }
];

const PAGE_MAP = new Map(PAGES.map(p => [p.id, p]));
export function findPage(id) { return PAGE_MAP.get(id) || null; }

/** 解析 location.hash → { pageId, query: URLSearchParams, raw }；空 hash 归 dashboard。 */
export function parseHash(hash = window.location.hash) {
  const raw = hash.replace(/^#/, '');
  const [pathPart, queryPart = ''] = raw.split('?');
  const pageId = pathPart.replace(/^\//, '').split('/')[0] || 'dashboard';
  return { pageId, query: new URLSearchParams(queryPart), raw };
}

/** 跳转：navigate('assets', {tab:'library'})；replace=true 时不留历史记录。 */
export function navigate(pageId, query, { replace = false } = {}) {
  const params = new URLSearchParams();
  if (query) {
    for (const [k, v] of Object.entries(query)) {
      if (v !== undefined && v !== null && v !== '') params.set(k, v);
    }
  }
  const qs = params.toString();
  const target = `#/${pageId}${qs ? `?${qs}` : ''}`;
  if (replace) window.history.replaceState(null, '', target);
  else window.location.hash = target;
  if (replace) window.dispatchEvent(new HashChangeEvent('hashchange'));
}

/** 合并更新当前 query（保留其余参数，如合并页 tab 切换）；值为 null/'' 时删除该键。 */
export function patchQuery(patch, { replace = false } = {}) {
  const { pageId, query } = parseHash();
  for (const [k, v] of Object.entries(patch)) {
    if (v === undefined || v === null || v === '') query.delete(k);
    else query.set(k, v);
  }
  const qs = query.toString();
  const target = `#/${pageId}${qs ? `?${qs}` : ''}`;
  if (replace) {
    window.history.replaceState(null, '', target);
    window.dispatchEvent(new HashChangeEvent('hashchange'));
  } else {
    window.location.hash = target;
  }
}

/** 当前路由 hook：hash 变化时重渲染。 */
export function useRoute() {
  const [route, setRoute] = useState(() => parseHash());
  useEffect(() => {
    const onChange = () => setRoute(parseHash());
    window.addEventListener('hashchange', onChange);
    return () => window.removeEventListener('hashchange', onChange);
  }, []);
  return route;
}

/** 当前 query 的普通对象视图 + patch 方法。 */
export function useQuery() {
  const { query } = useRoute();
  const obj = useMemo(() => Object.fromEntries(query.entries()), [query]);
  const patch = useCallback((p, opts) => patchQuery(p, opts), []);
  return [obj, patch];
}
