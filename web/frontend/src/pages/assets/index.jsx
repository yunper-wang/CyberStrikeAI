/**
 * 资产工作台：概览、资产库、信息收集与 ASM 扫描统一入口。
 */
import { lazy } from 'react';
import { useAuth } from '../../lib/auth';
import WorkspaceTabs from '../../components/workspace-tabs';

const AssetOverviewPage = lazy(() => import('../asset-overview'));
const AssetLibraryPage = lazy(() => import('../asset-library'));
const InfoCollectPage = lazy(() => import('../info-collect'));
const AsmScanPage = lazy(() => import('../asm-scan'));

const ITEMS = [
    { key: 'overview', i18n: 'nav.assetOverview', fallback: '资产概览', Component: AssetOverviewPage },
    { key: 'library', i18n: 'nav.assetLibrary', fallback: '资产库', Component: AssetLibraryPage },
    { key: 'collection', i18n: 'nav.infoCollect', fallback: '信息收集', Component: InfoCollectPage, permission: 'fofa:execute' },
    { key: 'asm', i18n: 'nav.asmScan', fallback: 'ASM 扫描', Component: AsmScanPage, permission: 'mcp:read' }
];

export default function AssetsWorkspacePage() {
    const { hasPermission } = useAuth();
    const items = ITEMS.filter(item => !item.permission || hasPermission(item.permission));
    return <WorkspaceTabs basePath="assets" items={items} defaultKey="library" />;
}
