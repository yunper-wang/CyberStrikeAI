import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Alert, Button, Checkbox, Drawer, Empty, ErrorState, Field, Input, JsonView,
  Select, SkeletonRows, Tabs, Tag, Textarea, Toolbar, useToast
} from '../../components/ui.jsx';
import { formatTime } from '../../lib/format.js';
import {
  driverLabel, pluginApi, pluginErrorText, pluginStateMeta, starterManifest,
  streamPluginLogs
} from './api.js';

/**
 * 能力平台抽屉组：安装计划确认 / Git 导入 / 新增市场条目 / 运行驱动探测 / 实例详情。
 * 全部按盘点契约新写；错误统一经 pluginErrorText 中文映射（未知码保留原码）。
 */

/* ================= 安装计划确认 ================= */
export function PlanDrawer({ planState, channels, onClose, onConfirmed }) {
  const toast = useToast();
  const [autoBindLLM, setAutoBindLLM] = useState(true);
  const [installing, setInstalling] = useState(false);
  const response = planState?.response;
  const plan = response?.plan;
  const manifest = response?.manifest;
  const probe = response?.driver_probe;
  const driverUnavailable = Boolean(probe && !probe.available);
  const llmDeclared = Boolean(manifest?.llm?.bindings?.length);
  const canConfirm = Boolean(
    plan?.id && response?.plan_digest && response?.can_confirm && !driverUnavailable);
  const defaultChannel = (channels || []).find(ch => ch.is_default) || (channels || [])[0] || null;
  const llmCompatible = !llmDeclared || !defaultChannel
    || manifest.llm.bindings.some(b => b.protocol === defaultChannel.protocol);

  const confirm = async () => {
    setInstalling(true);
    try {
      const op = await pluginApi.install({
        planId: plan.id,
        planDigest: response.plan_digest,
        autoBindLLM: llmDeclared ? autoBindLLM : undefined
      });
      toast.success('安装任务已提交');
      onConfirmed(op);
    } catch (err) {
      toast.error(pluginErrorText(err, '提交安装失败'));
    } finally {
      setInstalling(false);
    }
  };

  return (
    <Drawer open={Boolean(planState)} wide title="确认安装计划" onClose={onClose}
      footer={(
        <>
          <Button onClick={onClose} disabled={installing}>取消</Button>
          <Button variant="primary" loading={installing} disabled={!canConfirm}
            onClick={confirm}>确认安装</Button>
        </>
      )}>
      {planState?.loading ? <SkeletonRows rows={6} />
        : planState?.error ? (
          <Alert tone="error">{pluginErrorText(planState.error, '生成安装计划失败')}</Alert>
        ) : response ? (
          <div>
            {driverUnavailable ? (
              <Alert tone="error">
                <div>{pluginErrorText(probe.code, probe.guidance || '缺少所需运行驱动')}</div>
                {probe.install_command ? (
                  <pre className="code-block" style={{ marginTop: 8 }}>{probe.install_command}</pre>
                ) : null}
              </Alert>
            ) : null}
            {!response.can_confirm && !driverUnavailable ? (
              <Alert tone="warning">当前计划不可确认安装（can_confirm=false），请核对下方计划详情或重新生成。</Alert>
            ) : null}
            <dl className="kv">
              <div style={{ display: 'contents' }}>
                <dt>插件</dt>
                <dd>{manifest?.metadata?.title || plan?.plugin_id || planState.entry?.title || '—'}</dd>
              </div>
              <div style={{ display: 'contents' }}>
                <dt>计划 ID</dt><dd className="mono">{plan?.id || '—'}</dd>
              </div>
              <div style={{ display: 'contents' }}>
                <dt>运行驱动</dt><dd>{driverLabel(plan?.driver)}</dd>
              </div>
              <div style={{ display: 'contents' }}>
                <dt>隔离档位</dt><dd>{plan?.isolation || 'standard'}</dd>
              </div>
              <div style={{ display: 'contents' }}>
                <dt>驱动探测</dt>
                <dd>{probe
                  ? (probe.available
                    ? <Tag tone="success" dot>可用</Tag>
                    : <Tag tone="danger" dot>{probe.code || '不可用'}</Tag>)
                  : '—'}</dd>
              </div>
            </dl>

            {llmDeclared ? (
              <div style={{ marginTop: 18 }}>
                <Checkbox checked={autoBindLLM} onChange={setAutoBindLLM}
                  label="自动绑定 CSAI 模型通道（复用平台模型设置）" />
                {!llmCompatible ? (
                  <Alert tone="warning">
                    默认模型通道协议与插件声明不兼容，自动绑定可能失败；可先取消勾选，安装后在详情中手动绑定。
                  </Alert>
                ) : null}
              </div>
            ) : null}

            {manifest ? (
              <div style={{ marginTop: 18 }}>
                <h4 style={{ marginBottom: 8 }}>Manifest</h4>
                <JsonView value={manifest} maxHeight={320} />
              </div>
            ) : null}
          </div>
        ) : null}
    </Drawer>
  );
}

