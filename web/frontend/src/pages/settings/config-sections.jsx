import { useEffect, useMemo, useState } from 'react';
import { api, downloadFile, errorMessage } from '../../lib/http.js';
import { useAuth } from '../../lib/auth.jsx';
import {
  Alert, Button, Card, Field, Input, JsonView, Select, Switch, Table, Tag,
  Toolbar, useToast
} from '../../components/ui.jsx';
import {
  ApplyRetry, PermissionGate, ProbeResult, SectionState, applyConfig,
  focusFirstInvalid, numOr0, useDirtyGuard, useLoader
} from './helpers.jsx';

/** 联网搜索 / 全局能力 / 备份迁移 / 知识库配置分区。 */

/* ================= 联网搜索 ================= */

const SEARCH_PROVIDERS = [
  ['duckduckgo', 'DuckDuckGo（无需密钥）'], ['brave', 'Brave（需 API Key）'],
  ['tavily', 'Tavily（需 API Key）'], ['deepseek', 'DeepSeek（需 Search API Key）'],
  ['keenable', 'Keenable（密钥可选）']
];
const SEARCH_INITIAL = {
  enabled: false, provider: 'duckduckgo', max_results: 5, timeout_seconds: 30, proxy_url: ''
};

export function WebSearchSection() {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const canRead = hasPermission('config:read');
  const canWrite = hasPermission('config:write');
  const resource = useLoader(() => api.get('/config/web-search'), [canRead], { skip: !canRead });
  const [form, setForm] = useState(SEARCH_INITIAL);
  const [keys, setKeys] = useState({});
  const [clearKeys, setClearKeys] = useState([]);
  const [queryText, setQueryText] = useState('CyberStrikeAI');
  const [busy, setBusy] = useState('');
  const [error, setError] = useState(null);
  const [probe, setProbe] = useState(null);

  useEffect(() => {
    if (resource.data) {
      setForm({ ...SEARCH_INITIAL, ...resource.data });
      setKeys({});
      setClearKeys([]);
    }
  }, [resource.data]);

  if (!canRead) return <PermissionGate permission="config:read" label="读取联网搜索配置" />;
  const locked = !canWrite || Boolean(busy);
  const provider = form.provider;
  const keyField = `${provider}_api_key`;
  const keySet = Boolean(form[`${provider}_key_set`]);
  const changed = JSON.stringify(form) !== JSON.stringify({ ...SEARCH_INITIAL, ...resource.data })
    || Object.values(keys).some(Boolean) || clearKeys.length > 0;
  useDirtyGuard(Boolean(resource.data) && changed, '联网搜索');
  const [touched, setTouched] = useState(false);
  const maxBad = !Number.isInteger(Number(form.max_results))
    || Number(form.max_results) < 1 || Number(form.max_results) > 10 || form.max_results === '';
  const timeoutBad = !Number.isInteger(Number(form.timeout_seconds))
    || Number(form.timeout_seconds) < 5 || Number(form.timeout_seconds) > 120
    || form.timeout_seconds === '';

  const payload = () => {
    const max = Number(form.max_results);
    const timeout = Number(form.timeout_seconds);
    if (!Number.isInteger(max) || max < 1 || max > 10
      || !Number.isInteger(timeout) || timeout < 5 || timeout > 120) {
      throw new Error('最大结果数须为 1–10，超时须为 5–120 秒。');
    }
    return {
      enabled: form.enabled, provider: form.provider, max_results: max,
      timeout_seconds: timeout, proxy_url: form.proxy_url, ...keys, clear_keys: clearKeys
    };
  };

  const run = async action => {
    setTouched(true);
    if (maxBad || timeoutBad) {
      setError(new Error('最大结果数须为 1–10 的整数，超时须为 5–120 秒的整数。'));
      focusFirstInvalid();
      return;
    }
    setBusy(action); setError(null); setProbe(null);
    try {
      const body = payload();
      if (action === 'save') {
        const saved = await api.put('/config/web-search', body);
        resource.setData(saved);
        toast.success('联网搜索配置已保存');
      } else {
        setProbe(await api.post('/config/web-search/test', { ...body, query: queryText }));
      }
    } catch (err) { setError(err); }
    finally { setBusy(''); }
  };

  const update = (key, value) => { setForm(f => ({ ...f, [key]: value })); setProbe(null); };

  return (
    <SectionState resource={resource}>
      <Card title="联网搜索" extra={(
        <Tag tone={resource.data?.enabled ? 'success' : 'neutral'}>
          {resource.data?.enabled ? '已启用' : '未启用'}
        </Tag>
      )}>
        <div>
          {error ? <Alert tone="error">{errorMessage(error)}</Alert> : null}
          <Field label="启用联网搜索">
            <Switch checked={form.enabled} disabled={locked} ariaLabel="启用联网搜索"
              label={form.enabled ? '已启用' : '已停用'}
              onChange={v => update('enabled', v)} />
          </Field>
          <div className="form-grid">
            <Field label="搜索服务商">
              <Select value={provider} disabled={locked}
                onChange={e => update('provider', e.target.value)}
                options={SEARCH_PROVIDERS.map(([value, label]) => ({ value, label }))} />
            </Field>
            <Field label="最大结果数（1–10）"
              error={touched && maxBad ? '须为 1–10 的整数。' : undefined}>
              <Input type="number" min="1" max="10" step="1" value={form.max_results} disabled={locked}
                invalid={Boolean(touched && maxBad)} onBlur={() => setTouched(true)}
                onChange={e => update('max_results', e.target.value)} />
            </Field>
            <Field label="超时（秒，5–120）"
              error={touched && timeoutBad ? '须为 5–120 的整数。' : undefined}>
              <Input type="number" min="5" max="120" step="1" value={form.timeout_seconds} disabled={locked}
                invalid={Boolean(touched && timeoutBad)} onBlur={() => setTouched(true)}
                onChange={e => update('timeout_seconds', e.target.value)} />
            </Field>
            {provider !== 'duckduckgo' ? (
              <Field label={`${SEARCH_PROVIDERS.find(([v]) => v === provider)?.[1].split('（')[0]} API Key`}
                hint={keySet ? '已保存密钥，留空沿用；可清除后重新填写。' : '尚未保存密钥。'}>
                <Input type="password" autoComplete="new-password" disabled={locked || clearKeys.includes(provider)}
                  value={keys[keyField] || ''} placeholder={keySet ? '********' : '请输入 API Key'}
                  onChange={e => { setKeys(k => ({ ...k, [keyField]: e.target.value })); setProbe(null); }} />
              </Field>
            ) : null}
            <Field label="代理地址" hint="可选，例如 http://host:port 或 socks5://host:port。">
              <Input type="password" autoComplete="new-password" disabled={locked}
                value={form.proxy_url} placeholder="http://host:port / socks5://host:port"
                onChange={e => update('proxy_url', e.target.value)} />
            </Field>
          </div>
          {provider !== 'duckduckgo' && keySet ? (
            <Button size="sm" disabled={locked} onClick={() => {
              setClearKeys(prev => (prev.includes(provider)
                ? prev.filter(v => v !== provider) : [...prev, provider]));
              setProbe(null);
            }}>
              {clearKeys.includes(provider) ? '撤销清除密钥' : '清除已保存密钥'}
            </Button>
          ) : null}
          <Alert tone="info">
            {provider === 'duckduckgo'
              ? 'DuckDuckGo 无需密钥即可搜索，但结果质量与稳定性有限。'
              : '密钥仅保存在服务端配置中，页面不会回显明文。'}
          </Alert>
          <Toolbar>
            <Button variant="primary" loading={busy === 'save'} disabled={locked || !changed}
              onClick={() => run('save')}>保存</Button>
            {!canWrite ? <span className="muted small">当前账号为只读。</span> : null}
          </Toolbar>

          <div className="pgb-subsec"><h4>搜索测试</h4></div>
          <Toolbar>
            <Input value={queryText} disabled={locked} placeholder="测试查询词" aria-label="测试查询词"
              style={{ maxWidth: 360 }} onChange={e => { setQueryText(e.target.value); setProbe(null); }} />
            <Button loading={busy === 'test'} disabled={locked || !queryText.trim()}
              onClick={() => run('test')}>测试搜索</Button>
          </Toolbar>
          {probe ? (
            <div style={{ marginTop: 12 }}>
              <Alert tone={probe.success ? 'success' : 'error'}>
                {probe.success
                  ? `搜索成功${probe.latency_ms != null && Number.isFinite(Number(probe.latency_ms)) ? ` · ${probe.latency_ms} 毫秒` : ''} · ${probe.response?.results?.length || 0} 条结果`
                  : probe.error || '搜索失败'}
              </Alert>
              {(probe.response?.results || []).map((result, i) => (
                <div key={`${result.url}-${i}`} style={{
                  padding: '12px 2px',
                  borderBottom: '1px solid var(--hairline-2, var(--border))'
                }}>
                  <a href={/^https?:\/\//i.test(result.url) ? result.url : undefined}
                    target="_blank" rel="noopener noreferrer">
                    {result.title || result.url}
                  </a>
                  <div className="muted small mono" style={{ overflowWrap: 'anywhere' }}>{result.url}</div>
                  <p style={{ margin: '6px 0 0' }}>{result.snippet}</p>
                </div>
              ))}
              {probe.success && !(probe.response?.results || []).length ? (
                <p className="muted small">无结果返回。</p>
              ) : null}
            </div>
          ) : null}
        </div>
      </Card>
    </SectionState>
  );
}

/* ================= 全局能力 ================= */

const OPERATION_SWITCHES = [
  ['fetch_enabled', '启用网页正文读取 web_fetch'],
  ['http_enabled', '启用 HTTP 请求与重发工具'],
  ['record_http', '保存 HTTP 证据'],
  ['record_llm', '保存模型请求诊断'],
  ['script_review', '审批时审查脚本快照'],
  ['allow_private_http', '允许 HTTP 请求工具访问私网目标']
];

export function OperationsSection() {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const canRead = hasPermission('config:read');
  const canWrite = hasPermission('config:write');
  const resource = useLoader(() => api.get('/config/operations'), [canRead], { skip: !canRead });
  const [form, setForm] = useState(null);
  const [busy, setBusy] = useState('');
  const [error, setError] = useState(null);
  const [sandboxStatus, setSandboxStatus] = useState(null);
  const [health, setHealth] = useState(null);
  const [sandboxStale, setSandboxStale] = useState(false);
  const [healthStale, setHealthStale] = useState(false);
  const [touched, setTouched] = useState(false);

  useEffect(() => { if (resource.data) setForm(resource.data); }, [resource.data]);
  const opsDirty = Boolean(form && resource.data
    && JSON.stringify(form) !== JSON.stringify(resource.data));
  useDirtyGuard(opsDirty, '全局能力');
  if (!canRead) return <PermissionGate permission="config:read" label="读取全局能力配置" />;
  const locked = !canWrite || Boolean(busy) || !form;
  const markStale = () => {
    if (sandboxStatus) setSandboxStale(true);
    if (health) setHealthStale(true);
  };

  const update = (key, value) => { markStale(); setForm(prev => {
    const next = { ...prev, [key]: value };
    if ((key === 'http_enabled' || key === 'fetch_enabled') && value
      && !prev.http_enabled && !prev.fetch_enabled && !prev.record_http) {
      next.record_http = true;
    }
    return next;
  }); };
  const sandboxUpdate = (key, value) => {
    markStale();
    setForm(prev => ({ ...prev, sandbox: { ...prev.sandbox, [key]: value } }));
  };

  const numBad = (value, min, max) => value === '' || value === null || value === undefined
    || !Number.isFinite(Number(value)) || Number(value) < min
    || (max !== undefined && Number(value) > max);
  const retentionBad = form ? numBad(form.retention_days, 1, 365)
    || !Number.isInteger(Number(form.retention_days)) : false;
  const bodyBad = form ? numBad(form.max_body_bytes, 4096, 2097152)
    || !Number.isInteger(Number(form.max_body_bytes)) : false;
  const sandboxBad = key => {
    const v = form?.sandbox?.[key];
    if (v === '' || v === null || v === undefined) return true;
    return key === 'cpus' ? numBad(v, 0.1) : numBad(v, 1) || !Number.isInteger(Number(v));
  };

  const save = async () => {
    setTouched(true);
    if (retentionBad || bodyBad || ['memory_mib', 'cpus', 'pids'].some(sandboxBad)) {
      setError(new Error('请修正标红的数值字段后再保存（非法值不会自动改成默认值）。'));
      focusFirstInvalid();
      return;
    }
    setBusy('save'); setError(null);
    try {
      const payload = {
        ...form,
        retention_days: Number(form.retention_days),
        max_body_bytes: Number(form.max_body_bytes),
        sandbox: {
          ...form.sandbox,
          memory_mib: Number(form.sandbox?.memory_mib),
          cpus: Number(form.sandbox?.cpus),
          pids: Number(form.sandbox?.pids)
        }
      };
      const saved = await api.put('/config/operations', payload);
      resource.setData(saved);
      toast.success('全局能力配置已保存');
    } catch (err) { setError(err); }
    finally { setBusy(''); }
  };
  const check = async (key, path, setter) => {
    setBusy(key); setError(null);
    try {
      setter(await api.get(path));
      if (key === 'sandbox') setSandboxStale(false);
      if (key === 'health') setHealthStale(false);
    }
    catch (err) { setError(err); }
    finally { setBusy(''); }
  };

  return (
    <SectionState resource={resource}>
      {form ? (
        <div>
          {error ? <Alert tone="error">{errorMessage(error)}</Alert> : null}
          <Card title="全局研究与证据" pad>
            <p className="muted small">普通对话、多智能体、批量任务和深度测评共用。</p>
            <div style={{ display: 'flex', flexDirection: 'column', gap: 12, margin: '14px 0' }}>
              {OPERATION_SWITCHES.map(([key, label]) => (
                <Switch key={key} checked={Boolean(form[key])} disabled={locked} label={label}
                  onChange={v => update(key, v)} />
              ))}
            </div>
            <Alert tone="info">
              网页读取只访问公开地址；HTTP 请求不会自动重试或跟随重定向。开启模型诊断会保存会话上下文，
              仅具备全局配置与监控查看权限的账号可查看。
            </Alert>
            <div className="form-grid">
              <Field label="记录保留天数（1–365）"
                error={touched && retentionBad ? '须为 1–365 的整数。' : undefined}>
                <Input type="number" min="1" max="365" step="1" value={form.retention_days ?? ''} disabled={locked}
                  invalid={Boolean(touched && retentionBad)} onBlur={() => setTouched(true)}
                  onChange={e => update('retention_days', e.target.value)} />
              </Field>
              <Field label="每份正文最大字节数（4096–2097152）"
                error={touched && bodyBad ? '须为 4096–2097152 的整数。' : undefined}>
                <Input type="number" min="4096" max="2097152" step="1" value={form.max_body_bytes ?? ''} disabled={locked}
                  invalid={Boolean(touched && bodyBad)} onBlur={() => setTouched(true)}
                  onChange={e => update('max_body_bytes', e.target.value)} />
              </Field>
            </div>
            <p className="muted small">已绑定漏洞的证据不随记录保留期删除。</p>
          </Card>

          <Card title="任务容器（沙箱）" pad>
            <p className="muted small">
              命令在独立非 root Docker 容器内执行；关闭后沿用现有进程治理。
              默认网络 none 禁止联网，容器不共享宿主文件系统，只挂载本会话工作区。
            </p>
            <Field label="启用任务容器">
              <Switch checked={Boolean(form.sandbox?.enabled)} disabled={locked}
                ariaLabel="启用任务容器"
                label={form.sandbox?.enabled ? '已启用' : '已停用'}
                onChange={v => sandboxUpdate('enabled', v)} />
            </Field>
            <div className="form-grid">
              <Field label="工具镜像">
                <Input value={form.sandbox?.image || ''} disabled={locked}
                  onChange={e => sandboxUpdate('image', e.target.value)} />
              </Field>
              <Field label="Docker 网络">
                <Input value={form.sandbox?.network || 'none'} disabled={locked}
                  onChange={e => sandboxUpdate('network', e.target.value)} />
              </Field>
              {[['memory_mib', '内存上限 MiB'], ['cpus', 'CPU 上限'], ['pids', '进程数上限']]
                .map(([key, label]) => (
                  <Field key={key} label={label}
                    error={touched && sandboxBad(key)
                      ? (key === 'cpus' ? '须为不小于 0.1 的数字。' : '须为不小于 1 的整数。')
                      : undefined}>
                    <Input type="number" min={key === 'cpus' ? '0.1' : '1'}
                      step={key === 'cpus' ? '0.1' : '1'}
                      value={form.sandbox?.[key] ?? ''} disabled={locked}
                      invalid={Boolean(touched && sandboxBad(key))}
                      onBlur={() => setTouched(true)}
                      onChange={e => sandboxUpdate(key, e.target.value)} />
                  </Field>
                ))}
            </div>
            <Toolbar>
              <Button size="sm" loading={busy === 'sandbox'}
                onClick={() => check('sandbox', '/config/operations/sandbox', setSandboxStatus)}>
                检查 Docker 与运行容器
              </Button>
              {sandboxStatus ? (
                <span className="small">
                  <Tag tone={sandboxStatus.available ? 'success' : 'danger'}>
                    {sandboxStatus.available ? 'Docker 可用' : 'Docker 不可用'}
                  </Tag>
                  {' '}当前受管容器 {sandboxStatus.instances?.length || 0} 个
                </span>
              ) : null}
            </Toolbar>
            {sandboxStatus && sandboxStale ? (
              <Alert tone="warning">配置已修改，下方沙箱检查结果可能已过期，请重新检查。</Alert>
            ) : null}
            {sandboxStatus ? (
              <div style={sandboxStale ? { opacity: .55 } : undefined}>
                <JsonView value={sandboxStatus} maxHeight={220} />
              </div>
            ) : null}
          </Card>

          <Card title="跨入口能力与边界巡检" pad>
            <p className="muted small">
              核查当前开关、备份加密姿态、运行时限速器状态，以及各执行入口实际落地的安全与证据控制边界。
            </p>
            <Button size="sm" loading={busy === 'health'}
              onClick={() => check('health', '/config/operations/health', setHealth)}>
              运行能力与边界巡检
            </Button>
            {health && healthStale ? (
              <Alert tone="warning">配置已修改，下方巡检结果可能已过期，请重新运行巡检。</Alert>
            ) : null}
            {health ? (
              <div style={{ marginTop: 14, ...(healthStale ? { opacity: .55 } : {}) }}>
                <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', marginBottom: 10 }}>
                  <Tag>{health.backup_posture?.external_secret_key
                    ? '使用外部 CSAI_SECRET_KEY' : '使用本地 data/secret.key'}</Tag>
                  <Tag tone={health.sandbox?.available ? 'success' : 'warning'}>
                    {health.sandbox?.available ? 'Docker 可用' : 'Docker 不可用'}
                    （{health.sandbox?.network_mode || 'none'}）
                  </Tag>
                  <Tag>限速：活跃主机 {health.noise_governor?.active_hosts || 0}
                    · 退避 {health.noise_governor?.active_backoffs || 0}
                    · 累计拦截 {health.noise_governor?.total_throttled || 0}</Tag>
                  {health.external_mcp_trust ? (
                    <Tag>外部 MCP 信任：已信任 {health.external_mcp_trust.trusted || 0}
                      · 已漂移 {health.external_mcp_trust.drifted || 0}
                      · 待审 {health.external_mcp_trust.unreviewed || 0}</Tag>
                  ) : null}
                </div>
                {(health.external_mcp_trust?.drifted || 0) > 0 ? (
                  <Alert tone="error">
                    以下外部 MCP 配置已漂移，请复核：
                    {(health.external_mcp_trust.drifted_servers || []).join('、')}
                  </Alert>
                ) : null}
                {Array.isArray(health.entry_matrix) && health.entry_matrix.length ? (
                  <Table
                    columns={Object.keys(health.entry_matrix[0]).slice(0, 6).map(key => ({
                      key, label: key, ellipsis: true,
                      render: row => (typeof row[key] === 'boolean'
                        ? (row[key] ? '是' : '否') : String(row[key] ?? '—'))
                    }))}
                    rows={health.entry_matrix} rowKey={(row, i) => row.entry || i}
                    emptyTitle="无巡检矩阵" />
                ) : null}
                <JsonView value={health} maxHeight={260} />
              </div>
            ) : null}
          </Card>

          <Toolbar>
            <Button variant="primary" loading={busy === 'save'} disabled={locked} onClick={save}>
              保存全局能力配置
            </Button>
            {!canWrite ? <span className="muted small">当前账号为只读。</span> : null}
          </Toolbar>
        </div>
      ) : null}
    </SectionState>
  );
}

/* ================= 备份迁移 ================= */

export function BackupSection() {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const canWrite = hasPermission('config:write');
  const [busy, setBusy] = useState('');
  const [error, setError] = useState(null);
  const [result, setResult] = useState(null);
  const [file, setFile] = useState(null);
  const [exportPass, setExportPass] = useState('');
  const [exportConfirm, setExportConfirm] = useState('');
  const [inspectPass, setInspectPass] = useState('');
  const [touched, setTouched] = useState(false);

  const run = async action => {
    setTouched(true);
    setError(null);
    if (action === 'export') {
      if (exportPass.trim().length < 8) {
        setError(new Error('备份加密口令至少需要 8 个非空字符。'));
        return;
      }
      if (exportPass !== exportConfirm) {
        setError(new Error('两次输入的备份加密口令不一致。'));
        return;
      }
    } else if (!inspectPass.trim()) {
      setError(new Error('请输入备份解密口令。'));
      return;
    }
    setBusy(action);
    try {
      if (action === 'export') {
        await downloadFile('/config/backup/export',
          { method: 'POST', body: { passphrase: exportPass } });
        setExportPass(''); setExportConfirm('');
        toast.success('加密备份已开始下载');
      } else {
        const data = new FormData();
        data.append('file', file);
        data.append('passphrase', inspectPass);
        setResult(await api.post('/config/backup/inspect', data, { timeout: 300000 }));
        setInspectPass('');
        toast.success('备份校验完成');
      }
    } catch (err) { setError(err); }
    finally { setBusy(''); }
  };

  return (
    <Card title="备份与迁移" pad>
      <p className="muted small">
        导出经口令加密（AES-256-GCM + Argon2id）的实例快照，涵盖数据库、Agent 会话、配置、
        项目工作区、知识库、角色与技能；绝不打包明文 data/secret.key。
      </p>
      <Alert tone="warning">
        导出前请暂停全部任务并关闭定时执行。请将备份口令与主密钥分开妥善保管；
        当前页面只验证备份，不覆盖运行中的数据。
      </Alert>
      {error ? <Alert tone="error">{errorMessage(error)}</Alert> : null}
      {!canWrite ? <Alert tone="info">当前账号无 config:write 权限，无法导出或校验备份。</Alert> : null}

      <div className="pgb-subsec">
        <h4>导出加密备份</h4>
        <div style={{ maxWidth: 440 }}>
        <Field label="备份加密口令" required hint="至少 8 位。"
          error={touched && exportPass.trim().length < 8 ? '备份加密口令至少需要 8 个非空字符。' : undefined}>
          <Input type="password" autoComplete="new-password" value={exportPass}
            invalid={Boolean(touched && exportPass.trim().length < 8)}
            onBlur={() => setTouched(true)}
            disabled={!canWrite || Boolean(busy)}
            onChange={e => setExportPass(e.target.value)} />
        </Field>
        <Field label="再次确认口令" required
          error={touched && exportConfirm && exportPass !== exportConfirm ? '两次输入的备份加密口令不一致。' : undefined}>
          <Input type="password" autoComplete="new-password" value={exportConfirm}
            invalid={Boolean(touched && exportConfirm && exportPass !== exportConfirm)}
            onBlur={() => setTouched(true)}
            disabled={!canWrite || Boolean(busy)}
            onChange={e => setExportConfirm(e.target.value)} />
        </Field>
        <Button variant="primary" icon="download" loading={busy === 'export'}
          disabled={!canWrite || Boolean(busy)} onClick={() => run('export')}>
          下载加密实例备份
        </Button>
        </div>
      </div>

      <div className="pgb-subsec">
        <h4>验证待恢复备份</h4>
        <div style={{ maxWidth: 440 }}>
        <Field label="备份文件">
          <input type="file" accept=".csai-backup,.enc,.gz,.tgz"
            disabled={!canWrite || Boolean(busy)}
            onChange={e => { setFile(e.target.files?.[0] || null); setResult(null); }} />
        </Field>
        <Field label="备份解密口令" required
          error={touched && !inspectPass.trim() ? '请输入备份解密口令。' : undefined}>
          <Input type="password" autoComplete="new-password" value={inspectPass}
            invalid={Boolean(touched && !inspectPass.trim())}
            onBlur={() => setTouched(true)}
            disabled={!canWrite || Boolean(busy)}
            onChange={e => setInspectPass(e.target.value)} />
        </Field>
        <Button icon="upload" loading={busy === 'inspect'}
          disabled={!file || !canWrite || Boolean(busy)} onClick={() => run('inspect')}>
          上传并校验加密备份
        </Button>
        </div>
      </div>
      {result ? (
        <div style={{ marginTop: 18 }}>
          <Alert tone="success">
            校验通过：{result.manifest?.entries?.length || 0} 个文件。
            {result.instructions ? ` ${result.instructions}` : ''}
          </Alert>
          {(result.manifest?.external_secret_key || result.manifest?.secret_key_excluded) ? (
            <Alert tone="warning">
              此备份不含明文主密钥；恢复前请确保原 data/secret.key 已放回目标 data 目录，
              或通过环境变量 CSAI_SECRET_KEY 提供原密钥。
            </Alert>
          ) : null}
          <JsonView value={result.manifest || result} maxHeight={260} />
        </div>
      ) : null}
    </Card>
  );
}

/* ================= 知识库配置 ================= */

function knowledgeForm(knowledge = {}) {
  const emb = knowledge.embedding || {};
  const ret = knowledge.retrieval || {};
  const mq = ret.multi_query || {};
  const rerank = ret.rerank || {};
  const post = ret.post_retrieve || {};
  const idx = knowledge.indexing || {};
  const str = v => (v === undefined || v === null ? '' : String(v));
  return {
    enabled: Boolean(knowledge.enabled),
    base_path: knowledge.base_path || 'knowledge_base',
    embedding_provider: emb.provider || 'openai',
    embedding_model: emb.model || '',
    embedding_base_url: emb.base_url || '',
    embedding_api_key: emb.api_key || '',
    top_k: ret.top_k > 0 ? String(ret.top_k) : '5',
    similarity_threshold: ret.similarity_threshold > 0 ? String(ret.similarity_threshold) : '0.4',
    sub_index_filter: ret.sub_index_filter || '',
    multi_query_max_queries: mq.max_queries > 0 ? String(mq.max_queries) : '',
    rerank_provider: rerank.provider || '',
    rerank_model: rerank.model || '',
    rerank_base_url: rerank.base_url || '',
    rerank_api_key: rerank.api_key || '',
    prefetch_top_k: str(post.prefetch_top_k),
    max_context_chars: str(post.max_context_chars),
    max_context_tokens: str(post.max_context_tokens),
    chunk_strategy: idx.chunk_strategy || '',
    chunk_size: idx.chunk_size > 0 ? String(idx.chunk_size) : '',
    chunk_overlap: idx.chunk_overlap > 0 ? String(idx.chunk_overlap) : '',
    max_chunks_per_item: str(idx.max_chunks_per_item),
    batch_size: idx.batch_size > 0 ? String(idx.batch_size) : '',
    request_timeout_seconds: idx.request_timeout_seconds > 0 ? String(idx.request_timeout_seconds) : '',
    max_rpm: str(idx.max_rpm),
    rate_limit_delay_ms: str(idx.rate_limit_delay_ms),
    max_retries: idx.max_retries > 0 ? String(idx.max_retries) : '',
    retry_delay_ms: idx.retry_delay_ms > 0 ? String(idx.retry_delay_ms) : '',
    prefer_source_file: Boolean(idx.prefer_source_file),
    sub_indexes: Array.isArray(idx.sub_indexes) ? idx.sub_indexes.join(', ') : ''
  };
}

const KNOWLEDGE_NUM_FIELDS = [
  ['prefetch_top_k', '预取候选数'], ['max_context_chars', '返回内容最大字符数'],
  ['max_context_tokens', '返回内容最大 Token 数'], ['chunk_size', '分块大小'],
  ['chunk_overlap', '分块重叠'], ['max_chunks_per_item', '单个知识项最大块数'],
  ['batch_size', '嵌入批大小'], ['request_timeout_seconds', '嵌入 HTTP 超时（秒）'],
  ['max_rpm', '每分钟最大请求数'], ['rate_limit_delay_ms', '请求间隔延迟（毫秒）'],
  ['max_retries', '最大重试次数'], ['retry_delay_ms', '重试间隔（毫秒）'],
  ['multi_query_max_queries', 'MultiQuery 改写变体上限']
];

export function KnowledgeConfigSection() {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const canRead = hasPermission('config:read');
  const canWrite = hasPermission('config:write');
  const config = useLoader(
    () => api.get('/config', { include_tools: 0 }), [canRead], { skip: !canRead });
  const baseline = useMemo(() => knowledgeForm(config.data?.knowledge),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [JSON.stringify(config.data?.knowledge || {})]);
  const [draft, setDraft] = useState({});
  const [probe, setProbe] = useState(null);
  const [busy, setBusy] = useState('');
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState(null);
  const [applyPending, setApplyPending] = useState(false);
  const form = { ...baseline, ...draft };
  const dirty = Object.keys(draft).length > 0;
  const locked = !canWrite || saving || Boolean(busy);
  useDirtyGuard(dirty, '知识库配置');
  const [touched, setTouched] = useState(false);

  useEffect(() => { setDraft({}); setProbe(null); }, [baseline]);

  if (!canRead) return <PermissionGate permission="config:read" label="读取知识库配置" />;

  const update = (key, value) => {
    setProbe(null);
    setDraft(prev => {
      const next = { ...prev };
      if (value === baseline[key]) delete next[key];
      else next[key] = value;
      return next;
    });
  };

  const buildPayload = () => {
    const nums = {};
    for (const [key, label] of KNOWLEDGE_NUM_FIELDS) {
      const n = numOr0(form[key]);
      if (n === null) throw new Error(`${label}请输入非负整数。`);
      nums[key] = n;
    }
    const topK = numOr0(form.top_k);
    if (!topK) throw new Error('Top-K 结果数量须为正整数。');
    const threshold = Number(form.similarity_threshold);
    if (Number.isNaN(threshold) || threshold < 0 || threshold > 1) {
      throw new Error('相似度阈值须在 0–1 之间。');
    }
    return {
      enabled: Boolean(form.enabled),
      base_path: form.base_path.trim() || 'knowledge_base',
      embedding: {
        provider: form.embedding_provider.trim() || 'openai',
        model: form.embedding_model.trim() || 'text-embedding-3-small',
        base_url: form.embedding_base_url.trim(),
        api_key: form.embedding_api_key
      },
      retrieval: {
        top_k: topK, similarity_threshold: threshold,
        sub_index_filter: form.sub_index_filter.trim(),
        multi_query: { max_queries: nums.multi_query_max_queries },
        rerank: {
          provider: form.rerank_provider.trim(), model: form.rerank_model.trim(),
          base_url: form.rerank_base_url.trim(), api_key: form.rerank_api_key
        },
        post_retrieve: {
          prefetch_top_k: nums.prefetch_top_k,
          max_context_chars: nums.max_context_chars,
          max_context_tokens: nums.max_context_tokens
        }
      },
      indexing: {
        chunk_strategy: form.chunk_strategy.trim(),
        chunk_size: nums.chunk_size, chunk_overlap: nums.chunk_overlap,
        max_chunks_per_item: nums.max_chunks_per_item, batch_size: nums.batch_size,
        request_timeout_seconds: nums.request_timeout_seconds, max_rpm: nums.max_rpm,
        rate_limit_delay_ms: nums.rate_limit_delay_ms, max_retries: nums.max_retries,
        retry_delay_ms: nums.retry_delay_ms,
        prefer_source_file: Boolean(form.prefer_source_file),
        sub_indexes: String(form.sub_indexes || '').split(',').map(s => s.trim()).filter(Boolean)
      }
    };
  };

  const save = async () => {
    setError(null);
    setTouched(true);
    if (form.enabled && !form.embedding_model.trim()) {
      setError(new Error('启用知识库时请填写嵌入模型。'));
      return;
    }
    let payload;
    try { payload = buildPayload(); }
    catch (err) { setError(err); focusFirstInvalid(); return; }
    setSaving(true);
    try {
      await api.put('/config', { knowledge: payload });
      setDraft({});
      setApplyPending(!(await applyConfig(toast, '知识库配置已保存并应用')));
      await config.reload();
    } catch (err) { setError(err); }
    finally { setSaving(false); }
  };

  const defaultChannel = (() => {
    const channels = config.data?.ai?.channels || {};
    const id = config.data?.ai?.default_channel;
    if (id && channels[id]) return { id, ...channels[id] };
    return { id: '', ...(config.data?.openai || {}) };
  })();

  const runProbe = async (key, path, body) => {
    setBusy(key); setProbe(null);
    const startedAt = Date.now();
    try {
      const payload = await api.post(path, body);
      setProbe({ key, payload, elapsedMs: Date.now() - startedAt });
    } catch (err) {
      setProbe({ key, error: err, elapsedMs: Date.now() - startedAt });
    }
    finally { setBusy(''); }
  };

  const listedModels = probe?.key === 'list' && Array.isArray(probe.payload?.models)
    ? probe.payload.models : [];
  const textField = (key, label, props = {}) => (
    <Field label={label} hint={props.hint} required={props.required}
      error={touched ? props.error : undefined}>
      <Input value={form[key]} disabled={locked} placeholder={props.placeholder}
        invalid={Boolean(touched && props.error)}
        onBlur={() => setTouched(true)}
        type={props.password ? 'password' : undefined}
        autoComplete={props.password ? 'new-password' : undefined}
        onChange={e => update(key, e.target.value)} />
    </Field>
  );

  return (
    <SectionState resource={config}>
      <Card title="知识库设置" extra={(
        <Tag tone={form.enabled ? 'success' : 'neutral'}>{form.enabled ? '已启用' : '未启用'}</Tag>
      )}>
        <div>
          {error ? <Alert tone="error">{errorMessage(error)}</Alert> : null}
          <ApplyRetry pending={applyPending} busy={saving}
            onRetry={async () => setApplyPending(!(await applyConfig(toast, '配置已成功应用')))} />
          <Field label="启用知识库">
            <Switch checked={form.enabled} disabled={locked}
              ariaLabel="启用知识库"
              label={form.enabled ? '已启用' : '已停用'}
              onChange={v => update('enabled', v)} />
          </Field>
          <div className="form-grid">
            {textField('base_path', '知识库目录')}
            {textField('embedding_provider', '嵌入服务商')}
            {textField('embedding_model', '嵌入模型', {
              placeholder: 'text-embedding-3-small', required: form.enabled,
              error: form.enabled && !form.embedding_model.trim() ? '启用知识库时请填写嵌入模型。' : undefined
            })}
            {textField('embedding_base_url', '嵌入接口地址', { hint: '留空复用默认通道地址。' })}
            {textField('embedding_api_key', '嵌入 API Key', { password: true, hint: '留空复用默认通道密钥。' })}
          </div>
          <Toolbar>
            <Button size="sm" loading={busy === 'embedding'} disabled={locked}
              onClick={() => {
                if (!form.embedding_model.trim()) {
                  setProbe({ key: 'embedding', error: new Error('请先填写嵌入模型。') });
                  return;
                }
                runProbe('embedding', '/config/test-embedding', {
                  channel_id: defaultChannel.id || undefined,
                  embedding: {
                    provider: form.embedding_provider.trim() || 'openai',
                    model: form.embedding_model.trim(),
                    base_url: form.embedding_base_url.trim(),
                    api_key: form.embedding_api_key
                  },
                  openai: {
                    provider: defaultChannel.provider, base_url: defaultChannel.base_url,
                    api_key: defaultChannel.api_key, model: defaultChannel.model
                  }
                });
              }}>测试嵌入连接</Button>
            <Button size="sm" loading={busy === 'list'} disabled={locked}
              onClick={() => runProbe('list', '/config/list-models', {
                provider: form.embedding_provider.trim() || 'openai',
                credential_scope: form.embedding_api_key ? undefined : 'embedding',
                channel_id: defaultChannel.id || undefined,
                base_url: form.embedding_base_url.trim() || defaultChannel.base_url,
                api_key: form.embedding_api_key || defaultChannel.api_key
              })}>获取模型列表</Button>
          </Toolbar>
          {probe ? <div style={{ marginTop: 12 }}><ProbeResult probe={probe} modelLabel="嵌入模型" /></div> : null}
          {listedModels.length ? (
            <Field label="从模型列表选择嵌入模型">
              <Select value={listedModels.includes(form.embedding_model) ? form.embedding_model : ''}
                placeholder="请选择模型" disabled={locked}
                options={listedModels.map(id => ({ value: id, label: id }))}
                onChange={e => update('embedding_model', e.target.value)} />
            </Field>
          ) : null}

          <h4 style={{ margin: '22px 0 10px' }}>检索参数</h4>
          <div className="form-grid">
            <Field label="Top-K 结果数量"
              error={touched && !numOr0(form.top_k) ? '须为正整数。' : undefined}>
              <Input type="number" min="1" step="1" value={form.top_k} disabled={locked}
                invalid={Boolean(touched && !numOr0(form.top_k))}
                onBlur={() => setTouched(true)}
                onChange={e => update('top_k', e.target.value)} />
            </Field>
            <Field label="相似度阈值（0–1）"
              error={touched && (form.similarity_threshold === ''
                || Number.isNaN(Number(form.similarity_threshold))
                || Number(form.similarity_threshold) < 0
                || Number(form.similarity_threshold) > 1) ? '须在 0–1 之间。' : undefined}>
              <Input type="number" min="0" max="1" step="0.01" value={form.similarity_threshold}
                disabled={locked}
                invalid={Boolean(touched && (form.similarity_threshold === ''
                  || Number.isNaN(Number(form.similarity_threshold))
                  || Number(form.similarity_threshold) < 0
                  || Number(form.similarity_threshold) > 1))}
                onBlur={() => setTouched(true)}
                onChange={e => update('similarity_threshold', e.target.value)} />
            </Field>
            {textField('sub_index_filter', '子索引过滤')}
            {textField('multi_query_max_queries', 'MultiQuery 改写变体上限')}
            {textField('rerank_provider', '重排序服务商')}
            {textField('rerank_model', '重排序模型')}
            {textField('rerank_base_url', '重排序接口地址')}
            {textField('rerank_api_key', '重排序 API Key', { password: true })}
            {KNOWLEDGE_NUM_FIELDS.slice(0, 3).map(([key, label]) => (
              <Field key={key} label={label}
                error={touched && numOr0(form[key]) === null ? '请输入非负整数。' : undefined}>
                <Input type="number" min="0" step="1" value={form[key]} disabled={locked}
                  invalid={Boolean(touched && numOr0(form[key]) === null)}
                  onBlur={() => setTouched(true)}
                  onChange={e => update(key, e.target.value)} />
              </Field>
            ))}
          </div>

          <h4 style={{ margin: '22px 0 10px' }}>索引构建</h4>
          <div className="form-grid">
            {textField('chunk_strategy', '分块策略')}
            {KNOWLEDGE_NUM_FIELDS.slice(3, 12).map(([key, label]) => (
              <Field key={key} label={label}
                error={touched && numOr0(form[key]) === null ? '请输入非负整数。' : undefined}>
                <Input type="number" min="0" step="1" value={form[key]} disabled={locked}
                  invalid={Boolean(touched && numOr0(form[key]) === null)}
                  onBlur={() => setTouched(true)}
                  onChange={e => update(key, e.target.value)} />
              </Field>
            ))}
            {textField('sub_indexes', '子索引', { hint: '逗号分隔。' })}
          </div>
          <Field label="优先使用源文件">
            <Switch checked={form.prefer_source_file} disabled={locked}
              ariaLabel="优先使用源文件"
              label={form.prefer_source_file ? '已开启' : '已关闭'}
              onChange={v => update('prefer_source_file', v)} />
          </Field>

          <Toolbar>
            {dirty ? <Button size="sm" disabled={locked} onClick={() => setDraft({})}>撤销修改</Button> : null}
            <Button variant="primary" loading={saving} disabled={locked || !dirty} onClick={save}>
              保存知识库配置
            </Button>
            {!canWrite ? <span className="muted small">当前账号为只读。</span> : null}
          </Toolbar>
        </div>
      </Card>
    </SectionState>
  );
}
