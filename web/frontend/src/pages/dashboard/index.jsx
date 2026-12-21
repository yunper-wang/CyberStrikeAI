import { useMemo } from 'react';
import { useNavigate } from 'react-router-dom';
import { Banner, Button, Empty, List, Progress, Space, Tag, Typography } from '@douyinfe/semi-ui';
import {
    IconArrowRight, IconBolt, IconCheckCircleStroked, IconCheckList,
    IconComment, IconRefresh, IconShield, IconTerminal
} from '@douyinfe/semi-icons';
import { api } from '../../lib/http';
import { useI18n, useT } from '../../lib/i18n';
import { useInterval, useResource } from '../../components/hooks';
import { PageHeader, SectionCard, StatGrid, ErrorBanner, SeverityTag } from '../../components/ui';
import { formatDateTime, formatNumber, formatPercent } from '../../lib/format';
import VulnerabilityOverview, { asCount, displayCount, severityCount } from './vulnerability-overview';
import './page.css';

const { Text } = Typography;

async function safe(path, query) {
    try {
        return await api.get(path, query);
    } catch {
        return null;
    }
}

async function loadDashboard() {
    const [
        agentTasks, vulnStats, pendingVulnStats, vulnList, batchQueues, monitorStats, tokenUsage,
        hitlPending, projectSummary
    ] = await Promise.all([
        safe('/agent-loop/tasks'),
        safe('/vulnerabilities/stats'),
        safe('/vulnerabilities/stats', { status: 'open' }),
        safe('/vulnerabilities', { limit: 8, page: 1 }),
        safe('/batch-tasks', { status: 'running', limit: 1 }),
        safe('/monitor/stats', { top: 8 }),
        safe('/usage/tokens', { days: 7, limit: 20 }),
        safe('/hitl/pending', { pageSize: 1 }),
        safe('/projects/dashboard-summary', { fact_limit: 8 })
    ]);
    return dashboardSnapshot({
        agentTasks, vulnStats, pendingVulnStats, vulnList, batchQueues, monitorStats, tokenUsage,
        hitlPending, projectSummary
    });
}

async function loadCapabilities() {
    const [knowledgeStats, skillsStats, roles, agents, externalMcp, webshell, c2Listeners, c2Sessions, toolsConfig] = await Promise.all([
        safe('/knowledge/stats'),
        safe('/skills/stats'),
        safe('/roles'),
        safe('/multi-agent/markdown-agents'),
        safe('/external-mcp/stats'),
        safe('/webshell/connections'),
        safe('/c2/listeners'),
        safe('/c2/sessions', { limit: 200 }),
        safe('/config/tools', { page: 1, page_size: 1, include_external: false })
    ]);
    return dashboardSnapshot({ knowledgeStats, skillsStats, roles, agents, externalMcp, webshell, c2Listeners, c2Sessions, toolsConfig });
}

function dashboardSnapshot(sources) {
    return {
        ...sources,
        unavailableCount: Object.values(sources).filter(value => value == null).length,
        sourceCount: Object.keys(sources).length,
        loadedAt: new Date().toISOString()
    };
}

function getList(value, ...keys) {
    if (Array.isArray(value)) return value;
    for (const key of keys) {
        if (Array.isArray(value?.[key])) return value[key];
    }
    return null;
}

function countList(value, ...keys) {
    return getList(value, ...keys)?.length ?? null;
}

function DashboardEmpty({ loading, unavailable, title, description }) {
    const t = useT();
    return (
        <Empty
            className="dashboard-empty"
            title={loading ? t('dashboard.cards.loading') : unavailable ? t('dashboard.cards.unavailable') : title}
            description={loading ? t('dashboard.cards.wait') : unavailable ? t('dashboard.cards.failed') : description}
        />
    );
}

