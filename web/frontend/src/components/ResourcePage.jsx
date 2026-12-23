import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { api, errorMessage } from '../lib/http.js';
import { useAuth } from '../lib/auth.jsx';
import { parseHash } from '../lib/router.js';
import {
  displayValue, formatBytes, formatNumber, formatRelative, formatTime, isEmpty
} from '../lib/format.js';
import {
  Alert, Button, Card, Confirm, Drawer, ErrorState, Field, Input, JsonView,
  Menu, Modal, PageHeader, SearchInput, Select, SeverityTag, SkeletonRows, StatusTag,
  Switch, Table, Tag, Textarea, Toolbar, useToast
} from './ui.jsx';
import { sortRows } from './DataTable.jsx';
import { Icon } from './icons.jsx';

/**
 * 通用资源页引擎 v2：列表 + 搜索/筛选 chips + 排序 + 分页 + 详情抽屉 +
 * 新建/编辑表单 + 删除/批量操作 + 保存视图 + URL hash 同步。
 * v1 props 全部兼容；新增可选 props 见文件末尾规格注释。
 *
 * URL 同步：搜索/筛选/排序/分页写入 hash query（rp=<资源标识> 区分同页多表，
 * 其余参数如 tab 原样保留），用 history.replaceState 静默更新、不派发
 * hashchange，因此不触发整页重渲染/重挂载；深链接进入时读初始值，
 * 外部 hash 变化（后退/粘贴链接）时同步回状态。
 *
 * 排序契约：默认只排当前页（客户端，不臆造后端参数）；页面作者确认后端
 * 支持时传 sortParams={{field:'sort_by',dir:'sort_order'}} 改走服务端排序。
 */

/* 内嵌样式（rp- 前缀，令牌变量，深色随令牌适配） */
const RP_CSS = `
.rp-chips{display:flex;align-items:center;gap:6px;flex-wrap:wrap;padding:0 12px 12px}
.rp-chip{display:inline-flex;align-items:center;gap:6px;height:26px;padding:0 4px 0 10px;
  border:0;border-radius:var(--radius-pill);max-width:min(320px,100%);
  background:var(--brand-soft);color:var(--text);font-size:var(--fs-sm)}
.rp-chip-label{overflow:hidden;text-overflow:ellipsis;white-space:nowrap;min-width:0}
.rp-chip button{flex:none;transition:background var(--dur-fast),color var(--dur-fast)}
.rp-chip button:active{background:var(--surface-active)}
.rp-chip button{display:inline-grid;place-items:center;width:18px;height:18px;border:0;
  border-radius:50%;background:none;color:var(--text-2);cursor:pointer;padding:0}
.rp-chip button:hover{background:var(--surface);color:var(--text)}
.rp-chip button:focus-visible,.rp-clear-all:focus-visible{outline:2px solid var(--focus);outline-offset:2px}
.rp-clear-all{border:0;background:none;color:var(--brand);font-size:var(--fs-sm);
  font-weight:600;cursor:pointer;padding:2px 4px;border-radius:4px}
.rp-clear-all:hover{text-decoration:underline}
.rp-filter-label{font-size:var(--fs-sm);color:var(--text-2);white-space:nowrap}
`;
let rpStyleInjected = false;
function ensureRpStyle() {
  if (rpStyleInjected || typeof document === 'undefined') return;
  rpStyleInjected = true;
  if (document.getElementById('cs-resourcepage-v2')) return;
  const el = document.createElement('style');
  el.id = 'cs-resourcepage-v2';
  el.textContent = RP_CSS;
  document.head.appendChild(el);
}

function extractList(payload, listKey) {
  if (Array.isArray(payload)) return { items: payload, total: payload.length };
  if (!payload || typeof payload !== 'object') return { items: [], total: 0 };
  const keys = [listKey, 'items', 'list', 'data', 'rows'].filter(Boolean);
  for (const key of keys) {
    if (Array.isArray(payload[key])) {
      return { items: payload[key], total: payload.total ?? payload.count ?? payload[key].length };
    }
  }
  // BUG-25 不猜首个数组字段；调用方须配 listKey 或返回 items/list/data/rows
  return { items: [], total: payload.total ?? 0 };
}

function fillPath(template, row) {
  return template.replace(/\{(\w+)\}/g, (_, k) => encodeURIComponent(row?.[k] ?? ''));
}

function renderCell(col, row) {
  const value = typeof col.value === 'function' ? col.value(row) : row[col.key];
  if (col.render) return col.render(value, row);
  switch (col.type) {
    case 'time': return <span title={formatTime(value, { seconds: true })}>{formatTime(value)}</span>;
    case 'relative': return <span title={formatTime(value, { seconds: true })}>{formatRelative(value)}</span>;
    case 'tag': return isEmpty(value) ? '—' : <StatusTag status={value} />;
    case 'severity': return <SeverityTag severity={value} />;
    case 'number': return formatNumber(value);
    case 'bytes': return formatBytes(value);
    case 'bool': return value ? <Tag tone="success">是</Tag> : <Tag>否</Tag>;
    case 'mono': return <span className="mono">{displayValue(value)}</span>;
    default: return displayValue(value);
  }
}

