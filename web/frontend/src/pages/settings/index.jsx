import { useEffect, useRef, useState } from 'react';
import { useQuery } from '../../lib/router.js';
import { Card, Confirm, PageHeader } from '../../components/ui.jsx';
import { settingsDirtyLabels } from './helpers.jsx';
import { BasicSection, ModelsSection } from './basic-models.jsx';
import {
  BackupSection, KnowledgeConfigSection, OperationsSection, WebSearchSection
} from './config-sections.jsx';
import {
  AlertsSection, AppearanceSection, StorageSection, TokenUsageSection
} from './system-sections.jsx';
import { UpdateSection } from './update-section.jsx';
import { AuditSection } from './audit-section.jsx';
import '../pages-b.css';

/**
 * 系统设置：左侧分区导航 + ?section= 深链接。
 * 分区顺序与旧页面一致；每个分区独立加载与报错。
 */

const SECTIONS = [
  { id: 'basic', label: '基础配置', hint: '概览与 YAML' },
  { id: 'models', label: '模型与工具', hint: '通道 / 视觉 / 工具' },
  { id: 'web-search', label: '联网搜索', hint: '搜索服务商' },
  { id: 'operations', label: '全局能力', hint: '证据与沙箱' },
  { id: 'backup', label: '备份迁移', hint: '加密导出校验' },
  { id: 'knowledge', label: '知识库', hint: '嵌入与检索' },
  { id: 'token-usage', label: 'Token 用量', hint: '全局与会话' },
  { id: 'storage', label: '存储清理', hint: '占用与策略' },
  { id: 'update', label: '更新状态', hint: '检查与回滚' },
  { id: 'audit', label: '审计日志', hint: '筛选与导出' },
  { id: 'alerts', label: '机器人告警', hint: '绑定与订阅' },
  { id: 'appearance', label: '外观', hint: '主题与语言' }
];

export default function SettingsPage() {
  const [query, patchQuery] = useQuery();
  const section = SECTIONS.some(item => item.id === query.section)
    ? query.section : 'basic';

  const [pendingNav, setPendingNav] = useState(null); // {next, extra, labels}
  // BUG-27 侧栏导航/后退离开设置页时拦截脏修改
  const settingsHashRef = useRef(window.location.hash);
  useEffect(() => {
    const onHash = () => {
      const labels = settingsDirtyLabels();
      const leaving = !window.location.hash.startsWith('#/settings');
      if (labels.length && leaving) {
        if (!window.confirm(`${labels.join('、')}有未保存的修改，离开将丢失。确定离开吗？`)) {
          window.history.replaceState(null, '', settingsHashRef.current);
          window.dispatchEvent(new HashChangeEvent('hashchange'));
          return;
        }
      }
      settingsHashRef.current = window.location.hash;
    };
    window.addEventListener('hashchange', onHash);
    return () => window.removeEventListener('hashchange', onHash);
  }, []);
  const go = (next, extra = {}) => {
    if (next !== section) {
      const labels = settingsDirtyLabels();
      if (labels.length) { setPendingNav({ next, extra, labels }); return; }
    }
    patchQuery({ section: next, focus: null, ...extra });
  };

  return (
    <div className="pgb pgb-settings">
      <PageHeader
        title="系统设置"
        description="模型通道、工具、知识库、存储、更新、审计与外观分区管理"
      />
      <div className="settings-layout" style={{
        display: 'grid', gridTemplateColumns: 'minmax(170px, 220px) minmax(0, 1fr)',
        gap: 40, alignItems: 'start'
      }}>
        <Card pad className="settings-nav-card" style={{ position: 'sticky', top: 'calc(var(--topbar-h, 54px) + 12px)', maxHeight: 'calc(100vh - var(--topbar-h, 54px) - 24px)', overflowY: 'auto' }}>
          <nav aria-label="设置分区" style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            {SECTIONS.map(item => {
              const active = item.id === section;
              return (
                <button key={item.id} type="button" onClick={() => go(item.id)}
                  aria-current={active ? 'page' : undefined}
                  className={`settings-nav-item${active ? ' active' : ''}`}>
                  <span className="nav-label">
                    <span className="nav-dot" aria-hidden="true"
                      style={{ display: 'inline-block', width: 14, visibility: active ? 'visible' : 'hidden' }}>●</span>
                    {item.label}
                  </span>
                  <span className="muted small">{item.hint}</span>
                </button>
              );
            })}
          </nav>
        </Card>

        <div style={{ minWidth: 0 }}>
          {section === 'basic' ? (
            <BasicSection onNavigate={(next, extra) => go(next, extra)} />
          ) : null}
          {section === 'models' ? <ModelsSection focus={query.focus} /> : null}
          {section === 'web-search' ? <WebSearchSection /> : null}
          {section === 'operations' ? <OperationsSection /> : null}
          {section === 'backup' ? <BackupSection /> : null}
          {section === 'knowledge' ? <KnowledgeConfigSection /> : null}
          {section === 'token-usage' ? <TokenUsageSection /> : null}
          {section === 'storage' ? <StorageSection /> : null}
          {section === 'update' ? <UpdateSection /> : null}
          {section === 'audit' ? <AuditSection /> : null}
          {section === 'alerts' ? <AlertsSection /> : null}
          {section === 'appearance' ? <AppearanceSection /> : null}
        </div>
      </div>
      <Confirm open={Boolean(pendingNav)} danger title="放弃未保存的修改？"
        message={pendingNav
          ? `${pendingNav.labels.join('、')}有未保存的修改，切换分区将丢失这些修改。确定切换吗？`
          : ''}
        confirmLabel="放弃修改并切换"
        onCancel={() => setPendingNav(null)}
        onConfirm={() => {
          const { next, extra } = pendingNav;
          setPendingNav(null);
          patchQuery({ section: next, focus: null, ...extra });
        }} />
      <style>{`
        @media (max-width: 760px) {
          .settings-layout { grid-template-columns: minmax(0, 1fr) !important; }
          .settings-layout > :first-child { position: static !important; max-height: none !important; overflow: visible !important; }
          .settings-layout nav { flex-direction: row !important; flex-wrap: nowrap; overflow-x: auto; padding-bottom: 4px; scrollbar-width: thin; }
          .settings-layout nav button { width: auto !important; flex: none; white-space: nowrap; }
          .settings-layout nav button .muted { display: none; }
        }
      `}</style>
    </div>
  );
}
