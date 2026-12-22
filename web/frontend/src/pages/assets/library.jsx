import { useEffect, useMemo, useRef, useState } from 'react';
import { api, errorMessage } from '../../lib/http.js';
import { useAuth } from '../../lib/auth.jsx';
import { navigate } from '../../lib/router.js';
import { formatNumber, formatTime } from '../../lib/format.js';
import {
  Alert, Button, Card, Confirm, Drawer, Empty, ErrorState, Field, Input, Menu,
  JsonView, SearchInput, Select, SkeletonRows, Table, Tag, Textarea,
  Toolbar, useToast
} from '../../components/ui.jsx';
import {
  AssetStatusTag, CRITICALITY_OPTIONS, ENVIRONMENT_OPTIONS, PROTOCOL_OPTIONS,
  RISK_OPTIONS, SCAN_STATE_OPTIONS, SORT_OPTIONS, STATUS_OPTIONS, RiskTag,
  assetServiceLabel, assetsToCsv, assetsToXlsxBlob, criticalityLabel, csvTemplate,
  downloadBlobFile, downloadTextFile,
  environmentLabel, listOf, parseAssetTarget, recordsFromText, sourceLabel,
  splitAssetTargets, splitTags, targetInputFromAsset, useResource
} from './shared.jsx';

/**
 * 资产库：筛选/分页列表、详情（facts）、新建（多目标 import）/编辑、
 * 批量删除/批量编辑/合并/绑定项目、CSV·JSON 导入预览、导出、保存视图。
 * 深链接：?tab=library&project_id=&scope=all|unassigned&id=&q=
 */

const enc = encodeURIComponent;
const SAVED_VIEWS_KEY = 'cyberstrike.asset_saved_views';
const ADDITIONAL_FILTERS = [
  ['country', '国家/地区'], ['province', '省份/州'], ['city', '城市'],
  ['responsible_person', '负责人'], ['department', '部门'],
  ['business_system', '业务系统'], ['min_vulnerabilities', '最少漏洞数'],
  ['first_seen_after', '首次发现起'], ['first_seen_before', '首次发现止'],
  ['last_seen_after', '最近发现起'], ['last_seen_before', '最近发现止']
];
const EMPTY_FILTERS = {
  q: '', protocol: '', source: '', tag: '', status: '', risk_level: '',
  environment: '', criticality: '', ip: '', domain: '', port: '', scan: '',
  sort: 'last_seen_at:desc',
  ...Object.fromEntries(ADDITIONAL_FILTERS.map(([key]) => [key, '']))
};

function buildAssetQuery(filters, page, pageSize) {
  const query = {
    page, page_size: pageSize,
    q: filters.q, protocol: filters.protocol, source: filters.source,
    tag: filters.tag, status: filters.status, risk_level: filters.risk_level,
    environment: filters.environment, criticality: filters.criticality,
    ip: filters.ip, domain: filters.domain, port: filters.port
  };
  for (const [key] of ADDITIONAL_FILTERS) {
    if (!filters[key]) continue;
    if (key.endsWith('_before')) {
      const day = new Date(`${filters[key]}T00:00:00Z`);
      if (Number.isNaN(day.getTime())) continue;
      day.setUTCDate(day.getUTCDate() + 1);
      query[key] = day.toISOString().slice(0, 10);
    } else query[key] = filters[key];
  }
  const scan = String(filters.scan || '');
  const overdue = /^overdue:(\d+)$/.exec(scan);
  if (overdue) query.scan_overdue_days = overdue[1];
  else if (scan) query.scan_state = scan;
  const [sortBy, sortOrder] = String(filters.sort || 'last_seen_at:desc').split(':');
  query.sort_by = sortBy;
  query.sort_order = sortOrder || 'desc';
  return query;
}

export function useProjects() {
  const { hasPermission } = useAuth();
  const res = useResource(
    () => api.get('/projects', { limit: 500 }), [],
    { skip: !hasPermission('project:read') });
  return listOf(res.data, 'projects');
}
export const projectOptions = (projects, currentId) => {
  const active = projects.filter(p => (p.status || 'active') === 'active' || p.id === currentId);
  return active.map(p => ({
    value: p.id,
    label: (p.status || 'active') === 'archived' ? `${p.name}（已归档）` : p.name
  }));
};

