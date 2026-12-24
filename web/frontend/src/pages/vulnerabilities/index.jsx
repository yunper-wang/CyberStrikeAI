import { useEffect, useMemo, useState } from 'react';
import { api, downloadFile, errorMessage } from '../../lib/http.js';
import { useAuth } from '../../lib/auth.jsx';
import { useQuery } from '../../lib/router.js';
import { formatNumber, formatPercent, formatTime } from '../../lib/format.js';
import {
  Alert, Button, Card, Confirm, Drawer, ErrorState, Field, Input, Menu,
  PageHeader, SearchInput, Select, SeverityTag, SkeletonRows, Switch, Table,
  Tag, Textarea, Toolbar, useToast
} from '../../components/ui.jsx';
import {
  EVIDENCE_LEVEL_CODES, EVIDENCE_LEVEL_LABELS, EvidenceLevelTag, FILTER_KEYS,
  SEVERITY_CODES, SEVERITY_LABELS, SORT_OPTIONS, VERIFICATION_CODES,
  VERIFICATION_LABELS, VerificationTag, VulnStatusTag, evidenceLevelOptions,
  filterQuery, hasActiveFilters, hostText, listOf, severityOptions, shortId,
  statsQuery, statusOptions, useResource, verificationOptions
} from './shared.jsx';
import VulnDetail, { RetestDrawer } from './detail.jsx';

/**
 * 漏洞管理：严重度卡（可点筛选）+ 多维筛选（全量进 URL）+ 分组视图
 * （按宿主/任务）+ 列表（sticky 操作列）+ 详情抽屉 + 新建/编辑 +
 * 删除/批量删除/删除筛选结果 + 归档/恢复 + 复测 + 导出 + 告警订阅。
 * 深链接：?id=&q=&severity=&status=&archived=&project_id=&conversation_id=
 * &task_id=&conversation_tag=&task_tag=&assessment_id=&sort=&page=
 * &page_size=&group_by=host|task&selection=&host_q=&task_q=
 */

const enc = encodeURIComponent;
const PAGE_SIZES = [10, 20, 50, 100];