function RecentVulnerabilities({ data, loading, onOpen }) {
    const t = useT();
    const list = getList(data, 'vulnerabilities');
    return (
        <List
            className="dashboard-list dashboard-feed"
            loading={loading}
            dataSource={list || []}
            emptyContent={<DashboardEmpty loading={loading} unavailable={list === null} title={t('dashboard.cards.noIssues')} description={t('dashboard.cards.issuesHint')} />}
            renderItem={item => (
                <List.Item
                    key={item.id}
                    main={(
                        <div className="dashboard-record">
                            <Button theme="borderless" className="dashboard-record-link" onClick={() => onOpen(item.id)}>
                                {item.title || item.name || t('dashboard.cards.untitledIssue')}
                            </Button>
                            <Text type="tertiary" size="small" className="dashboard-meta">
                                {item.host || item.target || '—'} · {formatDateTime(item.created_at)}
                            </Text>
                        </div>
                    )}
                    extra={<SeverityTag severity={item.severity} />}
                />
            )}
        />
    );
}

function RecentFacts({ summary, loading, onOpen }) {
    const t = useT();
    const facts = getList(summary, 'recent_facts', 'facts');
    return (
        <List
            className="dashboard-list dashboard-feed dashboard-facts"
            split={false}
            loading={loading}
            dataSource={facts || []}
            emptyContent={<DashboardEmpty loading={loading} unavailable={facts === null} title={t('dashboard.cards.noFacts')} description={t('dashboard.cards.factsHint')} />}
            renderItem={(fact, index) => (
                <List.Item
                    key={fact.id || fact.key || fact.fact_key || index}
                    main={(
                        <div className="dashboard-record">
                            <Text strong className="dashboard-fact-title">{fact.title || fact.summary || fact.key || fact.fact_key || fact.subject || t('dashboard.cards.fact')}</Text>
                            <Text type="tertiary" size="small" className="dashboard-meta">
                                {fact.project_name || fact.projectName || fact.value || '—'}
                            </Text>
                        </div>
                    )}
                    extra={(
                        <Space spacing={8}>
                            {fact.status && <Tag size="small">{fact.status}</Tag>}
                            {fact.project_id && (
                                <Button theme="borderless" icon={<IconArrowRight />} aria-label={t('dashboard.cards.viewProject')} onClick={() => onOpen(fact.project_id)} />
                            )}
                        </Space>
                    )}
                />
            )}
        />
    );
}

