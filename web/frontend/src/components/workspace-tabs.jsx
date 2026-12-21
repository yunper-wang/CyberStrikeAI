/**
 * 统一工作台标签页：规范路由只接受 ?tab=。
 */
import { Suspense } from 'react';
import { useNavigate, useSearchParams } from 'react-router-dom';
import { Spin, Tabs } from '@douyinfe/semi-ui';
import { useT } from '../lib/i18n';
import './workspace-tabs.css';

export default function WorkspaceTabs({ basePath, items, defaultKey }) {
    const t = useT();
    const navigate = useNavigate();
    const [params] = useSearchParams();
    const requested = params.get('tab');
    const activeKey = items.some(item => item.key === requested)
        ? requested
        : defaultKey;
    const active = items.find(item => item.key === activeKey) || items[0];

    const change = key => {
        const next = new URLSearchParams(params);
        next.set('tab', key);
        navigate(`/${basePath}?${next.toString()}`);
    };

    return (
        <div className="cs-workspace">
            <Tabs
                type="button"
                activeKey={active?.key}
                onChange={change}
                lazyRender
                tabPaneMotion={false}
                className="cs-workspace-tabs"
            >
                {items.map(item => (
                    <Tabs.TabPane
                        key={item.key}
                        itemKey={item.key}
                        tab={t(item.i18n, null, item.fallback)}
                    >
                        {active?.key === item.key && (
                            <Suspense fallback={<div className="cs-page-loading"><Spin size="large" /></div>}>
                                <item.Component />
                            </Suspense>
                        )}
                    </Tabs.TabPane>
                ))}
            </Tabs>
        </div>
    );
}
