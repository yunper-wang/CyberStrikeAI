import { useCallback, useEffect, useMemo, useState } from 'react';
import {
  Alert, Button, Card, Empty, ErrorState, Field, Input, Select,
  SkeletonRows, Table, Tag, Toolbar, useToast
} from '../../components/ui.jsx';
import { errorMessage } from '../../lib/http.js';
import { formatBytes } from '../../lib/format.js';
import {
  buildOneliner, buildPayload, downloadPayload, listListeners, listenerTypeLabel
} from './api.js';

/**
 * C2 载荷：单行反弹命令（oneliner）+ Beacon 交叉编译构建/下载。
 * kind 选项随监听器类型变化：tcp_reverse 为反弹 shell 类，beacon 类为 curl_beacon。
 */

const REVERSE_KINDS = [
  { value: 'bash', label: 'Bash (/dev/tcp)' },
  { value: 'nc', label: 'Netcat (-e)' },
  { value: 'nc_mkfifo', label: 'Netcat (mkfifo)' },
  { value: 'python', label: 'Python' },
  { value: 'perl', label: 'Perl' },
  { value: 'powershell', label: 'PowerShell' }
];
const BEACON_KINDS = [{ value: 'curl_beacon', label: 'Curl Beacon (HTTP)' }];
const OS_OPTIONS = [
  { value: 'linux', label: 'Linux' },
  { value: 'windows', label: 'Windows' },
  { value: 'darwin', label: 'macOS' }
];
const ARCH_OPTIONS = [
  { value: 'amd64', label: 'AMD64' },
  { value: 'arm64', label: 'ARM64' },
  { value: '386', label: '386' }
];