function saveMarkdownFile(filename, content) {
  const url = URL.createObjectURL(new Blob([content || ''], { type: 'text/markdown;charset=utf-8' }));
  const a = document.createElement('a');
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

export default function VulnerabilitiesPage() {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const [query, patch] = useQuery();
  const canWrite = hasPermission('vulnerability:write');
  const canDelete = hasPermission('vulnerability:delete');

  const filters = useMemo(() => ({
    q: query.q || '',
    severity: SEVERITY_CODES.includes(query.severity) ? query.severity : '',
    status: query.status || '',
    verification_status: VERIFICATION_CODES.includes(query.verification_status)
      ? query.verification_status : '',
    evidence_level: EVIDENCE_LEVEL_CODES.includes(query.evidence_level)
      ? query.evidence_level : '',
    archived: ['true', 'all'].includes(query.archived) ? query.archived : '',
    project_id: query.project_id || '',
    conversation_id: query.conversation_id || '',
    task_id: query.task_id || '',
    conversation_tag: query.conversation_tag || '',
    task_tag: query.task_tag || '',
    assessment_id: query.assessment_id || '',
    sort: ['severity', 'latest', 'oldest'].includes(query.sort) ? query.sort : ''
  }), [query]);
  const page = Math.max(1, Number.parseInt(query.page || '1', 10) || 1);
  const pageSize = PAGE_SIZES.includes(Number(query.page_size))
    ? Number(query.page_size) : 20;
  const detailId = (query.id || '').trim();
  const groupView = query.group_by === 'host' || query.group_by === 'task'
    ? query.group_by : '';
  const groupSelection = groupView ? query.selection || '' : '';
  const groupSearchKey = groupView === 'task' ? 'task_q' : 'host_q';
  const groupSearch = groupView ? query[groupSearchKey] || '' : '';

  const [keyword, setKeyword] = useState(filters.q);
  const [groupKeyword, setGroupKeyword] = useState(groupSearch);
  const [selection, setSelection] = useState([]);
  const [editorTarget, setEditorTarget] = useState(undefined);
  const [retestTarget, setRetestTarget] = useState(null);
  const [exporting, setExporting] = useState(false);
  const [confirm, setConfirm] = useState(null);
  const [confirmLoading, setConfirmLoading] = useState(false);
  const [optionsVersion, setOptionsVersion] = useState(0);
  useEffect(() => { setKeyword(filters.q); }, [filters.q]);
  useEffect(() => { setGroupKeyword(groupSearch); }, [groupSearch]);
  useEffect(() => { setSelection([]); }, [JSON.stringify(filters), groupView, groupSelection, page, pageSize]);

  const patchParams = (patchObj, { resetPage = false } = {}) => {
    patch(resetPage ? { ...patchObj, page: null } : patchObj, { replace: true });
  };
  const applyFilter = (key, value) => patchParams({ [key]: value || null }, { resetPage: true });
  const resetFilters = () => {
    const patchObj = { sort: null, selection: null, host_q: null, task_q: null };
    for (const key of FILTER_KEYS) patchObj[key] = null;
    patchParams(patchObj, { resetPage: true });
  };

  const listQuery = {
    ...filterQuery(filters),
    ...(groupSearch ? { [groupSearchKey]: groupSearch } : {}),
    ...(groupView
      ? { group_by: groupView, pagination: 'records', selection: groupSelection || undefined }
      : {}),
    ...(filters.sort ? { sort: filters.sort } : {}),
    summary: 'true', page, limit: pageSize
  };
  const list = useResource(
    () => api.get('/vulnerabilities', listQuery), [JSON.stringify(listQuery)]);
  const rows = listOf(list.data, 'vulnerabilities');
  const total = Number(list.data?.total ?? rows.length);
  const groups = Array.isArray(list.data?.navigation) ? list.data.navigation : [];

  const stats = useResource(
    () => api.get('/vulnerabilities/stats', statsQuery(filters)),
    [JSON.stringify(statsQuery(filters))]);
  const options = useResource(
    () => api.get('/vulnerabilities/filter-options',
      filters.archived ? { archived: filters.archived } : {}),
    [optionsVersion, filters.archived]);
  const projectsRes = useResource(
    () => api.get('/projects', { limit: 500 }).catch(() => ({ projects: [] })), [],
    { skip: !hasPermission('project:read') });
  const projects = listOf(projectsRes.data, 'projects');
  const projectNames = useMemo(
    () => Object.fromEntries(projects.map(p => [p.id, p.name])), [projects]);

  const bySeverity = stats.data?.by_severity || {};
  const byVerification = stats.data?.by_verification_status || {};
  const pendingVerification = Number(
    stats.data?.pending_verification ?? byVerification.pending) || 0;
  const evidenceInsufficientCount = Number(stats.data?.evidence_insufficient) || 0;
  const statTotal = Number(stats.data?.total) || 0;
  const distinctCount = Number(stats.data?.distinct) || 0;

  const reloadAll = () => {
    list.reload(true);
    stats.reload(true);
    setOptionsVersion(v => v + 1);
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

  const toggleArchive = async record => {
    try {
      await api.put(`/vulnerabilities/${enc(record.id)}/archive`,
        { archived: !record.archived });
      toast.success(record.archived ? '漏洞已恢复' : '漏洞已归档');
      reloadAll();
    } catch (err) {
      toast.error(errorMessage(err, '更新归档状态失败'));
    }
  };

  const batchDeleteSelected = () => {
    if (!selection.length) return;
    const ids = [...selection];
    setConfirm({
      title: '批量删除漏洞', confirmLabel: '批量删除', danger: true,
      message: `确定删除所选 ${formatNumber(ids.length)} 条漏洞吗？此操作不可恢复。`,
      run: async () => {
        // 精确批量删除：ids 走 body，后端只删所列条目。
        const result = await api.del('/vulnerabilities/batch', { body: { ids } });
        const deleted = Number(result?.deleted) || 0;
        const failed = Math.max(0, ids.length - deleted);
        if (failed) {
          toast.warning(`成功删除 ${deleted} 条，${formatNumber(failed)} 条删除失败`);
        } else {
          toast.success(`成功删除 ${deleted} 条漏洞`);
        }
        setSelection([]);
        if (detailId && ids.includes(detailId)) patchParams({ id: null });
        reloadAll();
      }
    });
  };

  const deleteFiltered = async () => {
    const queryObj = {
      ...filterQuery(filters),
      ...(groupSearch ? { [groupSearchKey]: groupSearch } : {})
    };
    try {
      const head = await api.get('/vulnerabilities', { ...queryObj, page: 1, limit: 1 });
      const count = Number(head?.total) || 0;
      if (!count) {
        toast.warning('当前筛选条件下没有可删除的漏洞');
        return;
      }
      setConfirm({
        title: '删除筛选结果', confirmLabel: '全部删除', danger: true,
        message: `确定要删除当前筛选条件下的 ${count} 条漏洞吗？此操作不可恢复。`,
        run: async () => {
          // 筛选删除须显式 confirm=true（后端防空筛选误删全部）。
          const result = await api.del('/vulnerabilities/batch',
            { query: { ...queryObj, confirm: 'true' } });
          toast.success(`成功删除 ${Number(result?.deleted) || count} 条漏洞`);
          setSelection([]);
          patchParams({ id: null }, { resetPage: true });
          reloadAll();
        }
      });
    } catch (err) {
      toast.error(errorMessage(err, '删除筛选结果失败'));
    }
  };

  const exportReport = async () => {
    if (exporting) return;
    setExporting(true);
    try {
      const payload = await api.get('/vulnerabilities/export', {
        ...filterQuery(filters),
        ...(groupSearch ? { [groupSearchKey]: groupSearch } : {}),
        mode: 'summary', group_by: 'conversation'
      });
      const files = Array.isArray(payload?.files) ? payload.files : [];
      if (!files.length) {
        toast.warning('当前筛选条件下无可导出漏洞');
        return;
      }
      files.forEach((file, index) => saveMarkdownFile(
        file.filename || `vulnerability-export-${index + 1}.md`, file.content || ''));
      const confirmedTotal = Number(payload?.confirmed_total);
      const unconfirmedTotal = Number(payload?.unconfirmed_total);
      const scopeText = Number.isFinite(confirmedTotal)
        ? `（正文已复现确认 ${formatNumber(confirmedTotal)} 条`
          + `，未确认单列 ${formatNumber(unconfirmedTotal || 0)} 条）`
        : '';
      toast.success((files.length > 1
        ? `已开始下载 ${formatNumber(files.length)} 份报告` : '报告已开始下载') + scopeText);
    } catch (err) {
      toast.error(errorMessage(err, '导出失败'));
    } finally {
      setExporting(false);
    }
  };

  const downloadOne = async record => {
    try {
      const name = await downloadFile(`/vulnerabilities/${enc(record.id)}/download`,
        { query: { format: 'docx' } });
      toast.success(`下载成功${name ? ` · ${name}` : ''}`);
    } catch (err) {
      toast.error(errorMessage(err, '下载失败'));
    }
  };

  const filterOptions = options.data || {};
  const projectFilterOptions = useMemo(() => {
    const ids = Array.isArray(filterOptions.project_ids) ? filterOptions.project_ids : [];
    const merged = new Map(projects.map(p => [p.id, p.name]));
    for (const id of ids) if (!merged.has(id)) merged.set(id, id);
    if (filters.project_id && !merged.has(filters.project_id)) {
      merged.set(filters.project_id, filters.project_id);
    }
    return [...merged.entries()].map(([value, label]) => ({ value, label }));
  }, [filterOptions.project_ids, projects, filters.project_id]);

  const pageError = list.error;
  const FILTER_CHIP_LABELS = {
    q: '关键词', severity: '严重度', status: '状态',
    verification_status: '验证状态', evidence_level: '证据等级', archived: '归档',
    project_id: '项目', conversation_tag: '会话标签', task_tag: '任务标签',
    assessment_id: '深度测评', conversation_id: '会话', task_id: '任务'
  };
  const activeChips = Object.entries(filters)
    .filter(([key, value]) => value && key !== 'sort')
    .map(([key, value]) => ({
      key,
      label: `${FILTER_CHIP_LABELS[key] || key}：${key === 'severity'
        ? SEVERITY_LABELS[value] || value
        : key === 'verification_status' ? VERIFICATION_LABELS[value] || value
        : key === 'evidence_level' ? EVIDENCE_LEVEL_LABELS[value] || value
        : key === 'project_id' ? projectNames[value] || value
          : key === 'archived' ? (value === 'true' ? '已归档' : '含归档')
            : value}`
    }));

  return (
    <div className="pg-vuln">
      <style>{`.pg-vuln .toolbar{row-gap:8px}.pg-vuln .toolbar .select,.pg-vuln .toolbar>.input{border-radius:var(--radius-pill);min-height:34px;padding-left:14px}.pg-vuln .toolbar .select{padding-right:28px;min-width:132px}.pg-vuln .toolbar .search-input{flex:0 1 320px}.pg-vuln .toolbar .search-input .input{border-radius:var(--radius-pill);min-height:34px}.pg-vuln .toolbar .btn:not(.btn-primary):not(.btn-danger):not(.btn-text){border-color:transparent;background:var(--surface-2)}.pg-vuln .toolbar .btn:not(.btn-primary):not(.btn-danger):not(.btn-text):hover:not(:disabled){background:var(--surface-hover)}.pg-vuln .grid-stats{padding-bottom:18px;border-bottom:1px solid var(--hairline-2);margin-bottom:22px!important}.pg-vuln .stat-value,.pg-vuln .table td{font-variant-numeric:tabular-nums}.pg-vuln .card-head{padding-bottom:10px}.pg-vuln h4{font-size:14px}.pg-vuln .kv{row-gap:10px}.pg-vuln .tabs{margin-bottom:20px}.pg-vuln details>summary{padding:4px 0}.pg-vuln details>summary:hover{color:var(--brand)}.pg-vuln .sev-stat{border-radius:0;padding-bottom:12px}.pg-vuln .sev-stat:hover .stat-value{color:var(--brand)}.pg-vuln .sev-stat[aria-pressed="true"] .stat-label{color:var(--text)}.pg-vuln .table .input,.pg-vuln .table .select{min-height:32px;border-radius:8px}.pg-vuln .sheet-body .toolbar .select{min-width:0}`}</style>
      <PageHeader title="漏洞管理" description="资产、上报与处置进展：筛选、分组、复测与导出。"
        actions={(
          <>
            <AlertSubscription />
            <Button icon="download" loading={exporting} onClick={exportReport}>导出报告</Button>
            {canWrite ? (
              <Button variant="primary" icon="plus" onClick={() => setEditorTarget(null)}>
                新建漏洞
              </Button>
            ) : null}
          </>
        )} />

      {/* 严重度卡：一行六卡，可点切换筛选，不与筛选区拥挤 */}
      <div className="grid grid-stats" style={{
        gridTemplateColumns: 'repeat(auto-fit, minmax(150px, 1fr))'
      }}>
        <SeverityCard label="总漏洞数" value={statTotal} active={!filters.severity}
          sub={distinctCount && distinctCount !== statTotal
            ? `${formatNumber(distinctCount)} 个独立漏洞` : '全部严重度'}
          onClick={() => applyFilter('severity', '')} />
        {SEVERITY_CODES.map(code => {
          const count = Number(bySeverity[code]) || 0;
          const active = filters.severity === code;
          return (
            <SeverityCard key={code} label={SEVERITY_LABELS[code]} severity={code}
              value={count} active={active}
              sub={`${active ? '已筛选 · ' : ''}${statTotal ? formatPercent((count / statTotal) * 100) : '0.0%'}`}
              onClick={() => applyFilter('severity', active ? '' : code)} />
          );
        })}
      </div>

      {/* 验证计数行：紧凑文本按钮，可点切换验证筛选（计数口径同统计筛选） */}
      <div role="group" aria-label="验证状态计数" style={{
        display: 'flex', gap: 6, flexWrap: 'wrap', alignItems: 'center',
        margin: '-8px 0 18px'
      }}>
        <span className="muted small">验证：</span>
        {VERIFICATION_CODES.map(code => {
          const active = filters.verification_status === code;
          const count = code === 'pending'
            ? pendingVerification : Number(byVerification[code]) || 0;
          return (
            <button key={code} type="button" aria-pressed={active}
              className="btn btn-sm"
              style={{
                borderRadius: 'var(--radius-pill)',
                borderColor: active ? 'var(--brand)' : 'transparent',
                background: active ? 'var(--brand-soft)' : 'var(--surface-2)',
                fontWeight: active ? 600 : undefined
              }}
              onClick={() => applyFilter(
                'verification_status', active ? '' : code)}>
              {VERIFICATION_LABELS[code]} {formatNumber(count)}
            </button>
          );
        })}
        {evidenceInsufficientCount > 0 ? (
          <span className="small" role="status" style={{ color: 'var(--danger)' }}>
            证据不足（严重/高危未达 L3）{formatNumber(evidenceInsufficientCount)} 条
          </span>
        ) : null}
      </div>

      {stats.error && !stats.loading ? (
        <div style={{ marginBottom: 12 }}>
          <Alert tone="warning"
            action={<Button size="sm" icon="refresh" onClick={() => stats.reload()}>重试统计</Button>}>
            严重度统计加载失败，列表仍可正常使用：{errorMessage(stats.error)}
          </Alert>
        </div>
      ) : null}
      <Card>
        <div>
          {activeChips.length ? (
            <div role="status" style={{ display: 'flex', gap: 6, flexWrap: 'wrap', alignItems: 'center', marginBottom: 10 }}>
              <span className="muted small">已启用筛选：</span>
              {activeChips.map(chip => (
                <Tag key={chip.key} tone="info" className="filter-chip">
                  {chip.label}
                  <button type="button" aria-label={`移除筛选 ${chip.label}`}
                    style={{ background: 'none', border: 0, cursor: 'pointer', color: 'inherit', padding: '0 0 0 4px' }}
                    onClick={() => applyFilter(chip.key, '')}>×</button>
                </Tag>
              ))}
              <Button variant="text" size="sm" onClick={resetFilters}>清除全部</Button>
            </div>
          ) : null}
          <Toolbar>
            <SearchInput value={keyword} placeholder="搜索标题、目标、类型…"
              onChange={setKeyword}
              onSubmit={v => applyFilter('q', v.trim())} />
            <Button icon="search" onClick={() => applyFilter('q', keyword.trim())}>搜索</Button>
            <Select value={filters.status} placeholder="全部状态" aria-label="漏洞状态"
              options={statusOptions}
              onChange={e => applyFilter('status', e.target.value)} />
            <Select value={filters.verification_status} placeholder="全部验证状态"
              aria-label="验证状态"
              options={verificationOptions.map(option => ({
                ...option,
                label: `${option.label}（${formatNumber(
                  option.value === 'pending'
                    ? pendingVerification
                    : Number(byVerification[option.value]) || 0)}）`
              }))}
              onChange={e => applyFilter('verification_status', e.target.value)} />
            <Select value={filters.evidence_level} placeholder="全部证据等级"
              aria-label="证据等级" options={evidenceLevelOptions}
              onChange={e => applyFilter('evidence_level', e.target.value)} />
            <Select value={filters.archived} aria-label="归档状态"
              options={[
                { value: '', label: '未归档' },
                { value: 'true', label: '已归档' },
                { value: 'all', label: '全部（含归档）' }
              ]}
              onChange={e => applyFilter('archived', e.target.value)} />
            <Select value={filters.project_id} placeholder="全部项目" aria-label="所属项目"
              options={projectFilterOptions}
              onChange={e => applyFilter('project_id', e.target.value)} />
            <Select value={filters.sort} placeholder="默认顺序" aria-label="排序"
              options={SORT_OPTIONS}
              onChange={e => patchParams({ sort: e.target.value || null }, { resetPage: true })} />
            <Select value={groupView} aria-label="分组视图"
              options={[
                { value: '', label: '不分组' },
                { value: 'host', label: '按宿主分组' },
                { value: 'task', label: '按任务分组' }
              ]}
              onChange={e => patchParams({
                group_by: e.target.value || null, selection: null,
                host_q: null, task_q: null
              }, { resetPage: true })} />
            <Button onClick={resetFilters}
              disabled={!hasActiveFilters(filters) && !filters.sort && !groupView}>
              重置筛选
            </Button>
          </Toolbar>
          <details style={{ marginBottom: 4 }}
            open={Boolean(filters.conversation_tag || filters.task_tag
              || filters.assessment_id || filters.conversation_id || filters.task_id)}>
            <summary className="muted small" style={{ cursor: 'pointer', padding: '4px 0' }}>
              来源筛选（会话/任务标签、深度测评）
              {(filters.conversation_tag || filters.task_tag || filters.assessment_id
                || filters.conversation_id || filters.task_id) ? ' · 已启用' : ''}
            </summary>
          <Toolbar>
            <Select value={filters.conversation_tag} placeholder="会话标签" aria-label="会话标签"
              options={(filterOptions.conversation_tags || [])
                .map(v => ({ value: v, label: v }))}
              onChange={e => applyFilter('conversation_tag', e.target.value)} />
            <Select value={filters.task_tag} placeholder="任务标签" aria-label="任务标签"
              options={(filterOptions.task_tags || []).map(v => ({ value: v, label: v }))}
              onChange={e => applyFilter('task_tag', e.target.value)} />
            <Select value={filters.assessment_id} placeholder="深度测评" aria-label="深度测评"
              options={(filterOptions.assessment_ids || [])
                .map(v => ({ value: v, label: shortId(v, 16) }))}
              onChange={e => applyFilter('assessment_id', e.target.value)} />
            {filters.conversation_id ? (
              <Tag tone="info">
                会话 {shortId(filters.conversation_id, 10)}
                <button type="button" className="btn btn-text btn-sm"
                  onClick={() => applyFilter('conversation_id', '')}>清除</button>
              </Tag>
            ) : null}
            {filters.task_id ? (
              <Tag tone="info">
                任务 {shortId(filters.task_id, 10)}
                <button type="button" className="btn btn-text btn-sm"
                  onClick={() => applyFilter('task_id', '')}>清除</button>
              </Tag>
            ) : null}
            <Toolbar.Spacer />
            <span className="muted small">
              {total ? `显示 ${formatNumber((page - 1) * pageSize + 1)}–${formatNumber(Math.min(page * pageSize, total))} / 共 ${formatNumber(total)} 条`
                : '暂无漏洞记录'}
              {canDelete ? ' · 勾选行可批量操作' : ''}
            </span>
            <Button icon="refresh" loading={list.loading}
              onClick={() => { list.reload(); stats.reload(true); }}>刷新</Button>
          </Toolbar>
          </details>
          {(selection.length || (canDelete && !groupSelection && !groupSearch && hasActiveFilters(filters))) ? (
            <div role="toolbar" aria-label="批量操作" style={{
              display: 'flex', gap: 8, flexWrap: 'wrap', alignItems: 'center',
              padding: '9px 14px', margin: '4px 0 10px',
              borderRadius: 'var(--radius-pill)',
              background: 'var(--brand-soft)', fontSize: 'var(--fs-sm)'
            }}>
              <strong className="small">
                {selection.length
                  ? `已选 ${formatNumber(selection.length)} 项（仅本页，翻页/筛选将清除选择）`
                  : '批量操作'}
              </strong>
              {canDelete && selection.length ? (
                <Button size="sm" variant="danger" icon="trash" onClick={batchDeleteSelected}>
                  批量删除（{formatNumber(selection.length)}）
                </Button>
              ) : null}
              {selection.length ? (
                <>
                  <span style={{ flex: 1 }} />
                  <Button size="sm" variant="text" icon="x" onClick={() => setSelection([])}>
                    清除选择
                  </Button>
                </>
              ) : null}
              {canDelete && !groupSelection && !groupSearch && hasActiveFilters(filters) ? (
                <Button size="sm" variant="danger" onClick={deleteFiltered}>
                  删除筛选结果（共 {formatNumber(total)} 条）
                </Button>
              ) : null}
            </div>
          ) : null}
        </div>

        <div style={{ display: 'flex', alignItems: 'stretch', flexWrap: 'wrap' }}>
          {groupView ? (
            <GroupNavigator
              groups={groups} groupView={groupView} selection={groupSelection}
              keyword={groupKeyword} setKeyword={setGroupKeyword}
              onSearch={v => patchParams(
                { [groupSearchKey]: v || null, selection: null }, { resetPage: true })}
              onSelect={value => patchParams(
                { selection: value || null }, { resetPage: true })}
            />
          ) : null}
          <div style={{ flex: '1 1 560px', minWidth: 0 }}>
            {pageError && !list.loading ? (
              <ErrorState error={pageError} onRetry={() => { list.reload(); stats.reload(true); }} />
            ) : (
              <Table id="vulnerabilities" tableTools stickyFirstColumn sortable={false}
                columns={[
                  {
                    key: 'title', label: '漏洞名称', ellipsis: true, title: r => r.title || '',
                    render: r => (
                      <span>
                        <strong title={r.title}>{r.title || '—'}</strong>
                        <div className="muted small ellipsis"
                          title={[r.type,
                            r.project_id ? projectNames[r.project_id] || '' : '',
                            r.case_id ? '已归并' : '',
                            r.assessment_id ? '深度测评' : '',
                            r.archived ? '已归档' : ''].filter(Boolean).join(' · ')}>
                          {[r.type,
                            r.project_id ? projectNames[r.project_id] || '' : '',
                            r.case_id ? '已归并' : '',
                            r.assessment_id ? '深度测评' : '',
                            r.archived ? '已归档' : ''].filter(Boolean).join(' · ') || ' '}
                        </div>
                      </span>
                    )
                  },
                  {
                    key: 'severity', label: '严重度', width: 90,
                    render: r => <SeverityTag severity={r.severity} />
                  },
                  {
                    key: 'status', label: '状态 / 验证', width: 170,
                    render: r => (
                      <span style={{
                        display: 'inline-flex', gap: 4, flexWrap: 'wrap',
                        alignItems: 'center'
                      }}>
                        <VulnStatusTag status={r.status} />
                        <VerificationTag vuln={r} />
                        <EvidenceLevelTag vuln={r} compact />
                      </span>
                    )
                  },
                  {
                    key: 'target', label: '目标 / 宿主', width: 220, ellipsis: true,
                    title: r => [r.target, hostText(r)].filter(Boolean).join(' · '),
                    render: r => (
                      <span>
                        <span className="mono small" title={r.target}>{r.target || '—'}</span>
                        {hostText(r) && hostText(r) !== r.target
                          ? (
                            <div className="muted small ellipsis" title={hostText(r)}>
                              {hostText(r)}
                            </div>
                          ) : null}
                      </span>
                    )
                  },
                  {
                    key: 'conversation_tag', label: '来源', width: 150, ellipsis: true,
                    title: r => [r.conversation_tag, r.task_tag, r.conversation_id]
                      .filter(Boolean).join(' · '),
                    render: r => {
                      const tags = [r.conversation_tag, r.task_tag].filter(Boolean);
                      return (
                        <span>
                          {tags.length ? tags.map(t => <Tag key={t}>{t}</Tag>) : '—'}
                          {r.conversation_id ? (
                            <div className="faint small mono">
                              {shortId(r.conversation_id, 10)}
                            </div>
                          ) : null}
                        </span>
                      );
                    }
                  },
                  {
                    key: 'created_at', label: '创建时间', width: 150,
                    render: r => (
                      <span title={formatTime(r.created_at, { seconds: true })}>
                        {formatTime(r.created_at)}
                      </span>
                    )
                  }
                ]}
                rows={rows} rowKey={r => r.id} loading={list.loading}
                emptyTitle={hasActiveFilters(filters) || groupView
                  ? '没有符合条件的结果' : '暂无漏洞记录'}
                emptyDescription={hasActiveFilters(filters) || groupView
                  ? '当前筛选下没有漏洞，试试放宽条件。'
                  : 'Agent 上报或手动新建的漏洞会显示在这里。'}
                emptyAction={(hasActiveFilters(filters) || groupView) ? (
                  <Button size="sm" onClick={resetFilters}>清除筛选</Button>
                ) : canWrite ? (
                  <Button size="sm" variant="primary" icon="plus"
                    onClick={() => setEditorTarget(null)}>新建漏洞</Button>
                ) : null}
                onRowClick={r => patchParams({ id: r.id })}
                selection={canDelete ? {
                  selected: new Set(selection),
                  onToggle: (row, checked) => setSelection(prev => checked
                    ? [...new Set([...prev, row.id])]
                    : prev.filter(id => id !== row.id)),
                  onToggleAll: checked => setSelection(prev => checked
                    ? [...new Set([...prev, ...rows.map(r => r.id)])]
                    : prev.filter(id => !rows.some(r => r.id === id)))
                } : undefined}
                pagination={{
                  page, pageSize, total,
                  onPage: p => patchParams({ page: p > 1 ? p : null }),
                  onPageSize: size => patchParams(
                    { page_size: size !== 20 ? size : null }, { resetPage: true })
                }}
                actions={r => (
                  <>
                    <Button variant="text" size="sm"
                      onClick={() => patchParams({ id: r.id })}>详情</Button>
                    {canWrite ? (
                      <Button variant="text" size="sm"
                        onClick={() => setEditorTarget(r)}>编辑</Button>
                    ) : null}
                    <Menu label="更多操作" icon="dots" size="sm" align="right" items={[
                      ...(canWrite ? [{
                        key: 'retest', label: '复测', onClick: () => setRetestTarget(r)
                      }] : []),
                      ...(canWrite && !r.project_archived ? [{
                        key: 'archive', label: r.archived ? '恢复' : '归档',
                        onClick: () => toggleArchive(r)
                      }] : []),
                      { key: 'download', label: '下载', icon: 'download', onClick: () => downloadOne(r) },
                      ...(canDelete ? [
                        { separator: true },
                        {
                          key: 'delete', label: '删除', icon: 'trash', danger: true,
                          onClick: () => setConfirm({
                            title: '删除漏洞', confirmLabel: '删除', danger: true,
                            message: `确定删除漏洞「${r.title || r.id}」吗？此操作不可恢复。`,
                            run: async () => {
                              await api.del(`/vulnerabilities/${enc(r.id)}`);
                              toast.success('漏洞已删除');
                              if (detailId === r.id) patchParams({ id: null });
                              reloadAll();
                            }
                          })
                        }
                      ] : [])
                    ]} />
                  </>
                )}
              />
            )}
          </div>
        </div>
      </Card>

      {detailId ? (
        <VulnDetail vulnId={detailId} canWrite={canWrite}
          onClose={() => patchParams({ id: null })}
          onEdit={vuln => setEditorTarget(vuln)}
          onOpenVuln={id => patchParams({ id })}
          onChanged={() => { list.reload(true); stats.reload(true); }} />
      ) : null}
      {editorTarget !== undefined ? (
        <VulnEditor vuln={editorTarget} projects={projects}
          onClose={() => setEditorTarget(undefined)}
          onSaved={() => { setEditorTarget(undefined); reloadAll(); }} />
      ) : null}
      {retestTarget ? (
        <RetestDrawer vuln={retestTarget} onClose={() => setRetestTarget(null)} />
      ) : null}
      <Confirm open={Boolean(confirm)} title={confirm?.title} message={confirm?.message}
        danger={confirm?.danger} confirmLabel={confirm?.confirmLabel}
        loading={confirmLoading} onConfirm={runConfirm} onCancel={() => setConfirm(null)} />
    </div>
  );
}

function SeverityCard({ label, value, sub, severity, active, onClick }) {
  return (
    <button type="button" onClick={onClick} aria-pressed={active}
      className="card stat sev-stat"
      style={{
        textAlign: 'left', cursor: 'pointer', font: 'inherit',
        borderBottom: active ? '2px solid var(--brand)' : '2px solid transparent'
      }}>
      <span className="stat-label">
        {severity ? <SeverityTag severity={severity} /> : label}
      </span>
      <span className="stat-value">{formatNumber(value)}</span>
      <span className="stat-sub">{sub}</span>
    </button>
  );
}

/* ---------- 分组导航 ---------- */
function groupLabel(node, groupView) {
  if (node.label) return node.label;
  const key = String(node.key || '');
  if (key.startsWith('host:')) return key.slice(5) || '未知宿主';
  if (key.startsWith('task:')) return `任务 ${shortId(key.slice(5), 12)}`;
  if (key.startsWith('queue:')) return `任务队列 ${shortId(key.slice(6), 12)}`;
  if (key.startsWith('assessment:')) return `深度测评 ${shortId(key.slice(11), 12)}`;
  return key || (groupView === 'host' ? '未知宿主' : '未命名分组');
}

function GroupNavigator({ groups, groupView, selection, keyword, setKeyword, onSearch, onSelect }) {
  const renderNode = (node, depth) => (
    <div key={node.key}>
      <button type="button"
        className={`menu-item${selection === node.key ? ' active' : ''}`}
        style={{
          display: 'flex', width: '100%', alignItems: 'center', gap: 8,
          paddingLeft: 10 + depth * 16,
          background: selection === node.key ? 'var(--brand-soft)' : undefined,
          fontWeight: selection === node.key ? 600 : undefined
        }}
        onClick={() => onSelect(selection === node.key ? '' : node.key)}>
        <span className="ellipsis" style={{ flex: 1, textAlign: 'left' }}
          title={groupLabel(node, groupView)}>
          {groupLabel(node, groupView)}
        </span>
        {node.pending ? <Tag tone="warning">{formatNumber(node.pending)} 待处理</Tag> : null}
        <Tag>{formatNumber(node.count ?? 0)}</Tag>
      </button>
      {(node.children || []).map(child => renderNode(child, depth + 1))}
    </div>
  );
  return (
    <aside aria-label={groupView === 'host' ? '按宿主分组' : '按任务分组'}
      style={{
        flex: '0 1 280px', minWidth: 230,
        borderRight: '1px solid var(--hairline-2)', padding: '2px 18px 2px 0',
        marginRight: 20
      }}>
      <SearchInput value={keyword}
        placeholder={groupView === 'host' ? '搜索宿主…' : '搜索任务…'}
        onChange={setKeyword} onSubmit={v => onSearch(v.trim())} />
      <div style={{ marginTop: 10, maxHeight: 560, overflowY: 'auto' }}>
        <button type="button" className="menu-item"
          style={{
            display: 'flex', width: '100%', alignItems: 'center',
            background: !selection ? 'var(--brand-soft)' : undefined,
            fontWeight: !selection ? 600 : undefined
          }}
          onClick={() => onSelect('')}>
          <span style={{ flex: 1, textAlign: 'left' }}>全部</span>
        </button>
        {groups.length ? groups.map(node => renderNode(node, 0))
          : <p className="muted small" style={{ padding: '8px 10px' }}>暂无分组数据</p>}
      </div>
    </aside>
  );
}

/* ---------- 新建 / 编辑 ---------- */
const EMPTY_VULN = {
  title: '', severity: '', status: 'open', type: '', target: '', project_id: '',
  conversation_id: '', conversation_tag: '', task_tag: '', description: '',
  preconditions: '', reproduction_steps: '', evidence: '', impact: '',
  recommendation: '', retest_notes: '', evidence_level: 'L1',
  poc_script: '', request_evidence: '', response_evidence: ''
};

function VulnEditor({ vuln, projects, onClose, onSaved }) {
  const toast = useToast();
  const editing = Boolean(vuln?.id);
  const [values, setValues] = useState(() => editing ? {
    ...EMPTY_VULN,
    title: vuln.title || '', severity: vuln.severity || '',
    status: vuln.status || 'open', type: vuln.type || '',
    target: vuln.target || '', project_id: vuln.project_id || '',
    conversation_id: vuln.conversation_id || '',
    conversation_tag: vuln.conversation_tag || '', task_tag: vuln.task_tag || '',
    description: vuln.description || '', preconditions: vuln.preconditions || '',
    reproduction_steps: vuln.reproduction_steps || '', evidence: vuln.evidence || '',
    impact: vuln.impact || '', recommendation: vuln.recommendation || '',
    retest_notes: vuln.retest_notes || '',
    evidence_level: vuln.evidence_level || 'L1',
    poc_script: vuln.poc_script || '',
    request_evidence: vuln.request_evidence || '',
    response_evidence: vuln.response_evidence || ''
  } : EMPTY_VULN);
  const [saving, setSaving] = useState(false);
  const [loadError, setLoadError] = useState(null);
  const [errors, setErrors] = useState({});
  const [confirmClose, setConfirmClose] = useState(false);
  const [initialSnapshot, setInitialSnapshot] = useState(null);
  const dirty = initialSnapshot !== null
    && JSON.stringify(values) !== initialSnapshot;
  const requestClose = () => {
    if (saving) return;
    if (dirty) setConfirmClose(true);
    else onClose();
  };
  const update = patch => {
    setValues(prev => ({ ...prev, ...patch }));
    setErrors(prev => {
      const next = { ...prev };
      for (const key of Object.keys(patch)) delete next[key];
      return next;
    });
  };

  /* 编辑时按 id 拉全量（列表行可能只有摘要字段） */
  useEffect(() => {
    if (!editing) return undefined;
    let cancelled = false;
    api.get(`/vulnerabilities/${enc(vuln.id)}`)
      .then(payload => {
        if (cancelled) return;
        const full = payload?.vulnerability || payload;
        if (!full?.id) return;
        setValues(prev => {
          const next = {
            ...prev,
            ...Object.fromEntries(Object.keys(EMPTY_VULN)
              .map(key => [key, full[key] ?? prev[key]]))
          };
          setInitialSnapshot(JSON.stringify(next));
          return next;
        });
      })
      .catch(err => { if (!cancelled) setLoadError(err); });
    return () => { cancelled = true; };
  }, [editing, vuln?.id]);

  // 新建时以初始空表单为脏检查基线（编辑时等全量加载后设置）
  useEffect(() => {
    if (!editing) setInitialSnapshot(JSON.stringify(EMPTY_VULN));
  }, [editing]);

  const submit = async () => {
    const nextErrors = {};
    if (!values.title.trim()) nextErrors.title = '请填写漏洞标题';
    if (!values.severity) nextErrors.severity = '请选择严重程度';
    setErrors(nextErrors);
    const firstKey = ['title', 'severity'].find(k => nextErrors[k]);
    if (firstKey) {
      toast.error('请修正标红的字段后再保存');
      document.getElementById(`vuln-${firstKey}`)?.focus();
      return;
    }
    const trim = v => String(v || '').trim();
    const body = {
      title: trim(values.title), severity: values.severity,
      status: values.status || 'open', type: trim(values.type),
      target: trim(values.target), description: values.description || '',
      preconditions: values.preconditions || '',
      reproduction_steps: values.reproduction_steps || '',
      evidence: values.evidence || '', impact: values.impact || '',
      recommendation: values.recommendation || '',
      retest_notes: values.retest_notes || '',
      evidence_level: values.evidence_level || 'L1',
      poc_script: values.poc_script || '',
      request_evidence: values.request_evidence || '',
      response_evidence: values.response_evidence || '',
      project_id: trim(values.project_id),
      conversation_tag: trim(values.conversation_tag),
      task_tag: trim(values.task_tag)
    };
    if (!editing) body.conversation_id = trim(values.conversation_id);
    setSaving(true);
    try {
      if (editing) await api.put(`/vulnerabilities/${enc(vuln.id)}`, body);
      else await api.post('/vulnerabilities', body);
      toast.success(editing ? '漏洞已保存' : '漏洞已创建');
      onSaved();
    } catch (err) {
      toast.error(errorMessage(err, '保存漏洞失败'));
    } finally {
      setSaving(false);
    }
  };

  const projectOpts = projects
    .filter(p => (p.status || 'active') === 'active' || p.id === values.project_id)
    .map(p => ({
      value: p.id,
      label: (p.status || 'active') === 'archived' ? `${p.name}（已归档）` : p.name
    }));

  return (
    <Drawer open wide title={editing ? '编辑漏洞' : '新建漏洞'} onClose={requestClose}
      footer={(
        <>
          <Button onClick={requestClose} disabled={saving}>取消</Button>
          <Button variant="primary" loading={saving} onClick={submit}>保存</Button>
        </>
      )}>
      {loadError ? (
        <p className="small" style={{ color: 'var(--danger)' }}>
          获取漏洞全量失败：{errorMessage(loadError)}（可继续编辑已加载字段）
        </p>
      ) : null}
      <Field label="标题" required error={errors.title} htmlFor="vuln-title">
        <Input id="vuln-title" value={values.title} placeholder="/api/login 存在 SQL 注入"
          invalid={Boolean(errors.title)}
          onChange={e => update({ title: e.target.value })} />
      </Field>
      <div className="form-grid">
        <Field label="严重程度" required error={errors.severity} htmlFor="vuln-severity">
          <Select id="vuln-severity" value={values.severity} placeholder="选择严重程度"
            invalid={Boolean(errors.severity)}
            options={severityOptions}
            onChange={e => update({ severity: e.target.value })} />
        </Field>
        <Field label="状态">
          <Select value={values.status} options={statusOptions}
            onChange={e => update({ status: e.target.value })} />
        </Field>
        <Field label="证据等级" hint="L1 线索 / L2 请求响应 / L3 可复现 PoC / L4 独立复现确认">
          <Select value={values.evidence_level || 'L1'} options={evidenceLevelOptions}
            aria-label="证据等级"
            onChange={e => update({ evidence_level: e.target.value })} />
        </Field>
        <Field label="目标">
          <Input value={values.target} placeholder="精确到 URL/IP:端口/接口路径/参数名"
            onChange={e => update({ target: e.target.value })} />
        </Field>
        <Field label="漏洞类型">
          <Input value={values.type} placeholder="如：SQL注入、XSS、CSRF等"
            onChange={e => update({ type: e.target.value })} />
        </Field>
        <Field label="所属项目">
          <Select value={values.project_id} placeholder="不绑定项目" options={projectOpts}
            onChange={e => update({ project_id: e.target.value })} />
        </Field>
        {!editing ? (
          <Field label="来源会话 ID">
            <Input value={values.conversation_id}
              onChange={e => update({ conversation_id: e.target.value })} />
          </Field>
        ) : null}
        <Field label="会话标签">
          <Input value={values.conversation_tag}
            onChange={e => update({ conversation_tag: e.target.value })} />
        </Field>
        <Field label="任务标签">
          <Input value={values.task_tag}
            onChange={e => update({ task_tag: e.target.value })} />
        </Field>
      </div>
      {[
        ['description', '描述', '说明漏洞摘要、触发点、异常现象和为什么可被利用。', 3],
        ['preconditions', '前置条件', '登录状态、权限、账号、Header/Cookie、特定数据、环境/版本；无则写无。', 2],
        ['reproduction_steps', '复现步骤', '按 1/2/3 编号，写清入口、参数、payload、执行命令、观察点。', 4],
        ['evidence', '证据概述', '证据结论概述；原文分别填入下方 PoC / 请求 / 响应证据。', 3],
        ['poc_script', 'PoC 脚本', '可复现的脚本或命令原文（L3 证据）。', 4],
        ['request_evidence', '请求证据', '原始请求原文（方法、路径、Header、Body）。', 4],
        ['response_evidence', '响应证据', '原始响应原文（状态码、Header、关键 Body）。', 4],
        ['impact', '影响', '结合已验证事实说明实际影响，例如越权读取哪些数据。', 3],
        ['recommendation', '修复建议', '写具体修复点和复测标准。', 3],
        ['retest_notes', '复测方式', '修复后如何验证漏洞已关闭，包括应返回的状态码、错误信息或访问控制结果。', 3]
      ].map(([key, label, placeholder, rows]) => (
        <Field key={key} label={label}>
          <Textarea rows={rows} value={values[key]} placeholder={placeholder}
            onChange={e => update({ [key]: e.target.value })} />
        </Field>
      ))}
      <Confirm open={confirmClose} title="放弃未保存的修改？" danger
        confirmLabel="放弃修改"
        message="漏洞表单有未保存的修改，关闭后将丢失。确定放弃吗？"
        onConfirm={() => { setConfirmClose(false); onClose(); }}
        onCancel={() => setConfirmClose(false)} />
    </Drawer>
  );
}

/* ---------- 告警订阅 ---------- */
function AlertSubscription() {
  const toast = useToast();
  const [open, setOpen] = useState(false);
  const [enabled, setEnabled] = useState(false);
  const [minSeverity, setMinSeverity] = useState('high');
  const [loading, setLoading] = useState(false);
  const [saving, setSaving] = useState(false);

  const openDrawer = async () => {
    setOpen(true);
    setLoading(true);
    try {
      const payload = await api.get('/vulnerability-alerts/subscription');
      const sub = payload?.subscription || payload || {};
      setEnabled(Boolean(sub.enabled));
      setMinSeverity(sub.min_severity || 'high');
    } catch (err) {
      toast.error(errorMessage(err, '读取告警订阅失败'));
    } finally {
      setLoading(false);
    }
  };

  return (
    <>
      <Button icon="alert" onClick={openDrawer}>告警订阅</Button>
      {open ? (
        <Drawer open title="漏洞告警订阅" onClose={() => setOpen(false)}
          footer={(
            <>
              <Button onClick={() => setOpen(false)} disabled={saving}>取消</Button>
              <Button variant="primary" loading={saving} disabled={loading}
                onClick={async () => {
                  setSaving(true);
                  try {
                    await api.put('/vulnerability-alerts/subscription', {
                      enabled, min_severity: minSeverity
                    });
                    toast.success('告警订阅已保存');
                    setOpen(false);
                  } catch (err) {
                    toast.error(errorMessage(err, '保存告警订阅失败'));
                  } finally {
                    setSaving(false);
                  }
                }}>保存订阅</Button>
            </>
          )}>
          {loading ? <SkeletonRows rows={3} /> : (
            <>
              <p className="muted small" style={{ marginTop: 0 }}>
                新漏洞达到最低严重度时，通过已绑定的机器人渠道推送告警。
              </p>
              <div style={{ marginBottom: 16 }}>
                <Switch checked={enabled} onChange={setEnabled}
                  ariaLabel="启用漏洞告警" label="启用漏洞告警" />
              </div>
              <Field label="最低严重度">
                <Select value={minSeverity} options={severityOptions} disabled={!enabled}
                  onChange={e => setMinSeverity(e.target.value)} />
              </Field>
            </>
          )}
        </Drawer>
      ) : null}
    </>
  );
}