export default function DashboardPage() {
    const { lang, t } = useI18n();
    const navigate = useNavigate();
    const { data, loading, error, reload: reloadDashboard } = useResource(loadDashboard, []);
    const capabilities = useResource(loadCapabilities, []);
    const extra = capabilities.data;
    const unavailableCount = (data?.unavailableCount ?? 0) + (extra?.unavailableCount ?? 0);
    const loadedSourceCount = (data?.sourceCount ?? 0) + (extra?.sourceCount ?? 0);
    const allUnavailable = loadedSourceCount > 0 && unavailableCount === loadedSourceCount;
    function reload(options) {
        reloadDashboard(options);
        capabilities.reload(options);
    }
    useInterval(() => reload({ silent: true }), 60000);

    const metrics = useMemo(() => {
        const compactNumber = new Intl.NumberFormat(lang, { notation: 'compact', maximumFractionDigits: 1 });
        const runningAgents = countList(data?.agentTasks, 'tasks');
        const tokenCount = asCount(data?.tokenUsage?.summary?.totalTokens);
        const critical = severityCount(data?.vulnStats, 'critical');
        const pendingHigh = severityCount(data?.pendingVulnStats, 'high');
        const summary = data?.monitorStats?.summary;
        const successCalls = asCount(summary?.successCalls);
        const failedCalls = asCount(summary?.failedCalls);
        const effective = successCalls === null || failedCalls === null ? null : successCalls + failedCalls;
        const rate = effective > 0 ? successCalls / effective : null;
        const batchRunning = asCount(data?.batchQueues?.total);
        return [
            {
                id: 'tasks',
                label: t('dashboard.runningConversations', null, '运行中任务'),
                value: displayCount(runningAgents),
                detail: t('dashboard.cards.running', { count: displayCount(batchRunning) }),
                icon: <IconCheckList />,
                onClick: () => navigate('/tasks')
            },
            {
                id: 'vulnerabilities',
                label: t('dashboard.vulnTotal', null, '漏洞总数'),
                value: displayCount(data?.vulnStats?.total),
                detail: t('dashboard.openHighCountLabel', { count: displayCount(pendingHigh) }, `待处理高危 ${displayCount(pendingHigh)}`),
                tone: critical > 0 ? 'danger' : undefined,
                icon: <IconShield />,
                onClick: () => navigate('/vulnerabilities')
            },
            {
                id: 'calls',
                label: t('dashboard.toolCalls', null, '工具调用'),
                value: displayCount(summary?.totalCalls),
                detail: t('dashboard.cards.tools', { count: displayCount(summary?.toolCount) }),
                icon: <IconTerminal />,
                onClick: () => navigate('/mcp?tab=monitor')
            },
            {
                id: 'rate',
                label: t('dashboard.successRate', null, '执行成功率'),
                value: rate === null ? '—' : formatPercent(rate),
                detail: effective === null ? t('dashboard.cards.resultsUnavailable') : effective === 0 ? t('dashboard.cards.noCalls') : t('dashboard.cards.failures', { count: displayCount(failedCalls) }),
                tone: rate !== null && rate < 0.8 ? 'warning' : undefined,
                icon: <IconCheckCircleStroked />,
                onClick: () => navigate('/mcp?tab=monitor')
            },
            {
                id: 'tokens',
                label: t('dashboard.tokenUsage', null, 'Token 用量（7 天）'),
                value: tokenCount >= 1_000_000 ? compactNumber.format(tokenCount) : displayCount(tokenCount),
                valueTitle: tokenCount >= 1_000_000 ? displayCount(tokenCount) : undefined,
                detail: t('dashboard.cards.totalCalls', { count: displayCount(data?.tokenUsage?.summary?.modelCalls ?? data?.tokenUsage?.summary?.calls) }),
                icon: <IconBolt />,
                onClick: () => navigate('/settings?section=token-usage')
            }
        ].map(metric => ({ ...metric, loading, detail: loading ? t('dashboard.cards.refreshing') : metric.detail }));
    }, [data, loading, navigate, t, lang]);

    const alerts = useMemo(() => {
        const list = [];
        const critical = severityCount(data?.vulnStats, 'critical');
        if (critical > 0) list.push({ id: 'critical', text: t('dashboard.cards.critical', { count: displayCount(critical) }), page: '/vulnerabilities' });
        const pending = asCount(data?.hitlPending?.total);
        if (pending > 0) list.push({ id: 'pending', text: t('dashboard.cards.pending', { count: displayCount(pending) }), page: '/security?tab=hitl' });
        const failed = asCount(data?.monitorStats?.summary?.failedCalls);
        if (failed > 0) list.push({ id: 'failed', text: t('dashboard.cards.toolFailures', { count: displayCount(failed) }), page: '/mcp?tab=monitor' });
        const mcpTotal = asCount(extra?.externalMcp?.total);
        const mcpConnected = asCount(extra?.externalMcp?.connected);
        if (mcpTotal !== null && mcpConnected !== null && mcpTotal > mcpConnected) {
            list.push({ id: 'mcp', text: t('dashboard.cards.offline', { count: displayCount(mcpTotal - mcpConnected) }), page: '/mcp?tab=management' });
        }
        return list;
    }, [data, extra, t]);

    const capability = useMemo(() => [
        { id: 'tools', label: t('dashboard.cards.toolLabel'), value: extra?.toolsConfig?.total, page: '/mcp?tab=management' },
        { id: 'knowledge', label: t('knowledge.library.entries'), value: extra?.knowledgeStats?.total_items, page: '/knowledge?tab=management' },
        { id: 'skills', label: t('nav.skills'), value: extra?.skillsStats?.total_skills, page: '/skills?tab=management' },
        { id: 'roles', label: t('nav.roles'), value: countList(extra?.roles, 'roles'), page: '/roles-management' },
        { id: 'agents', label: t('nav.agents'), value: countList(extra?.agents, 'agents'), page: '/agents?tab=catalog' },
        { id: 'webshell', label: t('rbac.resourceTypes.webshell'), value: countList(extra?.webshell, 'connections'), page: '/webshell' },
        { id: 'listeners', label: t('rbac.resourceTypes.c2_listener'), value: countList(extra?.c2Listeners, 'listeners'), page: '/c2?tab=listeners' },
        { id: 'sessions', label: t('dashboard.cards.sessions'), value: countList(extra?.c2Sessions, 'sessions', 'items'), page: '/c2?tab=sessions' }
    ], [extra, t]);

    const lastUpdated = data?.loadedAt ? formatDateTime(data.loadedAt) : '—';
    const openProject = id => navigate(`/projects?id=${encodeURIComponent(id)}`);

    return (
        <div className="dashboard-page" aria-busy={loading || capabilities.loading}>
            <PageHeader
                title={t('dashboard.title', null, '仪表盘')}
                description={t('dashboard.cards.updated', { time: lastUpdated })}
                extra={<>
                    <Button icon={<IconRefresh />} onClick={() => reload()} loading={loading || capabilities.loading}>{t('common.refresh', null, '刷新')}</Button>
                    <Button theme="solid" icon={<IconComment />} onClick={() => navigate('/chat')}>{t('dashboard.cards.chat')}</Button>
                </>}
            />
            <StatGrid metrics={metrics} columns={5} />

            <ErrorBanner error={error || capabilities.error} onRetry={() => reload()} />
            {unavailableCount > 0 && (
                <Banner
                    className="dashboard-notice"
                    type="info"
                    fullMode={false}
                    closeIcon={null}
                    title={allUnavailable ? t('dashboard.cards.unavailable') : t('dashboard.cards.partial')}
                    description={allUnavailable
                        ? t('dashboard.cards.networkError')
                        : t('dashboard.cards.missing', { count: unavailableCount })}
                />
            )}
            {alerts.length > 0 && (
                <Banner
                    className="dashboard-notice"
                    type="warning"
                    fullMode={false}
                    closeIcon={null}
                    description={(
                        <Space wrap spacing={8}>
                            <Text strong>{t('dashboard.cards.attention')}</Text>
                            {alerts.map(item => (
                                <Button key={item.id} theme="borderless" type="warning" icon={<IconArrowRight />} iconPosition="right" onClick={() => navigate(item.page)}>
                                    {item.text}
                                </Button>
                            ))}
                        </Space>
                    )}
                />
            )}

            <div className="dashboard-grid">
                <div className="dashboard-column">
                    <VulnerabilityOverview
                        stats={data?.vulnStats}
                        pendingStats={data?.pendingVulnStats}
                        latest={data?.vulnList?.vulnerabilities?.[0]?.created_at}
                        loadedAt={data?.loadedAt}
                        loading={loading}
                    />
                    <SectionCard
                        title={t('dashboard.recentVulns', null, '最近漏洞')}
                        extra={<Button theme="borderless" size="small" icon={<IconArrowRight />} iconPosition="right" onClick={() => navigate('/vulnerabilities')}>{t('dashboard.cards.viewAll')}</Button>}
                    >
                        <RecentVulnerabilities data={data?.vulnList} loading={loading} onOpen={id => navigate(`/vulnerabilities?id=${encodeURIComponent(id)}`)} />
                    </SectionCard>
                </div>
                <div className="dashboard-column">
                    <SectionCard
                        title={t('dashboard.projects', null, '项目概览')}
                        extra={<Button theme="borderless" size="small" icon={<IconArrowRight />} iconPosition="right" onClick={() => navigate('/projects')}>{t('dashboard.cards.allProjects')}</Button>}
                    >
                        <ProjectSummary summary={data?.projectSummary} loading={loading} onOpen={openProject} />
                    </SectionCard>
                    <SectionCard
                        title={t('dashboard.toolsTop', null, '工具调用 Top')}
                        extra={<Button theme="borderless" size="small" onClick={() => navigate('/mcp?tab=monitor')}>{t('dashboard.cards.monitor')}</Button>}
                    >
                        <TopTools data={data?.monitorStats} loading={loading} />
                    </SectionCard>
                    <SectionCard
                        className="dashboard-capability-card"
                        bodyClassName="dashboard-capability-body"
                        title={t('dashboard.capability', null, '能力与运行态')}
                    >
                        <List
                            className="dashboard-capabilities"
                            split={false}
                            dataSource={capability}
                            renderItem={item => (
                                <List.Item key={item.id}>
                                    <Button block theme="borderless" type="tertiary" className="dashboard-capability" onClick={() => navigate(item.page)}>
                                        <span>{item.label}</span>
                                        <span className="dashboard-capability-value">{capabilities.loading ? '…' : displayCount(item.value)}</span>
                                    </Button>
                                </List.Item>
                            )}
                        />
                    </SectionCard>
                </div>
            </div>
            <SectionCard className="dashboard-facts-card" title={t('dashboard.recentFacts', null, '近期事实')}>
                <RecentFacts summary={data?.projectSummary} loading={loading} onOpen={openProject} />
            </SectionCard>
        </div>
    );
}