export default function PayloadsPanel({ canWrite }) {
  const toast = useToast();
  const [listeners, setListeners] = useState([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState(null);

  const [onelinerForm, setOnelinerForm] = useState({ listenerId: '', kind: '', host: '' });
  const [oneliner, setOneliner] = useState(null);
  const [onelinerBusy, setOnelinerBusy] = useState(false);

  const [buildForm, setBuildForm] = useState({
    listenerId: '', host: '', os: 'linux', arch: 'amd64',
    sleepSeconds: '5', jitterPercent: '0'
  });
  const [buildBusy, setBuildBusy] = useState(false);
  const [buildTouched, setBuildTouched] = useState(false);
  const editOneliner = patch => {
    setOneliner(null);
    setOnelinerForm(f => ({ ...f, ...patch }));
  };
  const [artifacts, setArtifacts] = useState([]);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const payload = await listListeners();
      setListeners(Array.isArray(payload?.listeners) ? payload.listeners : []);
      setError(null);
    } catch (err) {
      setError(err);
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => { load(); }, [load]);

  const listenerOptions = listeners.map(item => ({
    value: item.id,
    label: `${item.name || item.id}（${listenerTypeLabel(item.type)}）`
  }));

  const selectedListener = useMemo(
    () => listeners.find(item => item.id === (onelinerForm.listenerId || listeners[0]?.id)) || null,
    [listeners, onelinerForm.listenerId]
  );
  const kindOptions = selectedListener?.type === 'tcp_reverse' ? REVERSE_KINDS : BEACON_KINDS;

  const generateOneliner = async () => {
    const listenerId = onelinerForm.listenerId || listeners[0]?.id;
    if (!listenerId) { toast.warning('请先选择一个监听器'); return; }
    const kind = onelinerForm.kind || kindOptions[0]?.value;
    setOnelinerBusy(true);
    try {
      const payload = await buildOneliner({
        listener_id: listenerId, kind, host: onelinerForm.host.trim()
      });
      setOneliner(payload);
    } catch (err) {
      toast.error(errorMessage(err, '生成单行载荷失败'));
    } finally {
      setOnelinerBusy(false);
    }
  };

  const sleepError = !Number.isInteger(Number(buildForm.sleepSeconds))
    || Number(buildForm.sleepSeconds) < 1 || buildForm.sleepSeconds === ''
    ? 'Sleep 须为不小于 1 的整数秒，不会自动改成默认值。' : '';
  const jitterError = !Number.isInteger(Number(buildForm.jitterPercent))
    || Number(buildForm.jitterPercent) < 0 || Number(buildForm.jitterPercent) > 100
    || buildForm.jitterPercent === ''
    ? 'Jitter 须为 0–100 的整数百分比。' : '';

  const buildBeacon = async () => {
    setBuildTouched(true);
    if (sleepError || jitterError) {
      requestAnimationFrame(() =>
        document.querySelector('[aria-invalid="true"]')?.focus?.());
      return;
    }
    const listenerId = buildForm.listenerId || listeners[0]?.id;
    if (!listenerId) { toast.warning('请先选择一个监听器'); return; }
    setBuildBusy(true);
    try {
      const payload = await buildPayload({
        listener_id: listenerId,
        host: buildForm.host.trim(),
        os: buildForm.os,
        arch: buildForm.arch,
        sleep_seconds: Number(buildForm.sleepSeconds),
        jitter_percent: Number(buildForm.jitterPercent)
      });
      const result = payload?.payload || payload;
      if (result) {
        const fileName = String(result.output_path || '').split(/[\\/]/).pop();
        setArtifacts(current => [{
          id: result.payload_id || fileName,
          fileName,
          listenerId,
          os: result.os,
          arch: result.arch,
          size: result.size_bytes
        }, ...current]);
        toast.success(`构建成功（${formatBytes(result.size_bytes)}）`);
      } else {
        toast.warning('构建响应为空，请查看事件日志确认');
      }
    } catch (err) {
      toast.error(errorMessage(err, '构建 Beacon 失败'));
    } finally {
      setBuildBusy(false);
    }
  };

  const download = async artifact => {
    if (!artifact.fileName?.startsWith('beacon_')) {
      toast.warning('该产物文件名不合规，不可下载');
      return;
    }
    try {
      await downloadPayload(artifact.fileName, artifact.fileName);
      toast.success('已开始下载');
    } catch (err) {
      toast.error(errorMessage(err, '下载失败'));
    }
  };

  const copyOneliner = async () => {
    try {
      await navigator.clipboard.writeText(oneliner.oneliner);
      toast.success('已复制到剪贴板');
    } catch {
      toast.error('复制失败，请手动选择文本');
    }
  };

  if (error) return <ErrorState error={error} onRetry={load} />;
  if (loading) return <SkeletonRows rows={6} />;
  if (!listeners.length) {
    return (
      <Card>
        <Empty title="暂无监听器"
          description="生成载荷前请先在「监听器」页签创建一个监听器，载荷将回连到该监听器。" />
      </Card>
    );
  }

  return (
    <div>
      {!canWrite ? (
        <Alert tone="warning">当前账号没有 c2:write 权限，载荷生成已禁用。</Alert>
      ) : null}
      <div className="grid grid-2" style={{ columnGap: 56 }}>
        <Card title="单行载荷" pad>
          <p className="muted small" style={{ marginBottom: 14 }}>
            生成可在目标机直接执行的反弹命令。
          </p>
          <Field label="监听器">
            <Select options={listenerOptions} aria-label="单行载荷监听器"
              value={onelinerForm.listenerId || listeners[0]?.id || ''}
              onChange={e => editOneliner({ listenerId: e.target.value, kind: '' })} />
          </Field>
          <Field label="类型">
            <Select options={kindOptions} aria-label="单行载荷类型"
              value={onelinerForm.kind || kindOptions[0]?.value || ''}
              onChange={e => editOneliner({ kind: e.target.value })} />
          </Field>
          <Field label="回连地址（可选）" hint="留空则使用监听器回连地址">
            <Input value={onelinerForm.host} placeholder="公网 IP 或域名"
              onChange={e => editOneliner({ host: e.target.value })} />
          </Field>
          <Button variant="primary" icon="bolt" loading={onelinerBusy} disabled={!canWrite}
            onClick={generateOneliner}>生成单行载荷</Button>
          {!oneliner ? (
            <p className="muted small" style={{ marginTop: 8 }}>
              修改监听器、类型或回连地址后，旧单行命令会自动失效，需重新生成。
            </p>
          ) : null}
          {oneliner?.oneliner ? (
            <div style={{ marginTop: 16 }}>
              <Toolbar>
                <Tag tone="brand">{oneliner.kind}</Tag>
                <span className="muted small mono">{oneliner.host}:{oneliner.port}</span>
                <Toolbar.Spacer />
                <Button size="sm" icon="copy" onClick={copyOneliner}>复制</Button>
              </Toolbar>
              <pre className="code-block">{oneliner.oneliner}</pre>
            </div>
          ) : null}
        </Card>

        <Card title="Beacon 构建" pad>
          <p className="muted small" style={{ marginBottom: 14 }}>
            交叉编译完整 Beacon 二进制，构建产物可在下方下载。
          </p>
          <Field label="监听器">
            <Select options={listenerOptions}
              value={buildForm.listenerId || listeners[0]?.id || ''}
              onChange={e => setBuildForm(f => ({ ...f, listenerId: e.target.value }))} />
          </Field>
          <Field label="回连地址（可选）" hint="留空则使用监听器回连地址">
            <Input value={buildForm.host} placeholder="公网 IP 或域名"
              onChange={e => setBuildForm(f => ({ ...f, host: e.target.value }))} />
          </Field>
          <div className="form-grid">
            <Field label="目标系统">
              <Select options={OS_OPTIONS} value={buildForm.os}
                onChange={e => setBuildForm(f => ({ ...f, os: e.target.value }))} />
            </Field>
            <Field label="目标架构">
              <Select options={ARCH_OPTIONS} value={buildForm.arch}
                onChange={e => setBuildForm(f => ({ ...f, arch: e.target.value }))} />
            </Field>
            <Field label="Sleep（秒）" required
              error={buildTouched ? sleepError || undefined : undefined}>
              <Input type="number" min="1" step="1" value={buildForm.sleepSeconds}
                invalid={Boolean(buildTouched && sleepError)}
                onBlur={() => setBuildTouched(true)}
                onChange={e => setBuildForm(f => ({ ...f, sleepSeconds: e.target.value }))} />
            </Field>
            <Field label="Jitter（%）" required
              error={buildTouched ? jitterError || undefined : undefined}>
              <Input type="number" min="0" max="100" step="1" value={buildForm.jitterPercent}
                invalid={Boolean(buildTouched && jitterError)}
                onBlur={() => setBuildTouched(true)}
                onChange={e => setBuildForm(f => ({ ...f, jitterPercent: e.target.value }))} />
            </Field>
          </div>
          <Button variant="primary" icon="settings" loading={buildBusy} disabled={!canWrite}
            onClick={buildBeacon}>构建 Beacon</Button>
        </Card>
      </div>

      <Card title="本次构建产物" className="pgb-sec">
        <Table
          columns={[
            {
              key: 'fileName', label: '文件', ellipsis: true,
              render: row => <span className="mono">{row.fileName || '—'}</span>
            },
            { key: 'os', label: '系统', width: 110 },
            { key: 'arch', label: '架构', width: 110 },
            { key: 'size', label: '大小', width: 120, render: row => formatBytes(row.size) }
          ]}
          rows={artifacts} rowKey={row => row.id} actionsWidth={110}
          emptyTitle="暂无构建产物" emptyDescription="构建 Beacon 后产物会出现在这里，可直接下载。"
          actions={row => (
            <Button variant="text" size="sm" icon="download" onClick={() => download(row)}>
              下载
            </Button>
          )} />
      </Card>
    </div>
  );
}