function FormField({ spec, value, error, onChange }) {
  const set = v => onChange(spec.name, v);
  let control;
  switch (spec.type) {
    case 'textarea':
      control = <Textarea rows={spec.rows || 4} value={value ?? ''} placeholder={spec.placeholder}
        invalid={Boolean(error)} onChange={e => set(e.target.value)} />;
      break;
    case 'json':
      control = <Textarea code rows={spec.rows || 6} value={value ?? ''} placeholder={spec.placeholder || '{ }'}
        invalid={Boolean(error)} onChange={e => set(e.target.value)} />;
      break;
    case 'select':
      control = <Select options={spec.options || []} placeholder={spec.placeholder ?? '请选择'}
        value={value ?? ''} invalid={Boolean(error)} onChange={e => set(e.target.value)} />;
      break;
    case 'number':
      control = <Input type="number" value={value ?? ''} placeholder={spec.placeholder}
        invalid={Boolean(error)} onChange={e => set(e.target.value === '' ? '' : Number(e.target.value))} />;
      break;
    case 'password':
      control = <Input type="password" autoComplete="new-password" value={value ?? ''}
        placeholder={spec.placeholder} invalid={Boolean(error)}
        onChange={e => set(e.target.value)} />;
      break;
    case 'switch':
      control = <Switch checked={Boolean(value)} onChange={set} label={spec.switchLabel} />;
      break;
    default:
      control = <Input value={value ?? ''} placeholder={spec.placeholder}
        invalid={Boolean(error)} onChange={e => set(e.target.value)} />;
  }
  return (
    <Field label={spec.label} required={spec.required} hint={spec.hint} error={error}>
      {control}
    </Field>
  );
}

/** 文本型筛选：本地草稿，Enter/失焦提交，避免逐字请求。 */
function TextFilter({ spec, value, onCommit }) {
  const [draft, setDraft] = useState(value || '');
  useEffect(() => { setDraft(value || ''); }, [value]);
  return (
    <Input value={draft} placeholder={spec.placeholder || spec.label}
      aria-label={spec.label} style={{ width: spec.width || 160 }}
      onChange={e => setDraft(e.target.value)}
      onBlur={() => { if (draft.trim() !== (value || '')) onCommit(draft.trim()); }}
      onKeyDown={e => { if (e.key === 'Enter') onCommit(draft.trim()); }} />
  );
}

