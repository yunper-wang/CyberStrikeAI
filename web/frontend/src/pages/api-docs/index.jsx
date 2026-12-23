import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Alert, Button, Card, Confirm, Empty, ErrorState, Field, Input, JsonView,
  PageHeader, SearchInput, Select, SkeletonRows, Switch, Table, Tag, Textarea,
  Toolbar, useToast
} from '../../components/ui.jsx';
import { api, errorMessage } from '../../lib/http.js';
import { useQuery } from '../../lib/router.js';
import '../pages-b.css';

/**
 * API 文档：GET /openapi/spec 拉 OpenAPI，按 tag 分组列操作，
 * Try-it-out 以任意 method/path 发真实请求（全站唯一动态 ANY 端点，盘点 §5）。
 * 深链接：?op=<METHOD 路径>&q=<搜索>。
 * 无 OpenAPI（端点缺失/无 openapi:read 权限/paths 为空）时给出明确错误态，不假装有文档。
 */

const METHODS = ['get', 'post', 'put', 'patch', 'delete', 'head', 'options'];
const METHOD_TONES = {
  GET: 'success', POST: 'info', PUT: 'warning', PATCH: 'warning',
  DELETE: 'danger', HEAD: 'neutral', OPTIONS: 'neutral'
};

function collectOperations(spec) {
  const operations = [];
  for (const [path, methods] of Object.entries(spec?.paths || {})) {
    for (const [method, op] of Object.entries(methods || {})) {
      if (!METHODS.includes(method.toLowerCase())) continue;
      const operation = op || {};
      operations.push({
        id: `${method.toUpperCase()} ${path}`,
        method: method.toUpperCase(),
        path,
        summary: operation.summary || operation.description || '',
        operationId: operation.operationId || '',
        tag: (Array.isArray(operation.tags) && operation.tags[0]) || '未分组',
        operation
      });
    }
  }
  return operations.sort((a, b) =>
    a.tag.localeCompare(b.tag) || a.path.localeCompare(b.path)
    || a.method.localeCompare(b.method));
}

function schemaType(schema) {
  if (!schema || typeof schema !== 'object') return '—';
  if (schema.$ref) return schema.$ref.split('/').pop();
  if (schema.type === 'array') return `${schemaType(schema.items)}[]`;
  if (Array.isArray(schema.enum)) return schema.enum.join(' | ');
  return schema.type || schema.format || 'object';
}

function pathParamNames(path) {
  return Array.from(String(path).matchAll(/\{([^}]+)\}/g)).map(m => m[1]);
}

