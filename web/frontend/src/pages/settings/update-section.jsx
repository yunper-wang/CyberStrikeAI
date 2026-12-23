import { useEffect, useRef, useState } from 'react';
import { api, errorMessage } from '../../lib/http.js';
import { useAuth } from '../../lib/auth.jsx';
import { formatTime } from '../../lib/format.js';
import {
  Alert, Button, Card, Confirm, Field, Input, JsonView, Select, Tag,
  Toolbar, useToast
} from '../../components/ui.jsx';
import { PermissionGate, SectionState, focusFirstInvalid, useDirtyGuard, useLoader } from './helpers.jsx';

/** 系统更新分区：状态 / 来源 / 检查 / 一键更新 / 回滚 / 任务轮询。 */

const CHANNEL_OPTIONS = [
  { value: 'stable', label: '稳定版 stable' },
  { value: 'beta', label: '测试版 beta' }
];
const JOB_STATES = {
  running: ['执行中', 'info'], succeeded: ['已成功', 'success'],
  failed: ['已失败', 'danger'], pending: ['等待中', 'warning']
};
const JOB_KINDS = { update: '更新', rollback: '回滚', build: '构建' };

function shortCommit(value) {
  return value ? String(value).slice(0, 12) : '—';
}

export function UpdateSection() {
  const toast = useToast();
  const { hasPermission, appVersion } = useAuth();
  const canRead = hasPermission('update:read');
  const canManage = hasPermission('update:apply');
  const resource = useLoader(() => api.get('/system/update'), [canRead], { skip: !canRead });
  const [sourceDraft, setSourceDraft] = useState({});
  const [branches, setBranches] = useState([]);
  const [busy, setBusy] = useState('');
  const [error, setError] = useState(null);
  const [notice, setNotice] = useState(null);
  const [downgradeConfirm, setDowngradeConfirm] = useState(false);
  const [rollbackConfirm, setRollbackConfirm] = useState(false);
  const [updateConfirm, setUpdateConfirm] = useState(null); // 检查结果 status
  const [branchesStale, setBranchesStale] = useState(false);
  const [touched, setTouched] = useState(false);
  useDirtyGuard(Object.keys(sourceDraft).length > 0, '更新来源');
  const [restarting, setRestarting] = useState(false);
  const pollRef = useRef(null);

  const data = resource.data || {};
  const status = data.status || {};
  const source = { ...(data.source || {}), ...sourceDraft };
  const job = data.job;
  const containerMode = Boolean(data.containerMode);
  const manageLocked = !canManage || containerMode || Boolean(busy) || restarting;

  useEffect(() => () => { if (pollRef.current) clearInterval(pollRef.current); }, []);

  if (!canRead) return <PermissionGate permission="update:read" label="查看更新状态" />;

  const adopt = payload => {
    if (payload && typeof payload === 'object') resource.setData(payload);
  };

  const pollJob = (bootID, targetCommit) => {
    if (pollRef.current) clearInterval(pollRef.current);
    let misses = 0;
    let polling = false; // BUG-30 防重叠
    pollRef.current = setInterval(async () => {
      if (document.hidden) return; // BUG-44 后台不轮询，回前台继续
      if (polling) return;
      polling = true;
      try {
        const current = await api.get('/system/update/job', {}, { timeout: 5000 });
        misses = 0;
        if (current && (current.state === 'running' || current.state === 'pending')) {
          resource.setData({ ...resource.data, job: current });
          return;
        }
        if (current && current.state && current.state !== 'pending') {
          clearInterval(pollRef.current);
          setRestarting(false);
          const fresh = await resource.reload(); // BUG-30 先确认刷新再报成功
          if (current.state === 'succeeded') {
            if (fresh) toast.success('更新任务已完成');
            else toast.warning('更新任务已完成，但状态刷新失败，请手动刷新确认');
          } else if (current.state === 'failed') {
            setError(new Error(current.error || '更新任务失败，请查看任务详情。'));
          } else {
            // BUG-30 未知终态显式提示，不静默停轮询
            toast.warning(`更新任务已结束（状态：${current.state}），请刷新查看详情`);
            setNotice(`更新任务状态：${current.state}`);
          }
          return;
        }
        throw new Error('empty job');
      } catch {
        // 服务重启期间请求失败属预期；随后以 bootID / 版本确认新进程已上线。
        misses += 1;
        try {
          const fresh = await api.get('/system/update', {}, { timeout: 5000 });
          const revision = fresh?.buildRevision || fresh?.status?.commit;
          if (fresh?.bootID && bootID && fresh.bootID !== bootID
            && (!targetCommit || revision === targetCommit)
            && !fresh?.needsRestart) {
            clearInterval(pollRef.current);
            toast.success('服务已更新并重启，正在刷新页面');
            window.setTimeout(() => window.location.reload(), 800);
            return;
          }
          if (fresh) adopt(fresh);
        } catch { /* 重启窗口内继续等待 */ }
        if (misses > 60) {
          clearInterval(pollRef.current);
          setRestarting(false);
          setError(new Error('等待更新任务超时，请稍后刷新查看状态。'));
        }
      } finally {
        polling = false;
      }
    }, 2000);
  };

  const repoBad = Boolean(source.repo && !/^(https?:\/\/|git@)/.test(String(source.repo).trim()));
  const editSource = patch => {
    if (branches.length) setBranchesStale(true);
    setSourceDraft(d => ({ ...d, ...patch }));
  };
  const saveSource = async () => {
    setTouched(true);
    if (repoBad) {
      setError(new Error('仓库地址须以 http://、https:// 或 git@ 开头。'));
      focusFirstInvalid();
      return;
    }
    setBusy('source'); setError(null); setNotice(null);
    try {
      adopt(await api.post('/system/update/source', {
        repo: source.repo || '', channel: source.channel || 'stable',
        branch: source.branch || '', proxy: source.proxy || ''
      }));
      setSourceDraft({});
      toast.success('更新来源已保存');
    } catch (err) { setError(err); }
    finally { setBusy(''); }
  };

  const loadBranches = async () => {
    setBusy('branches'); setError(null);
    try {
      const payload = await api.get('/system/update/branches', {
        repo: source.repo || undefined, channel: source.channel || undefined,
        proxy: source.proxy || undefined
      });
      const list = Array.isArray(payload) ? payload
        : payload?.branches || payload?.items || [];
      setBranches(list.map(item => (typeof item === 'string' ? item : item.name)).filter(Boolean));
      setBranchesStale(false);
      if (!list.length) setNotice('未获取到分支列表，可手动填写分支名。');
    } catch (err) { setError(err); }
    finally { setBusy(''); }
  };

  const check = async () => {
    setBusy('check'); setError(null); setNotice(null);
    try {
      const fresh = await api.post('/system/update/check', {});
      adopt(fresh);
      const next = fresh?.status || {};
      if (next.checkError) setError(new Error(next.checkError));
      else if (next.updateAvailable) setNotice(`发现可用更新${next.targetTag ? `：${next.targetTag}` : ''}。`);
      else setNotice('当前已是最新版本。');
      return fresh;
    } catch (err) { setError(err); return null; }
    finally { setBusy(''); }
  };

  const blockers = next => {
    const list = [];
    if (next.rollbackPending) list.push('存在待完成的回滚');
    if (!next.installed) list.push('当前目录不是可更新的 Git 安装');
    if (next.diverged) list.push('本地与远程提交已分叉');
    if (next.blockingChanges && (next.updateAvailable || next.buildPending)) {
      list.push('存在阻止更新的本地改动');
    }
    return list;
  };

  const apply = async allowDowngrade => {
    setBusy('apply'); setError(null); setNotice(null);
    try {
      const payload = await api.post('/system/update/apply', {
        restart: true,
        ...(allowDowngrade ? { allowDowngrade: true } : {})
      });
      const jobId = payload?.job_id || payload?.job?.id;
      setRestarting(true);
      setNotice(`更新任务已启动${jobId ? `（${jobId}）` : ''}，服务可能重启，请勿重复提交。`);
      pollJob(payload?.bootID || data.bootID, status.commit);
    } catch (err) {
      const existing = err?.payload?.job || err?.data?.job;
      if (err?.status === 409 && existing) {
        resource.setData({ ...resource.data, job: existing });
        setRestarting(existing.state === 'running');
        setNotice('已有更新任务在执行，已切换为跟踪该任务。');
        pollJob(data.bootID, existing?.result?.toCommit);
      } else setError(err);
    } finally { setBusy(''); }
  };

  const oneClick = async () => {
    const fresh = await check();
    if (!fresh) return;
    const next = fresh.status || {};
    if (next.checkError) return;
    const blocked = blockers(next);
    if (blocked.length) {
      setError(new Error(`无法一键更新：${blocked.join('；')}。`));
      return;
    }
    if (!next.updateAvailable && !next.buildPending) {
      setNotice('当前已是最新版本，无需更新。');
      return;
    }
    if (next.channelDowngrade) { setDowngradeConfirm(true); return; }
    setUpdateConfirm(next);
  };

  const rollback = async () => {
    setBusy('rollback'); setError(null);
    try {
      const payload = await api.post('/system/update/rollback/job', {
        targetCommit: status.rollbackTo, restart: true
      });
      setRestarting(true);
      setNotice('回滚任务已启动，服务可能重启。');
      pollJob(payload?.bootID || data.bootID, status.rollbackTo);
    } catch (err) { setError(err); }
    finally { setBusy(''); }
  };

  const statusTags = [
    status.updateAvailable ? ['有可用更新', 'warning'] : ['已是最新', 'success'],
    status.installed ? ['Git 安装', 'info'] : ['非 Git 安装', 'neutral'],
    data.needsRestart ? ['需要重启', 'warning'] : null,
    containerMode ? ['容器模式', 'neutral'] : null,
    status.localChanges ? ['有本地改动', 'warning'] : null,
    status.diverged ? ['提交已分叉', 'danger'] : null
  ].filter(Boolean);

  return (
    <SectionState resource={resource}>
      <div>
        {error ? <Alert tone="error">{errorMessage(error)}</Alert> : null}
        {notice ? <Alert tone="info">{notice}</Alert> : null}
        {restarting ? (
          <Alert tone="warning">更新/回滚任务执行中，服务可能重启；页面会自动跟踪状态。</Alert>
        ) : null}
        {containerMode ? (
          <Alert tone="info">容器模式下请通过镜像更新，页面内更新与回滚已禁用。</Alert>
        ) : null}
        {!canManage ? (
          <Alert tone="info">当前账号无 update:apply 权限，仅可查看更新状态。</Alert>
        ) : null}

        <Card title="当前版本" pad>
          <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', marginBottom: 12 }}>
            {statusTags.map(([label, tone]) => <Tag key={label} tone={tone}>{label}</Tag>)}
          </div>
          <div className="form-grid">
            {[
              ['应用版本', appVersion || '—'],
              ['构建版本', shortCommit(data.buildRevision || status.commit)],
              ['构建时间', formatTime(data.binaryBuiltAt)],
              ['更新通道', status.channel || source.channel || 'stable'],
              ['当前分支', status.branch || source.branch || '—'],
              ['目标版本', status.targetTag || '—'],
              ['领先 / 落后', `${status.ahead ?? 0} / ${status.behind ?? 0}`],
              ['最近提交', status.subject || '—'],
              ['提交时间', formatTime(status.committedAt)],
              ['安装目录', status.root || '—'],
              ['Go 工具链', status.goToolchain || '—'],
              ['自动重启', data.autoRestart ? '已开启' : '未开启']
            ].map(([label, value]) => (
              <Field key={label} label={label}>
                <div className="mono" style={{ overflowWrap: 'anywhere' }}>{value}</div>
              </Field>
            ))}
          </div>
          {status.checkError ? <Alert tone="error">检查失败：{status.checkError}</Alert> : null}
          <Toolbar>
            <Button loading={busy === 'check'} disabled={Boolean(busy) || restarting}
              onClick={check}>检查更新</Button>
            <Button variant="primary" loading={busy === 'apply'} disabled={manageLocked}
              onClick={oneClick}>一键更新</Button>
            {status.hasRollback && status.rollbackTo ? (
              <Button variant="danger" disabled={manageLocked}
                onClick={() => setRollbackConfirm(true)}>
                回滚到 {status.rollbackVersion || shortCommit(status.rollbackTo)}
              </Button>
            ) : null}
          </Toolbar>
        </Card>

        <Card title="更新来源" pad>
          <div className="form-grid">
            <Field label="仓库地址" hint={source.defaultRepo ? `默认：${source.defaultRepo}` : undefined}
              error={touched && repoBad ? '须以 http://、https:// 或 git@ 开头。' : undefined}>
              <Input value={source.repo || ''} disabled={manageLocked}
                invalid={Boolean(touched && repoBad)} onBlur={() => setTouched(true)}
                onChange={e => editSource({ repo: e.target.value })} />
            </Field>
            <Field label="通道">
              <Select value={source.channel || 'stable'} disabled={manageLocked}
                options={CHANNEL_OPTIONS}
                onChange={e => editSource({ channel: e.target.value })} />
            </Field>
            <Field label="分支">
              <Input value={source.branch || ''} disabled={manageLocked}
                placeholder="留空使用通道默认分支"
                onChange={e => setSourceDraft(d => ({ ...d, branch: e.target.value }))} />
            </Field>
            <Field label="代理地址">
              <Input type="password" autoComplete="new-password" value={source.proxy || ''}
                disabled={manageLocked} placeholder="http://host:port"
                onChange={e => editSource({ proxy: e.target.value })} />
            </Field>
          </div>
          {branches.length && branchesStale ? (
            <Alert tone="warning">更新来源已修改，下方分支列表可能已过期，请重新获取分支列表。</Alert>
          ) : null}
          {branches.length ? (
            <Field label="从远程分支选择">
              <Select value={branches.includes(source.branch) ? source.branch : ''}
                placeholder="请选择分支" disabled={manageLocked}
                options={branches.map(name => ({ value: name, label: name }))}
                onChange={e => setSourceDraft(d => ({ ...d, branch: e.target.value }))} />
            </Field>
          ) : null}
          <Toolbar>
            <Button size="sm" loading={busy === 'branches'} disabled={manageLocked}
              onClick={loadBranches}>获取分支列表</Button>
            <Button variant="primary" loading={busy === 'source'}
              disabled={manageLocked || !Object.keys(sourceDraft).length}
              onClick={saveSource}>保存更新来源</Button>
          </Toolbar>
        </Card>

        {job ? (
          <Card title="最近更新任务" pad>
            <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', marginBottom: 10 }}>
              <Tag>{JOB_KINDS[job.kind] || job.kind || '任务'}</Tag>
              <Tag tone={(JOB_STATES[job.state] || ['', 'neutral'])[1]}>
                {(JOB_STATES[job.state] || [job.state || '未知'])[0]}
              </Tag>
              {job.restartRequested ? <Tag tone="warning">将重启服务</Tag> : null}
              {job.result?.needsRestart ? <Tag tone="warning">完成后需重启</Tag> : null}
            </div>
            <JsonView value={job} maxHeight={260} />
          </Card>
        ) : null}
      </div>

      <Confirm open={Boolean(updateConfirm)} title="确认一键更新"
        message={updateConfirm
          ? `将更新到${updateConfirm.targetTag ? ` ${updateConfirm.targetTag}` : '最新版本'}并重启服务，更新期间页面可能短暂不可用。确定继续吗？`
          : ''}
        confirmLabel="确认更新并重启" loading={busy === 'apply'}
        onCancel={() => setUpdateConfirm(null)}
        onConfirm={async () => { setUpdateConfirm(null); await apply(false); }} />
      <Confirm open={downgradeConfirm} onCancel={() => setDowngradeConfirm(false)}
        title="确认降级更新"
        message="目标通道版本低于当前版本。继续将以 allowDowngrade 方式执行更新并重启服务。"
        confirmLabel="确认降级更新" danger loading={busy === 'apply'}
        onConfirm={async () => { await apply(true); setDowngradeConfirm(false); }} />
      <Confirm open={rollbackConfirm} onCancel={() => setRollbackConfirm(false)}
        title="确认回滚"
        message={`将回滚到 ${status.rollbackVersion || shortCommit(status.rollbackTo)} 并重启服务。`}
        confirmLabel="确认回滚" danger loading={busy === 'rollback'}
        onConfirm={async () => { await rollback(); setRollbackConfirm(false); }} />
    </SectionState>
  );
}
