import { Component, lazy, Suspense, useEffect } from 'react';
import { AuthProvider, useAuth } from './lib/auth.jsx';
import { findPage, navigate, useRoute } from './lib/router.js';
import AppLayout from './layout/AppLayout.jsx';
import LoginPage from './layout/LoginPage.jsx';
import { Button, SkeletonRows, ToastProvider } from './components/ui.jsx';
import { Icon } from './components/icons.jsx';

/** 21 页注册表（懒加载）；页面组替换各目录 index.jsx 即可，无需改此处。 */
const PAGE_COMPONENTS = {
  dashboard: lazy(() => import('./pages/dashboard/index.jsx')),
  chat: lazy(() => import('./pages/chat/index.jsx')),
  'deep-assessments': lazy(() => import('./pages/deep-assessments/index.jsx')),
  security: lazy(() => import('./pages/security/index.jsx')),
  projects: lazy(() => import('./pages/projects/index.jsx')),
  assets: lazy(() => import('./pages/assets/index.jsx')),
  vulnerabilities: lazy(() => import('./pages/vulnerabilities/index.jsx')),
  tasks: lazy(() => import('./pages/tasks/index.jsx')),
  workflows: lazy(() => import('./pages/workflows/index.jsx')),
  webshell: lazy(() => import('./pages/webshell/index.jsx')),
  c2: lazy(() => import('./pages/c2/index.jsx')),
  'chat-files': lazy(() => import('./pages/chat-files/index.jsx')),
  'plugin-hub': lazy(() => import('./pages/plugin-hub/index.jsx')),
  mcp: lazy(() => import('./pages/mcp/index.jsx')),
  knowledge: lazy(() => import('./pages/knowledge/index.jsx')),
  skills: lazy(() => import('./pages/skills/index.jsx')),
  agents: lazy(() => import('./pages/agents/index.jsx')),
  'roles-management': lazy(() => import('./pages/roles-management/index.jsx')),
  'platform-rbac': lazy(() => import('./pages/platform-rbac/index.jsx')),
  settings: lazy(() => import('./pages/settings/index.jsx')),
  'api-docs': lazy(() => import('./pages/api-docs/index.jsx'))
};

class ErrorBoundary extends Component {
  constructor(props) {
    super(props);
    this.state = { error: null };
  }
  static getDerivedStateFromError(error) { return { error }; }
  componentDidUpdate(prev) {
    if (prev.resetKey !== this.props.resetKey && this.state.error) {
      this.setState({ error: null });
    }
  }
  render() {
    if (!this.state.error) return this.props.children;
    return (
      <div className="state-page">
        <span style={{ color: 'var(--danger)' }}><Icon name="alert" size={44} strokeWidth={1.4} /></span>
        <h2>页面出现异常</h2>
        <p className="mono">{String(this.state.error?.message || this.state.error)}</p>
        <Button icon="refresh" onClick={() => this.setState({ error: null })}>重新加载本页</Button>
      </div>
    );
  }
}

function StatePage({ code, title, description }) {
  return (
    <div className="state-page">
      <span className="state-code">{code}</span>
      <h2>{title}</h2>
      <p>{description}</p>
      <Button variant="primary" icon="home" onClick={() => navigate('dashboard')}>回到仪表盘</Button>
    </div>
  );
}

function Shell() {
  const { authenticated, checking, hasAnyPermission } = useAuth();
  const { pageId, raw } = useRoute();

  // 浏览器标题与面包屑/页面标题同源（router 注册表 label）
  useEffect(() => {
    const label = authenticated ? findPage(pageId)?.label : null;
    document.title = label ? `${label} · CyberStrikeAI` : 'CyberStrikeAI 安全作业平台';
  }, [authenticated, pageId]);

  if (checking) {
    return (
      <div className="state-page" aria-busy="true">
        <Icon name="refresh" size={30} className="spin" />
        <p>正在校验登录状态…</p>
      </div>
    );
  }
  if (!authenticated) return <LoginPage />;

  const page = findPage(pageId);
  const PageComponent = PAGE_COMPONENTS[pageId];
  let content;
  if (!page || !PageComponent) {
    content = <StatePage code="404" title="页面不存在" description="该地址没有对应的页面，请从左侧导航进入。" />;
  } else if (page.anyPermission && !hasAnyPermission(page.anyPermission)) {
    content = <StatePage code="403" title="无权访问" description="当前账号没有访问该页面的权限，请联系管理员开通。" />;
  } else {
    content = (
      <ErrorBoundary resetKey={raw}>
        <Suspense fallback={<SkeletonRows rows={8} />}>
          <PageComponent />
        </Suspense>
      </ErrorBoundary>
    );
  }
  return <AppLayout pageId={pageId}>{content}</AppLayout>;
}

export default function App() {
  return (
    <AuthProvider>
      <ToastProvider>
        <Shell />
      </ToastProvider>
    </AuthProvider>
  );
}