function TopTools({ data, loading }) {
    const t = useT();
    const tools = getList(data, 'topTools');
    const items = tools?.slice(0, 8).map(tool => ({
        name: tool.name || tool.toolName || t('dashboard.cards.unnamedTool'),
        count: asCount(tool.count ?? tool.calls ?? tool.totalCalls)
    })) || [];
    const max = Math.max(...items.map(tool => tool.count ?? 0), 1);
    return (
        <List
            className="dashboard-list"
            loading={loading}
            dataSource={items}
            emptyContent={<DashboardEmpty loading={loading} unavailable={tools === null} title={t('dashboard.cards.emptyTools')} description={t('dashboard.cards.toolHint')} />}
            renderItem={(tool, index) => (
                <List.Item key={`${tool.name}-${index}`} className="dashboard-tool-row">
                    <Text type="tertiary" size="small" className="dashboard-tool-rank">{index + 1}</Text>
                    <div className="dashboard-record">
                        <div className="dashboard-tool-heading">
                            <Text className="dashboard-tool-name" title={tool.name}>{tool.name}</Text>
                            <Text type="secondary" size="small" className="dashboard-count">{t('dashboard.cards.callCount', { count: displayCount(tool.count) })}</Text>
                        </div>
                        {tool.count !== null && (
                            <Progress percent={Math.round((tool.count / max) * 100)} showInfo={false} size="small" stroke="var(--semi-color-primary)" aria-label={t('dashboard.cards.callLabel', { name: tool.name })} aria-valuetext={t('dashboard.cards.callCount', { count: displayCount(tool.count) })} />
                        )}
                    </div>
                </List.Item>
            )}
        />
    );
}

