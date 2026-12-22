import { patchQuery, useQuery } from '../../lib/router.js';
import { useAuth } from '../../lib/auth.jsx';
import { Card, Empty, PageHeader, Tabs } from '../../components/ui.jsx';
import HitlPanel from './hitl.jsx';
import ToolGuardPanel from './toolguard.jsx';
import '../pages-b.css';

/**
 * 安全防护合并页（契约盘点 §4.3/§5）：tab=hitl（hitl:read）
 * / tool-guard（config:read）；无权限页签过滤，非法 tab 回落首个可见页签。
 * 页面级守卫由 App 按 hitl:read|config:read 处理。
 */
export default function SecurityPage() {
  const { hasPermission } = useAuth();
  const [query] = useQuery();
  const canHitl = hasPermission('hitl:read');
  const canToolGuard = hasPermission('config:read');
  const tabs = [
    ...(canHitl ? [{ key: 'hitl', label: '人工审核' }] : []),
    ...(canToolGuard ? [{ key: 'tool-guard', label: '工具防护' }] : [])
  ];
  const active = tabs.some(t => t.key === query.tab)
    ? query.tab : tabs[0]?.key;

  return (
    <div className="pgb pgb-security">
      <PageHeader title="安全防护"
        description="人工审核拦截敏感工具调用，工具防护按规则自动拦截危险调用。" />
      {tabs.length ? (
        <>
          <Tabs ariaLabel="安全防护页签" tabs={tabs} value={active}
            onChange={key => patchQuery({ tab: key })} />
          <div>
            {active === 'hitl'
              ? <HitlPanel canWrite={hasPermission('hitl:write')} query={query} />
              : <ToolGuardPanel />}
          </div>
        </>
      ) : (
        <Card pad>
          <Empty icon="lock" title="无权访问安全防护"
            description="当前账号没有人工审核（hitl:read）或工具防护（config:read）读取权限。" />
        </Card>
      )}
    </div>
  );
}