/* ================= Git 导入 ================= */
export function ImportGitDrawer({ open, initialEntry, onClose, onPlanReady, onCatalogSaved }) {
  const toast = useToast();
  const [repository, setRepository] = useState('');
  const [revision, setRevision] = useState('');
  const [inspecting, setInspecting] = useState(false);
  const [inspected, setInspected] = useState(null);
  const [manifestText, setManifestText] = useState('');
  const [driver, setDriver] = useState('auto');
  const [isolation, setIsolation] = useState('standard');
  const [planning, setPlanning] = useState(false);
  const [savingCatalog, setSavingCatalog] = useState(false);
  const [touched, setTouched] = useState(false);
  const repoError = !repository.trim() ? 'GitHub 仓库地址为必填项。'
    : !/^https:\/\/github\.com\/[^/\s]+\/[^/\s]+/.test(repository.trim())
      ? '仅支持公开的 GitHub HTTPS 仓库地址，示例：https://github.com/owner/repo' : '';
  const manifestError = (() => {
    if (!manifestText.trim()) return 'Manifest 草案不能为空。';
    try {
      const v = JSON.parse(manifestText);
      return !v || typeof v !== 'object' || Array.isArray(v)
        ? 'Manifest 草案必须是 JSON 对象。' : '';
    } catch { return 'Manifest 草案需为合法 JSON 格式。'; }
  })();
  /* 探测后改仓库/版本：旧探测结果与据此生成的计划失效 */
  const editRepo = value => {
    setRepository(value);
    if (inspected) { setInspected(null); setManifestText(''); }
  };
  const editRevision = value => {
    setRevision(value);
    if (inspected) { setInspected(null); setManifestText(''); }
  };

  useEffect(() => {
    if (open) {
      setRepository(initialEntry?.repository || '');
      setRevision(initialEntry?.revision || '');
      setInspected(null);
      setManifestText('');
      setTouched(false);
    }
  }, [open, initialEntry]);

  const inspect = async () => {
    setTouched(true);
    if (repoError) {
      requestAnimationFrame(() =>
        document.querySelector('[aria-invalid="true"]')?.focus?.());
      return;
    }
    setInspecting(true);
    setInspected(null);
    try {
      const res = await pluginApi.inspectGit(repository, revision);
      setInspected(res);
      if (res?.inspection?.manifest) {
        setManifestText(JSON.stringify(res.inspection.manifest, null, 2));
      } else {
        setManifestText(starterManifest(res?.inspection));
      }
      toast.success('仓库只读探测完成');
    } catch (err) {
      toast.error(pluginErrorText(err, '探测仓库失败'));
    } finally {
      setInspecting(false);
    }
  };

  const generatePlan = async () => {
    if (!inspected?.id) return;
    setTouched(true);
    if (manifestError) {
      requestAnimationFrame(() =>
        document.querySelector('[aria-invalid="true"]')?.focus?.());
      return;
    }
    const parsed = JSON.parse(manifestText);
    setPlanning(true);
    try {
      const planRes = await pluginApi.createPlan({
        inspection_id: inspected.id, manifest: parsed, driver, isolation
      });
      onPlanReady(planRes);
    } catch (err) {
      toast.error(pluginErrorText(err, '生成锁定安装计划失败'));
    } finally {
      setPlanning(false);
    }
  };

  const saveToCatalog = async () => {
    if (!inspected?.inspection) return;
    setSavingCatalog(true);
    try {
      await pluginApi.saveCatalog({
        repository: inspected.inspection.repository || repository.trim(),
        revision: revision.trim(),
        manifest: manifestText.trim()
      });
      toast.success('已保存到能力市场');
      onCatalogSaved();
    } catch (err) {
      toast.error(pluginErrorText(err, '保存到能力市场失败'));
    } finally {
      setSavingCatalog(false);
    }
  };

  const info = inspected?.inspection;

  return (
    <Drawer open={open} wide title="手工导入 Git 仓库插件" onClose={onClose}
      footer={(
        <>
          <Button onClick={onClose}>取消</Button>
          <Button loading={savingCatalog} disabled={!info || !manifestText.trim()}
            onClick={saveToCatalog}>保存到能力市场</Button>
          <Button variant="primary" loading={planning}
            disabled={!inspected?.id || !manifestText.trim()}
            onClick={generatePlan}>生成锁定安装计划</Button>
        </>
      )}>
      <Field label="GitHub 仓库地址" required hint="仅支持公开的 GitHub HTTPS 仓库"
        error={touched ? repoError || undefined : undefined}>
        <Input value={repository} placeholder="https://github.com/owner/repo"
          invalid={Boolean(touched && repoError)} onBlur={() => setTouched(true)}
          onChange={e => editRepo(e.target.value)} />
      </Field>
      <Field label="版本（分支 / Tag / Commit，可选）"
        hint={inspected ? '修改仓库或版本后需重新探测，旧计划将失效。' : undefined}>
        <Input value={revision} placeholder="留空使用默认分支"
          onChange={e => editRevision(e.target.value)} />
      </Field>
      <Button icon="search" loading={inspecting} onClick={inspect}>只读探测仓库</Button>

      {info ? (
        <div style={{ marginTop: 18 }}>
          <Alert tone="success">
            探测完成：{info.repository || repository}
            {info.manifest ? '（仓库自带 Manifest）' : '（无 Manifest，已生成草案模板，请核对后修改）'}
            {Array.isArray(info.candidates) && info.candidates.length
              ? `；候选驱动：${info.candidates.join('、')}` : ''}
          </Alert>
          <div className="form-grid">
            <Field label="运行驱动">
              <Select value={driver} onChange={e => setDriver(e.target.value)}
                options={[
                  { value: 'auto', label: '自动择优' },
                  { value: 'release', label: 'Release 预编译包' },
                  { value: 'git', label: 'Git 源码构建' },
                  { value: 'container', label: 'Docker / Compose 容器' }
                ]} />
            </Field>
            <Field label="隔离档位">
              <Select value={isolation} onChange={e => setIsolation(e.target.value)}
                options={[
                  { value: 'standard', label: 'standard（非 root 单机默认）' },
                  { value: 'strict', label: 'strict（强制容器隔离）' }
                ]} />
            </Field>
          </div>
          <Field label="Manifest 草案（JSON）" required
            error={touched ? manifestError || undefined : undefined}>
            <Textarea code rows={16} value={manifestText}
              invalid={Boolean(touched && manifestError)}
              onBlur={() => setTouched(true)}
              onChange={e => setManifestText(e.target.value)} />
          </Field>
        </div>
      ) : null}
    </Drawer>
  );
}