export default function ApiDocsPage() {
  const [query, patchQuery] = useQuery();
  const [spec, setSpec] = useState(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState(null);
  const [keyword, setKeyword] = useState(query.q || '');
  const [method, setMethod] = useState('all');
  const [collapsed, setCollapsed] = useState(() => new Set());

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const payload = await api.get('/openapi/spec');
      setSpec(payload);
      setError(null);
    } catch (err) {
      setError(err);
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => { load(); }, [load]);

  const operations = useMemo(() => collectOperations(spec), [spec]);

  const filtered = useMemo(() => {
    const needle = keyword.trim().toLowerCase();
    return operations.filter(op => {
      if (method !== 'all' && op.method !== method) return false;
      if (!needle) return true;
      return op.path.toLowerCase().includes(needle)
        || op.summary.toLowerCase().includes(needle)
        || op.method.toLowerCase().includes(needle)
        || op.tag.toLowerCase().includes(needle)
        || op.operationId.toLowerCase().includes(needle);
    });
  }, [operations, keyword, method]);

  const groups = useMemo(() => {
    const map = new Map();
    for (const op of filtered) {
      if (!map.has(op.tag)) map.set(op.tag, []);
      map.get(op.tag).push(op);
    }
    return [...map.entries()];
  }, [filtered]);

  const [pinnedId, setPinnedId] = useState(null);
  const pinnedInitRef = useRef(false);
  useEffect(() => {
    if (!operations.length || pinnedInitRef.current) return;
    pinnedInitRef.current = true;
    setPinnedId(query.op && operations.some(op => op.id === query.op)
      ? query.op : operations[0].id);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [operations]);
  useEffect(() => {
    if (query.op && operations.some(op => op.id === query.op)) setPinnedId(query.op);
  }, [query.op, operations]);
  const selected = useMemo(
    () => operations.find(op => op.id === pinnedId) || null,
    [operations, pinnedId]
  );

  const select = op => {
    setPinnedId(op.id);
    patchQuery({ op: op.id }, { replace: true });
  };
  const applySearch = value => {
    setKeyword(value);
    patchQuery({ q: value.trim() || null }, { replace: true });
  };

  const toggleGroup = tag => setCollapsed(prev => {
    const next = new Set(prev);
    if (next.has(tag)) next.delete(tag); else next.add(tag);
    return next;
  });

  return (
    <div className="pgb pgb-api-docs">
      <style>{`
        .ad3-layout{display:grid;grid-template-columns:minmax(300px,420px) minmax(0,1fr);gap:0;align-items:start}
        .ad3-op{display:flex;gap:8px;align-items:center;width:100%;text-align:left;border:0;border-bottom:1px solid var(--hairline-2);background:transparent;padding:10px;border-radius:var(--radius-sm);color:var(--text);font:inherit;cursor:pointer}
        .ad3-op:hover{background:var(--surface-2)}
        .ad3-op.active{background:var(--surface-hover)}
        @media (max-width:960px){.ad3-layout{grid-template-columns:minmax(0,1fr)}}
      `}</style>
      <PageHeader title="API 文档"
        description={spec?.info
          ? `${spec.info.title || 'CyberStrikeAI API'} · 版本 ${spec.info.version || '—'} · OpenAPI ${spec.openapi || ''} · 共 ${operations.length} 个操作`
          : '基于后端 OpenAPI 规范的操作目录与在线调试'}
        actions={<Button icon="refresh" loading={loading} onClick={load}>重新拉取规范</Button>} />

      {loading && !spec ? (
        <Card><SkeletonRows rows={8} /></Card>
      ) : error ? (
        <Card>
          <ErrorState error={error} title="无法加载 OpenAPI 规范" onRetry={load} />
          <div>
            <Alert tone="warning">
              文档来自 GET /api/openapi/spec。加载失败通常意味着：后端未启用 OpenAPI 端点、
              当前账号缺少 openapi:read 权限，或服务不可达。修复后点击「重新拉取规范」。
            </Alert>
          </div>
        </Card>
      ) : operations.length === 0 ? (
        <Card>
          <Empty title="OpenAPI 规范为空"
            description="后端返回了规范，但 paths 中没有任何操作。确认后端已注册路由并生成 OpenAPI 后重试。"
            action={<Button icon="refresh" onClick={load}>重新拉取规范</Button>} />
        </Card>
      ) : (
        <div className="ad3-layout">
          <Card title={`操作目录（${filtered.length}/${operations.length}）`}
            style={{ display: 'flex', flexDirection: 'column', maxHeight: 'calc(100vh - 220px)' }}>
            <div className="pgb-filters" style={{ display: 'flex', gap: 8 }}>
              <SearchInput value={keyword} placeholder="搜索路径 / 摘要 / 分组…"
                ariaLabel="搜索操作" onChange={applySearch} />
              <Select value={method} style={{ width: 128, flex: 'none' }}
                aria-label="按方法筛选" onChange={e => setMethod(e.target.value)}
                options={[
                  { value: 'all', label: '全部方法' },
                  ...METHODS.map(m => ({ value: m.toUpperCase(), label: m.toUpperCase() }))
                ]} />
            </div>
            <div style={{ flex: 1, overflowY: 'auto', marginTop: 10 }}>
              {groups.length === 0 ? (
                <Empty title="无匹配操作" description="换个关键词或方法筛选试试。" />
              ) : groups.map(([tag, ops]) => (
                <div key={tag}>
                  <button type="button" onClick={() => toggleGroup(tag)}
                    aria-expanded={!collapsed.has(tag)}
                    aria-label={`${tag} 分组，共 ${ops.length} 个操作`}
                    className="pgb-op-group">
                    <span>{collapsed.has(tag) ? '▸' : '▾'}</span>
                    <span style={{ flex: 1 }}>{tag}</span>
                    <Tag>{ops.length}</Tag>
                  </button>
                  {!collapsed.has(tag) ? ops.map(op => (
                    <button key={op.id} type="button"
                      aria-current={selected?.id === op.id ? 'true' : undefined}
                      className={`ad3-op${selected?.id === op.id ? ' active' : ''}`}
                      onClick={() => select(op)}>
                      <Tag tone={METHOD_TONES[op.method] || 'neutral'}>{op.method}</Tag>
                      <span style={{ flex: 1, minWidth: 0 }}>
                        <span className="mono ellipsis" title={op.path}
                          style={{ display: 'block' }}>{op.path}</span>
                        {op.summary ? (
                          <span className="muted small ellipsis" title={op.summary}
                            style={{ display: 'block' }}>
                            {op.summary}
                          </span>
                        ) : null}
                      </span>
                    </button>
                  )) : null}
                </div>
              ))}
            </div>
          </Card>

          {selected ? (
            <OperationDetail key={selected.id} operation={selected} spec={spec} />
          ) : (
            <Card><Empty title="选择操作" description="在左侧目录中选择一个操作查看参数并在线调试。" /></Card>
          )}
        </div>
      )}
    </div>
  );
}

function OperationDetail({ operation, spec }) {
  const op = operation.operation || {};
  const params = Array.isArray(op.parameters) ? op.parameters : [];
  const responses = op.responses && typeof op.responses === 'object'
    ? Object.entries(op.responses) : [];

  return (
    <Card pad style={{ minWidth: 0 }}>
      <Toolbar>
        <Tag tone={METHOD_TONES[operation.method] || 'neutral'}>{operation.method}</Tag>
        <strong className="mono" style={{ wordBreak: 'break-all' }}>{operation.path}</strong>
        <Tag>{operation.tag}</Tag>
      </Toolbar>
      <p className="muted" style={{ marginBottom: 16 }}>
        {operation.summary || '无描述'}
        {operation.operationId ? (
          <span className="mono small"> · {operation.operationId}</span>
        ) : null}
      </p>

      <div className="pgb-subsec"><h4>请求参数</h4></div>
      {params.length ? (
        <Table
          columns={[
            { key: 'name', label: '名称', render: row => <span className="mono">{row.name}</span> },
            { key: 'in', label: '位置', width: 90 },
            {
              key: 'required', label: '必填', width: 80,
              render: row => (row.required ? <Tag tone="warning">必填</Tag> : <Tag>可选</Tag>)
            },
            {
              key: 'type', label: '类型', width: 160,
              render: row => <span className="mono">{schemaType(row.schema)}</span>
            },
            { key: 'description', label: '说明', ellipsis: true,
              title: row => row.description || '' }
          ]}
          rows={params} rowKey={row => `${row.in}:${row.name}`}
          emptyTitle="无参数" />
      ) : <p className="muted small" style={{ marginBottom: 8 }}>该操作无声明参数。</p>}

      {op.requestBody ? (
        <div className="pgb-subsec">
          <h4>请求体</h4>
          <JsonView value={op.requestBody} maxHeight={260} />
        </div>
      ) : null}

      {responses.length ? (
        <div className="pgb-subsec">
          <h4>响应</h4>
          <Table
            columns={[
              { key: 'code', label: '状态码', width: 110, render: row => {
                const code = Number(row.code);
                const tone = !Number.isFinite(code) ? 'neutral'
                  : code >= 200 && code < 300 ? 'success'
                    : code >= 300 && code < 400 ? 'info'
                      : code >= 400 && code < 500 ? 'warning' : 'danger';
                return <Tag tone={tone} dot>{row.code}</Tag>;
              } },
              { key: 'description', label: '说明', ellipsis: true,
                title: row => row.description || '' }
            ]}
            rows={responses.map(([code, value]) => ({
              code, description: value?.description || '—'
            }))}
            rowKey={row => row.code} emptyTitle="无响应声明" />
        </div>
      ) : null}

      <TryPanel operation={operation} spec={spec} />
    </Card>
  );
}

function TryPanel({ operation }) {
  const toast = useToast();
  const op = operation.operation || {};
  const params = Array.isArray(op.parameters) ? op.parameters : [];
  const pathParams = pathParamNames(operation.path);
  const queryParams = params.filter(p => p.in === 'query');
  const headerParams = params.filter(p => p.in === 'header');
  const [values, setValues] = useState({});
  const [body, setBody] = useState('');
  const [result, setResult] = useState(null);
  const [sending, setSending] = useState(false);
  const [touched, setTouched] = useState(false);
  const [confirmSend, setConfirmSend] = useState(false);
  const sendSeqRef = useRef(0); // BUG-16

  useEffect(() => {
    const next = {};
    for (const name of pathParams) {
      const declared = params.find(p => p.name === name && p.in === 'path');
      next[`path:${name}`] = declared?.schema?.default ?? declared?.example ?? '';
    }
    for (const p of [...queryParams, ...headerParams]) {
      if (p.schema?.default !== undefined) {
        next[`${p.in}:${p.name}`] = String(p.schema.default);
      }
    }
    sendSeqRef.current += 1; // BUG-16: 切接口作废在途响应
    setValues(next);
    setBody(op.requestBody ? '{\n  \n}' : '');
    setResult(null);
    setTouched(false);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [operation.id]);

  const setValue = (key, value) => {
    sendSeqRef.current += 1; // BUG-16: 改参作废在途响应
    setResult(null); // 改参数后旧结果失效
    setValues(v => ({ ...v, [key]: value }));
  };

  const paramError = (prefix, p) => {
    const raw = values[`${prefix}:${p.name}`];
    const value = raw === undefined ? '' : String(raw);
    if ((prefix === 'path' || p.required) && value.trim() === '') {
      return `${p.name} 为必填项。`;
    }
    if (value.trim() === '') return '';
    const schema = p.schema || {};
    if (Array.isArray(schema.enum)
      && !schema.enum.map(String).includes(value)) {
      return `须为以下值之一：${schema.enum.join('、')}。`;
    }
    if (schema.type === 'integer' && !/^-?\d+$/.test(value.trim())) {
      return '须为整数。';
    }
    if ((schema.type === 'number' || schema.type === 'integer')
      && !Number.isFinite(Number(value))) {
      return '须为数字。';
    }
    if (schema.minimum !== undefined && Number(value) < schema.minimum) {
      return `不能小于 ${schema.minimum}。`;
    }
    if (schema.maximum !== undefined && Number(value) > schema.maximum) {
      return `不能大于 ${schema.maximum}。`;
    }
    if (schema.type === 'boolean' && !['true', 'false'].includes(value)) {
      return '须为 true 或 false。';
    }
    return '';
  };
  const allParams = [
    ...pathParams.map(name => ['path',
      params.find(p => p.name === name && p.in === 'path') || { name, required: true }]),
    ...queryParams.map(p => ['query', p]),
    ...headerParams.map(p => ['header', p])
  ];
  const bodyError = (() => {
    if (!op.requestBody) return '';
    if (!body.trim()) return op.requestBody.required ? '请求体为必填项。' : '';
    try {
      JSON.parse(body);
      return '';
    } catch { return '请求体不是合法 JSON。'; }
  })();

  const buildPath = () => {
    let path = operation.path;
    for (const name of pathParams) {
      path = path.replace(`{${name}}`,
        encodeURIComponent(values[`path:${name}`] ?? `{${name}}`));
    }
    const query = {};
    for (const p of queryParams) {
      const value = values[`query:${p.name}`];
      if (value !== undefined && value !== '') query[p.name] = value;
    }
    const qs = new URLSearchParams(query).toString();
    return qs ? `${path}?${qs}` : path;
  };
  const requestUrl = buildPath();
  // R8 spec 路径已含 /api 前缀时预览不再拼，避免 /api/api 双前缀
  const displayUrl = requestUrl.startsWith('/api/') || requestUrl === '/api'
    ? requestUrl : `/api${requestUrl}`;

  const shellQuote = s => `'${String(s).replace(/'/g, "'\\''")}'`; // BUG-16
  const copyCurl = async () => {
    const lines = [`curl -X ${operation.method} ${shellQuote(`${window.location.origin}${displayUrl}`)}`];
    for (const p of headerParams) {
      const value = values[`header:${p.name}`];
      if (value !== undefined && value !== '') lines.push(`  -H ${shellQuote(`${p.name}: ${value}`)}`);
    }
    if (op.requestBody && body.trim()) {
      lines.push("  -H 'Content-Type: application/json'");
      lines.push(`  -d ${shellQuote(body)}`);
    }
    lines.push('  # 需自行补充登录凭据（如 Cookie / Authorization）');
    try {
      await navigator.clipboard.writeText(lines.join(' \\\n'));
      toast.success('curl 命令已复制');
    } catch { toast.error('复制失败，请手动复制请求 URL'); }
  };

  const requestSend = () => {
    setTouched(true);
    const hasError = allParams.some(([prefix, p]) => paramError(prefix, p)) || bodyError;
    if (hasError) {
      requestAnimationFrame(() =>
        document.querySelector('[aria-invalid="true"]')?.focus?.());
      return;
    }
    if (['POST', 'PUT', 'PATCH', 'DELETE'].includes(operation.method)) {
      setConfirmSend(true);
      return;
    }
    send();
  };

  const send = async () => {
    let path = operation.path;
    for (const name of pathParams) {
      path = path.replace(`{${name}}`, encodeURIComponent(values[`path:${name}`] ?? ''));
    }
    if (!path.startsWith('/') || path.startsWith('//')) {
      toast.error('仅允许站内相对路径，拒绝外部 URL');
      return;
    }
    const query = {};
    for (const p of queryParams) {
      const value = values[`query:${p.name}`];
      if (value !== undefined && value !== '') query[p.name] = value;
    }
    const headers = {};
    for (const p of headerParams) {
      const value = values[`header:${p.name}`];
      if (value !== undefined && value !== '') {
        // BUG-16: 禁止覆盖登录凭据头。
        if (/^(authorization|cookie)$/i.test(p.name)) {
          toast.error(`不允许通过 Try-it 覆盖 ${p.name} 头`);
          return;
        }
        headers[p.name] = value;
      }
    }
    const options = {
      method: operation.method, query, headers, raw: true, timeout: 120000
    };
    if (op.requestBody && body.trim()) options.body = JSON.parse(body);
    const seq = ++sendSeqRef.current;
    setSending(true);
    setResult(null);
    const started = Date.now();
    try {
      const response = await api.request(
        path.startsWith('/api/') ? path.slice(4) : path, options);
      const contentType = response.headers.get('content-type') || '';
      const payload = contentType.includes('application/json')
        ? await response.json().catch(() => null)
        : await response.text();
      if (seq !== sendSeqRef.current) return; // BUG-16 旧响应不落到新参数
      setResult({
        ok: response.ok, status: response.status,
        ms: Date.now() - started, payload
      });
    } catch (err) {
      if (seq === sendSeqRef.current) setResult({
        ok: false,
        status: err?.status || 0,
        ms: Date.now() - started,
        payload: err?.payload ?? errorMessage(err, '请求失败')
      });
    } finally {
      if (seq === sendSeqRef.current) setSending(false);
    }
  };

  const paramField = (prefix, p) => {
    const key = `${prefix}:${p.name}`;
    const value = values[key] ?? '';
    const error = touched ? paramError(prefix, p) : '';
    const schema = p.schema || {};
    let control;
    if (Array.isArray(schema.enum)) {
      control = (
        <Select value={value} invalid={Boolean(error)}
          placeholder={prefix === 'path' || p.required ? '请选择' : '未设置'}
          options={schema.enum.map(v => ({ value: String(v), label: String(v) }))}
          onChange={e => setValue(key, e.target.value)} />
      );
    } else if (schema.type === 'boolean') {
      control = (
        <Switch checked={value === 'true'}
          ariaLabel={`${p.name}（${value === '' ? '未设置' : value}）`}
          label={value === '' ? '未设置（点击设为 true）' : value}
          onChange={v => setValue(key, String(v))} />
      );
    } else if (schema.type === 'integer' || schema.type === 'number') {
      control = (
        <Input type="number" value={value} invalid={Boolean(error)}
          min={schema.minimum} max={schema.maximum}
          step={schema.type === 'integer' ? 1 : 'any'}
          placeholder={p.example !== undefined ? String(p.example) : ''}
          onBlur={() => setTouched(true)}
          onChange={e => setValue(key, e.target.value)} />
      );
    } else {
      control = (
        <Input value={value} invalid={Boolean(error)}
          placeholder={p.example !== undefined ? String(p.example) : ''}
          onBlur={() => setTouched(true)}
          onChange={e => setValue(key, e.target.value)} />
      );
    }
    return (
      <Field key={key} label={p.name} required={prefix === 'path' || p.required}
        error={error || undefined}
        hint={p.description || schemaType(p.schema)}>
        {control}
      </Field>
    );
  };

  const isDelete = operation.method === 'DELETE';
  return (
    <div className="pgb-subsec">
      <h4 style={{ marginBottom: 4 }}>在线调试（Try it out）</h4>
      <p className="muted small" style={{ marginBottom: 14 }}>
        将以当前登录凭据发送真实请求到 {operation.method} {operation.path}，写操作会真实生效，请谨慎。
        修改参数后旧响应会自动失效。
      </p>

      {pathParams.length ? (
        <>
          <h5 style={{ margin: '10px 0 8px' }}>路径参数</h5>
          <div className="form-grid">
            {pathParams.map(name => paramField('path',
              params.find(p => p.name === name && p.in === 'path') || { name, required: true }))}
          </div>
        </>
      ) : null}
      {queryParams.length ? (
        <>
          <h5 style={{ margin: '10px 0 8px' }}>Query 参数</h5>
          <div className="form-grid">{queryParams.map(p => paramField('query', p))}</div>
        </>
      ) : null}
      {headerParams.length ? (
        <>
          <h5 style={{ margin: '10px 0 8px' }}>Header 参数</h5>
          <div className="form-grid">{headerParams.map(p => paramField('header', p))}</div>
        </>
      ) : null}
      {op.requestBody ? (
        <Field label="请求体（JSON）" required={Boolean(op.requestBody.required)}
          error={touched ? bodyError || undefined : undefined}>
          <Textarea code rows={8} value={body} invalid={Boolean(touched && bodyError)}
            onBlur={() => setTouched(true)}
            onChange={e => { setBody(e.target.value); setResult(null); }} />
        </Field>
      ) : null}

      <Field label="请求 URL 预览">
        <div className="mono small" style={{
          padding: '8px 10px', borderRadius: 'var(--radius-sm)',
          background: 'var(--surface-2)', overflowWrap: 'anywhere'
        }}>
          {operation.method} {displayUrl}
        </div>
      </Field>
      <Toolbar>
        <Button variant={isDelete ? 'danger' : 'primary'} icon="send" loading={sending}
          onClick={requestSend}>
          {isDelete ? '发送 DELETE 请求' : '发送请求'}
        </Button>
        <Button icon="copy" onClick={copyCurl}>复制 curl</Button>
        <Button icon="copy" onClick={async () => {
          try {
            await navigator.clipboard.writeText(displayUrl);
            toast.success('请求 URL 已复制');
          } catch { toast.error('复制失败，请手动复制'); }
        }}>复制 URL</Button>
      </Toolbar>

      {result ? (
        <div style={{ marginTop: 16 }}>
          <Toolbar>
            <Tag tone={result.ok ? 'success'
              : result.status >= 400 && result.status < 500 ? 'warning' : 'danger'} dot>
              HTTP {result.status || '—'}
            </Tag>
            <span className="muted small">{result.ms} ms</span>
          </Toolbar>
          <JsonView value={result.payload} maxHeight={420} />
        </div>
      ) : null}

      <Confirm open={confirmSend} danger={isDelete}
        title={`确认发送 ${operation.method} 请求`}
        message={`将以当前登录凭据向 ${displayUrl} 发送真实 ${operation.method} 请求，写操作会真实生效${isDelete ? '，删除不可恢复' : ''}。确定发送吗？`}
        confirmLabel={isDelete ? '确认删除请求' : '确认发送'}
        loading={sending}
        onCancel={() => setConfirmSend(false)}
        onConfirm={async () => { setConfirmSend(false); await send(); }} />
    </div>
  );
}
