/**
 * C2 统一工作台：监听器、会话、任务、载荷、事件和流量伪装共用一个入口。
 */
import { lazy } from 'react';
import WorkspaceTabs from '../../components/workspace-tabs';

const C2ListenersPage = lazy(() => import('../c2-listeners'));
const C2SessionsPage = lazy(() => import('../c2-sessions'));
const C2TasksPage = lazy(() => import('../c2-tasks'));
const C2PayloadsPage = lazy(() => import('../c2-payloads'));
const C2EventsPage = lazy(() => import('../c2-events'));
const C2ProfilesPage = lazy(() => import('../c2-profiles'));

const ITEMS = [
    { key: 'listeners', i18n: 'nav.c2Listeners', fallback: '监听器', Component: C2ListenersPage },
    { key: 'sessions', i18n: 'nav.c2Sessions', fallback: '会话', Component: C2SessionsPage },
    { key: 'tasks', i18n: 'nav.c2Tasks', fallback: '任务', Component: C2TasksPage },
    { key: 'payloads', i18n: 'nav.c2Payloads', fallback: '载荷', Component: C2PayloadsPage },
    { key: 'events', i18n: 'nav.c2Events', fallback: '事件', Component: C2EventsPage },
    { key: 'profiles', i18n: 'nav.c2Profiles', fallback: '流量伪装', Component: C2ProfilesPage }
];

export default function C2WorkspacePage() {
    return <WorkspaceTabs basePath="c2" items={ITEMS} defaultKey="listeners" />;
}
