import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Alert, Button, Card, Checkbox, Confirm, ErrorState, PageHeader,
  IconBtn, SearchInput, SkeletonRows, Stat, Table, Tabs, Tag, Toolbar, useToast, Menu } from '../../components/ui.jsx';
import { useAuth } from '../../lib/auth.jsx';
import { useQuery } from '../../lib/router.js';
import { formatTime } from '../../lib/format.js';
import PluginWorkspace from './Workspace.jsx';
import {
  AddCatalogDrawer, DetailDrawer, ImportGitDrawer, PlanDrawer, ProbesDrawer
} from './Drawers.jsx';
import {
  driverLabel, operationKindLabel, pluginApi, pluginErrorText, pluginStateMeta
} from './api.js';
import '../pages-b.css';

/**
 * 能力平台：已安装应用 / 能力市场双页签 + 插件工作区（embed）。
 * 深链接：?tab=installed|market&app=<installId>（app 定位已装应用工作区）。
 * 权限：页面守卫 plugins:read（路由层）；plugins:use 打开工作区，
 *       plugins:manage 管安装/启停/卸载/目录/日志/LLM。
 */

export default function PluginHubPage() {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const canManage = hasPermission('plugins:manage');
  const canUse = hasPermission('plugins:use');
  const [query, patchQuery] = useQuery();
  const activeAppId = query.app || '';

  const [installs, setInstalls] = useState([]);
  const [catalog, setCatalog] = useState([]);
  const [hiddenBuiltins, setHiddenBuiltins] = useState(0);
  const [channels, setChannels] = useState([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState(null);
  const [search, setSearch] = useState('');
  const [importOpen, setImportOpen] = useState(false);
  const [importInitial, setImportInitial] = useState(null);
  const [addCatalogOpen, setAddCatalogOpen] = useState(false);
  const [probesOpen, setProbesOpen] = useState(false);
  const [planState, setPlanState] = useState(null);
  const [detailTarget, setDetailTarget] = useState(null);
  const [activeOp, setActiveOp] = useState(null);
  const [busyId, setBusyId] = useState('');
  const [confirmUninstall, setConfirmUninstall] = useState(null);
  const [purgeData, setPurgeData] = useState(false);
  const [confirmDeleteCatalog, setConfirmDeleteCatalog] = useState(null);
  const [confirmOp, setConfirmOp] = useState(null); // {record, kind}
  const [deletingCatalog, setDeletingCatalog] = useState(false);
  const [restoring, setRestoring] = useState(false);
  const autoOpenRef = useRef(null);

  const loadAll = useCallback(async silent => {
    if (!silent) setLoading(true);
    try {
      const [installsRes, catalogRes, channelsRes] = await Promise.all([
        pluginApi.listInstalls(),
        pluginApi.listCatalog(),
        pluginApi.listLLMChannels().catch(() => ({ channels: [] }))
      ]);
      setInstalls(Array.isArray(installsRes?.items) ? installsRes.items : []);
      setCatalog(Array.isArray(catalogRes?.items) ? catalogRes.items : []);
      setHiddenBuiltins(Number(catalogRes?.hidden_builtins || 0));
      setChannels(Array.isArray(channelsRes?.channels) ? channelsRes.channels : []);
      setError(null);
    } catch (err) {
      if (!silent) setError(err);
    } finally {
      if (!silent) setLoading(false);
    }
  }, []);

  useEffect(() => { loadAll(false); }, [loadAll]);

  const activeTab = query.tab === 'market' || query.tab === 'installed'
    ? query.tab
    : (!loading && installs.length === 0 && catalog.length > 0 ? 'market' : 'installed');

  const activeApp = useMemo(
    () => installs.find(item => String(item.id) === String(activeAppId)) || null,
    [installs, activeAppId]
  );

  const setTab = tab => {
    autoOpenRef.current = null; // 用户已切走，不再劫持跳转
    patchQuery({ tab, app: null }, { replace: true });
  };
  const openApp = install => {
    if (autoOpenRef.current?.id !== String(install.id)) autoOpenRef.current = null;
    patchQuery({ tab: 'installed', app: install.id }, { replace: true });
  };
  const closeApp = () => patchQuery({ app: null }, { replace: true });

  /* operation 轮询至终态（BUG-29 seq 防回退、终态只报一次、连续失败上限） */
  const opPollRef = useRef({ id: null, seq: 0, failures: 0, notified: false });
  useEffect(() => {
    if (!activeOp?.id || !canManage) return undefined;
    if (activeOp.status !== 'queued' && activeOp.status !== 'running') return undefined;
    const opId = activeOp.id;
    if (opPollRef.current.id !== opId) {
      opPollRef.current = { id: opId, seq: 0, failures: 0, notified: false };
    }
    const timer = setInterval(async () => {
      if (document.hidden) return;
      const seq = ++opPollRef.current.seq;
      try {
        const latest = await pluginApi.getOperation(opId);
        if (seq !== opPollRef.current.seq || opPollRef.current.id !== opId) return;
        opPollRef.current.failures = 0;
        setActiveOp(prev => {
          // 已终态不被慢响应盖回 running
          if (prev && prev.id === opId
            && prev.status !== 'queued' && prev.status !== 'running') return prev;
          return latest;
        });
        if (latest.status !== 'queued' && latest.status !== 'running'
          && !opPollRef.current.notified) {
          opPollRef.current.notified = true;
          clearInterval(timer);
          loadAll(true);
          if (latest.status === 'succeeded') {
            toast.success(`${operationKindLabel(latest.kind)}操作已完成`);
          } else if (latest.status === 'failed') {
            if (autoOpenRef.current?.id === String(latest.install_id)) autoOpenRef.current = null;
            toast.error(`${operationKindLabel(latest.kind)}操作失败，请查看插件日志`);
          } else {
            toast.warning(`插件操作已结束（状态：${latest.status}）`);
          }
        }
      } catch (err) {
        opPollRef.current.failures += 1;
        if (opPollRef.current.failures >= 5) {
          clearInterval(timer);
          toast.error('插件操作状态查询连续失败，已停止轮询，请刷新页面确认');
        }
      }
    }, 1200);
    return () => clearInterval(timer);
    // 只依赖 op id/status，避免对象每轮重建 interval
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [activeOp?.id, activeOp?.status, canManage, loadAll, toast]);

  /* 过渡态轻量刷新 + 就绪自动进入工作区 */
  const transitioning = installs.some(i =>
    ['installing', 'starting', 'stopping'].includes(i.observed_state));
  useEffect(() => {
    if (!transitioning && !autoOpenRef.current) return undefined;
    const timer = setInterval(() => { if (!document.hidden) loadAll(true); }, 2000); // BUG-44
    return () => clearInterval(timer);
  }, [transitioning, loadAll]);

  useEffect(() => {
    const pending = autoOpenRef.current;
    if (!pending || !canUse) return;
    /* 用户已切到其他页签/打开其他应用/打开抽屉时取消自动进入 */
    if ((query.tab && query.tab !== pending.tab)
      || (activeAppId && String(activeAppId) !== pending.id)
      || detailTarget || importOpen || addCatalogOpen || probesOpen || planState) {
      autoOpenRef.current = null;
      return;
    }
    const ready = installs.find(item => String(item.id) === pending.id);
    if (!ready) return;
    if (ready.observed_state === 'healthy') {
      autoOpenRef.current = null;
      openApp(ready);
    } else if (ready.observed_state === 'failed' || ready.observed_state === 'degraded') {
      autoOpenRef.current = null;
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [installs, canUse, query.tab, activeAppId, detailTarget, importOpen,
    addCatalogOpen, probesOpen, planState]);

  /* 安装链 */
  const reviewCatalogPlan = async entry => {
    setPlanState({ entry, loading: true });
    try {
      const response = await pluginApi.createCatalogPlan(entry.id);
      setPlanState({ entry, response });
    } catch (err) {
      setPlanState({ entry, error: err });
    }
  };

  const handleCatalogInstall = async entry => {
    if (entry.availability !== 'plan_available') {
      setImportInitial({ repository: entry.repository, revision: entry.revision || '' });
      setImportOpen(true);
      return;
    }
    await reviewCatalogPlan(entry);
  };

  const onPlanConfirmed = op => {
    setPlanState(null);
    setImportOpen(false);
    if (op?.id) setActiveOp(op);
    if (canUse && op?.install_id) {
      autoOpenRef.current = { id: String(op.install_id), tab: query.tab || 'installed' };
    }
    loadAll(true);
  };

  const runOperation = async (install, kind, extra = {}, autoOpen = false) => {
    setBusyId(install.id);
    try {
      const op = await pluginApi.operate(install.id, kind, extra);
      if (op?.id) setActiveOp(op);
      if (autoOpen && canUse) {
        autoOpenRef.current = { id: String(install.id), tab: query.tab || 'installed' };
        toast.success(`正在启动「${install.title || install.plugin_id}」，就绪后将自动进入页面…`);
      } else {
        toast.success(`已提交${operationKindLabel(kind)}任务`);
      }
      loadAll(true);
    } catch (err) {
      toast.error(pluginErrorText(err));
    } finally {
      setBusyId('');
    }
  };

  const removeCatalog = async () => {
    setDeletingCatalog(true);
    try {
      await pluginApi.deleteCatalog(confirmDeleteCatalog.id);
      toast.success('已从能力市场移除');
      setConfirmDeleteCatalog(null);
      loadAll(true);
    } catch (err) {
      toast.error(pluginErrorText(err, '删除市场条目失败'));
    } finally { setDeletingCatalog(false); }
  };

  const restoreBuiltins = async () => {
    setRestoring(true);
    try {
      await pluginApi.restoreCatalog();
      toast.success('已恢复全部默认精选目录');
      loadAll(true);
    } catch (err) {
      toast.error(pluginErrorText(err, '恢复默认精选失败'));
    } finally {
      setRestoring(false);
    }
  };

  const kw = search.trim().toLowerCase();
  const filteredInstalls = kw
    ? installs.filter(item => [item.title, item.plugin_id, item.driver]
      .some(v => String(v || '').toLowerCase().includes(kw)))
    : installs;
  const filteredCatalog = kw
    ? catalog.filter(item => [item.title, item.id, item.summary]
      .some(v => String(v || '').toLowerCase().includes(kw)))
    : catalog;
  const healthyCount = installs.filter(i => i.observed_state === 'healthy').length;

  if (activeApp) {
    return (
      <div className="pgb pgb-plugin-hub">
        <PageHeader title="能力平台" description="插件工作区（隔离代理会话）" />
        <PluginWorkspace install={activeApp} onBack={closeApp}
          onOpenDetail={install => setDetailTarget({ id: install.id, tab: 'overview' })} />
        <DetailDrawer target={detailTarget} channels={channels} canManage={canManage}
          onClose={() => setDetailTarget(null)} onChanged={() => loadAll(true)} />
      </div>
    );
  }

  const installActions = record => {
    const running = record.observed_state === 'healthy';
    const busy = busyId === record.id
      || ['installing', 'starting', 'stopping'].includes(record.observed_state);
    const overflow = [
      ...(running && canManage ? [
        {
          key: 'restart', label: '重启', icon: 'refresh', disabled: busy,
          onClick: () => setConfirmOp({ record, kind: 'restart' })
        },
        {
          key: 'stop', label: '停止', icon: 'stop', disabled: busy,
          onClick: () => setConfirmOp({ record, kind: 'stop' })
        }
      ] : []),
      ...(canManage ? [
        {
          key: 'logs', label: '日志', icon: 'terminal',
          onClick: () => setDetailTarget({ id: record.id, tab: 'logs' })
        },
        {
          key: 'llm', label: '模型', icon: 'settings',
          onClick: () => setDetailTarget({ id: record.id, tab: 'llm' })
        },
        { separator: true },
        {
          key: 'uninstall', label: '卸载', icon: 'trash', danger: true, disabled: busy,
          onClick: () => { setPurgeData(false); setConfirmUninstall(record); }
        }
      ] : [])
    ];
    return (
      <>
        {running && canUse ? (
          <Button variant="text" size="sm" icon="external"
            onClick={() => openApp(record)}>打开</Button>
        ) : null}
        {!running && canManage ? (
          <Button variant="text" size="sm" icon="play" disabled={busy}
            onClick={() => runOperation(record, 'start', {}, canUse)}>
            {record.observed_state === 'failed' ? '重试启动' : '启动'}
          </Button>
        ) : null}
        <Button variant="text" size="sm"
          onClick={() => setDetailTarget({ id: record.id, tab: 'overview' })}>详情</Button>
        {overflow.length ? (
          <Menu label="更多操作" align="right" items={overflow}
            trigger={<IconBtn icon="dots" label="更多操作" plain size={16} />} />
        ) : null}
      </>
    );
  };

  return (
    <div className="pgb pgb-plugin-hub">
      <PageHeader title="能力平台"
        description="安装与运行插件化能力应用，统一管理驱动、日志与模型绑定"
        actions={(
          <>
            <Button icon="refresh" loading={loading} onClick={() => loadAll(false)}>刷新</Button>
            {canManage ? (
              <>
                <Button icon="server" onClick={() => setProbesOpen(true)}>驱动探测</Button>
                <Button icon="download" onClick={() => {
                  setImportInitial(null);
                  setImportOpen(true);
                }}>导入 Git 仓库</Button>
                <Button variant="primary" icon="plus"
                  onClick={() => setAddCatalogOpen(true)}>新增市场插件</Button>
              </>
            ) : null}
          </>
        )} />

      {!canManage ? (
        <Alert tone="info">
          当前账号为只读/使用权限{canUse ? '：可打开运行中的插件工作区' : ''}，
          安装与管理操作需要 plugins:manage 权限。
        </Alert>
      ) : null}

      <div className="grid grid-stats">
        <Stat label="已安装应用" value={installs.length} icon="grid" />
        <Stat label="运行中" value={healthyCount} icon="bolt"
          tone={healthyCount ? 'success' : undefined} />
        <Stat label="能力市场" value={catalog.length} icon="book"
          sub={hiddenBuiltins ? `已隐藏 ${hiddenBuiltins} 个内置精选` : ''} />
        <Stat label="模型通道" value={channels.length} icon="server" />
      </div>

      {activeOp && (activeOp.status === 'queued' || activeOp.status === 'running') ? (
        <Alert tone="info">
          正在执行{operationKindLabel(activeOp.kind)}任务（{activeOp.status === 'queued' ? '排队中' : '执行中'}），
          完成后将自动刷新列表。
        </Alert>
      ) : null}

      <Tabs tabs={[
        { key: 'installed', label: `已安装应用 (${installs.length})` },
        { key: 'market', label: `能力市场 (${catalog.length})` }
      ]} value={activeTab} onChange={setTab} />

      <Card>
        <div>
          <Toolbar>
            <SearchInput value={search} placeholder="搜索插件名称 / 标识 / 简介…"
              ariaLabel="搜索插件" onChange={setSearch} />
            <Toolbar.Spacer />
            {activeTab === 'market' && canManage && hiddenBuiltins > 0 ? (
              <Button icon="refresh" loading={restoring} onClick={restoreBuiltins}>
                恢复默认精选（{hiddenBuiltins}）
              </Button>
            ) : null}
          </Toolbar>
        </div>

        {error && !loading ? <ErrorState error={error} onRetry={() => loadAll(false)} />
          : loading && !installs.length && !catalog.length ? <SkeletonRows rows={6} />
            : activeTab === 'installed' ? (
              <Table loading={loading} fixedLayout actionsWidth={208}
                columns={[
                  {
                    key: 'title', label: '插件应用',
                    render: row => (
                      <span>
                        <strong className="ellipsis" title={row.title || row.plugin_id}
                          style={{ display: 'inline-block', maxWidth: 260, verticalAlign: 'bottom' }}>
                          {row.title || row.plugin_id}
                        </strong>{' '}
                        <Tag>{row.plugin_id}</Tag>
                        {row.last_error_code ? (
                          <span className="small ellipsis" style={{ display: 'block', color: 'var(--danger)' }}
                            title={pluginErrorText(row.last_error_code, row.last_error_code)}>
                            {pluginErrorText(row.last_error_code, row.last_error_code)}
                          </span>
                        ) : null}
                      </span>
                    )
                  },
                  {
                    key: 'observed_state', label: '运行状态', width: 110,
                    render: row => {
                      const meta = pluginStateMeta(row.observed_state);
                      return <Tag tone={meta.tone} dot>{meta.label}</Tag>;
                    }
                  },
                  {
                    key: 'driver', label: '驱动', width: 140, ellipsis: true,
                    render: row => driverLabel(row.driver)
                  },
                  {
                    key: 'version', label: '版本', width: 80,
                    render: row => row.version || '—'
                  },
                  {
                    key: 'updated_at', label: '更新时间', width: 140,
                    render: row => formatTime(row.updated_at)
                  }
                ]}
                rows={filteredInstalls} rowKey={row => row.id}
                emptyTitle="暂无已安装应用"
                emptyDescription="到「能力市场」选择插件一键安装，或导入 Git 仓库插件。"
                actions={installActions} />
            ) : (
              <Table loading={loading}
                columns={[
                  {
                    key: 'title', label: '插件', ellipsis: true,
                    render: row => {
                      const existing = installs.find(i => i.plugin_id === row.id);
                      return (
                        <span>
                          <strong>{row.title || row.id}</strong>{' '}
                          {row.builtin ? <Tag tone="brand">内置精选</Tag> : <Tag>自定义</Tag>}
                          {existing ? (
                            <Tag tone={pluginStateMeta(existing.observed_state).tone}>
                              已安装 · {pluginStateMeta(existing.observed_state).label}
                            </Tag>
                          ) : null}
                          {row.summary ? (
                            <span className="muted small ellipsis" title={row.summary}
                              style={{ display: 'block', maxWidth: 420 }}>
                              {row.summary}
                            </span>
                          ) : null}
                        </span>
                      );
                    }
                  },
                  {
                    key: 'repository', label: '仓库', width: 280, ellipsis: true,
                    render: row => <span className="mono">{row.repository || '—'}</span>
                  },
                  {
                    key: 'availability', label: '安装方式', width: 140,
                    render: row => (row.availability === 'plan_available'
                      ? <Tag tone="success">一键安装</Tag>
                      : <Tag tone="warning">探测导入</Tag>)
                  }
                ]}
                rows={filteredCatalog} rowKey={row => row.id} actionsWidth={220}
                emptyTitle="能力市场为空"
                emptyDescription="新增市场插件或恢复默认精选后，这里会列出可安装的插件。"
                actions={row => {
                  const existing = installs.find(i => i.plugin_id === row.id);
                  return (
                    <>
                      {existing && canUse && existing.observed_state === 'healthy' ? (
                        <Button variant="text" size="sm" icon="external"
                          onClick={() => openApp(existing)}>打开</Button>
                      ) : null}
                      {existing && canManage && existing.observed_state !== 'healthy' ? (
                        <Button variant="text" size="sm" icon="play"
                          onClick={() => runOperation(existing, 'start', {}, canUse)}>启动</Button>
                      ) : null}
                      {!existing && canManage ? (
                        <Button variant="text" size="sm" icon="download"
                          onClick={() => handleCatalogInstall(row)}>
                          {row.availability === 'plan_available' ? '一键安装' : '探测导入'}
                        </Button>
                      ) : null}
                      {canManage ? (
                        <Button variant="text" size="sm" className="danger"
                          onClick={() => setConfirmDeleteCatalog(row)}>
                          {row.builtin ? '隐藏' : '删除'}
                        </Button>
                      ) : null}
                    </>
                  );
                }} />
            )}
      </Card>

      {activeTab === 'installed' && !installs.length && !loading && !error && !kw ? (
        <div style={{ marginTop: 12 }}>
          <Button variant="primary" onClick={() => setTab('market')}>去能力市场安装</Button>
        </div>
      ) : null}

      <PlanDrawer planState={planState} channels={channels}
        onClose={() => setPlanState(null)} onConfirmed={onPlanConfirmed} />
      <ImportGitDrawer open={importOpen} initialEntry={importInitial}
        onClose={() => setImportOpen(false)}
        onPlanReady={response => setPlanState({ response })}
        onCatalogSaved={() => { setImportOpen(false); loadAll(true); }} />
      <AddCatalogDrawer open={addCatalogOpen} onClose={() => setAddCatalogOpen(false)}
        onSaved={() => { setAddCatalogOpen(false); loadAll(true); }} />
      <ProbesDrawer open={probesOpen} onClose={() => setProbesOpen(false)} />
      <DetailDrawer target={detailTarget} channels={channels} canManage={canManage}
        onClose={() => setDetailTarget(null)} onChanged={() => loadAll(true)} />

      <Confirm open={Boolean(confirmUninstall)} title="卸载插件" danger confirmLabel="卸载"
        loading={Boolean(confirmUninstall && busyId === confirmUninstall.id)}
        message={(
          <span>
            确定卸载插件「{confirmUninstall?.title || confirmUninstall?.plugin_id}」吗？
            将停止插件进程/容器、撤销代理会话与模型网关 Token，并退役隔离端口。
            <span style={{ display: 'block', marginTop: 12 }}>
              <Checkbox checked={purgeData} onChange={setPurgeData}
                label="同时删除持久化运行数据与卷（默认保留数据）" />
            </span>
          </span>
        )}
        onConfirm={async () => {
          const install = confirmUninstall;
          setConfirmUninstall(null);
          await runOperation(install, 'uninstall', { purge_data: purgeData });
        }}
        onCancel={() => setConfirmUninstall(null)} />

      <Confirm open={Boolean(confirmOp)}
        danger={confirmOp?.kind === 'stop'}
        title={confirmOp?.kind === 'stop' ? '停止插件' : '重启插件'}
        message={confirmOp?.kind === 'stop'
          ? `确定停止插件「${confirmOp?.record.title || confirmOp?.record.plugin_id}」吗？停止后其工作区将不可用，正在进行的会话会中断。`
          : `确定重启插件「${confirmOp?.record.title || confirmOp?.record.plugin_id}」吗？重启期间工作区短暂不可用。`}
        confirmLabel={confirmOp?.kind === 'stop' ? '停止' : '重启'}
        loading={Boolean(confirmOp && busyId === confirmOp.record.id)}
        onCancel={() => setConfirmOp(null)}
        onConfirm={async () => {
          const { record, kind } = confirmOp;
          await runOperation(record, kind);
          setConfirmOp(null);
        }} />

      <Confirm open={Boolean(confirmDeleteCatalog)}
        title={confirmDeleteCatalog?.builtin ? '隐藏市场条目' : '删除市场条目'}
        danger confirmLabel={confirmDeleteCatalog?.builtin ? '隐藏' : '删除'}
        loading={deletingCatalog}
        message={confirmDeleteCatalog?.builtin
          ? `从能力市场隐藏内置精选「${confirmDeleteCatalog?.title || confirmDeleteCatalog?.id}」？可随时通过「恢复默认精选」找回，不影响已安装实例。`
          : `从能力市场永久删除自定义条目「${confirmDeleteCatalog?.title || confirmDeleteCatalog?.id}」？不影响已安装的插件实例。`}
        onConfirm={removeCatalog}
        onCancel={() => setConfirmDeleteCatalog(null)} />
    </div>
  );
}