/* ================= 新增市场条目 ================= */
export function AddCatalogDrawer({ open, onClose, onSaved }) {
  const toast = useToast();
  const [repository, setRepository] = useState('');
  const [revision, setRevision] = useState('');
  const [id, setId] = useState('');
  const [title, setTitle] = useState('');
  const [summary, setSummary] = useState('');
  const [manifestText, setManifestText] = useState('');
  const [inspecting, setInspecting] = useState(false);
  const [saving, setSaving] = useState(false);
  const [touched, setTouched] = useState(false);
  const [probedRepo, setProbedRepo] = useState('');
  const [manifestFromProbe, setManifestFromProbe] = useState(false);
  const repoError = repository.trim()
    && !/^https:\/\/github\.com\/[^/\s]+\/[^/\s]+/.test(repository.trim())
    ? '仅支持公开的 GitHub HTTPS 仓库地址。' : '';
  const idError = id.trim() && !/^[a-z][a-z0-9-]*$/.test(id.trim())
    ? '插件 ID 须以小写字母开头，仅含小写字母、数字和连字符。' : '';
  const formError = !repository.trim() && !manifestText.trim()
    ? '请填写 GitHub 仓库地址或提供 Manifest。' : '';

  useEffect(() => {
    if (open) {
      setRepository(''); setRevision(''); setId(''); setTitle('');
      setSummary(''); setManifestText(''); setTouched(false);
      setProbedRepo(''); setManifestFromProbe(false);
    }
  }, [open]);

  const inferFromRepo = value => {
    const seg = String(value || '').replace(/\/+$/, '').split('/').pop() || '';
    const slug = seg.toLowerCase().replace(/[^a-z0-9-]+/g, '-').replace(/^-+|-+$/g, '');
    return { seg, slug };
  };

  const onRepoChange = value => {
    setRepository(value);
    /* 探测后改仓库：探测带出的 Manifest 失效，避免把 A 仓库的 Manifest 存到 B */
    if (probedRepo && value.trim() !== probedRepo && manifestFromProbe) {
      setManifestText('');
      setManifestFromProbe(false);
      toast.info('仓库已变更，探测带出的 Manifest 已失效，请重新探测或手动填写。');
    }
    const { seg, slug } = inferFromRepo(value);
    if (!id && slug && /^[a-z]/.test(slug)) setId(slug);
    if (!title && seg) setTitle(seg);
  };

  const probe = async () => {
    setTouched(true);
    if (!repository.trim() || repoError) {
      requestAnimationFrame(() =>
        document.querySelector('[aria-invalid="true"]')?.focus?.());
      return;
    }
    setInspecting(true);
    try {
      const res = await pluginApi.inspectGit(repository, revision);
      const info = res?.inspection;
      setProbedRepo((info?.repository || repository).trim());
      if (info?.repository) setRepository(info.repository);
      if (info?.manifest) {
        const m = info.manifest;
        if (m.metadata?.id) setId(m.metadata.id);
        if (m.metadata?.title) setTitle(m.metadata.title);
        if (m.metadata?.summary) setSummary(m.metadata.summary);
        setManifestText(JSON.stringify(m, null, 2));
        setManifestFromProbe(true);
        toast.success('已探测到仓库自带 Manifest，保存后支持一键安装');
      } else {
        const { seg, slug } = inferFromRepo(info?.repository || repository);
        if (!id && slug && /^[a-z]/.test(slug)) setId(slug);
        if (!title && seg) setTitle(seg);
        toast.success('仓库只读探测完成，已自动填充基础信息');
      }
    } catch (err) {
      toast.error(pluginErrorText(err, '探测仓库失败'));
    } finally {
      setInspecting(false);
    }
  };

  const save = async () => {
    setTouched(true);
    if (formError || repoError || idError) {
      requestAnimationFrame(() =>
        document.querySelector('[aria-invalid="true"]')?.focus?.());
      return;
    }
    setSaving(true);
    try {
      await pluginApi.saveCatalog({
        id: id.trim(),
        title: title.trim(),
        repository: repository.trim(),
        revision: revision.trim(),
        summary: summary.trim(),
        manifest: manifestText.trim()
      });
      toast.success('已保存到能力市场');
      onSaved();
    } catch (err) {
      toast.error(pluginErrorText(err, '保存到能力市场失败'));
    } finally {
      setSaving(false);
    }
  };

  return (
    <Drawer open={open} wide title="新增能力市场插件" onClose={onClose}
      footer={(
        <>
          <Button onClick={onClose} disabled={saving}>取消</Button>
          <Button variant="primary" loading={saving} onClick={save}>保存到能力市场</Button>
        </>
      )}>
      <p className="muted small" style={{ marginBottom: 14 }}>
        将公开 GitHub 仓库收录到本机能力市场。留空 Manifest 将以「支持探测导入」模式展示；
        提供合法 YAML/JSON Manifest 后将直接支持「一键下载安装」。
      </p>
      <Field label="GitHub 仓库地址"
        error={touched ? repoError || formError || undefined : undefined}>
        <span style={{ display: 'flex', gap: 8 }}>
          <Input value={repository} placeholder="https://github.com/owner/repo"
            invalid={Boolean(touched && (repoError || formError))}
            onBlur={() => setTouched(true)}
            onChange={e => onRepoChange(e.target.value)} />
          <Button icon="search" loading={inspecting} onClick={probe}>探测</Button>
        </span>
      </Field>
      <div className="form-grid">
        <Field label="插件 ID" hint="小写字母开头，仅限小写字母、数字和连字符"
          error={touched ? idError || undefined : undefined}>
          <Input value={id} invalid={Boolean(touched && idError)}
            onBlur={() => setTouched(true)}
            onChange={e => setId(e.target.value)} />
        </Field>
        <Field label="标题">
          <Input value={title} onChange={e => setTitle(e.target.value)} />
        </Field>
        <Field label="版本（分支 / Tag / Commit）">
          <Input value={revision} onChange={e => setRevision(e.target.value)} />
        </Field>
      </div>
      <Field label="简介">
        <Textarea rows={3} value={summary} onChange={e => setSummary(e.target.value)} />
      </Field>
      <Field label="Manifest（YAML/JSON，可选）">
        <Textarea code rows={10} value={manifestText}
          onChange={e => { setManifestFromProbe(false); setManifestText(e.target.value); }} />
      </Field>
    </Drawer>
  );
}

