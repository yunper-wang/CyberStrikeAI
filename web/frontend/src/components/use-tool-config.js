import { useCallback, useEffect, useMemo, useState } from 'react';

import { useDebounced, useResource } from './hooks.js';
import { toastError, toastSuccess } from './ui.jsx';
import { api } from '../lib/http.js';

export function toolKey(tool) {
    if (tool?.is_external && tool?.external_mcp) return `${tool.external_mcp}::${tool.name}`;
    return tool?.name || '';
}

function draftEntry(tool, enabled) {
    return {
        name: tool.name,
        enabled,
        is_external: Boolean(tool.is_external),
        external_mcp: tool.external_mcp || undefined
    };
}

export function useToolConfigDraft({
    canRead = true,
    canWrite = false,
    includeExternal = true,
    refreshKey = 0,
    savedMessage,
    failedMessage,
    onSaved
}) {
    const [page, setPage] = useState(1);
    const [pageSize, setPageSize] = useState(20);
    const [searchInput, setSearchInput] = useState('');
    const search = useDebounced(searchInput, 350);
    const [filter, setFilter] = useState('all');
    const [drafts, setDrafts] = useState({});
    const [saving, setSaving] = useState(false);
    const [saveError, setSaveError] = useState(null);

    useEffect(() => {
        setPage(1);
    }, [search, filter, pageSize, includeExternal]);

    const resource = useResource(
        () => api.get('/config/tools', {
            page,
            page_size: pageSize,
            search: search || undefined,
            tool_filter: filter === 'all' ? undefined : filter,
            include_external: includeExternal ? undefined : '0'
        }),
        [page, pageSize, search, filter, includeExternal, refreshKey],
        { skip: !canRead }
    );

    const rows = useMemo(() => {
        const list = Array.isArray(resource.data?.tools) ? resource.data.tools : [];
        return list.map(tool => {
            const key = toolKey(tool);
            const changed = drafts[key];
            const serverEnabled = Boolean(tool.enabled);
            return {
                ...tool,
                key,
                serverEnabled,
                enabled: changed ? changed.enabled : serverEnabled,
                dirty: Boolean(changed)
            };
        });
    }, [resource.data, drafts]);

    const dirtyCount = Object.keys(drafts).length;

    const toggle = useCallback((tool, next) => {
        if (!canWrite) return;
        const key = tool.key || toolKey(tool);
        setDrafts(current => {
            const copy = { ...current };
            if (next === Boolean(tool.serverEnabled ?? tool.enabled)) delete copy[key];
            else copy[key] = draftEntry(tool, next);
            return copy;
        });
    }, [canWrite]);

    const toggleMany = useCallback((items, enabled) => {
        if (!canWrite) return;
        setDrafts(current => {
            const next = { ...current };
            (items || []).forEach(tool => {
                const key = tool.key || toolKey(tool);
                if (enabled === Boolean(tool.serverEnabled ?? tool.enabled)) delete next[key];
                else next[key] = draftEntry(tool, enabled);
            });
            return next;
        });
    }, [canWrite]);

    const reset = useCallback(() => setDrafts({}), []);

    const save = useCallback(async () => {
        if (!canWrite || !dirtyCount) return;
        setSaving(true);
        setSaveError(null);
        try {
            await api.put('/config', { tools: Object.values(drafts) });
            await api.post('/config/apply', {});
            toastSuccess(savedMessage);
            setDrafts({});
            await resource.reload({ silent: true });
            onSaved?.();
        } catch (error) {
            setSaveError(error);
            toastError(error, failedMessage);
        } finally {
            setSaving(false);
        }
    }, [canWrite, dirtyCount, drafts, failedMessage, onSaved, resource.reload, savedMessage]);

    return {
        page,
        pageSize,
        setPage,
        setPageSize,
        searchInput,
        setSearchInput,
        filter,
        setFilter,
        rows,
        data: resource.data,
        loading: resource.loading,
        error: resource.error,
        reload: resource.reload,
        dirtyCount,
        saving,
        saveError,
        toggle,
        toggleMany,
        reset,
        save
    };
}
