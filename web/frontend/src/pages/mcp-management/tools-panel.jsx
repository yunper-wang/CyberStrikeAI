/** MCP 工具配置：共享工具清单、启用状态与保存（PUT /config + POST /config/apply）。 */
import { useState } from 'react';
import { Button, Checkbox, Input, Select, Space, Switch, Tag, Typography } from '@douyinfe/semi-ui';
import { IconRefresh, IconSearch } from '@douyinfe/semi-icons';
import { DataTable, ErrorBanner, SectionCard } from '../../components/ui';
import { useToolConfigDraft } from '../../components/use-tool-config';
import { useAuth } from '../../lib/auth';
import { useT } from '../../lib/i18n';
import { sourceLabel } from './utils';

const { Text } = Typography;

export default function ToolsPanel({ canWrite, refreshKey = 0 }) {
    const t = useT();
    const { hasPermission } = useAuth();
    const canRead = hasPermission('config:read') || hasPermission('mcp:read');
    const [includeExternal, setIncludeExternal] = useState(true);
    const {
        page,
        pageSize,
        setPage,
        setPageSize,
        searchInput,
        setSearchInput,
        filter,
        setFilter,
        rows,
        data,
        loading,
        error,
        reload,
        dirtyCount,
        saving,
        toggle,
        toggleMany,
        reset,
        save
    } = useToolConfigDraft({
        canRead,
        canWrite,
        includeExternal,
        refreshKey,
        savedMessage: t('mcp.toolsConfigSaved', null, '工具配置已成功保存'),
        failedMessage: t('mcp.saveToolsConfigFailed', null, '保存工具配置失败')
    });

    const columns = [
        {
            title: t('mcpMonitor.columnTool', null, '工具'),
            dataIndex: 'name',
            render: value => <span className="mcp-management-mono mcp-management-tool-name">{value}</span>
        },
        {
            title: t('common.origin'),
            dataIndex: 'is_external',
            width: 180,
            render: (value, record) => (
                <Tag size="small" color={value ? 'blue' : 'grey'}>{sourceLabel(record, t)}</Tag>
            )
        },
        {
            title: t('mcp.filterEnabled', null, '已启用'),
            dataIndex: 'enabled',
            width: 110,
            render: (value, record) => (
                <Switch
                    size="small"
                    checked={value}
                    disabled={!canWrite || saving}
                    onChange={checked => toggle(record, checked)}
                />
            )
        },
        {
            title: t('mcp.description', null, '描述'),
            dataIndex: 'description',
            render: value => (
                <Text type="tertiary" ellipsis={{ showTooltip: true }} style={{ maxWidth: 560 }}>
                    {value || t('mcp.noDescription', null, '暂无描述')}
                </Text>
            )
        }
    ];

    const pagination = {
        currentPage: page,
        pageSize,
        total: Number(data?.total) || 0,
        showSizeChanger: true,
        pageSizeOpts: [20, 50, 100],
        showTotal: true,
        onPageChange: setPage,
        onPageSizeChange: size => {
            setPageSize(size);
            setPage(1);
        }
    };

    const filterOptions = [
        { value: 'all', label: t('mcp.filterAll', null, '全部') },
        { value: 'on', label: t('mcp.filterEnabled', null, '已启用') },
        { value: 'off', label: t('mcp.filterDisabled', null, '已停用') }
    ];
    const enabledOnPage = rows.filter(item => item.enabled).length;

    return (
        <SectionCard
            title={t('mcp.toolConfig', null, 'MCP 工具配置')}
            description={`${t('mcp.currentPageEnabled', null, '当前页已启用')} ${enabledOnPage} / ${rows.length} · ${t('mcp.totalEnabled', null, '已启用工具总数')} ${data?.total_enabled ?? '—'}`}
            extra={(
                <Space spacing={8}>
                    {dirtyCount > 0 && (
                        <Tag size="small" color="amber">{t('mcp.toolChanges', { count: dirtyCount })}</Tag>
                    )}
                    {dirtyCount > 0 && (
                        <Button size="small" theme="borderless" onClick={reset} disabled={saving}>
                            {t('mcp.discardDraft')}
                        </Button>
                    )}
                    <Button size="small" icon={<IconRefresh />} theme="borderless" onClick={() => reload()} loading={loading}>
                        {t('common.refresh', null, '刷新')}
                    </Button>
                    <Button
                        size="small"
                        theme="solid"
                        disabled={!canWrite || !dirtyCount}
                        loading={saving}
                        onClick={save}
                    >
                        {t('mcp.saveToolConfig', null, '保存工具配置')}
                    </Button>
                </Space>
            )}
        >
            <ErrorBanner error={error || undefined} onRetry={() => reload()} />
            <DataTable
                columns={columns}
                dataSource={rows}
                rowKey="key"
                loading={loading}
                pagination={pagination}
                size="small"
                emptyText={t('mcp.noTools', null, '暂无工具')}
                toolbar={(
                    <Space spacing={8} wrap>
                        <Input
                            prefix={<IconSearch />}
                            showClear
                            style={{ width: 240 }}
                            value={searchInput}
                            placeholder={t('mcp.toolSearchPlaceholder', null, '搜索工具…')}
                            onChange={value => {
                                setSearchInput(value);
                                setPage(1);
                            }}
                        />
                        <Select
                            value={filter}
                            style={{ width: 140 }}
                            optionList={filterOptions}
                            onChange={value => {
                                setFilter(value);
                                setPage(1);
                            }}
                        />
                        <Checkbox
                            checked={includeExternal}
                            onChange={event => {
                                setIncludeExternal(event.target.checked);
                                setPage(1);
                            }}
                        >
                            {t('mcp.includeExternal')}
                        </Checkbox>
                        <Button size="small" theme="borderless" disabled={!canWrite} onClick={() => toggleMany(rows, true)}>
                            {t('mcp.selectAll', null, '全选')}
                        </Button>
                        <Button size="small" theme="borderless" disabled={!canWrite} onClick={() => toggleMany(rows, false)}>
                            {t('mcp.deselectAll', null, '全不选')}
                        </Button>
                    </Space>
                )}
            />
            <p className="mcp-management-hint">
                {t('mcp.saveSummary')}
            </p>
        </SectionCard>
    );
}