/* ================= 运行驱动探测 ================= */
export function ProbesDrawer({ open, onClose }) {
  const toast = useToast();
  const [isolation, setIsolation] = useState('standard');
  const [data, setData] = useState(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState(null);

  const load = useCallback(async target => {
    setLoading(true);
    try {
      const res = await pluginApi.probes(target);
      setData(res);
      setError(null);
    } catch (err) {
      setError(err);
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => { if (open) load(isolation); }, [open, isolation, load]);

  const copyCommand = async command => {
    try {
      await navigator.clipboard.writeText(command);
      toast.success('安装命令已复制');
    } catch {
      toast.error('复制失败，请手动复制');
    }
  };

  return (
    <Drawer open={open} wide title="运行驱动探测" onClose={onClose}>
      <Toolbar>
        <Select value={isolation} style={{ width: 260 }} aria-label="隔离档位"
          onChange={e => setIsolation(e.target.value)}
          options={[
            { value: 'standard', label: 'standard（非 root 单机默认）' },
            { value: 'strict', label: 'strict（强制容器隔离）' }
          ]} />
        <Toolbar.Spacer />
        <Button icon="refresh" loading={loading} onClick={() => load(isolation)}>重新探测</Button>
      </Toolbar>
      {data?.os || data?.arch ? (
        <p className="muted small" style={{ marginBottom: 12 }}>
          宿主机：{data.os || '—'}/{data.arch || '—'}
        </p>
      ) : null}
      {loading && !data ? <SkeletonRows rows={5} />
        : error ? <ErrorState error={error} onRetry={() => load(isolation)} />
          : data ? (
            <div>
              {Object.entries(data.drivers || {}).map(([name, probe]) => (
                <div key={name} className="pgb-result">
                  <Toolbar>
                    <strong>{driverLabel(name)}</strong>
                    <span className="mono muted small">{name}</span>
                    <Toolbar.Spacer />
                    {probe?.available
                      ? <Tag tone="success" dot>可用</Tag>
                      : <Tag tone="danger" dot>{probe?.code || '不可用'}</Tag>}
                  </Toolbar>
                  {!probe?.available && probe?.code ? (
                    <p style={{ color: 'var(--danger)', marginTop: 6 }}>
                      {pluginErrorText(probe.code, probe.guidance || '驱动不可用')}
                    </p>
                  ) : null}
                  {probe?.guidance ? (
                    <p className="muted small" style={{ marginTop: 4 }}>{probe.guidance}</p>
                  ) : null}
                  {probe?.install_command ? (
                    <Toolbar>
                      <pre className="code-block" style={{ flex: 1 }}>{probe.install_command}</pre>
                      <Button size="sm" icon="copy"
                        onClick={() => copyCommand(probe.install_command)}>复制</Button>
                    </Toolbar>
                  ) : null}
                </div>
              ))}
              {!Object.keys(data.drivers || {}).length ? (
                <Empty title="无驱动探测结果" description="后端未返回 drivers 字段。" />
              ) : null}
            </div>
          ) : null}
    </Drawer>
  );
}

/* ================= 实例详情（概览/日志/LLM） ================= */
export function DetailDrawer({ target, channels, canManage, onClose, onChanged }) {
  const toast = useToast();
  const installId = target?.id;
  const [tab, setTab] = useState('overview');
  const [detail, setDetail] = useState(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState(null);
  const [logs, setLogs] = useState([]);
  const [streaming, setStreaming] = useState(false);
  const [logError, setLogError] = useState(null);
  const [llmMode, setLlmMode] = useState('follow_default');
  const [channelId, setChannelId] = useState('');
  const [concurrency, setConcurrency] = useState(4);
  const [rpm, setRpm] = useState(60);
  const [tokenBudget, setTokenBudget] = useState(2000000);
  const [savingLLM, setSavingLLM] = useState(false);
  const [llmTouched, setLlmTouched] = useState(false);
  const [restartBanner, setRestartBanner] = useState(false);
  const logBoxRef = useRef(null);
  const [followLog, setFollowLog] = useState(true); // BUG-40 上翻看历史不劫持滚动
  const [logRetry, setLogRetry] = useState(0);
  const logAttemptsRef = useRef(0);

  useEffect(() => {
    if (target) setTab(target.tab || 'overview');
  }, [target]);

  const loadDetail = useCallback(async () => {
    if (!installId) return;
    setLoading(true);
    try {
      const data = await pluginApi.getInstall(installId);
      setDetail(data);
      const first = Array.isArray(data?.llm_bindings) ? data.llm_bindings[0] : null;
      if (first) {
        setLlmMode(first.mode || 'follow_default');
        setChannelId(first.channel_id || '');
        setConcurrency(first.concurrency ?? first.limits?.concurrency ?? '');
        setRpm(first.rpm ?? first.limits?.rpm ?? '');
        setTokenBudget(first.token_budget ?? first.limits?.token_budget ?? '');
      } else {
        setLlmMode('follow_default');
        setChannelId('');
      }
      setError(null);
    } catch (err) {
      setError(err);
    } finally {
      setLoading(false);
    }
  }, [installId]);

  useEffect(() => { if (installId) loadDetail(); }, [installId, loadDetail]);

  /* 日志：先分页拉历史，再以 next_cursor 续传 SSE */
  useEffect(() => {
    if (!installId || tab !== 'logs' || !canManage) return undefined;
    let active = true;
    let stop = null;
    let retryTimer = null;
    if (logRetry === 0) { setLogs([]); logAttemptsRef.current = 0; }
    setLogError(null);
    (async () => {
      try {
        const initial = await pluginApi.readLogs(installId, 0, 200);
        if (!active) return;
        const items = Array.isArray(initial?.items) ? initial.items : [];
        setLogs(items);
        // BUG-40: 无 next_cursor 时 SSE 从 0 重放会与历史重复——用多重集
        // 吞掉与历史逐条相同的重放条目（同文案多条按计数逐一抵扣）。
        const replay = new Map();
        if (!initial?.next_cursor) {
          for (const item of items) {
            const key = `${item.cursor ?? item.id ?? ''}|${item.created_at || ''}|${item.line || ''}`;
            replay.set(key, (replay.get(key) || 0) + 1);
          }
        }
        setStreaming(true);
        stop = streamPluginLogs(installId, {
          after: initial?.next_cursor || 0,
          onEntry: entry => {
            if (!active) return;
            const key = `${entry.cursor ?? entry.id ?? ''}|${entry.created_at || ''}|${entry.line || ''}`;
            const left = replay.get(key) || 0;
            if (left > 0) { replay.set(key, left - 1); return; }
            logAttemptsRef.current = 0;
            setLogs(prev => [...prev.slice(-499), entry]);
          },
          onClose: () => { if (active) setStreaming(false); },
          onError: err => {
            if (!active) return;
            setStreaming(false);
            // BUG-40: 断线自动重连（退避 1/2/4/8/16s，最多 5 次），与 C2 策略一致。
            logAttemptsRef.current += 1;
            if (logAttemptsRef.current <= 5) {
              setLogError(new Error(`日志流已断开，正在自动重连（第 ${logAttemptsRef.current} 次）…`));
              retryTimer = setTimeout(() => { if (active) setLogRetry(v => v + 1); },
                Math.min(16000, 1000 * 2 ** (logAttemptsRef.current - 1)));
            } else {
              setLogError(err);
            }
          }
        });
      } catch (err) {
        if (active) setLogError(err);
      }
    })();
    return () => {
      active = false;
      clearTimeout(retryTimer);
      stop?.();
      setStreaming(false);
    };
  }, [installId, tab, canManage, logRetry]);

  useEffect(() => {
    const el = logBoxRef.current;
    if (el && followLog) el.scrollTop = el.scrollHeight;
  }, [logs, followLog]);

  const llmNumError = (value, label) => (
    value === '' || value === null || value === undefined
    || !Number.isInteger(Number(value)) || Number(value) < 1
      ? `${label}须为不小于 1 的整数，不会自动改成默认值。` : '');
  const concurrencyError = llmMode !== 'disabled' ? llmNumError(concurrency, '并发上限') : '';
  const rpmError = llmMode !== 'disabled' ? llmNumError(rpm, 'RPM 上限') : '';
  const budgetError = llmMode !== 'disabled' ? llmNumError(tokenBudget, 'Token 预算') : '';
  const channelError = llmMode === 'channel' && !channelId ? '请选择模型通道。' : '';

  const saveLLM = async () => {
    setLlmTouched(true);
    if (concurrencyError || rpmError || budgetError || channelError) {
      requestAnimationFrame(() =>
        document.querySelector('[aria-invalid="true"]')?.focus?.());
      return;
    }
    setSavingLLM(true);
    try {
      const res = await pluginApi.patchLLM(installId, {
        mode: llmMode,
        channel_id: llmMode === 'channel' ? channelId : '',
        limits: {
          concurrency: Number(concurrency),
          rpm: Number(rpm),
          token_budget: Number(tokenBudget)
        }
      });
      toast.success('模型通道绑定已更新');
      setRestartBanner(Boolean(res?.restart_required));
      loadDetail();
      onChanged?.();
    } catch (err) {
      toast.error(pluginErrorText(err, '保存模型配置失败'));
    } finally {
      setSavingLLM(false);
    }
  };

  const compatibleChannels = useMemo(() => {
    const declared = new Set((detail?.llm_declared?.bindings || []).map(b => b.protocol));
    return (channels || []).filter(ch => declared.size === 0 || declared.has(ch.protocol));
  }, [detail, channels]);

  const meta = pluginStateMeta(detail?.observed_state);

  return (
    <Drawer open={Boolean(target)} wide
      title={detail ? (detail.title || detail.plugin_id || '插件详情') : '插件详情'}
      onClose={onClose}>
      {loading && !detail ? <SkeletonRows rows={6} />
        : error && !detail ? <ErrorState error={error} onRetry={loadDetail} />
          : detail ? (
            <div>
              <Tabs tabs={[
                { key: 'overview', label: '概览' },
                { key: 'logs', label: '运行日志' },
                { key: 'llm', label: '模型配置' }
              ]} value={tab} onChange={setTab} />

              {tab === 'overview' ? (
                <div>
                  {(detail.observed_state === 'failed' || detail.observed_state === 'degraded')
                    && detail.last_error_code ? (
                      <Alert tone="error">
                        {pluginErrorText(detail.last_error_code, '插件安装或运行异常')}
                      </Alert>
                    ) : null}
                  <dl className="kv">
                    <div style={{ display: 'contents' }}>
                      <dt>实例 ID</dt><dd className="mono">{detail.id}</dd>
                    </div>
                    <div style={{ display: 'contents' }}>
                      <dt>插件标识</dt><dd className="mono">{detail.plugin_id || '—'}</dd>
                    </div>
                    <div style={{ display: 'contents' }}>
                      <dt>版本</dt><dd>{detail.version || '—'}</dd>
                    </div>
                    <div style={{ display: 'contents' }}>
                      <dt>运行驱动</dt><dd>{driverLabel(detail.driver)}</dd>
                    </div>
                    <div style={{ display: 'contents' }}>
                      <dt>运行状态</dt>
                      <dd><Tag tone={meta.tone} dot>{meta.label}</Tag></dd>
                    </div>
                    <div style={{ display: 'contents' }}>
                      <dt>代理隔离模式</dt><dd>{detail.proxy_mode || 'port'}</dd>
                    </div>
                    <div style={{ display: 'contents' }}>
                      <dt>源码仓库</dt>
                      <dd className="mono">{detail.repository || '—'}</dd>
                    </div>
                    <div style={{ display: 'contents' }}>
                      <dt>最近错误</dt>
                      <dd>{detail.last_error_code
                        ? pluginErrorText(detail.last_error_code, detail.last_error_code)
                        : '—'}</dd>
                    </div>
                    <div style={{ display: 'contents' }}>
                      <dt>更新时间</dt>
                      <dd>{formatTime(detail.updated_at, { seconds: true })}</dd>
                    </div>
                  </dl>
                  {detail.summary ? (
                    <p className="muted" title={detail.summary} style={{
                      marginTop: 14, display: '-webkit-box', WebkitLineClamp: 3,
                      WebkitBoxOrient: 'vertical', overflow: 'hidden'
                    }}>{detail.summary}</p>
                  ) : null}
                  {detail.permissions ? (
                    <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap', marginTop: 14 }}>
                      <Tag>持久化数据卷：{detail.permissions.persistentData ? '是' : '否'}</Tag>
                      <Tag>CSAI 模型网关：{detail.permissions.modelGateway ? '是' : '否'}</Tag>
                      {(detail.permissions.egress || []).map(e => (
                        <Tag key={e} tone="brand">{e}</Tag>
                      ))}
                    </div>
                  ) : null}
                  {detail.extensions?.capabilities?.length > 0 ? (
                    <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap', marginTop: 10 }}>
                      {detail.extensions.capabilities.map(cap => (
                        <Tag key={String(cap)}>{String(cap)}</Tag>
                      ))}
                    </div>
                  ) : null}
                  <div style={{ marginTop: 18 }}>
                    <h4 style={{ marginBottom: 8 }}>原始数据</h4>
                    <JsonView value={detail} maxHeight={300} />
                  </div>
                </div>
              ) : null}

              {tab === 'logs' ? (
                !canManage ? (
                  <Alert tone="warning">查看运行日志需要 plugins:manage 权限。</Alert>
                ) : (
                  <div>
                    <Toolbar>
                      <Tag tone={streaming ? 'success' : 'neutral'} dot>
                        {streaming ? '日志实时流已连接' : '日志流未连接'}
                      </Tag>
                      <span className="muted small">共 {logs.length} 行（脱敏日志）</span>
                      <Toolbar.Spacer />
                      <Button size="sm" icon="copy" disabled={!logs.length}
                        onClick={async () => {
                          try {
                            await navigator.clipboard.writeText(
                              logs.map(item => `[${item.created_at || ''}] ${item.line}`).join('\n'));
                            toast.success('日志已复制');
                          } catch {
                            toast.error('复制失败');
                          }
                        }}>复制日志</Button>
                    </Toolbar>
                    {logError ? (
                      <Alert tone="error">{pluginErrorText(logError, '日志加载失败')}</Alert>
                    ) : null}
                    {!followLog ? (
                      <div style={{ marginBottom: 8 }}>
                        <Button size="sm" onClick={() => setFollowLog(true)}>回到底部并跟随新日志</Button>
                      </div>
                    ) : null}
                    <div ref={logBoxRef} className="json-view"
                      onScroll={e => {
                        const el = e.currentTarget;
                        setFollowLog(el.scrollHeight - el.scrollTop - el.clientHeight < 40);
                      }}
                      style={{ maxHeight: '55vh', overflow: 'auto', whiteSpace: 'pre-wrap', wordBreak: 'break-all' }}>
                      {logs.length
                        ? logs.map(item => `[${item.created_at || ''}] ${item.line}`).join('\n')
                        : '暂无日志输出'}
                    </div>
                  </div>
                )
              ) : null}

              {tab === 'llm' ? (
                <div>
                  {restartBanner ? (
                    <Alert tone="warning">模型配置已更新，需要重启插件后生效。</Alert>
                  ) : null}
                  <Field label="绑定模式">
                    <Select value={llmMode} disabled={!canManage}
                      onChange={e => setLlmMode(e.target.value)}
                      options={[
                        { value: 'follow_default', label: '跟随 CSAI 默认模型通道' },
                        { value: 'channel', label: '指定 CSAI 模型通道' },
                        { value: 'disabled', label: '关闭模型托管' }
                      ]} />
                  </Field>
                  {llmMode === 'channel' ? (
                    <Field label="模型通道" required
                      error={llmTouched ? channelError || undefined : undefined}
                      hint={compatibleChannels.length
                        ? '仅列出与插件声明协议兼容的通道' : '暂无兼容通道，请先在系统设置中配置模型通道'}>
                      <Select value={channelId} disabled={!canManage}
                        invalid={Boolean(llmTouched && channelError)}
                        placeholder="请选择通道"
                        options={compatibleChannels.map(ch => ({
                          value: ch.id,
                          label: `${ch.name || ch.id}${ch.protocol ? `（${ch.protocol}）` : ''}${ch.is_default ? ' · 默认' : ''}`
                        }))}
                        onChange={e => setChannelId(e.target.value)} />
                    </Field>
                  ) : null}
                  {llmMode !== 'disabled' ? (
                    <div className="form-grid">
                      <Field label="并发上限" required
                        error={llmTouched ? concurrencyError || undefined : undefined}>
                        <Input type="number" min="1" step="1" value={concurrency} disabled={!canManage}
                          invalid={Boolean(llmTouched && concurrencyError)}
                          onBlur={() => setLlmTouched(true)}
                          onChange={e => setConcurrency(e.target.value)} />
                      </Field>
                      <Field label="RPM 上限" required
                        error={llmTouched ? rpmError || undefined : undefined}>
                        <Input type="number" min="1" step="1" value={rpm} disabled={!canManage}
                          invalid={Boolean(llmTouched && rpmError)}
                          onBlur={() => setLlmTouched(true)}
                          onChange={e => setRpm(e.target.value)} />
                      </Field>
                      <Field label="Token 预算" required
                        error={llmTouched ? budgetError || undefined : undefined}>
                        <Input type="number" min="1" step="1" value={tokenBudget} disabled={!canManage}
                          invalid={Boolean(llmTouched && budgetError)}
                          onBlur={() => setLlmTouched(true)}
                          onChange={e => setTokenBudget(e.target.value)} />
                      </Field>
                    </div>
                  ) : null}
                  <Button variant="primary" loading={savingLLM} disabled={!canManage}
                    onClick={saveLLM}>保存模型配置</Button>
                  {!canManage ? (
                    <p className="muted small" style={{ marginTop: 10 }}>
                      修改模型配置需要 plugins:manage 权限。
                    </p>
                  ) : null}
                </div>
              ) : null}
            </div>
          ) : null}
    </Drawer>
  );
}
