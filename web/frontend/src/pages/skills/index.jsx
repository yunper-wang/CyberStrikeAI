/**
 * 技能工作台：技能状态与技能目录共用同一入口。
 */
import { lazy } from 'react';
import WorkspaceTabs from '../../components/workspace-tabs';

const SkillsMonitorPage = lazy(() => import('../skills-monitor'));
const SkillsManagementPage = lazy(() => import('../skills-management'));

const ITEMS = [
    { key: 'monitor', i18n: 'nav.skillsMonitor', fallback: '技能状态', Component: SkillsMonitorPage },
    { key: 'management', i18n: 'nav.skillsManagement', fallback: '技能管理', Component: SkillsManagementPage }
];

export default function SkillsWorkspacePage() {
    return <WorkspaceTabs basePath="skills" items={ITEMS} defaultKey="monitor" />;
}