function ProjectSummary({ summary, loading, onOpen }) {
    const t = useT();
    const projects = getList(summary, 'projects');
    const facts = getList(summary, 'recent_facts', 'facts');
    const totalsSource = summary?.totals || summary;
    const totals = [
        [t('dashboard.cards.activeProjects'), totalsSource?.active_projects ?? totalsSource?.activeProjects],
        [t('dashboard.cards.factCount'), totalsSource?.total_facts ?? totalsSource?.totalFacts],
        [t('dashboard.cards.recent'), facts?.length]
    ];
    return (
        <div>
            <dl className="dashboard-project-totals">
                {totals.map(([label, value]) => (
                    <div key={label}>
                        <dt>{label}</dt>
                        <dd>{loading ? '…' : displayCount(value)}</dd>
                    </div>
                ))}
            </dl>
            <List
                className="dashboard-list dashboard-feed"
                loading={loading}
                dataSource={projects?.slice(0, 6) || []}
                emptyContent={(
                    <DashboardEmpty
                        loading={loading}
                        unavailable={!summary}
                        title={projects === null ? t('dashboard.cards.continue') : t('dashboard.cards.emptyProjects')}
                        description={projects === null ? t('dashboard.cards.summaryHint') : t('dashboard.cards.projectHint')}
                    />
                )}
                renderItem={project => (
                    <List.Item
                        key={project.id}
                        main={(
                            <div className="dashboard-record">
                                <Button theme="borderless" className="dashboard-record-link" onClick={() => onOpen(project.id)}>{project.name || t('dashboard.cards.unnamedProject')}</Button>
                                <Text type="tertiary" size="small" className="dashboard-meta">
                                    {project.status || '—'} · {formatDateTime(project.updated_at)}
                                </Text>
                            </div>
                        )}
                    />
                )}
            />
        </div>
    );
}