export default function AssetLibrary({ query, patch }) {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const canWrite = hasPermission('asset:write');
  const canDelete = hasPermission('asset:delete');
  const projects = useProjects();

  const projectId = query.project_id || '';
  const scope = projectId ? `project:${projectId}`
    : query.scope === 'unassigned' ? 'unassigned' : 'all';
  const [filters, setFilters] = useState(() => ({ ...EMPTY_FILTERS, q: query.q || '' }));
  const [appliedQ, setAppliedQ] = useState(query.q || '');
  const [showAdvanced, setShowAdvanced] = useState(false);
  const [page, setPage] = useState(1);
  const [pageSize, setPageSize] = useState(20);
  const [selection, setSelection] = useState({ keys: [], rows: [] });
  const [detailAsset, setDetailAsset] = useState(null);
  const [editorAsset, setEditorAsset] = useState(undefined);
  const [importOpen, setImportOpen] = useState(false);
  const [mergeOpen, setMergeOpen] = useState(false);
  const [bindOpen, setBindOpen] = useState(false);
  const [bulkOpen, setBulkOpen] = useState(false);
  const [exporting, setExporting] = useState(false);
  const [collectionsOpen, setCollectionsOpen] = useState(false);
  const [confirm, setConfirm] = useState(null);
  const [confirmLoading, setConfirmLoading] = useState(false);
  const selectionRevision = useRef(0);

  const scopeQuery = useMemo(() => ({
    project_id: projectId || undefined,
    project_unassigned: scope === 'unassigned' ? true : undefined,
    sync_project_scope: projectId ? 1 : undefined
  }), [projectId, scope]);
  const effectiveFilters = useMemo(
    () => ({ ...filters, q: appliedQ }), [filters, appliedQ]);
  const listQuery = useMemo(
    () => ({ ...buildAssetQuery(effectiveFilters, page, pageSize), ...scopeQuery }),
    [effectiveFilters, page, pageSize, scopeQuery]);
  const list = useResource(
    () => api.get('/assets', listQuery), [JSON.stringify(listQuery)]);
  const assets = listOf(list.data, 'assets');
  const total = Number(list.data?.total ?? assets.length);

  const patchFilters = patchObj => {
    setFilters(prev => ({ ...prev, ...patchObj }));
    setPage(1);
  };

  /* 深链接 id= 打开详情 */
  const deepId = query.id || '';
  useEffect(() => {
    if (!deepId) return undefined;
    let cancelled = false;
    api.get('/assets', { ...scopeQuery, id: deepId, page_size: 1 })
      .then(payload => {
        if (cancelled) return;
        const found = listOf(payload, 'assets')[0];
        if (found) setDetailAsset(found);
        else toast.warning('深链接资产不存在或不在当前范围');
      })
      .catch(err => { if (!cancelled) toast.error(errorMessage(err, '加载资产失败')); });
    return () => { cancelled = true; };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [deepId]);

  const openDetail = asset => {
    setDetailAsset(asset);
    patch({ id: asset.id }, { replace: true });
  };
  const closeDetail = () => {
    setDetailAsset(null);
    patch({ id: null }, { replace: true });
  };
  const changeScope = value => {
    setPage(1);
    setSelection({ keys: [], rows: [] });
    if (value.startsWith('project:')) patch({ project_id: value.slice(8), scope: null, id: null });
    else if (value === 'unassigned') patch({ project_id: null, scope: 'unassigned', id: null });
    else patch({ project_id: null, scope: null, id: null });
  };

  const selectionQuery = useMemo(() => {
    const { page: _p, page_size: _s, ...rest } = listQuery;
    return rest;
  }, [listQuery]);

  const selectAllMatching = async () => {
    const revision = ++selectionRevision.current;
    try {
      const payload = await api.get('/assets/selection', selectionQuery);
      if (revision !== selectionRevision.current) return;
      const rows = listOf(payload, 'assets');
      setSelection({ keys: rows.map(r => r.id), rows });
      toast.success(`已选择全部结果 ${formatNumber(rows.length)} 项`);
    } catch (err) {
      if (revision === selectionRevision.current) {
        toast.error(errorMessage(err, '选择全部结果失败'));
      }
    }
  };

  const exportAssets = async (all, format = 'csv') => {
    if (exporting) return;
    setExporting(true);
    try {
      let rows = selection.rows;
      if (all) {
        const payload = await api.get('/assets/selection', selectionQuery);
        rows = listOf(payload, 'assets');
      } else if (!rows.length) rows = assets;
      if (!rows.length) { toast.warning('没有可导出的资产'); return; }
      const stamp = new Date().toISOString().slice(0, 10);
      if (format === 'xlsx') {
        downloadBlobFile(`assets-${stamp}.xlsx`, assetsToXlsxBlob(rows));
        toast.success(`已导出 ${formatNumber(rows.length)} 个资产（XLSX）`);
      } else {
        downloadTextFile(`assets-${stamp}.csv`, assetsToCsv(rows));
        toast.success(`已导出 ${formatNumber(rows.length)} 个资产（CSV）`);
      }
    } catch (err) {
      toast.error(errorMessage(err, '导出失败'));
    } finally {
      setExporting(false);
    }
  };

  const runConfirm = async () => {
    if (!confirm) return;
    setConfirmLoading(true);
    try {
      await confirm.run();
      setConfirm(null);
    } catch (err) {
      toast.error(errorMessage(err));
    } finally {
      setConfirmLoading(false);
    }
  };
  const afterMutation = () => {
    setSelection({ keys: [], rows: [] });
    list.reload(true);
  };

  const advancedCount = ['source', 'tag', 'status', 'risk_level', 'environment',
    'criticality', 'ip', 'domain', 'port', 'scan',
    ...ADDITIONAL_FILTERS.map(([k]) => k)]
    .filter(key => filters[key]).length;
  const selectedSet = useMemo(() => new Set(selection.keys), [selection.keys]);
  const FILTER_LABELS = {
    q: '关键词', protocol: '协议', source: '来源', tag: '标签', status: '状态',
    risk_level: '风险', environment: '环境', criticality: '重要性',
    ip: 'IP', domain: '域名', port: '端口', scan: '扫描状态',
    ...Object.fromEntries(ADDITIONAL_FILTERS)
  };
  const CHIP_VALUE_LABELS = {
    protocol: v => PROTOCOL_OPTIONS.find(o => o.value === v)?.label || v,
    source: v => sourceLabel(v) || v,
    status: v => STATUS_OPTIONS.find(o => o.value === v)?.label || '未知状态',
    risk_level: v => RISK_OPTIONS.find(o => o.value === v)?.label || '未知风险',
    environment: v => environmentLabel(v) || '未知环境',
    criticality: v => criticalityLabel(v) || '未知重要性',
    scan: v => SCAN_STATE_OPTIONS.find(o => o.value === v)?.label || '未知扫描状态'
  };
  const activeChips = Object.entries(effectiveFilters)
    .filter(([key, value]) => value && key !== 'sort')
    .map(([key, value]) => ({
      key,
      label: `${FILTER_LABELS[key] || '筛选'}：${(CHIP_VALUE_LABELS[key] || (v => v))(value)}`
    }));
  const clearChip = key => {
    if (key === 'q') {
      setFilters(prev => ({ ...prev, q: '' }));
      setAppliedQ('');
      patch({ q: null }, { replace: true });
      setPage(1);
    } else patchFilters({ [key]: '' });
  };

  const hasActiveFilters = activeChips.length > 0;
  const clearAllFilters = () => {
    setFilters({ ...EMPTY_FILTERS }); setAppliedQ(''); setPage(1);
    patch({ q: null }, { replace: true });
  };
  return (
    <div>
      <Card title="资产库" extra={canWrite ? (
        <Button variant="primary" icon="plus" onClick={() => setEditorAsset(null)}>
          新建资产
        </Button>
      ) : null}>
        <div>
          <Toolbar>
            <Select value={scope} aria-label="资产范围" onChange={e => changeScope(e.target.value)}
              options={[
                { value: 'all', label: '全部资产' },
                { value: 'unassigned', label: '未绑定项目' },
                ...projectOptions(projects, projectId)
                  .map(o => ({ value: `project:${o.value}`, label: `项目：${o.label}` }))
              ]} />
            <SearchInput value={filters.q} placeholder="搜索主机、IP、域名、标题、服务或标签"
              onChange={v => setFilters(prev => ({ ...prev, q: v }))}
              onSubmit={v => { setAppliedQ(v.trim()); setPage(1); patch({ q: v.trim() || null }, { replace: true }); }} />
            <Button icon="search" onClick={() => {
              setAppliedQ(filters.q.trim()); setPage(1);
              patch({ q: filters.q.trim() || null }, { replace: true });
            }}>搜索</Button>
            <Select value={filters.protocol} placeholder="类型 / 协议" aria-label="协议"
              options={PROTOCOL_OPTIONS}
              onChange={e => patchFilters({ protocol: e.target.value })} />
            <Select value={filters.sort} aria-label="排序" options={SORT_OPTIONS}
              onChange={e => patchFilters({ sort: e.target.value })} />
            <Button onClick={() => setShowAdvanced(v => !v)} aria-expanded={showAdvanced}>
              高级筛选{advancedCount ? `（${formatNumber(advancedCount)}）` : ''}
            </Button>
            <Button onClick={() => {
              setFilters({ ...EMPTY_FILTERS }); setAppliedQ(''); setPage(1);
              patch({ q: null }, { replace: true });
            }}>重置</Button>
          </Toolbar>
          {showAdvanced ? (
            <div className="form-grid" style={{ marginBottom: 12 }}>
              <Field label="来源">
                <Input value={filters.source} placeholder="来源名称"
                  onChange={e => patchFilters({ source: e.target.value })} />
              </Field>
              <Field label="标签">
                <Input value={filters.tag} placeholder="标签"
                  onChange={e => patchFilters({ tag: e.target.value })} />
              </Field>
              <Field label="状态">
                <Select value={filters.status} placeholder="全部状态" options={STATUS_OPTIONS}
                  onChange={e => patchFilters({ status: e.target.value })} />
              </Field>
              <Field label="风险等级">
                <Select value={filters.risk_level} placeholder="全部风险" options={RISK_OPTIONS}
                  onChange={e => patchFilters({ risk_level: e.target.value })} />
              </Field>
              <Field label="环境">
                <Select value={filters.environment} placeholder="全部环境" options={ENVIRONMENT_OPTIONS}
                  onChange={e => patchFilters({ environment: e.target.value })} />
              </Field>
              <Field label="重要性">
                <Select value={filters.criticality} placeholder="全部重要性" options={CRITICALITY_OPTIONS}
                  onChange={e => patchFilters({ criticality: e.target.value })} />
              </Field>
              <Field label="IP">
                <Input value={filters.ip} onChange={e => patchFilters({ ip: e.target.value })} />
              </Field>
              <Field label="域名">
                <Input value={filters.domain} onChange={e => patchFilters({ domain: e.target.value })} />
              </Field>
              <Field label="端口">
                <Input value={filters.port} inputMode="numeric"
                  onChange={e => patchFilters({ port: e.target.value })} />
              </Field>
              <Field label="扫描状态">
                <Select value={filters.scan} placeholder="全部扫描状态" options={SCAN_STATE_OPTIONS}
                  onChange={e => patchFilters({ scan: e.target.value })} />
              </Field>
              {ADDITIONAL_FILTERS.map(([key, label]) => (
                <Field key={key} label={label}>
                  <Input value={filters[key]}
                    type={key.includes('_seen_') ? 'date' : 'text'}
                    onChange={e => patchFilters({ [key]: e.target.value })} />
                </Field>
              ))}
            </div>
          ) : null}
          {activeChips.length ? (
            <div role="status" style={{ display: 'flex', gap: 6, flexWrap: 'wrap', alignItems: 'center', marginBottom: 10 }}>
              <span className="muted small">已启用筛选：</span>
              {activeChips.map(chip => (
                <Tag key={chip.key} tone="info">
                  {chip.label}
                  <button type="button" aria-label={`清除筛选 ${chip.label}`}
                    style={{ background: 'none', border: 0, cursor: 'pointer', color: 'inherit', padding: '0 0 0 4px' }}
                    onClick={() => clearChip(chip.key)}>×</button>
                </Tag>
              ))}
              <Button variant="text" size="sm" onClick={() => {
                setFilters({ ...EMPTY_FILTERS }); setAppliedQ(''); setPage(1);
                patch({ q: null }, { replace: true });
              }}>清除全部</Button>
            </div>
          ) : null}
          <Toolbar>
            <Button icon="folder" onClick={() => setCollectionsOpen(true)}>资产集合</Button>
            {canWrite ? (
              <Button icon="upload" onClick={() => setImportOpen(true)}>批量导入</Button>
            ) : null}
            <SavedViews filters={effectiveFilters} scope={scope}
              onApply={(nextFilters, nextScope) => {
                setFilters({ ...EMPTY_FILTERS, ...nextFilters });
                setAppliedQ(nextFilters.q || '');
                setPage(1);
                if (nextScope !== scope) changeScope(nextScope);
              }} />
            <Toolbar.Spacer />
            <span className="muted small">
              {selection.keys.length
                ? `已选 ${formatNumber(selection.keys.length)} 项（可跨页，含「选择全部结果」）`
                : `共 ${formatNumber(total)} 个资产`}
            </span>
            <Button size="sm" onClick={selectAllMatching}>选择全部结果</Button>
            {selection.keys.length ? (
              <Button size="sm" onClick={() => setSelection({ keys: [], rows: [] })}>清除选择</Button>
            ) : null}
            <Menu label="导出" icon="download" size="sm" items={[
              {
                key: 'xlsx', label: '导出 XLSX（所选/本页）', disabled: exporting,
                onClick: () => exportAssets(false, 'xlsx')
              },
              {
                key: 'csv', label: '导出 CSV', disabled: exporting,
                onClick: () => exportAssets(false, 'csv')
              },
              {
                key: 'all-xlsx', label: '导出全部结果（XLSX）', disabled: exporting,
                onClick: () => exportAssets(true, 'xlsx')
              }
            ]} />
            <Button icon="refresh" loading={list.loading} onClick={() => list.reload()}>刷新</Button>
          </Toolbar>
          {selection.keys.length ? (
            <div role="toolbar" aria-label="批量操作" style={{
              display: 'flex', gap: 8, flexWrap: 'wrap', alignItems: 'center',
              padding: '9px 14px', margin: '4px 0 10px',
              borderRadius: 'var(--radius-pill)', fontSize: 'var(--fs-sm)',
              background: 'var(--brand-soft)'
            }}>
              <strong className="small">已选 {formatNumber(selection.keys.length)} 项（可跨页）</strong>
              {canWrite ? <Button size="sm" onClick={() => setBulkOpen(true)}>批量编辑</Button> : null}
              {canWrite ? <Button size="sm" onClick={() => setBindOpen(true)}>绑定项目</Button> : null}
              {canWrite && selection.keys.length >= 2 ? (
                <Button size="sm" onClick={() => setMergeOpen(true)}>合并资产</Button>
              ) : null}
              {canDelete ? (
                <Button size="sm" variant="danger" icon="trash" onClick={() => setConfirm({
                  title: '批量删除资产', confirmLabel: '批量删除', danger: true,
                  message: `确定删除所选 ${formatNumber(selection.keys.length)} 个资产吗？此操作不可恢复。`,
                  run: async () => {
                    const result = await api.post('/assets/batch-delete',
                      { asset_ids: selection.keys });
                    toast.success(`已删除 ${Number(result?.deleted || selection.keys.length)} 个资产`);
                    afterMutation();
                  }
                })}>批量删除（{formatNumber(selection.keys.length)}）</Button>
              ) : null}
              <Button size="sm" variant="text"
                onClick={() => setSelection({ keys: [], rows: [] })}>清除选择</Button>
            </div>
          ) : null}
        </div>

        {list.error && !list.loading ? (
          <ErrorState error={list.error} onRetry={() => list.reload()} />
        ) : (
          <Table id="assets-library" tableTools stickyFirstColumn sortable={false}
            columns={[
              {
                key: 'host', label: '目标', ellipsis: true,
                title: r => [r.host || r.domain || r.ip, r.title].filter(Boolean).join(' · '),
                render: r => (
                  <span>
                    <strong title={r.host || r.domain || r.ip}>{r.host || r.domain || r.ip || '—'}</strong>
                    <div className="muted small ellipsis"
                      title={[r.ip && r.ip !== r.host ? r.ip : '', r.title].filter(Boolean).join(' · ')}>
                      {[r.ip && r.ip !== r.host ? r.ip : '', r.title].filter(Boolean).join(' · ') || ' '}
                    </div>
                  </span>
                )
              },
              {
                key: 'protocol', label: '服务', width: 130,
                render: r => <span className="mono">{assetServiceLabel(r)}</span>
              },
              {
                key: 'project_name', label: '所属项目', width: 150, ellipsis: true,
                title: r => r.project_name
                  || projects.find(p => p.id === r.project_id)?.name || r.project_id || '',
                render: r => r.project_name
                  || projects.find(p => p.id === r.project_id)?.name
                  || (r.project_id ? <span className="mono small">{r.project_id}</span> : '未绑定')
              },
              {
                key: 'source', label: '来源', width: 130, ellipsis: true,
                title: r => sourceLabel(r.source) || '',
                render: r => sourceLabel(r.source) || '—'
              },
              {
                key: 'risk_level', label: '风险等级', width: 120,
                render: r => (
                  <span>
                    <RiskTag level={r.risk_level} />
                    {Number(r.vulnerability_count || 0) > 0
                      ? <span className="muted small"> {formatNumber(r.vulnerability_count)} 漏洞</span> : null}
                  </span>
                )
              },
              {
                key: 'last_seen_at', label: '最近发现', width: 150,
                render: r => (
                  <span title={formatTime(r.last_seen_at, { seconds: true })}>
                    {formatTime(r.last_seen_at)}
                  </span>
                )
              }
            ]}
            rows={assets} rowKey={r => r.id} loading={list.loading}
            emptyTitle={hasActiveFilters ? '没有符合条件的结果' : '暂无资产'}
            emptyDescription={hasActiveFilters
              ? '当前筛选下没有资产，试试放宽条件。'
              : '新建/导入资产，或通过信息收集与 ASM 扫描沉淀资产。'}
            emptyAction={hasActiveFilters ? (
              <Button size="sm" onClick={clearAllFilters}>清除筛选</Button>
            ) : canWrite ? (
              <Button size="sm" variant="primary" icon="plus"
                onClick={() => setEditorAsset(null)}>新建资产</Button>
            ) : null}
            onRowClick={openDetail}
            selection={{
              selected: selectedSet,
              onToggle: (row, checked) => setSelection(prev => {
                const keys = checked
                  ? [...new Set([...prev.keys, row.id])]
                  : prev.keys.filter(k => k !== row.id);
                const rows = checked
                  ? [...prev.rows.filter(r => r.id !== row.id), row]
                  : prev.rows.filter(r => r.id !== row.id);
                return { keys, rows };
              }),
              onToggleAll: checked => setSelection(prev => checked
                ? {
                  keys: [...new Set([...prev.keys, ...assets.map(r => r.id)])],
                  rows: [...prev.rows.filter(r => !assets.some(a => a.id === r.id)), ...assets]
                }
                : {
                  keys: prev.keys.filter(k => !assets.some(a => a.id === k)),
                  rows: prev.rows.filter(r => !assets.some(a => a.id === r.id))
                })
            }}
            pagination={{
              page, pageSize, total,
              onPage: setPage,
              onPageSize: size => { setPageSize(size); setPage(1); }
            }}
            actions={r => (
              <>
                <Button variant="text" size="sm" onClick={() => openDetail(r)}>详情</Button>
                {canWrite ? (
                  <Button variant="text" size="sm" onClick={() => setEditorAsset(r)}>编辑</Button>
                ) : null}
                {canDelete ? (
                  <Button variant="text" size="sm" className="danger" onClick={() => setConfirm({
                    title: '删除资产', confirmLabel: '删除', danger: true,
                    message: `确定删除资产「${r.host || r.domain || r.ip || r.id}」吗？此操作不可恢复。`,
                    run: async () => {
                      await api.del(`/assets/${enc(r.id)}`);
                      toast.success('资产已删除');
                      if (detailAsset?.id === r.id) closeDetail();
                      afterMutation();
                    }
                  })}>删除</Button>
                ) : null}
              </>
            )}
          />
        )}
      </Card>

      {detailAsset ? (
        <AssetDetail asset={detailAsset} projects={projects} canWrite={canWrite}
          onClose={closeDetail}
          onEdit={() => setEditorAsset(detailAsset)} />
      ) : null}
      {editorAsset !== undefined ? (
        <AssetEditor asset={editorAsset} projects={projects}
          defaultProjectId={projectId} fixedProject={Boolean(projectId)}
          onClose={() => setEditorAsset(undefined)}
          onSaved={() => { setEditorAsset(undefined); list.reload(true); }} />
      ) : null}
      {importOpen ? (
        <AssetImport projects={projects} defaultProjectId={projectId}
          onClose={() => setImportOpen(false)}
          onDone={() => { setImportOpen(false); list.reload(true); }} />
      ) : null}
      {mergeOpen ? (
        <MergeModal rows={selection.rows} onClose={() => setMergeOpen(false)}
          onDone={() => { setMergeOpen(false); afterMutation(); }} />
      ) : null}
      {bindOpen ? (
        <BindProjectModal ids={selection.keys} projects={projects}
          onClose={() => setBindOpen(false)}
          onDone={() => { setBindOpen(false); afterMutation(); }} />
      ) : null}
      {bulkOpen ? (
        <BulkEditModal ids={selection.keys} onClose={() => setBulkOpen(false)}
          onDone={() => { setBulkOpen(false); afterMutation(); }} />
      ) : null}
      {collectionsOpen ? (
        <CollectionsDrawer projectId={projectId} projects={projects}
          onClose={() => setCollectionsOpen(false)}
          onOpenAsset={asset => { setCollectionsOpen(false); openDetail(asset); }} />
      ) : null}
      <Confirm open={Boolean(confirm)} title={confirm?.title} message={confirm?.message}
        danger={confirm?.danger} confirmLabel={confirm?.confirmLabel}
        loading={confirmLoading} onConfirm={runConfirm} onCancel={() => setConfirm(null)} />
    </div>
  );
}

/* ---------- 资产集合（GET /assets/collections + /assets/collections/{id}） ---------- */
function CollectionsDrawer({ projectId, projects, onClose, onOpenAsset }) {
  const [selectedId, setSelectedId] = useState('');
  const listRes = useResource(
    () => api.get('/assets/collections', { project_id: projectId || undefined }),
    [projectId]);
  const collections = listOf(listRes.data, 'collections');
  const detailRes = useResource(
    () => (selectedId
      ? api.get(`/assets/collections/${enc(selectedId)}`)
      : Promise.resolve(null)),
    [selectedId], { skip: !selectedId });
  const detail = detailRes.data?.collection || detailRes.data || null;
  const detailAssets = detail
    ? listOf(detail, 'assets').length ? listOf(detail, 'assets')
      : listOf(detailRes.data, 'assets')
    : [];
  const scalarRows = detail && typeof detail === 'object'
    ? Object.entries(detail).filter(([, v]) =>
      v === null || ['string', 'number', 'boolean'].includes(typeof v))
    : [];
  const LABELS = {
    id: '集合 ID', name: '名称', title: '名称', project_id: '所属项目',
    asset_count: '资产数量', count: '资产数量', total: '资产数量',
    source: '来源', source_query: '来源查询', created_at: '创建时间',
    updated_at: '更新时间', description: '说明'
  };
  return (
    <Drawer open wide title="资产集合" onClose={onClose}>
      <p className="muted small">
        集合由导入/收集沉淀生成{projectId ? '，当前仅显示所选项目的集合' : ''}。
        点击集合查看详情与包含的资产。
      </p>
      {listRes.error && !listRes.loading ? (
        <ErrorState error={listRes.error} onRetry={() => listRes.reload()} />
      ) : listRes.loading && !listRes.data ? (
        <SkeletonRows rows={4} />
      ) : !collections.length ? (
        <Empty title="暂无资产集合"
          description="批量导入或信息收集后，生成的资产集合会出现在这里。" />
      ) : (
        <div style={{ display: 'grid', gap: 8, marginBottom: 16 }}>
          {collections.map(item => {
            const id = String(item.id ?? item.collection_id ?? '');
            const active = id && id === selectedId;
            return (
              <button key={id || item.name} type="button" disabled={!id}
                onClick={() => setSelectedId(active ? '' : id)}
                aria-expanded={active}
                style={{
                  display: 'flex', gap: 10, alignItems: 'center', width: '100%',
                  padding: '10px 12px', textAlign: 'left', font: 'inherit',
                  cursor: id ? 'pointer' : 'default', color: 'inherit',
                  background: active ? 'var(--brand-soft)' : 'var(--surface-2)',
                  border: 0,
                  borderRadius: 'var(--radius-lg)'
                }}>
                <span style={{ flex: 1, minWidth: 0 }}>
                  <strong className="ellipsis" style={{ display: 'block' }}
                    title={item.name || item.title || id || '未命名集合'}>
                    {item.name || item.title || id || '未命名集合'}
                  </strong>
                  <span className="muted small">
                    {[
                      item.project_id
                        ? `项目 ${projects.find(pr => pr.id === item.project_id)?.name || item.project_id}` : '',
                      item.source ? `来源 ${sourceLabel(item.source)}` : '',
                      item.created_at ? formatTime(item.created_at) : ''
                    ].filter(Boolean).join(' · ') || '—'}
                  </span>
                </span>
                <Tag tone="info">
                  {(item.asset_count ?? item.count ?? item.total) != null
                    ? `${formatNumber(item.asset_count ?? item.count ?? item.total)} 个资产`
                    : '—'}
                </Tag>
              </button>
            );
          })}
        </div>
      )}
      {selectedId ? (
        detailRes.error && !detailRes.loading ? (
          <ErrorState error={detailRes.error} onRetry={() => detailRes.reload()} />
        ) : detailRes.loading && !detail ? (
          <SkeletonRows rows={4} />
        ) : detail ? (
          <div>
            <h4 style={{ margin: '4px 0 10px' }}>
              集合详情{detail.name || detail.title ? ` · ${detail.name || detail.title}` : ''}
            </h4>
            {scalarRows.length ? (
              <dl className="kv">
                {scalarRows.map(([key, value]) => (
                  <div key={key} style={{ display: 'contents' }}>
                    <dt>{LABELS[key] || '其他字段'}</dt>
                    <dd>{key === 'project_id'
                      ? projects.find(pr => pr.id === value)?.name || String(value ?? '—')
                      : key.endsWith('_at') ? formatTime(value)
                        : String(value ?? '—')}</dd>
                  </div>
                ))}
              </dl>
            ) : null}
            <h4 style={{ margin: '18px 0 10px' }}>包含资产（{formatNumber(detailAssets.length)}）</h4>
            {detailAssets.length ? detailAssets.slice(0, 100).map(asset => (
              <div key={asset.id || asset.host || asset.ip} style={{
                display: 'flex', gap: 10, alignItems: 'center',
                padding: '9px 2px', borderBottom: '1px solid var(--hairline-2)'
              }}>
                <span style={{ flex: 1, minWidth: 0 }}>
                  <strong className="ellipsis" style={{ display: 'block' }}
                    title={asset.host || asset.domain || asset.ip || asset.id}>
                    {asset.host || asset.domain || asset.ip || asset.id || '—'}
                  </strong>
                  <span className="muted small"
                    title={[assetServiceLabel(asset), asset.title].filter(Boolean).join(' · ')}>
                    {[assetServiceLabel(asset), asset.title].filter(Boolean).join(' · ')}
                  </span>
                </span>
                {asset.id ? (
                  <Button variant="text" size="sm" onClick={() => onOpenAsset(asset)}>
                    资产详情
                  </Button>
                ) : null}
              </div>
            )) : (
              <p className="muted small">
                详情未直接返回资产列表；可在资产库按集合来源/项目筛选查看。
              </p>
            )}
            <details style={{ marginTop: 16 }}>
              <summary className="muted small" style={{ cursor: 'pointer' }}>
                原始详情数据（JSON）
              </summary>
              <JsonView value={detailRes.data} maxHeight={300} />
            </details>
          </div>
        ) : null
      ) : null}
    </Drawer>
  );
}

/* ---------- 保存视图（localStorage，与旧键兼容） ---------- */
function SavedViews({ filters, scope, onApply }) {
  const toast = useToast();
  const [views, setViews] = useState(() => {
    try {
      const parsed = JSON.parse(localStorage.getItem(SAVED_VIEWS_KEY) || '[]');
      return Array.isArray(parsed) ? parsed.filter(v => v?.name) : [];
    } catch { return []; }
  });
  const [selected, setSelected] = useState('');
  const [name, setName] = useState(null);
  const persist = next => {
    setViews(next);
    try { localStorage.setItem(SAVED_VIEWS_KEY, JSON.stringify(next)); } catch { /* 忽略 */ }
  };
  return (
    <>
      <Select value={selected} placeholder="保存的视图" aria-label="保存的视图"
        options={views.map(v => ({ value: v.name, label: v.name }))}
        onChange={e => {
          const view = views.find(v => v.name === e.target.value);
          setSelected(e.target.value);
          if (view) onApply(view.filters || {}, view.scope || 'all');
        }} />
      <Button size="sm" onClick={() => setName('')}>保存视图</Button>
      {selected ? (
        <Button size="sm" onClick={() => {
          persist(views.filter(v => v.name !== selected));
          setSelected('');
        }}>删除视图</Button>
      ) : null}
      {name !== null ? (
        <Drawer open title="保存当前视图" onClose={() => setName(null)}
          footer={(
            <>
              <Button onClick={() => setName(null)}>取消</Button>
              <Button variant="primary" disabled={!name.trim()} onClick={() => {
                const key = name.trim();
                persist([...views.filter(v => v.name !== key), { name: key, filters, scope }]);
                setSelected(key);
                setName(null);
                toast.success('视图已保存');
              }}>保存</Button>
            </>
          )}>
          <Field label="视图名称" required>
            <Input value={name} maxLength={60} autoFocus
              onChange={e => setName(e.target.value)} />
          </Field>
          <p className="muted small">保存当前筛选条件与资产范围，下次一键恢复。</p>
        </Drawer>
      ) : null}
    </>
  );
}

/* ---------- 资产详情 ---------- */
function AssetDetail({ asset, projects, canWrite, onClose, onEdit }) {
  const factsRes = useResource(
    () => api.get(`/assets/${enc(asset.id)}/facts`).catch(() => ({ facts: [] })),
    [asset.id]);
  const facts = listOf(factsRes.data, 'facts');
  const rows = [
    ['Host', asset.host], ['IP', asset.ip], ['域名', asset.domain],
    ['服务', assetServiceLabel(asset)],
    ['所属项目', asset.project_name
      || projects.find(p => p.id === asset.project_id)?.name || asset.project_id],
    ['环境', environmentLabel(asset.environment)],
    ['重要性', criticalityLabel(asset.criticality)],
    ['地区', [asset.country, asset.province, asset.city].filter(Boolean).join(' / ')],
    ['负责人', asset.responsible_person], ['部门', asset.department],
    ['业务系统', asset.business_system], ['标题/指纹', asset.title],
    ['服务指纹', asset.server], ['来源', sourceLabel(asset.source)],
    ['来源查询', asset.source_query],
    ['标签', Array.isArray(asset.tags) ? asset.tags.join('、') : asset.tags],
    ['首次发现', formatTime(asset.first_seen_at)],
    ['最近发现', formatTime(asset.last_seen_at)],
    ['上次扫描', formatTime(asset.last_scan_at)],
    ['创建时间', formatTime(asset.created_at)],
    ['更新时间', formatTime(asset.updated_at)],
    ['资产 ID', asset.id]
  ];
  const isAsmTask = String(asset.last_scan_task_id || '').startsWith('asmtask_');
  return (
    <Drawer open wide title={asset.host || asset.domain || asset.ip || '资产详情'}
      onClose={onClose}
      footer={(
        <>
          {asset.last_scan_task_id && !isAsmTask ? (
            <Button onClick={() => navigate('vulnerabilities', { task_id: asset.last_scan_task_id })}>
              查看任务漏洞
            </Button>
          ) : null}
          {asset.last_scan_conversation_id ? (
            <Button onClick={() => navigate('vulnerabilities',
              { conversation_id: asset.last_scan_conversation_id })}>查看会话漏洞</Button>
          ) : null}
          {canWrite ? <Button variant="primary" onClick={onEdit}>编辑资产</Button> : null}
        </>
      )}>
      <div style={{ display: 'flex', gap: 8, alignItems: 'center', flexWrap: 'wrap', marginBottom: 14 }}>
        <AssetStatusTag status={asset.status} />
        <RiskTag level={asset.risk_level} />
        <span className="muted small">
          漏洞 {formatNumber(asset.vulnerability_count || 0)} 个
        </span>
      </div>
      <dl className="kv">
        {rows.map(([label, value]) => (
          <div key={label} style={{ display: 'contents' }}>
            <dt>{label}</dt>
            <dd title={typeof value === 'string' ? value : undefined}>{value || '—'}</dd>
          </div>
        ))}
      </dl>
      <h4 style={{ margin: '20px 0 10px' }}>关联项目事实（{formatNumber(facts.length)}）</h4>
      {factsRes.loading ? <SkeletonRows rows={3} />
        : !facts.length ? <p className="muted small">暂无关联事实。</p>
          : facts.map(fact => (
            <div key={fact.id || fact.fact_key} style={{
              borderBottom: '1px solid var(--hairline-2)', padding: '10px 2px'
            }}>
              <div style={{ display: 'flex', gap: 8, alignItems: 'center', flexWrap: 'wrap' }}>
                <span className="mono small" title={fact.fact_key}>{fact.fact_key}</span>
                {fact.category ? (
                  <Tag>{{ target: '目标', service: '服务', credential: '凭据',
                    vulnerability: '漏洞', note: '备注', other: '其他' }[fact.category]
                    || '未知分类'}</Tag>
                ) : null}
                <span style={{ flex: 1 }} />
                {fact.project_id ? (
                  <Button variant="text" size="sm"
                    onClick={() => navigate('projects', { id: fact.project_id, tab: 'facts' })}>
                    打开项目
                  </Button>
                ) : null}
              </div>
              <p className="small" style={{ margin: '6px 0 0' }}>{fact.summary || '—'}</p>
            </div>
          ))}
      <div style={{ marginTop: 18 }}>
        <h4 style={{ marginBottom: 8 }}>原始数据</h4>
        <JsonView value={asset} />
      </div>
    </Drawer>
  );
}

/* ---------- 新建 / 编辑 ---------- */
function AssetEditor({ asset, projects, defaultProjectId, fixedProject, onClose, onSaved }) {
  const toast = useToast();
  const editing = Boolean(asset?.id);
  const [targets, setTargets] = useState('');
  const [values, setValues] = useState(() => ({
    target: targetInputFromAsset(asset),
    host: asset?.host || '', ip: asset?.ip || '', domain: asset?.domain || '',
    port: asset?.port ?? '', protocol: asset?.protocol || '',
    title: asset?.title || '', server: asset?.server || '',
    project_id: asset ? asset.project_id || '' : defaultProjectId || '',
    status: asset?.status || 'active', environment: asset?.environment || '',
    criticality: asset?.criticality || '', country: asset?.country || '',
    province: asset?.province || '', city: asset?.city || '',
    responsible_person: asset?.responsible_person || '',
    department: asset?.department || '', business_system: asset?.business_system || '',
    tags: Array.isArray(asset?.tags) ? asset.tags.join(', ') : ''
  }));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [targetsError, setTargetsError] = useState('');
  const [confirmClose, setConfirmClose] = useState(false);
  const [initialValues] = useState(() => JSON.stringify(values));
  const dirty = editing
    ? JSON.stringify(values) !== initialValues
    : Boolean(targets.trim());
  const requestClose = () => {
    if (busy) return;
    if (dirty) setConfirmClose(true);
    else onClose();
  };
  const update = patch => setValues(prev => ({ ...prev, ...patch }));

  const applyTarget = raw => {
    const parsed = parseAssetTarget(raw);
    update({
      target: raw, host: parsed.host, ip: parsed.ip, domain: parsed.domain,
      port: parsed.port || '', protocol: parsed.protocol
    });
  };

  const submit = async () => {
    if (!editing) {
      const list = splitAssetTargets(targets);
      if (!list.length) {
        setTargetsError('请输入资产地址');
        toast.error('请修正标红的字段后再保存');
        document.getElementById('asset-targets')?.focus();
        return;
      }
      if (list.length > 200) {
        setTargetsError(`一次最多添加 200 个地址，当前 ${formatNumber(list.length)} 个`);
        toast.error('请修正标红的字段后再保存');
        document.getElementById('asset-targets')?.focus();
        return;
      }
      setTargetsError('');
    }
    setError('');
    setBusy(true);
    try {
      if (editing) {
        const parsed = parseAssetTarget(values.target);
        const targetChanged = values.target.trim() !== targetInputFromAsset(asset);
        const payload = {
          host: values.host.trim() || (targetChanged ? parsed.host : ''),
          ip: values.ip.trim().toLowerCase() || (targetChanged ? parsed.ip : ''),
          domain: values.domain.trim() || (targetChanged ? parsed.domain : ''),
          port: Number(values.port || 0) || (targetChanged ? parsed.port : 0),
          protocol: values.protocol.trim().toLowerCase() || (targetChanged ? parsed.protocol : ''),
          title: values.title.trim(), server: values.server.trim(),
          status: values.status || 'active',
          source: asset.source || 'manual',
          source_query: asset.source_query || '',
          country: values.country.trim(), province: values.province.trim(),
          city: values.city.trim(),
          responsible_person: values.responsible_person.trim(),
          department: values.department.trim(),
          business_system: values.business_system.trim(),
          environment: values.environment, criticality: values.criticality,
          project_id: values.project_id || '',
          tags: splitTags(values.tags)
        };
        await api.put(`/assets/${enc(asset.id)}`, payload);
        toast.success('资产已更新');
      } else {
        const list = splitAssetTargets(targets);
        if (!list.length) throw new Error('请输入资产地址');
        if (list.length > 200) throw new Error('一次最多添加 200 个地址');
        const projectID = fixedProject ? defaultProjectId : values.project_id || '';
        const createdAssets = list.map(target => {
          const parsed = parseAssetTarget(target);
          return {
            host: parsed.host || parsed.domain || parsed.ip,
            ip: parsed.ip, domain: parsed.domain, port: parsed.port,
            protocol: parsed.protocol, project_id: projectID, tags: []
          };
        });
        const result = await api.post('/assets/import',
          { assets: createdAssets, source: 'manual' });
        const created = Number(result?.created || 0);
        const updated = Number(result?.updated || 0);
        const skipped = Number(result?.skipped || 0);
        const conflicts = Number(result?.project_conflicts || 0);
        if (!created && !updated && skipped) {
          throw new Error(conflicts
            ? `已跳过 ${conflicts} 条归属不同的重复资产。`
            : '资产未保存，可能已存在且你没有更新权限');
        }
        const parts = [];
        if (created) parts.push(`新增 ${created}`);
        if (updated) parts.push(`合并 ${updated}`);
        if (skipped) parts.push(`跳过 ${skipped}`);
        toast.success(parts.length ? `已写入资产库：${parts.join('，')}` : '资产已添加');
        if (conflicts) toast.warning(`已跳过 ${conflicts} 条归属不同的重复资产。`);
      }
      onSaved();
    } catch (err) {
      setError(errorMessage(err, '保存资产失败'));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Drawer open wide title={editing ? '编辑资产' : '新建资产'} onClose={requestClose}
      footer={(
        <>
          <Button onClick={requestClose} disabled={busy}>取消</Button>
          <Button variant="primary" loading={busy} onClick={submit}>保存</Button>
        </>
      )}>
      {error ? <Alert tone="error">{error}</Alert> : null}
      {!editing ? (
        <>
          <Field label="资产地址" required error={targetsError} htmlFor="asset-targets"
            hint="每行一个，支持 URL / 域名 / IP / host:port，一次最多 200 个">
            <Textarea id="asset-targets" rows={6} value={targets}
              placeholder={'https://example.com\n10.0.0.1:22'}
              invalid={Boolean(targetsError)}
              onChange={e => { setTargets(e.target.value); setTargetsError(''); }} />
          </Field>
          <Field label="所属项目">
            <Select value={values.project_id} placeholder="不绑定项目" disabled={fixedProject}
              options={projectOptions(projects, values.project_id)}
              onChange={e => update({ project_id: e.target.value })} />
          </Field>
        </>
      ) : (
        <>
          <Field label="目标" hint="修改后自动解析 host / IP / 域名 / 端口 / 协议">
            <Input value={values.target} onChange={e => applyTarget(e.target.value)} />
          </Field>
          <div className="form-grid">
            <Field label="Host"><Input value={values.host}
              onChange={e => update({ host: e.target.value })} /></Field>
            <Field label="IP"><Input value={values.ip}
              onChange={e => update({ ip: e.target.value })} /></Field>
            <Field label="域名"><Input value={values.domain}
              onChange={e => update({ domain: e.target.value })} /></Field>
            <Field label="端口"><Input type="number" value={values.port}
              onChange={e => update({ port: e.target.value })} /></Field>
            <Field label="协议">
              <Select value={values.protocol} placeholder="选择协议" options={PROTOCOL_OPTIONS}
                onChange={e => update({ protocol: e.target.value })} />
            </Field>
            <Field label="所属项目">
              <Select value={values.project_id} placeholder="不绑定项目"
                options={projectOptions(projects, values.project_id)}
                onChange={e => update({ project_id: e.target.value })} />
            </Field>
            <Field label="标题/指纹"><Input value={values.title}
              onChange={e => update({ title: e.target.value })} /></Field>
            <Field label="服务指纹"><Input value={values.server}
              onChange={e => update({ server: e.target.value })} /></Field>
            <Field label="状态">
              <Select value={values.status} options={STATUS_OPTIONS}
                onChange={e => update({ status: e.target.value })} />
            </Field>
            <Field label="环境">
              <Select value={values.environment} placeholder="选择环境" options={ENVIRONMENT_OPTIONS}
                onChange={e => update({ environment: e.target.value })} />
            </Field>
            <Field label="重要性">
              <Select value={values.criticality} placeholder="选择重要性" options={CRITICALITY_OPTIONS}
                onChange={e => update({ criticality: e.target.value })} />
            </Field>
            <Field label="标签" hint="逗号分隔">
              <Input value={values.tags} onChange={e => update({ tags: e.target.value })} />
            </Field>
            <Field label="国家/地区"><Input value={values.country}
              onChange={e => update({ country: e.target.value })} /></Field>
            <Field label="省份/州"><Input value={values.province}
              onChange={e => update({ province: e.target.value })} /></Field>
            <Field label="城市"><Input value={values.city}
              onChange={e => update({ city: e.target.value })} /></Field>
            <Field label="负责人"><Input value={values.responsible_person}
              onChange={e => update({ responsible_person: e.target.value })} /></Field>
            <Field label="部门"><Input value={values.department}
              onChange={e => update({ department: e.target.value })} /></Field>
            <Field label="业务系统"><Input value={values.business_system}
              onChange={e => update({ business_system: e.target.value })} /></Field>
          </div>
        </>
      )}
      <Confirm open={confirmClose} title="放弃未保存的修改？" danger
        confirmLabel="放弃修改"
        message="资产表单有未保存的修改，关闭后将丢失。确定放弃吗？"
        onConfirm={() => { setConfirmClose(false); onClose(); }}
        onCancel={() => setConfirmClose(false)} />
    </Drawer>
  );
}

/* ---------- 批量导入 ---------- */
function AssetImport({ projects, defaultProjectId, onClose, onDone }) {
  const toast = useToast();
  const [format, setFormat] = useState('csv');
  const [text, setText] = useState('');
  const [fileName, setFileName] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [confirmClose, setConfirmClose] = useState(false);
  const requestClose = () => {
    if (busy) return;
    if (text.trim() || fileName) setConfirmClose(true);
    else onClose();
  };
  const fileRef = useRef(null);

  const parsed = useMemo(() => {
    if (!text.trim()) return { records: [], error: '' };
    try {
      return {
        records: recordsFromText(text, format,
          { projects, projectId: defaultProjectId, source: 'manual-import' }),
        error: ''
      };
    } catch (err) {
      return { records: [], error: err.message };
    }
  }, [text, format, projects, defaultProjectId]);
  const valid = parsed.records.filter(r => !r.error);
  const invalid = parsed.records.filter(r => r.error);

  const handleFile = async file => {
    if (!file || busy) return;
    const extension = String(file.name || '').split('.').pop().toLowerCase();
    if (!['csv', 'json', 'txt'].includes(extension)) {
      setError('仅支持 .csv / .json / .txt 文件（xlsx 请先另存为 CSV）');
      return;
    }
    if (file.size > 100 * 1024 * 1024) { setError('文件超过 100MB 限制'); return; }
    setError('');
    setFileName(file.name);
    setFormat(extension === 'json' ? 'json' : 'csv');
    setText(await file.text());
  };

  const submit = async () => {
    if (!valid.length) { setError('没有可导入的有效记录'); return; }
    setBusy(true);
    setError('');
    try {
      const result = await api.post('/assets/import', {
        assets: valid.map(r => r.asset), source: 'manual-import'
      });
      toast.success(`导入完成：新增 ${Number(result?.created || 0)}、合并 ${Number(result?.updated || 0)}、跳过 ${Number(result?.skipped || 0)}`);
      if (Number(result?.project_conflicts || 0)) {
        toast.warning(`已跳过 ${result.project_conflicts} 条归属不同的重复资产。`);
      }
      onDone();
    } catch (err) {
      setError(errorMessage(err, '导入失败'));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Drawer open wide title="批量导入资产" onClose={requestClose}
      footer={(
        <>
          <Button onClick={requestClose} disabled={busy}>取消</Button>
          <Button variant="primary" loading={busy} disabled={!valid.length} onClick={submit}>
            导入 {formatNumber(valid.length)} 条
          </Button>
        </>
      )}>
      {error || parsed.error ? <Alert tone="error">{error || parsed.error}</Alert> : null}
      <Toolbar>
        <Select value={format} aria-label="导入格式"
          options={[{ value: 'csv', label: 'CSV' }, { value: 'json', label: 'JSON' }]}
          onChange={e => setFormat(e.target.value)} />
        <Button icon="upload" onClick={() => fileRef.current?.click()}>选择文件</Button>
        <input ref={fileRef} type="file" accept=".csv,.json,.txt" hidden
          onChange={e => handleFile(e.target.files?.[0])} />
        {fileName ? <span className="muted small">{fileName}</span> : null}
        <Toolbar.Spacer />
        <Button size="sm" icon="download"
          onClick={() => downloadTextFile('assets-template.csv', csvTemplate())}>
          下载 CSV 模板
        </Button>
      </Toolbar>
      <Field label={format === 'csv' ? 'CSV 内容' : 'JSON 内容'}
        hint="支持中英文表头别名；先校验预览，错误行不会导入">
        <Textarea code rows={9} value={text}
          placeholder={format === 'csv' ? 'target,project,tags\nhttps://example.com,,web' : '[{"target":"https://example.com"}]'}
          onChange={e => setText(e.target.value)} />
      </Field>
      {parsed.records.length ? (
        <>
          <p className="small">
            共 {formatNumber(parsed.records.length)} 行：有效 {formatNumber(valid.length)}、错误 {formatNumber(invalid.length)}
          </p>
          <Table sortable={false}
            columns={[
              { key: 'rowNumber', label: '行号', width: 70, render: r => r.rowNumber },
              {
                key: 'target', label: '目标', ellipsis: true,
                title: r => r.asset.host || r.asset.domain || r.asset.ip || '',
                render: r => r.asset.host || r.asset.domain || r.asset.ip || '—'
              },
              { key: 'project', label: '所属项目', width: 150, render: r => r.projectName || '—' },
              {
                key: 'result', label: '校验结果', width: 220,
                render: r => r.error
                  ? <span style={{ color: 'var(--danger)' }}>{r.error}</span>
                  : <span style={{ color: 'var(--success)' }}>通过</span>
              }
            ]}
            rows={parsed.records.slice(0, 100)} rowKey={r => r.rowNumber}
            emptyTitle="暂无预览"
          />
          {parsed.records.length > 100
            ? <p className="muted small">仅预览前 100 行，导入将处理全部有效行。</p> : null}
        </>
      ) : (
        <Empty icon="upload" title="粘贴或上传后在此预览校验结果" />
      )}
      <Confirm open={confirmClose} title="放弃未导入的内容？" danger
        confirmLabel="放弃导入"
        message="导入内容尚未提交，关闭后将丢失。确定放弃吗？"
        onConfirm={() => { setConfirmClose(false); onClose(); }}
        onCancel={() => setConfirmClose(false)} />
    </Drawer>
  );
}

/* ---------- 合并 / 绑定 / 批量编辑 ---------- */
function MergeModal({ rows, onClose, onDone }) {
  const toast = useToast();
  const [primaryId, setPrimaryId] = useState(rows[0]?.id || '');
  const [busy, setBusy] = useState(false);
  return (
    <Drawer open title="合并资产" onClose={onClose}
      footer={(
        <>
          <Button onClick={onClose} disabled={busy}>取消</Button>
          <Button variant="primary" loading={busy} onClick={async () => {
            setBusy(true);
            try {
              const result = await api.post('/assets/merge', {
                asset_ids: rows.map(r => r.id),
                primary_id: primaryId || rows[0].id
              });
              toast.success(`合并完成${result?.merged ? `，已合并 ${result.merged} 个资产` : ''}`);
              onDone();
            } catch (err) {
              toast.error(errorMessage(err, '合并资产失败'));
            } finally { setBusy(false); }
          }}>确认合并</Button>
        </>
      )}>
      <p className="muted small" style={{ marginTop: 0 }}>
        选择保留的主资产，其余资产的字段、标签与关联将并入主资产后删除。
      </p>
      {rows.map(row => (
        <label key={row.id} className="check-row" style={{ display: 'flex', marginBottom: 10 }}>
          <input type="radio" name="merge-primary" checked={primaryId === row.id}
            onChange={() => setPrimaryId(row.id)} />
          <span>
            <strong>{row.host || row.domain || row.ip || row.id}</strong>
            <span className="muted small"> · {assetServiceLabel(row)} · {sourceLabel(row.source) || '—'}</span>
          </span>
        </label>
      ))}
    </Drawer>
  );
}

function BindProjectModal({ ids, projects, onClose, onDone }) {
  const toast = useToast();
  const [projectId, setProjectId] = useState('');
  const [unbind, setUnbind] = useState(false);
  const [busy, setBusy] = useState(false);
  return (
    <Drawer open title="绑定项目" onClose={onClose}
      footer={(
        <>
          <Button onClick={onClose} disabled={busy}>取消</Button>
          <Button variant="primary" loading={busy}
            disabled={!unbind && !projectId}
            onClick={async () => {
              setBusy(true);
              try {
                await api.put('/assets/project-binding', {
                  asset_ids: ids, project_id: unbind ? '' : projectId
                });
                toast.success(unbind ? '已解除项目绑定' : '已绑定到项目');
                onDone();
              } catch (err) {
                toast.error(errorMessage(err, '绑定项目失败'));
              } finally { setBusy(false); }
            }}>{unbind ? '解除绑定' : '确认绑定'}</Button>
        </>
      )}>
      <p className="muted small" style={{ marginTop: 0 }}>将所选 {formatNumber(ids.length)} 个资产绑定到项目。</p>
      <Field label="目标项目">
        <Select value={projectId} placeholder="选择项目" disabled={unbind}
          options={projectOptions(projects, projectId)}
          onChange={e => setProjectId(e.target.value)} />
      </Field>
      <label className="check-row">
        <input type="checkbox" checked={unbind} onChange={e => setUnbind(e.target.checked)} />
        <span>解除绑定（不属于任何项目）</span>
      </label>
    </Drawer>
  );
}

function BulkEditModal({ ids, onClose, onDone }) {
  const toast = useToast();
  const [values, setValues] = useState({
    status: '', environment: '', criticality: '', responsible_person: '',
    department: '', business_system: '', add_tags: '', remove_tags: ''
  });
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const update = patch => setValues(prev => ({ ...prev, ...patch }));
  return (
    <Drawer open title={`批量编辑（${formatNumber(ids.length)} 个资产）`} onClose={onClose}
      footer={(
        <>
          <Button onClick={onClose} disabled={busy}>取消</Button>
          <Button variant="primary" loading={busy} onClick={async () => {
            const body = { asset_ids: ids };
            ['status', 'environment', 'criticality', 'responsible_person',
              'department', 'business_system'].forEach(key => {
              const value = String(values[key] || '').trim();
              if (value) body[key] = value;
            });
            const addTags = splitTags(values.add_tags);
            const removeTags = splitTags(values.remove_tags);
            if (addTags.length) body.add_tags = addTags;
            if (removeTags.length) body.remove_tags = removeTags;
            if (Object.keys(body).length === 1) {
              setError('请至少填写一项需要修改的内容');
              return;
            }
            setBusy(true);
            setError('');
            try {
              const result = await api.put('/assets/bulk', body);
              toast.success(`已更新 ${Number(result?.updated || ids.length)} 个资产`);
              onDone();
            } catch (err) {
              setError(errorMessage(err, '批量编辑失败'));
            } finally { setBusy(false); }
          }}>保存</Button>
        </>
      )}>
      {error ? <Alert tone="error">{error}</Alert> : null}
      <p className="muted small" style={{ marginTop: 0 }}>仅提交填写的字段，空白保持原值。</p>
      <div className="form-grid">
        <Field label="状态">
          <Select value={values.status} placeholder="保持原值" options={STATUS_OPTIONS}
            onChange={e => update({ status: e.target.value })} />
        </Field>
        <Field label="环境">
          <Select value={values.environment} placeholder="保持原值" options={ENVIRONMENT_OPTIONS}
            onChange={e => update({ environment: e.target.value })} />
        </Field>
        <Field label="重要性">
          <Select value={values.criticality} placeholder="保持原值" options={CRITICALITY_OPTIONS}
            onChange={e => update({ criticality: e.target.value })} />
        </Field>
        <Field label="负责人">
          <Input value={values.responsible_person}
            onChange={e => update({ responsible_person: e.target.value })} />
        </Field>
        <Field label="部门">
          <Input value={values.department}
            onChange={e => update({ department: e.target.value })} />
        </Field>
        <Field label="业务系统">
          <Input value={values.business_system}
            onChange={e => update({ business_system: e.target.value })} />
        </Field>
        <Field label="添加标签" hint="逗号分隔">
          <Input value={values.add_tags} onChange={e => update({ add_tags: e.target.value })} />
        </Field>
        <Field label="移除标签" hint="逗号分隔">
          <Input value={values.remove_tags}
            onChange={e => update({ remove_tags: e.target.value })} />
        </Field>
      </div>
    </Drawer>
  );
}
