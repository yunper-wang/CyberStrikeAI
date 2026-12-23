import { useEffect, useMemo, useState } from 'react';
import { api, errorMessage } from '../../lib/http.js';
import { useAuth } from '../../lib/auth.jsx';
import { useQuery } from '../../lib/router.js';
import { formatNumber, formatPercent, formatTime } from '../../lib/format.js';
import {
  Alert, Button, Card, Checkbox, Drawer, Empty, ErrorState, Field, Input,
  PageHeader, Select, SkeletonRows, Stat, Switch, Table, Tabs, Tag, Textarea,
  Toolbar, useToast
} from '../../components/ui.jsx';
import {
  RiskTag, assetServiceLabel, downloadTextFile, listOf, parseAssetTarget,
  sourceLabel, useResource
} from './shared.jsx';
import AssetLibrary, { projectOptions, useProjects } from './library.jsx';
import AsmScan from './asm.jsx';

/**
 * 资产管理合并页：资产概览 / 资产库 / 信息收集 / ASM 扫描。
 * 深链接：?tab=overview|library|collection|asm（默认 library），
 * collection 需 fofa:execute、asm 需 mcp:read（无权限页签过滤）。
 */

export default function AssetsPage() {
  const [query, patch] = useQuery();
  const { hasPermission } = useAuth();
  const tabs = [
    { key: 'overview', label: '资产概览' },
    { key: 'library', label: '资产库' },
    ...(hasPermission('fofa:execute') ? [{ key: 'collection', label: '信息收集' }] : []),
    ...(hasPermission('mcp:read') ? [{ key: 'asm', label: 'ASM 扫描' }] : [])
  ];
  const tab = tabs.some(t => t.key === query.tab) ? query.tab : 'library';
  return (
    <div className="pg-assets">
      <style>{`.pg-assets .toolbar{row-gap:8px}.pg-assets .toolbar .select,.pg-assets .toolbar>.input{border-radius:var(--radius-pill);min-height:34px;padding-left:14px}.pg-assets .toolbar .select{padding-right:28px;min-width:132px}.pg-assets .toolbar .search-input{flex:0 1 320px}.pg-assets .toolbar .search-input .input{border-radius:var(--radius-pill);min-height:34px}.pg-assets .toolbar .btn:not(.btn-primary):not(.btn-danger):not(.btn-text){border-color:transparent;background:var(--surface-2)}.pg-assets .toolbar .btn:not(.btn-primary):not(.btn-danger):not(.btn-text):hover:not(:disabled){background:var(--surface-hover)}.pg-assets .grid-stats{padding-bottom:18px;border-bottom:1px solid var(--hairline-2);margin-bottom:22px!important}.pg-assets .stat-value,.pg-assets .table td{font-variant-numeric:tabular-nums}.pg-assets .card-head{padding-bottom:10px}.pg-assets h4{font-size:14px}.pg-assets .kv{row-gap:10px}.pg-assets .tabs{margin-bottom:20px}.pg-assets details>summary{padding:4px 0}.pg-assets details>summary:hover{color:var(--brand)}.pg-assets .progress{height:5px}.pg-assets .bar-count{font-variant-numeric:tabular-nums}.pg-assets .table .input,.pg-assets .table .select{min-height:32px;border-radius:8px}.pg-assets .sheet-body .toolbar .select{min-width:0}`}</style>
      <PageHeader title="资产管理"
        description="统一资产库、外部情报收集与 ASM 攻击面扫描，资产沉淀后供项目与漏洞关联。" />
      <Tabs ariaLabel="资产页签" tabs={tabs} value={tab} onChange={key => patch({ tab: key })} />
      <div style={{ marginTop: 16 }}>
        {tab === 'overview' ? <AssetOverview patch={patch} />
          : tab === 'collection' ? <InfoCollect />
            : tab === 'asm' ? <AsmScan query={query} patch={patch} />
              : <AssetLibrary query={query} patch={patch} />}
      </div>
    </div>
  );
}

/* ================= 资产概览 ================= */