export default function ResourcePage({
  title, description, headerActions, hideTitle = false,
  listEndpoint, listKey, query: fixedQuery,
  searchParam = 'q', searchPlaceholder = '搜索…', searchable = true,
  pageParam = 'page', pageSizeParam = 'page_size', defaultPageSize = 20,
  columns, rowKey = 'id',
  detail,           // {endpoint?, title?(row), fields?:[{key,label,type,render}], json?:bool}
  form,             // {fields:[...], createEndpoint?, updateEndpoint?, createLabel?, transform?(values,row)}
  deleteEndpoint,   // '/things/{id}'
  batchDelete,      // {endpoint, bodyKey='ids', method='POST'}
  bulkActions = [], // [{label,icon,danger,confirm,permission,onClick(ids,rows,ctx)}]
  actions = [],     // [{label, icon?, endpoint?, method?, confirm?, permission?, danger?, visible?(row), onClick?(row,ctx)}]
  toolbarExtra,     // node 或 (ctx)=>node
  filters = [],     // [{name,label,type:'select'|'text',options,placeholder,param,width,chipLabel}]
  extraChips = [],  // 外部筛选 chips [{key,label,onRemove}]（toolbarExtra 自管筛选时用）
  sortParams,       // {field,dir} 服务端排序参数名；缺省客户端排当前页
  urlSync = true,   // 搜索/筛选/排序/分页同步 hash query
  savedViews = true,
  stickyFirstColumn = true,
  maxHeight = 'min(68vh, 720px)',
  permission = {},  // {write, delete} 权限键（空格分隔任一命中）
  emptyTitle = '暂无数据', emptyDescription
}) {
  ensureRpStyle();
  const toast = useToast();
  const { hasPermission } = useAuth();
  const canWrite = !permission.write || hasPermission(permission.write);
  const canDelete = !permission.delete || hasPermission(permission.delete);

  /* ---------- URL 初始状态（只读一次；rp 不匹配说明是同页另一张表的状态） ---------- */
  const slug = useMemo(
    () => String(listEndpoint || title || 'list').replace(/^\//, '').replace(/[^\w-]+/g, '-'),
    [listEndpoint, title]
  );
  const urlKeys = useMemo(() => ({
    rp: 'rp', q: searchParam, page: 'page', size: 'size', sort: 'sort', dir: 'dir',
    filter: name => `f_${name}`
  }), [searchParam]);

  const readUrlState = useCallback(() => {
    if (!urlSync || typeof window === 'undefined') return null;
    const { query } = parseHash();
    const rp = query.get(urlKeys.rp);
    if (rp && rp !== slug) return null; // 另一张表的状态，不套用
    const filterValues = {};
    for (const spec of filters) {
      const v = query.get(urlKeys.filter(spec.name));
      if (v) filterValues[spec.name] = v;
    }
    const sortKey = query.get(urlKeys.sort);
    return {
      keyword: query.get(urlKeys.q) || '',
      page: Math.max(1, Number(query.get(urlKeys.page)) || 1),
      pageSize: Number(query.get(urlKeys.size)) >= 1 && Number(query.get(urlKeys.size)) <= 500
        ? Number(query.get(urlKeys.size)) : defaultPageSize,
      sort: sortKey && columns.some(c => c.key === sortKey)
        ? { key: sortKey, dir: query.get(urlKeys.dir) === 'desc' ? 'desc' : 'asc' } : null,
      filters: filterValues
    };
    // filters/columns 为页面声明，挂载后视为稳定
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [urlSync, slug, urlKeys, defaultPageSize]);

  const [initial] = useState(() => readUrlState());
  const [rows, setRows] = useState([]);
  const [total, setTotal] = useState(0);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState(null);
  const [page, setPage] = useState(initial?.page || 1);
  const [pageSize, setPageSize] = useState(initial?.pageSize || defaultPageSize);
  const [keyword, setKeyword] = useState(initial?.keyword || '');
  const [appliedKeyword, setAppliedKeyword] = useState(initial?.keyword || '');
  const [filterValues, setFilterValues] = useState(initial?.filters || {});
  const [sort, setSort] = useState(initial?.sort || null);
  const [selected, setSelected] = useState(() => new Set());
  const requestSeq = useRef(0);

  const keyOf = useCallback(row => (typeof rowKey === 'function' ? rowKey(row) : row[rowKey]), [rowKey]);

  const load = useCallback(async () => {
    const seq = ++requestSeq.current;
    setLoading(true);
    try {
      const query = { ...fixedQuery, [pageParam]: page, [pageSizeParam]: pageSize };
      if (searchable && appliedKeyword) query[searchParam] = appliedKeyword;
      for (const spec of filters) {
        const v = filterValues[spec.name];
        if (v !== undefined && v !== '') query[spec.param || spec.name] = v;
      }
      if (sortParams && sort) {
        query[sortParams.field] = sort.key;
        if (sortParams.dir) query[sortParams.dir] = sort.dir;
      }
      const payload = await api.get(listEndpoint, query);
      if (seq !== requestSeq.current) return;
      const { items, total: t } = extractList(payload, listKey);
      setRows(items);
      setTotal(t);
      setError(null);
    } catch (err) {
      if (seq !== requestSeq.current) return;
      setError(err);
    } finally {
      if (seq === requestSeq.current) setLoading(false);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [listEndpoint, listKey, fixedQuery, page, pageSize, appliedKeyword,
    searchable, searchParam, pageParam, pageSizeParam,
    JSON.stringify(filterValues), sortParams, sort]);

  useEffect(() => { load(); }, [load]);
  useEffect(() => { setSelected(new Set()); }, [page, appliedKeyword, listEndpoint]);
  // 总数收缩后页码越界 → 回到最后一页
  useEffect(() => {
    const pages = Math.max(1, Math.ceil(total / pageSize));
    if (!loading && total > 0 && page > pages) setPage(pages);
  }, [total, pageSize, page, loading]);

  /* ---------- URL 同步：静默 replaceState，不派发 hashchange ---------- */
  const stateSig = JSON.stringify({
    q: appliedKeyword, page, pageSize, sort, filters: filterValues
  });
  const lastWrittenSig = useRef(stateSig);
  const firstSync = useRef(true);
  useEffect(() => {
    if (!urlSync) return;
    if (firstSync.current) { firstSync.current = false; return; }
    if (stateSig === lastWrittenSig.current) return;
    lastWrittenSig.current = stateSig;
    const { pageId, query } = parseHash();
    const isDefault = !appliedKeyword && page === 1 && pageSize === defaultPageSize
      && !sort && !Object.values(filterValues).some(Boolean);
    const setOrDelete = (key, value, keep) => {
      if (keep) query.set(key, value); else query.delete(key);
    };
    if (isDefault) {
      if (query.get(urlKeys.rp) === slug) query.delete(urlKeys.rp);
      [urlKeys.q, urlKeys.page, urlKeys.size, urlKeys.sort, urlKeys.dir]
        .forEach(k => query.delete(k));
      filters.forEach(spec => query.delete(urlKeys.filter(spec.name)));
    } else {
      query.set(urlKeys.rp, slug);
      setOrDelete(urlKeys.q, appliedKeyword, Boolean(appliedKeyword));
      setOrDelete(urlKeys.page, String(page), page > 1);
      setOrDelete(urlKeys.size, String(pageSize), pageSize !== defaultPageSize);
      setOrDelete(urlKeys.sort, sort?.key || '', Boolean(sort));
      setOrDelete(urlKeys.dir, sort?.dir || '', Boolean(sort));
      filters.forEach(spec => setOrDelete(
        urlKeys.filter(spec.name), filterValues[spec.name] || '',
        Boolean(filterValues[spec.name])
      ));
    }
    const qs = query.toString();
    window.history.replaceState(null, '', `#/${pageId}${qs ? `?${qs}` : ''}`);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [stateSig, urlSync]);

  // 外部 hash 变化（后退/前进/粘贴深链接）→ 同步回状态；自写不派发事件故无回环
  useEffect(() => {
    if (!urlSync) return undefined;
    const onHashChange = () => {
      const next = readUrlState();
      if (!next) return;
      const sig = JSON.stringify({
        q: next.keyword, page: next.page, pageSize: next.pageSize,
        sort: next.sort, filters: next.filters
      });
      if (sig === lastWrittenSig.current) return;
      lastWrittenSig.current = sig;
      setKeyword(next.keyword);
      setAppliedKeyword(next.keyword);
      setPage(next.page);
      setPageSize(next.pageSize);
      setSort(next.sort);
      setFilterValues(next.filters);
    };
    window.addEventListener('hashchange', onHashChange);
    return () => window.removeEventListener('hashchange', onHashChange);
  }, [urlSync, readUrlState]);

  /* ---------- 筛选 / chips ---------- */
  const setFilter = useCallback((name, value) => {
    setPage(1);
    setFilterValues(prev => {
      const next = { ...prev };
      if (value === '' || value === undefined || value === null) delete next[name];
      else next[name] = value;
      return next;
    });
  }, []);
  const clearFilters = useCallback(() => {
    setKeyword('');
    setAppliedKeyword('');
    setFilterValues({});
    setPage(1);
  }, []);
  const hasActiveFilter = Boolean(appliedKeyword)
    || Object.values(filterValues).some(Boolean) || extraChips.length > 0;

  const chips = useMemo(() => {
    const list = [];
    if (appliedKeyword) {
      list.push({
        key: 'keyword', label: `搜索：${appliedKeyword}`,
        onRemove: () => { setKeyword(''); setAppliedKeyword(''); setPage(1); }
      });
    }
    for (const spec of filters) {
      const v = filterValues[spec.name];
      if (!v) continue;
      const optionLabel = spec.options?.find(o => String(
        typeof o === 'object' ? o.value : o) === String(v));
      const display = spec.chipLabel ? spec.chipLabel(v)
        : optionLabel ? (typeof optionLabel === 'object' ? optionLabel.label : optionLabel) : v;
      list.push({
        key: `f-${spec.name}`, label: `${spec.label}：${display}`,
        onRemove: () => setFilter(spec.name, '')
      });
    }
    if (sort) {
      const col = columns.find(c => c.key === sort.key);
      list.push({
        key: 'sort',
        label: `排序：${col?.label || sort.key} ${sort.dir === 'asc' ? '升序' : '降序'}`,
        onRemove: () => { setSort(null); setPage(1); }
      });
    }
    return [...list, ...extraChips];
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [appliedKeyword, filterValues, sort, JSON.stringify(extraChips.map(c => c.label))]);

  /* ---------- 保存视图（localStorage 按资源） ---------- */
  const viewsKey = `cs-views:${listEndpoint}`;
  const readViews = useCallback(() => {
    try {
      const parsed = JSON.parse(window.localStorage.getItem(viewsKey));
      // BUG-13: 非数组旧值丢弃，条目逐项校验，不整页崩溃。
      return Array.isArray(parsed)
        ? parsed.filter(v => v && typeof v.name === 'string' && v.state && typeof v.state === 'object')
        : [];
    } catch { return []; }
  }, [viewsKey]);
  const [views, setViews] = useState(readViews);
  useEffect(() => { setViews(readViews()); }, [readViews]); // 资源切换重读，不串键
  const [viewNameOpen, setViewNameOpen] = useState(false);
  const [viewName, setViewName] = useState('');
  const persistViews = useCallback(next => {
    setViews(next);
    try { window.localStorage.setItem(viewsKey, JSON.stringify(next)); } catch { /* 忽略 */ }
  }, [viewsKey]);
  const applyView = useCallback(view => {
    const s = view.state || {};
    setKeyword(s.keyword || '');
    setAppliedKeyword(s.keyword || '');
    setFilterValues(s.filters || {});
    setSort(s.sort || null);
    if (s.pageSize) setPageSize(s.pageSize);
    setPage(1);
  }, []);
  const saveView = useCallback(() => {
    const name = viewName.trim();
    if (!name) return;
    const state = {
      keyword: appliedKeyword, filters: filterValues, sort, pageSize
    };
    persistViews([...views.filter(v => v.name !== name), { name, state }]);
    setViewNameOpen(false);
    setViewName('');
    toast.success(`视图「${name}」已保存`);
  }, [viewName, appliedKeyword, filterValues, sort, pageSize, views, persistViews, toast]);

  /* ---------- 详情 ---------- */
  const [detailRow, setDetailRow] = useState(null);
  const [detailData, setDetailData] = useState(null);
  const [detailLoading, setDetailLoading] = useState(false);
  const [detailError, setDetailError] = useState(null);

  const detailSeq = useRef(0);
  const openDetail = useCallback(async row => {
    const seq = ++detailSeq.current; // BUG-23 慢详情不覆盖新选择
    setDetailRow(row);
    setDetailData(row);
    setDetailError(null);
    if (!detail?.endpoint) return;
    setDetailLoading(true);
    try {
      const payload = await api.get(fillPath(detail.endpoint, row));
      if (seq !== detailSeq.current) return;
      const inner = payload && typeof payload === 'object' && !Array.isArray(payload)
        ? (payload.item || payload.data || payload) : payload;
      setDetailData(inner && typeof inner === 'object' ? { ...row, ...inner } : row);
    } catch (err) {
      if (seq === detailSeq.current) setDetailError(err);
    } finally {
      if (seq === detailSeq.current) setDetailLoading(false);
    }
  }, [detail]);

  /* ---------- 表单（新建/编辑） ---------- */
  const [formState, setFormState] = useState(null);
  const [formValues, setFormValues] = useState({});
  const [formErrors, setFormErrors] = useState({});
  const [saving, setSaving] = useState(false);

  const openForm = useCallback((mode, row) => {
    const values = {};
    for (const spec of form.fields) {
      let v = mode === 'edit' ? row?.[spec.name] : spec.defaultValue;
      if (spec.type === 'json' && v !== undefined && typeof v !== 'string') {
        v = JSON.stringify(v, null, 2);
      }
      values[spec.name] = v ?? (spec.type === 'switch' ? false : '');
    }
    setFormValues(values);
    setFormErrors({});
    setFormState({ mode, row: row || null, initial: JSON.stringify(values) });
  }, [form]);

  const submitForm = useCallback(async () => {
    const errors = {};
    const values = { ...formValues };
    for (const spec of form.fields) {
      const v = values[spec.name];
      if (spec.required && (v === undefined || v === null || (typeof v === 'string' && !v.trim()))) { // BUG-26 空白不算填
        errors[spec.name] = `请填写${spec.label}`;
      }
      if (spec.type === 'json' && v) {
        try { values[spec.name] = JSON.parse(v); }
        catch { errors[spec.name] = 'JSON 格式不正确'; }
      }
      if (spec.validate) {
        const msg = spec.validate(v, values);
        if (msg) errors[spec.name] = msg;
      }
      if (v === '' && !spec.required && spec.omitEmpty !== false) delete values[spec.name];
    }
    setFormErrors(errors);
    if (Object.keys(errors).length) return;
    const body = form.transform ? form.transform(values, formState.row) : values;
    setSaving(true);
    try {
      if (formState.mode === 'create') {
        await api.post(form.createEndpoint || listEndpoint, body);
        toast.success('已创建');
      } else {
        const endpoint = fillPath(form.updateEndpoint || `${listEndpoint}/{${typeof rowKey === 'string' ? rowKey : 'id'}}`, formState.row);
        await api.put(endpoint, body);
        toast.success('已保存');
      }
      setFormState(null);
      await load(); // BUG-35 成功以刷新结果为准
    } catch (err) {
      toast.error(errorMessage(err, '保存失败'));
    } finally {
      setSaving(false);
    }
  }, [form, formValues, formState, listEndpoint, rowKey, load, toast]);

  /* ---------- 删除 / 行操作 / 批量 ---------- */
  const [confirmState, setConfirmState] = useState(null);
  const [confirmLoading, setConfirmLoading] = useState(false);

  const runConfirm = useCallback(async () => {
    if (!confirmState) return;
    setConfirmLoading(true);
    try {
      await confirmState.run();
      setConfirmState(null);
      await load(); // BUG-35
    } catch (err) {
      toast.error(errorMessage(err));
    } finally {
      setConfirmLoading(false);
    }
  }, [confirmState, load, toast]);

  const askDelete = useCallback(row => {
    setConfirmState({
      title: '删除确认',
      message: '确定删除该条记录吗？此操作不可恢复。',
      danger: true, confirmLabel: '删除',
      run: async () => {
        await api.del(fillPath(deleteEndpoint, row));
        toast.success('已删除');
      }
    });
  }, [deleteEndpoint, toast]);

  const ctx = useMemo(() => ({
    reload: load, toast, selected, rows,
    keyword: appliedKeyword, filters: filterValues, sort,
    setFilter, clearFilters
  }), [load, toast, selected, rows, appliedKeyword, filterValues, sort, setFilter, clearFilters]);

  const tableBulkActions = useMemo(() => {
    const list = [];
    if (batchDelete && canDelete) {
      list.push({
        label: '批量删除', icon: 'trash', danger: true,
        onClick: ids => setConfirmState({
          title: '批量删除确认',
          message: `确定删除选中的 ${ids.length} 条记录吗？此操作不可恢复。`,
          danger: true, confirmLabel: '批量删除',
          run: async () => {
            const method = (batchDelete.method || 'POST').toLowerCase();
            const body = { [batchDelete.bodyKey || 'ids']: ids };
            if (method === 'delete') await api.del(batchDelete.endpoint, { body });
            else await api[method](batchDelete.endpoint, body);
            setSelected(new Set());
            toast.success(`已删除 ${ids.length} 条`);
          }
        })
      });
    }
    for (const action of bulkActions) {
      if (action.permission && !hasPermission(action.permission)) continue;
      list.push({
        label: action.label, icon: action.icon, danger: action.danger,
        onClick: (ids, selectedRows) => {
          const exec = async () => {
            await action.onClick(ids, selectedRows, ctx);
            setSelected(new Set());
          };
          if (action.confirm) {
            setConfirmState({
              title: action.label,
              message: typeof action.confirm === 'string'
                ? action.confirm : `确定对选中的 ${ids.length} 条记录执行「${action.label}」吗？`,
              danger: action.danger, confirmLabel: action.label, run: exec
            });
          } else {
            exec().then(load).catch(err => toast.error(errorMessage(err)));
          }
        }
      });
    }
    return list;
  }, [batchDelete, canDelete, bulkActions, hasPermission, ctx, load, toast]);

  const runAction = useCallback(async (action, row) => {
    const exec = async () => {
      if (action.onClick) { await action.onClick(row, ctx); return; }
      const method = (action.method || 'POST').toLowerCase();
      const endpoint = fillPath(action.endpoint, row);
      const body = typeof action.body === 'function' ? action.body(row) : action.body;
      if (method === 'delete') await api.del(endpoint, { body });
      else if (method === 'get') await api.get(endpoint);
      else await api[method](endpoint, body ?? {});
      toast.success(action.successMessage || '操作完成');
    };
    if (action.confirm) {
      setConfirmState({
        title: action.label,
        message: typeof action.confirm === 'string' ? action.confirm : `确定执行「${action.label}」吗？`,
        danger: action.danger, confirmLabel: action.label, run: exec
      });
    } else {
      try { await exec(); load(); }
      catch (err) { toast.error(errorMessage(err)); }
    }
  }, [ctx, load, toast]);

  const tableColumns = useMemo(() => columns.map(col => ({
    key: col.key, label: col.label, width: col.width,
    align: col.align || (col.type === 'number' || col.type === 'bytes' ? 'right' : undefined),
    ellipsis: col.ellipsis, type: col.type, numeric: col.numeric,
    sortable: col.sortable, sortValue: col.sortValue
      || (typeof col.value === 'function' ? col.value : undefined),
    hideable: col.hideable, hidden: col.hidden, title: col.title,
    render: row => renderCell(col, row)
  })), [columns]);

  // 客户端排序：只排当前页（sortParams 存在时服务端已排）
  const displayRows = useMemo(() => {
    if (!sort || sortParams) return rows;
    const col = columns.find(c => c.key === sort.key);
    return col ? sortRows(rows, col, sort.dir) : rows;
  }, [rows, sort, sortParams, columns]);

  const hasRowActions = detail || (form && canWrite) || (deleteEndpoint && canDelete) || actions.length;
  const rowActions = hasRowActions ? row => {
    const items = [
      ...(detail ? [{ label: '详情', onClick: () => openDetail(row) }] : []),
      ...actions
        .filter(a => (!a.permission || hasPermission(a.permission)) && (!a.visible || a.visible(row)))
        .map(a => ({
          label: a.label, icon: a.icon, danger: a.danger, onClick: () => runAction(a, row)
        })),
      ...(form && canWrite ? [{ label: '编辑', onClick: () => openForm('edit', row) }] : []),
      ...(deleteEndpoint && canDelete
        ? [{ label: '删除', danger: true, onClick: () => askDelete(row) }] : [])
    ];
    const visible = items.length > 3 ? items.slice(0, 2) : items;
    const overflow = items.length > 3 ? items.slice(2) : [];
    return (
      <>
        {visible.map(item => (
          <Button key={item.label} variant="text" size="sm" icon={item.icon}
            className={item.danger ? 'danger' : ''}
            onClick={item.onClick}>{item.label}</Button>
        ))}
        {overflow.length ? (
          <Menu label="更多操作" align="right"
            trigger={(
              <button type="button" className="icon-btn" aria-label="更多操作" title="更多操作">
                <Icon name="dots" size={17} />
              </button>
            )}
            items={overflow.map(item => ({
              key: item.label, label: item.label, icon: item.icon,
              danger: item.danger, onClick: item.onClick
            }))} />
        ) : null}
      </>
    );
  } : undefined;

  const detailFields = detail?.fields || columns.map(c => ({ key: c.key, label: c.label, type: c.type }));
  const selectable = tableBulkActions.length > 0;

  const viewsMenu = savedViews ? (
    <Menu label="视图" icon="eye" align="left" size="sm" items={[
      ...views.map(view => ({
        key: `view-${view.name}`, label: view.name, icon: 'eye',
        onClick: () => applyView(view)
      })),
      ...(views.length ? [{ separator: true }] : []),
      {
        key: 'save', label: '保存当前视图…', icon: 'plus',
        onClick: () => { setViewName(''); setViewNameOpen(true); }
      },
      ...views.map(view => ({
        key: `del-${view.name}`, label: `删除视图「${view.name}」`, icon: 'trash', danger: true,
        onClick: () => persistViews(views.filter(v => v.name !== view.name))
      }))
    ]} />
  ) : null;

  const primaryAction = form && canWrite ? (
    <Button variant="primary" icon="plus" onClick={() => openForm('create')}>
      {form.createLabel || '新建'}
    </Button>
  ) : null;

  return (
    <div>
      {hideTitle ? null : (
        <PageHeader title={title} description={description} actions={(
          <>{headerActions}{primaryAction}</>
        )} />
      )}

      <Card>
        <div style={{ padding: '14px 12px 0' }}>
          <Toolbar>
            {searchable ? (
              <SearchInput value={keyword} placeholder={searchPlaceholder}
                onChange={setKeyword}
                onSubmit={v => { setPage(1); setAppliedKeyword(v.trim()); }} />
            ) : null}
            {searchable ? (
              <Button icon="search" onClick={() => { setPage(1); setAppliedKeyword(keyword.trim()); }}>
                搜索
              </Button>
            ) : null}
            {filters.map(spec => (spec.type === 'text' ? (
              <TextFilter key={spec.name} spec={spec}
                value={filterValues[spec.name] || ''}
                onCommit={v => setFilter(spec.name, v)} />
            ) : (
              <span key={spec.name} style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                <label className="rp-filter-label" htmlFor={`rp-f-${slug}-${spec.name}`}>
                  {spec.label}
                </label>
                <Select id={`rp-f-${slug}-${spec.name}`}
                  value={filterValues[spec.name] || ''}
                  placeholder={spec.placeholder ?? '全部'}
                  options={spec.options || []}
                  style={{ width: spec.width || 140 }}
                  onChange={e => setFilter(spec.name, e.target.value)} />
              </span>
            )))}
            {typeof toolbarExtra === 'function' ? toolbarExtra(ctx) : toolbarExtra}
            <Toolbar.Spacer />
            {hideTitle ? <>{headerActions}{primaryAction}</> : null}
            <Button variant="ghost" icon="refresh" onClick={load} loading={loading}>刷新</Button>
          </Toolbar>
        </div>

        {chips.length ? (
          <div className="rp-chips" aria-label="已生效筛选">
            {chips.map(chip => (
              <span key={chip.key} className="rp-chip" title={chip.label}>
                <span className="rp-chip-label">{chip.label}</span>
                <button type="button" aria-label={`移除筛选 ${chip.label}`}
                  onClick={chip.onRemove}><Icon name="x" size={12} /></button>
              </span>
            ))}
            <button type="button" className="rp-clear-all"
              onClick={() => { clearFilters(); setSort(null); }}>
              清除全部
            </button>
          </div>
        ) : null}

        {error && !loading && !rows.length ? (
          <ErrorState error={error} onRetry={load} />
        ) : (
          <>
            {error && rows.length ? (
              <div style={{ padding: '0 12px' }}>
                <Alert tone="error" action={<Button size="sm" onClick={load}>重试</Button>}>
                  刷新失败，当前显示上次数据：{errorMessage(error)}
                </Alert>
              </div>
            ) : null}
            <Table
              id={listEndpoint} tableTools toolbarExtra={viewsMenu}
              stickyFirstColumn={stickyFirstColumn} maxHeight={maxHeight}
              ariaLabel={title}
              columns={tableColumns} rows={displayRows} rowKey={keyOf} loading={loading}
              emptyTitle={hasActiveFilter ? '没有符合条件的结果' : emptyTitle}
              emptyDescription={hasActiveFilter
                ? '试试放宽搜索或筛选条件。' : emptyDescription}
              emptyAction={hasActiveFilter
                ? <Button icon="x" onClick={clearFilters}>清除筛选</Button>
                : primaryAction}
              actions={rowActions}
              sort={sort}
              onSortChange={next => { setSort(next); setPage(1); }}
              bulkActions={tableBulkActions}
              selection={selectable ? {
                selected,
                onClear: () => setSelected(new Set()),
                onToggle: (row, checked) => setSelected(prev => {
                  const next = new Set(prev);
                  if (checked) next.add(keyOf(row)); else next.delete(keyOf(row));
                  return next;
                }),
                onToggleAll: checked => setSelected(
                  checked ? new Set(displayRows.map(keyOf)) : new Set()
                )
              } : undefined}
              pagination={{
                page, pageSize, total,
                onPage: setPage,
                onPageSize: size => { setPageSize(size); setPage(1); },
                showQuickJumper: total > pageSize * 5
              }}
            />
          </>
        )}
      </Card>

      {/* 详情抽屉：字段表 + 原始 JSON */}
      <Drawer open={Boolean(detailRow)} wide={detail?.wide}
        title={detail?.title ? detail.title(detailData || detailRow || {}) : `${title}详情`}
        onClose={() => setDetailRow(null)}>
        {detailLoading ? <SkeletonRows rows={6} />
          : detailError ? <ErrorState error={detailError} onRetry={() => openDetail(detailRow)} />
          : detailData ? (
            <>
              <dl className="kv">
                {detailFields.map(f => (
                  <div key={f.key} style={{ display: 'contents' }}>
                    <dt>{f.label}</dt>
                    <dd>{f.render ? f.render(detailData[f.key], detailData)
                      : renderCell({ ...f, render: undefined }, detailData)}</dd>
                  </div>
                ))}
              </dl>
              {detail?.extra ? detail.extra(detailData, ctx) : null}
              {detail?.json !== false ? (
                <div style={{ marginTop: 20 }}>
                  <h4 style={{ marginBottom: 8 }}>原始数据</h4>
                  <JsonView value={detailData} />
                </div>
              ) : null}
            </>
          ) : null}
      </Drawer>

      {/* 新建/编辑抽屉 */}
      <Drawer open={Boolean(formState)}
        title={formState?.mode === 'create' ? (form?.createLabel || '新建') : '编辑'}
        dirty={Boolean(formState) && JSON.stringify(formValues) !== formState.initial}
        onClose={() => setFormState(null)}
        footer={(
          <>
            <Button onClick={() => setFormState(null)} disabled={saving}>取消</Button>
            <Button variant="primary" loading={saving} onClick={submitForm}>保存</Button>
          </>
        )}>
        {form ? (
          <div className={form.twoColumn ? 'form-grid' : undefined}>
            {form.fields
              .filter(spec => !(formState?.mode === 'edit' && spec.createOnly))
              .map(spec => (
                <FormField key={spec.name} spec={spec} value={formValues[spec.name]}
                  error={formErrors[spec.name]}
                  onChange={(name, v) => setFormValues(prev => ({ ...prev, [name]: v }))} />
              ))}
          </div>
        ) : null}
      </Drawer>

      {/* 保存视图命名 */}
      <Modal open={viewNameOpen} title="保存视图" onClose={() => setViewNameOpen(false)}
        footer={(
          <>
            <Button onClick={() => setViewNameOpen(false)}>取消</Button>
            <Button variant="primary" disabled={!viewName.trim()} onClick={saveView}>保存</Button>
          </>
        )}>
        <Field label="视图名称" hint="保存当前搜索、筛选、排序与每页条数">
          <Input value={viewName} autoFocus placeholder="如：高危未处理"
            onChange={e => setViewName(e.target.value)}
            onKeyDown={e => { if (e.key === 'Enter') saveView(); }} />
        </Field>
      </Modal>

      <Confirm open={Boolean(confirmState)} title={confirmState?.title}
        message={confirmState?.message} danger={confirmState?.danger}
        confirmLabel={confirmState?.confirmLabel} loading={confirmLoading}
        onConfirm={runConfirm} onCancel={() => setConfirmState(null)} />
    </div>
  );
}

/* ================= props 规格（供页面组） =================
v1 props 不变（title/description/headerActions/hideTitle/listEndpoint/listKey/
query/searchParam/searchPlaceholder/searchable/pageParam/pageSizeParam/
defaultPageSize/columns/rowKey/detail/form/deleteEndpoint/batchDelete/
actions/toolbarExtra/permission/emptyTitle/emptyDescription），规格见 git 历史。

v2 新增（全部可选）：
  filters={[{ name:'status', label:'状态', type:'select',   // 或 'text'（Enter/失焦提交）
              options:[{value,label}], placeholder:'全部',
              param:'status',        // 发往后端的 query 名，缺省=name（页面作者按契约填）
              width:140, chipLabel: v => '…' }]}
    → 工具栏筛选控件 + 可移除 chips + URL f_status= 同步 + 清除全部。
  extraChips={[{key,label,onRemove}]}  // toolbarExtra 自管筛选时补 chips
  bulkActions={[{ label:'归档', icon:'check', danger:false, confirm:'…',
                  permission:'x:write',
                  onClick: async (ids, rows, ctx) => {…} }]}
    → 与 batchDelete 一起进入表格上方批量条（已选数/清除选择）。
  sortParams={{ field:'sort_by', dir:'sort_order' }}
    → 服务端排序（确认后端契约后才传）；缺省客户端只排当前页，排序 chip 可移除。
  urlSync={true}        // 搜索/筛选/排序/分页 ↔ hash query（rp= 资源标识，
                        // 静默 replaceState 不重挂载；深链接读初始值）
  savedViews={true}     // 视图菜单：保存/应用/删除（localStorage 按 listEndpoint）
  stickyFirstColumn / maxHeight  // 透传 DataTable，缺省开 / min(68vh,720px)
  columns 扩展：type number|bytes 自动右对齐；sortable=false 关排序；
    sortValue(row)、hideable=false、hidden 默认隐藏、title(row) 截断全文。
  ctx 扩展：{reload,toast,selected,rows,keyword,filters,sort,setFilter,clearFilters}
注：工具栏主操作唯一突出（新建在页头 primary，搜索/刷新为次级）；
    空态有下一步：筛选无结果→清除筛选，无数据且可写→新建。
*/
