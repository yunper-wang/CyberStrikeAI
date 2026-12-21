/** MCP 管理页共用展示映射。 */

export const CONNECTION_STATUS = {
    connected: { color: 'green', label: '已连接' },
    connecting: { color: 'blue', label: '连接中' },
    disconnected: { color: 'amber', label: '未连接' },
    disabled: { color: 'grey', label: '已停用' },
    error: { color: 'red', label: '连接失败' }
};

export function connectionMeta(status, t) {
    const key = String(status || '').toLowerCase();
    const meta = CONNECTION_STATUS[key];
    return meta ? { ...meta, label: t(`mcp.connections.${key}`, null, meta.label) }
        : { color: 'grey', label: status || t('mcp.originUnknown') };
}

export function transportOf(config) {
    if (!config) return 'http';
    return String(config.type || config.transport || (config.command ? 'stdio' : 'http')).toLowerCase();
}

export function sourceLabel(tool, t) {
    if (!tool) return '—';
    return tool.is_external ? t('mcp.originExternal', { name: tool.external_mcp || t('mcp.originUnknown') }) : t('mcp.originInternal');
}