function BarRow({ label, count, total, tone }) {
  const percent = total ? Math.min(100, (Number(count || 0) / total) * 100) : 0;
  return (
    <div style={{ marginBottom: 10 }}>
      <div style={{ display: 'flex', gap: 8, alignItems: 'baseline' }}>
        <span className="small" style={{ flex: 1 }}>{label}</span>
        <span className="muted small bar-count">
          {formatNumber(count || 0)} · {formatPercent(percent)}
        </span>
      </div>
      <div className="progress" role="progressbar" aria-label={label}
        aria-valuemin={0} aria-valuemax={100}
        aria-valuenow={Math.round(percent * 10) / 10}
        aria-valuetext={`${label} ${formatPercent(percent)}`}
        style={{ marginTop: 4 }}>
        <div style={{
          width: `${percent}%`,
          background: tone ? `var(--${tone})` : undefined
        }} />
      </div>
    </div>
  );
}

function AssetOverview({ patch }) {
  const { hasPermission } = useAuth();
  const canRead = hasPermission('asset:read');
  const [days, setDays] = useState(30);
  const statsRes = useResource(
    () => api.get('/assets/stats', { days }), [days], { skip: !canRead });
  const recentRes = useResource(
    () => api.get('/assets', {
      page: 1, page_size: 10, sort_by: 'last_seen_at', sort_order: 'desc'
    }),
    [], { skip: !canRead });
  const stats = statsRes.data || {};
  const coverage = stats.coverage || {};
  const protocols = Array.isArray(stats.protocols) ? stats.protocols : [];
  const protocolTotal = protocols.reduce((sum, item) => sum + Number(item.count || 0), 0);
  const recentAssets = listOf(recentRes.data, 'assets');
  const total = Number(stats.total || 0);

  if (!canRead) {
    return (
      <Card>
        <Empty icon="lock" title="无资产读取权限"
          description="资产概览需要 asset:read 权限；你仍可使用有权限的页签。" />
      </Card>
    );
  }
  if (statsRes.error && !statsRes.loading) {
    return (
      <Card>
        <ErrorState error={statsRes.error} onRetry={() => statsRes.reload()} />
      </Card>
    );
  }

  return (
    <div>
      <Toolbar>
        <span className="muted small">统计窗口</span>
        <Select value={days} aria-label="统计天数"
          options={[7, 30, 90].map(value => ({ value, label: `近 ${value} 天` }))}
          onChange={e => setDays(Number(e.target.value))} />
        <Toolbar.Spacer />
        <Button icon="refresh" loading={statsRes.loading}
          onClick={() => { statsRes.reload(); recentRes.reload(true); }}>刷新</Button>
      </Toolbar>

      <div className="grid grid-stats" style={{ marginBottom: 16 }}>
        <Stat label="资产总数" icon="database" value={formatNumber(total)} />
        <Stat label="IP 数量" icon="server" value={formatNumber(stats.ips || 0)} />
        <Stat label="域名数量" icon="flag" value={formatNumber(stats.domains || 0)} />
        <Stat label="端口数量" icon="grid" value={formatNumber(stats.ports || 0)} />
        <Stat label="服务类型" icon="puzzle" value={formatNumber(protocols.length)} />
        <Stat label={`近 ${days} 天发现`} icon="clock" value={formatNumber(stats.recent || 0)}
          sub={total ? `占当前资产总量的 ${formatPercent((Number(stats.recent || 0) / total) * 100)}` : ''} />
      </div>

      {statsRes.loading && !statsRes.data ? (
        <Card><SkeletonRows rows={6} /></Card>
      ) : (
        <div className="grid grid-2">
          <Card title="协议分布" pad>
            {protocols.length ? protocols.slice(0, 12).map(item => (
              <BarRow key={item.name || item.label || item.value}
                label={(() => { const n = item.name || item.label || item.value; return !n || /^unknown$/i.test(String(n).trim()) ? '未知协议' : n; })()}
                count={item.count} total={total || protocolTotal} />
            )) : <Empty title="暂无协议分布数据" />}
          </Card>
          <Card title="扫描覆盖" pad
            extra={(
              <span className="muted small">
                {formatNumber(coverage.scanned || 0)} / {formatNumber(total)} 已覆盖
              </span>
            )}>
            <BarRow label="已扫描资产" count={coverage.scanned} total={total} tone="success" />
            <BarRow label="近 30 天覆盖" count={coverage.scanned_30d} total={total} tone="info" />
            <BarRow label="从未扫描" count={coverage.never_scanned} total={total} tone="warning" />
            <BarRow label="超过 30 天未扫描" count={coverage.stale} total={total} tone="danger" />
            {coverage.rate !== undefined ? (
              <p className="muted small">覆盖率 {formatPercent(Number(coverage.rate) <= 1
                ? Number(coverage.rate) * 100 : Number(coverage.rate))}</p>
            ) : null}
            {stats.observation ? (
              <p className="muted small">
                观测覆盖 {formatNumber(stats.observation.observed || 0)}
                {' / '}{formatNumber(stats.observation.total || total)}
                {stats.observation.rate !== undefined
                  ? `（${formatPercent(Number(stats.observation.rate) <= 1
                    ? Number(stats.observation.rate) * 100
                    : Number(stats.observation.rate))}）` : ''}
              </p>
            ) : null}
          </Card>
        </div>
      )}

      <Card title="最近发现资产" style={{ marginTop: 30 }}
        extra={(
          <Button size="sm" onClick={() => patch({ tab: 'library' })}>打开资产库</Button>
        )}>
        {recentRes.error && !recentRes.loading ? (
          <ErrorState error={recentRes.error} onRetry={() => recentRes.reload()} />
        ) : (
          <Table sortable={false}
            columns={[
              {
                key: 'host', label: '目标', ellipsis: true,
                title: r => [r.host || r.domain || r.ip, r.title].filter(Boolean).join(' · '),
                render: r => (
                  <span>
                    <strong title={r.host || r.domain || r.ip}>
                      {r.host || r.domain || r.ip || '—'}
                    </strong>
                    <div className="muted small ellipsis" title={r.title}>{r.title || ' '}</div>
                  </span>
                )
              },
              {
                key: 'protocol', label: '服务', width: 130,
                render: r => <span className="mono">{assetServiceLabel(r)}</span>
              },
              {
                key: 'source', label: '来源', width: 140, ellipsis: true,
                title: r => sourceLabel(r.source) || '',
                render: r => sourceLabel(r.source) || '—'
              },
              {
                key: 'risk_level', label: '风险等级', width: 120,
                render: r => <RiskTag level={r.risk_level} />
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
            rows={recentAssets} rowKey={r => r.id} loading={recentRes.loading}
            emptyTitle="暂无资产" emptyDescription="资产库为空时这里没有最近发现记录。"
            onRowClick={r => patch({ tab: 'library', id: r.id })}
          />
        )}
      </Card>
    </div>
  );
}

/* ================= 信息收集 ================= */

const INFO_PROVIDERS = {
  fofa: {
    label: 'FOFA', maxSize: 10000, supportsFull: true,
    defaultFields: 'host,ip,port,domain,title,protocol,country,region,city,server',
    placeholder: 'app="Apache" && country="CN"',
    fieldPresets: [
      ['最小字段', 'host,ip,port,domain'],
      ['Web 常用', 'host,title,ip,port,domain,protocol,server,icp,country,region,city'],
      ['情报增强', 'host,ip,port,domain,title,protocol,country,region,city,server,asn,org,icp,header,banner']
    ],
    queryPresets: [
      ['Apache + 中国', 'app="Apache" && country="CN"'],
      ['登录页 + 中国', 'title="登录" && country="CN"'],
      ['指定域名', 'domain="example.com"'],
      ['指定 IP', 'ip="1.1.1.1"']
    ]
  },
  zoomeye: {
    label: 'ZoomEye', maxSize: 10000, supportsFull: false,
    defaultFields: 'ip,port,domain,hostname,title,service,app,country,city',
    placeholder: 'app="Apache" && country="CN"',
    fieldPresets: [
      ['最小字段', 'ip,port,domain,hostname'],
      ['Web 常用', 'ip,port,domain,hostname,title,service,app,country,city'],
      ['情报增强', 'ip,port,domain,hostname,title,service,app,country,city,org,isp,ssl']
    ],
    queryPresets: [
      ['Apache + 中国', 'app="Apache" && country="CN"'],
      ['SSH 服务', 'service="ssh"'],
      ['指定域名', 'domain="example.com"'],
      ['指定 IP', 'ip="1.1.1.1"']
    ]
  },
  quake: {
    label: 'Quake', maxSize: 10000, supportsFull: true,
    defaultFields: 'ip,port,domain,service.name,service.http.title,location.country_cn,location.province_cn,location.city_cn',
    placeholder: 'service.name:"http" AND country_cn:"中国"',
    fieldPresets: [
      ['最小字段', 'ip,port,domain'],
      ['Web 常用', 'ip,port,domain,service.name,service.http.title,location.country_cn,location.city_cn'],
      ['情报增强', 'ip,port,domain,service.name,service.http.title,service.http.server,location.country_cn,location.province_cn,location.city_cn,asn']
    ],
    queryPresets: [
      ['HTTP + 中国', 'service.name:"http" AND country_cn:"中国"'],
      ['443 端口', 'port:443'],
      ['指定域名', 'domain:"example.com"'],
      ['指定 IP', 'ip:"1.1.1.1"']
    ]
  },
  shodan: {
    label: 'Shodan', maxSize: 1000, supportsFull: false,
    defaultFields: 'ip_str,port,hostnames,domains,org,isp,location.country_name,location.city,product,transport',
    placeholder: 'product:nginx country:CN',
    fieldPresets: [
      ['最小字段', 'ip_str,port,hostnames,domains'],
      ['Web 常用', 'ip_str,port,hostnames,domains,product,org,location.country_name,location.city'],
      ['情报增强', 'ip_str,port,hostnames,domains,org,isp,asn,location.country_name,location.city,product,transport,ssl.cert.subject.cn']
    ],
    queryPresets: [
      ['Nginx + 中国', 'product:nginx country:CN'],
      ['SSH 服务', 'port:22'],
      ['证书域名', 'ssl.cert.subject.cn:example.com'],
      ['Amazon 443', 'org:"Amazon" port:443']
    ]
  }
};
const FORM_KEY = 'csf.info-collect.form';
const RESULT_FIELD_LIMIT = 5;

function defaultVisibleFields(fields) {
  const preferred = ['host', 'ip', 'port', 'domain', 'title', 'protocol', 'server', 'country', 'city'];
  const picked = preferred.filter(f => fields.includes(f));
  const rest = fields.filter(f => !picked.includes(f));
  return [...picked, ...rest].slice(0, RESULT_FIELD_LIMIT);
}
function inferTarget(row) {
  const pick = names => {
    for (const name of names) {
      const value = row?.[name];
      if (Array.isArray(value) && value.length) return String(value[0]);
      if (value) return String(value);
    }
    return '';
  };
  return pick(['host', 'url', 'hostname']) || pick(['domain', 'domains', 'hostnames'])
    || (pick(['ip', 'ip_str']) ? `${pick(['ip', 'ip_str'])}${row.port ? `:${row.port}` : ''}` : '');
}
function rowToAsset(row, provider, queryText, projectId) {
  const parsed = parseAssetTarget(inferTarget(row));
  const pick = names => {
    for (const name of names) {
      const value = row?.[name];
      if (Array.isArray(value) && value.length) return String(value[0]);
      if (value) return String(value);
    }
    return '';
  };
  return {
    host: pick(['host', 'url', 'hostname']) || parsed.host,
    ip: pick(['ip', 'ip_str']) || parsed.ip,
    domain: pick(['domain', 'domains', 'hostnames']) || parsed.domain,
    port: Number(row.port || 0) || parsed.port || 0,
    protocol: pick(['protocol', 'service', 'transport']) || parsed.protocol,
    title: pick(['title', 'service.http.title']),
    server: pick(['server', 'product', 'service.http.server', 'app']),
    country: pick(['country', 'location.country_cn', 'location.country_name']),
    province: pick(['region', 'location.province_cn']),
    city: pick(['city', 'location.city_cn', 'location.city']),
    source: provider,
    source_query: queryText,
    project_id: projectId || '',
    tags: []
  };
}

function sanitizeInfoForm(saved) {
  // BUG-33 字段级校验/归一，旧值不整表恢复
  if (!saved || typeof saved !== 'object' || !INFO_PROVIDERS[saved.provider]) return null;
  const cfg = INFO_PROVIDERS[saved.provider];
  const size = Number(saved.size);
  return {
    provider: saved.provider,
    query: typeof saved.query === 'string' ? saved.query.slice(0, 2000) : '',
    size: Number.isFinite(size) ? Math.min(Math.max(Math.round(size), 1), cfg.maxSize) : 100,
    fields: typeof saved.fields === 'string' && /^[\w.,\s-]+$/.test(saved.fields)
      ? saved.fields : cfg.defaultFields,
    full: cfg.supportsFull ? saved.full === true : false
  };
}

function InfoCollect() {
  const toast = useToast();
  const { hasPermission, user } = useAuth();
  const formKey = `${FORM_KEY}:${user?.id || user?.username || 'anon'}`; // BUG-33 按用户隔离
  const canWrite = hasPermission('asset:write');
  const projects = useProjects();
  const [form, setForm] = useState(() => {
    try {
      const saved = sanitizeInfoForm(JSON.parse(localStorage.getItem(formKey) || 'null'));
      if (saved) return saved;
    } catch { /* 忽略损坏的本地表单 */ }
    return {
      provider: 'fofa', query: '', size: 100,
      fields: INFO_PROVIDERS.fofa.defaultFields, full: false
    };
  });
  const [result, setResult] = useState(null);
  const [currentPage, setCurrentPage] = useState(1);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState(null);
  const [selected, setSelected] = useState(new Set());
  const [visibleFields, setVisibleFields] = useState([]);
  const [projectId, setProjectId] = useState('');
  const [importing, setImporting] = useState(false);
  const [parseOpen, setParseOpen] = useState(false);

  useEffect(() => {
    try { localStorage.setItem(formKey, JSON.stringify(form)); } catch { /* 忽略 */ }
  }, [form, formKey]);

  const config = INFO_PROVIDERS[form.provider] || INFO_PROVIDERS.fofa;
  const update = patch => setForm(prev => ({ ...prev, ...patch }));
  const changeProvider = provider => {
    const next = INFO_PROVIDERS[provider];
    update({
      provider, fields: next.defaultFields,
      size: Math.min(Number(form.size || 100), next.maxSize), full: false
    });
  };
  const effectiveSize = Math.min(Math.max(Number(form.size || 100), 1), config.maxSize);
  const results = Array.isArray(result?.results) ? result.results : [];
  const resultsWithIdx = results.map((r, i) => ({ ...r, __idx: i }));
  const total = Number(result?.total || 0);
  const fields = useMemo(
    () => (Array.isArray(result?.fields) && result.fields.length
      ? result.fields
      : String(form.fields || '').split(',').map(s => s.trim()).filter(Boolean)),
    [result, form.fields]);
  const shownFields = visibleFields.length ? visibleFields : defaultVisibleFields(fields);

  const [queryError, setQueryError] = useState('');
  const runSearch = async (page = 1, queryOverride) => {
    const queryText = String(queryOverride ?? form.query ?? '').trim();
    if (!queryText) {
      setQueryError('请输入查询语句');
      toast.error('请修正标红的字段后再查询');
      document.getElementById('recon-query')?.focus();
      return;
    }
    setQueryError('');
    setLoading(true);
    setError(null);
    try {
      const payload = await api.post('/fofa/search', {
        provider: form.provider, query: queryText, size: effectiveSize,
        page, fields: form.fields, full: Boolean(form.full)
      });
      setResult(payload);
      setCurrentPage(page);
      setSelected(new Set());
      setVisibleFields(defaultVisibleFields(
        Array.isArray(payload?.fields) ? payload.fields : fields));
    } catch (err) {
      setError(err);
    } finally {
      setLoading(false);
    }
  };

  const importRows = async rows => {
    if (!rows.length) { toast.warning('请先选择要导入的结果'); return; }
    setImporting(true);
    try {
      const converted = rows.map(row => rowToAsset(row, form.provider, form.query.trim(), projectId));
      const assets = converted.filter(a => a.host || a.ip || a.domain);
      const invalidCount = converted.length - assets.length;
      if (!assets.length) throw new Error('所选结果无法转换为资产（缺少 host/ip/domain）');
      const payload = await api.post('/assets/import', {
        assets, source: form.provider, source_query: form.query.trim()
      });
      toast.success(`导入完成：新增 ${Number(payload?.created || 0)}、合并 ${Number(payload?.updated || 0)}、跳过 ${Number(payload?.skipped || 0)}${invalidCount ? `，无效 ${invalidCount}` : ''}`);
      if (Number(payload?.project_conflicts || 0)) {
        toast.warning(`已跳过 ${payload.project_conflicts} 条归属不同的重复资产。`);
      }
    } catch (err) {
      toast.error(errorMessage(err, '导入资产库失败'));
    } finally {
      setImporting(false);
    }
  };

  const exportResults = format => {
    if (!results.length) return;
    const columns = fields;
    const cell = v => {
      const text = Array.isArray(v) ? v.join(';') : String(v ?? '');
      return /[",\n]/.test(text) ? `"${text.replace(/"/g, '""')}"` : text;
    };
    if (format === 'json') {
      downloadTextFile(`${form.provider}-results-${currentPage}.json`,
        JSON.stringify({ total, page: currentPage, size: effectiveSize, fields, results }, null, 2),
        'application/json;charset=utf-8');
    } else {
      const lines = [columns.join(','),
        ...results.map(row => columns.map(f => cell(row[f])).join(','))];
      downloadTextFile(`${form.provider}-results-${currentPage}.csv`,
        `\uFEFF${lines.join('\n')}\n`);
    }
    toast.success('结果已开始下载');
  };

  return (
    <div>
      <Card title="信息收集查询" pad>
        <div className="form-grid">
          <Field label="情报平台">
            <Select value={form.provider}
              options={Object.entries(INFO_PROVIDERS)
                .map(([value, meta]) => ({ value, label: meta.label }))}
              onChange={e => changeProvider(e.target.value)} />
          </Field>
          <Field label={`每页数量（上限 ${formatNumber(config.maxSize)}）`}>
            <Input type="number" value={form.size} min={1} max={config.maxSize}
              onChange={e => update({ size: e.target.value })} />
          </Field>
        </div>
        <Field label="查询语句" required error={queryError} htmlFor="recon-query">
          <Textarea id="recon-query" code rows={3} value={form.query}
            placeholder={config.placeholder} invalid={Boolean(queryError)}
            onChange={e => { update({ query: e.target.value }); setQueryError(''); }} />
        </Field>
        <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', marginBottom: 12 }}>
          {config.queryPresets.map(([label, preset]) => (
            <Button key={label} size="sm" onClick={() => update({ query: preset })}>
              {label}
            </Button>
          ))}
          <Button size="sm" onClick={() => setParseOpen(true)}>粘贴解析查询</Button>
        </div>
        <Field label="返回字段" hint="逗号分隔">
          <Input value={form.fields} onChange={e => update({ fields: e.target.value })} />
        </Field>
        <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', marginBottom: 12 }}>
          {config.fieldPresets.map(([label, preset]) => (
            <Button key={label} size="sm" onClick={() => update({ fields: preset })}>
              {label}
            </Button>
          ))}
        </div>
        <div style={{ display: 'flex', gap: 16, alignItems: 'center', flexWrap: 'wrap' }}>
          {config.supportsFull ? (
            <Switch checked={Boolean(form.full)} onChange={v => update({ full: v })}
              ariaLabel="全量数据" label="全量数据（full）" />
          ) : null}
          <span style={{ flex: 1 }} />
          <Button variant="primary" icon="search" loading={loading}
            onClick={() => runSearch(1)}>开始查询</Button>
        </div>
      </Card>

      {error ? (
        <Card style={{ marginTop: 16 }}>
          <ErrorState error={error} onRetry={() => runSearch(currentPage)} />
        </Card>
      ) : !result && !loading ? (
        <Card style={{ marginTop: 16 }}>
          <Empty icon="search" title="尚未查询"
            description="选择情报平台并输入查询语句，结果可勾选后导入资产库。" />
        </Card>
      ) : (
        <Card title="查询结果" style={{ marginTop: 16 }}
          extra={(
            <span className="muted small">
              {config.label} · 共 {formatNumber(total)} 条 · 第 {formatNumber(currentPage)} 页 · 返回 {formatNumber(results.length)} 条
            </span>
          )}>
          <div>
            <Toolbar>
              <span className="muted small">显示字段：</span>
              {fields.map(field => (
                <Checkbox key={field} label={field}
                  checked={shownFields.includes(field)}
                  onChange={v => setVisibleFields(prev => {
                    const base = prev.length ? prev : shownFields;
                    return v ? [...base, field] : base.filter(f => f !== field);
                  })} />
              ))}
            </Toolbar>
            <Toolbar>
              <Select value={projectId} placeholder="导入到项目（可选）" aria-label="导入项目"
                options={projectOptions(projects, projectId)}
                onChange={e => setProjectId(e.target.value)} />
              {canWrite ? (
                <Button size="sm" variant="primary" icon="upload" loading={importing}
                  disabled={!selected.size}
                  onClick={() => importRows(results.filter((_, i) => selected.has(i)))}>
                  导入所选（{formatNumber(selected.size)}）
                </Button>
              ) : null}
              {canWrite ? (
                <Button size="sm" icon="upload" loading={importing} disabled={!results.length}
                  onClick={() => importRows(results)}>导入本页全部</Button>
              ) : null}
              <Toolbar.Spacer />
              <Button size="sm" icon="download" disabled={!results.length}
                onClick={() => exportResults('csv')}>导出 CSV</Button>
              <Button size="sm" icon="download" disabled={!results.length}
                onClick={() => exportResults('json')}>导出 JSON</Button>
            </Toolbar>
          </div>
          <Table sortable={false}
            columns={shownFields.map(field => ({
              key: field, label: field, ellipsis: true,
              title: r => Array.isArray(r[field]) ? r[field].join(', ') : String(r[field] ?? ''),
              render: r => {
                const value = r[field];
                return Array.isArray(value) ? value.join(', ') : String(value ?? '—');
              }
            }))}
            rows={resultsWithIdx} rowKey={r => r.__idx} loading={loading}
            emptyTitle="没有符合条件的结果" emptyDescription="调整查询语句或字段后重试。"
            selection={{
              selected,
              onToggle: (row, checked) => {
                const index = row.__idx;
                setSelected(prev => {
                  const next = new Set(prev);
                  if (checked) next.add(index); else next.delete(index);
                  return next;
                });
              },
              onToggleAll: checked => setSelected(
                checked ? new Set(results.map((_, i) => i)) : new Set())
            }}
            pagination={total > effectiveSize ? {
              page: currentPage, pageSize: effectiveSize, total,
              onPage: page => runSearch(page), onPageSize: () => {}
            } : undefined}
          />
        </Card>
      )}

      {parseOpen ? (
        <ParseQueryDrawer provider={form.provider}
          onClose={() => setParseOpen(false)}
          onApply={queryText => { update({ query: queryText }); setParseOpen(false); }} />
      ) : null}
    </div>
  );
}

function ParseQueryDrawer({ provider, onClose, onApply }) {
  const toast = useToast();
  const [text, setText] = useState('');
  const [parsed, setParsed] = useState('');
  const [busy, setBusy] = useState(false);
  return (
    <Drawer open title="粘贴解析查询" onClose={onClose}
      footer={(
        <>
          <Button onClick={onClose} disabled={busy}>取消</Button>
          <Button variant="primary" disabled={!parsed} onClick={() => onApply(parsed)}>
            使用解析结果
          </Button>
        </>
      )}>
      <p className="muted small" style={{ marginTop: 0 }}>
        粘贴平台页面上的查询文本，后端解析为 {INFO_PROVIDERS[provider]?.label || provider} 查询语句。
      </p>
      <Field label="原始文本" required>
        <Textarea code rows={6} value={text} onChange={e => setText(e.target.value)} />
      </Field>
      <Button loading={busy} disabled={!text.trim()} onClick={async () => {
        setBusy(true);
        try {
          const payload = await api.post('/fofa/parse', { provider, text: text.trim() });
          const queryText = payload?.query || '';
          if (!queryText) throw new Error('未能解析出查询语句');
          setParsed(queryText);
        } catch (err) {
          toast.error(errorMessage(err, '解析失败'));
        } finally {
          setBusy(false);
        }
      }}>开始解析</Button>
      {parsed ? (
        <div style={{ marginTop: 16 }}>
          <Alert tone="success">解析结果：<span className="mono">{parsed}</span></Alert>
        </div>
      ) : null}
      <div style={{ marginTop: 12 }}>
        <Tag>提示</Tag>
        <span className="muted small"> 解析后可先检查语句再执行查询，不会自动发起检索。</span>
      </div>
    </Drawer>
  );
}
