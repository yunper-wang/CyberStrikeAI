import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { api, errorMessage } from '../../lib/http.js';
import { useAuth } from '../../lib/auth.jsx';
import { useQuery } from '../../lib/router.js';
import { formatTime } from '../../lib/format.js';
import {
  Alert, Button, Card, Checkbox, Confirm, Drawer, ErrorState, Field, Input,
  JsonView, PageHeader, SearchInput, Select, SkeletonRows, Switch, Table,
  Tabs, Tag, Textarea, Toolbar, useToast
} from '../../components/ui.jsx';
import { PERMISSION_KEYS, PermissionPicker } from '../roles-management/index.jsx';
import '../pages-b.css';

/**
 * 平台权限：RBAC 角色（权限勾选 + 数据范围 scope）、成员（添加 / 角色分配 /
 * 启用禁用）、资源授权（数据范围细粒度分配）。操作列始终有入口（详情兜底）。
 * 深链接 ?tab=roles|users|assignments。
 */

const SCOPE_LABELS = { all: '全部数据', assigned: '已分配数据', own: '仅本人数据' };
const RESOURCE_TYPES = [
  ['project', '项目'], ['conversation', '会话'], ['asset', '资产'],
  ['vulnerability', '漏洞'], ['deep_assessment', '深度测评'], ['batch_task', '批量任务']
];
const resourceTypeLabel = type => RESOURCE_TYPES.find(([v]) => v === type)?.[1] || type || '—';

function useLoader(loader, deps) {
  const [state, setState] = useState({ data: null, loading: true, error: null });
  const seq = useRef(0);
  const load = useCallback(async () => {
    const id = ++seq.current;
    setState(s => ({ ...s, loading: true }));
    try {
      const data = await loader();
      if (id === seq.current) setState({ data, loading: false, error: null });
    } catch (error) {
      if (id === seq.current) setState(s => ({ ...s, loading: false, error }));
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, deps);
  useEffect(() => { load(); }, [load]);
  return { ...state, reload: load };
}

export default function PlatformRbacPage() {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const canWrite = hasPermission('rbac:write');
  const [query, patch] = useQuery();
  const tabs = [
    { key: 'roles', label: '角色' },
    { key: 'users', label: '成员' },
    { key: 'assignments', label: '资源授权' }
  ];
  const tab = tabs.some(t => t.key === query.tab) ? query.tab : 'roles';

  const metadata = useLoader(() => api.get('/rbac/metadata'), []);
  const roles = useLoader(() => api.get('/rbac/roles'), []);
  const users = useLoader(() => api.get('/rbac/users'), []);
  const assignments = useLoader(() => api.get('/rbac/resource-assignments'), []);

  const [roleEditor, setRoleEditor] = useState(null);
  const [userEditor, setUserEditor] = useState(null);
  const [grantOpen, setGrantOpen] = useState(false);
  const [detail, setDetail] = useState(null); // {title, data}
  const [confirm, setConfirm] = useState(null); // {title,message,run}
  const [busy, setBusy] = useState('');

  const roleRows = Array.isArray(roles.data?.roles) ? roles.data.roles : [];
  const userRows = Array.isArray(users.data?.users) ? users.data.users : [];
  const assignmentRows = Array.isArray(assignments.data?.assignments) ? assignments.data.assignments : [];

  const permissionOptions = useMemo(() => {
    const raw = metadata.data?.permissions;
    const keys = Array.isArray(raw) ? raw : raw && typeof raw === 'object' ? Object.keys(raw) : [];
    return keys.length ? [...new Set([...keys, ...PERMISSION_KEYS])] : PERMISSION_KEYS;
  }, [metadata.data]);
  const scopeOptions = useMemo(() => {
    const raw = Array.isArray(metadata.data?.scopes) && metadata.data.scopes.length
      ? metadata.data.scopes : ['all', 'assigned', 'own'];
    return raw.map(item => {
      const value = typeof item === 'string' ? item : item.value || item.id || item.key;
      const label = typeof item === 'string' ? (SCOPE_LABELS[item] || item) : item.label || SCOPE_LABELS[value] || value;
      return { value, label };
    }).filter(o => o.value);
  }, [metadata.data]);

  const roleNames = useMemo(
    () => new Map(roleRows.map(role => [role.id, role.name || role.id])), [roleRows]);
  const userNames = useMemo(
    () => new Map(userRows.map(user => [user.id, user.display_name || user.username || user.id])), [userRows]);

  const reloadAll = () => { metadata.reload(); roles.reload(); users.reload(); assignments.reload(); };

  const runConfirm = async () => {
    setBusy('confirm');
    try {
      await confirm.run();
      toast.success(confirm.successText || '已删除');
      setConfirm(null);
      reloadAll();
    } catch (err) { toast.error(errorMessage(err, confirm.errorText || '删除失败')); }
    finally { setBusy(''); }
  };

  const toggleUserEnabled = async user => {
    setBusy(`user:${user.id}`);
    try {
      await api.put(`/rbac/users/${encodeURIComponent(user.id)}`, {
        display_name: user.display_name || '',
        enabled: user.enabled === false,
        roles: user.roles || []
      });
      toast.success(user.enabled === false ? '成员已启用' : '成员已禁用');
      users.reload();
    } catch (err) { toast.error(errorMessage(err, '操作失败')); }
    finally { setBusy(''); }
  };

  const tabLabel = (key, count) => `${tabs.find(t => t.key === key).label}（${count}）`;

  return (
    <div className="pgb pgb-rbac">
      <PageHeader title="平台权限"
        description="管理平台角色、成员与数据范围：角色决定权限键与数据范围，资源授权把具体资源分配给成员。"
        actions={<Button icon="refresh" onClick={reloadAll}>刷新</Button>} />
      <Tabs value={tab} onChange={key => patch({ tab: key })}
        tabs={[
          { key: 'roles', label: tabLabel('roles', roleRows.length) },
          { key: 'users', label: tabLabel('users', userRows.length) },
          { key: 'assignments', label: tabLabel('assignments', assignmentRows.length) }
        ]} />
      {!canWrite ? (
        <Alert tone="info">当前账号无平台权限写权限（rbac:write），以下为只读视图。</Alert>
      ) : null}
      {metadata.error ? (
        <Alert tone="warning">权限元数据加载失败，已使用内置 70 个权限键全集。</Alert>
      ) : null}

      {tab === 'roles' ? (
        <Card title="平台角色" extra={canWrite ? (
          <Button variant="primary" icon="plus"
            onClick={() => setRoleEditor({ role: null, form: { name: '', description: '', scope: 'assigned' }, permissions: [] })}>
            新建角色
          </Button>
        ) : null}>
          {roles.error && !roles.loading ? <ErrorState error={roles.error} onRetry={roles.reload} /> : (
            <Table
              columns={[
                { key: 'name', label: '角色', ellipsis: true, render: row => (
                  <span>
                    <strong>{row.name || row.id}</strong>
                    {row.is_system ? <> <Tag tone="brand">系统内置</Tag></> : null}
                    <span className="muted small ellipsis" title={row.description || undefined}
                      style={{ display: 'block', maxWidth: 420 }}>{row.description || '—'}</span>
                  </span>
                ) },
                { key: 'scope', label: '数据范围', width: 150,
                  render: row => (row.scope ? <Tag tone="info">{SCOPE_LABELS[row.scope] || row.scope}</Tag> : '—') },
                { key: 'permissions', label: '权限键', width: 110,
                  render: row => `${Array.isArray(row.permissions) ? row.permissions.length : 0} 个` }
              ]}
              rows={roleRows} rowKey={row => row.id} loading={roles.loading}
              emptyTitle="暂无平台角色" emptyDescription="新建角色后，可为其勾选权限键与数据范围。"
              actions={row => (
                <>
                  <Button variant="text" size="sm"
                    onClick={() => setDetail({ title: `角色详情 · ${row.name || row.id}`, data: row })}>详情</Button>
                  {canWrite && !row.is_system ? (
                    <>
                      <Button variant="text" size="sm" onClick={() => setRoleEditor({
                        role: row,
                        form: { name: row.name || '', description: row.description || '', scope: row.scope || '' },
                        permissions: Array.isArray(row.permissions) ? [...row.permissions] : []
                      })}>编辑</Button>
                      <Button variant="text" size="sm" className="danger" onClick={() => setConfirm({
                        title: '删除角色', confirmLabel: '删除角色',
                        message: `确定删除角色「${row.name || row.id}」吗？已分配该角色的成员将失去对应权限。`,
                        run: () => api.del(`/rbac/roles/${encodeURIComponent(row.id)}`)
                      })}>删除</Button>
                    </>
                  ) : null}
                </>
              )}
            />
          )}
        </Card>
      ) : null}

      {tab === 'users' ? (
        <Card title="成员" extra={canWrite ? (
          <Button variant="primary" icon="plus" onClick={() => setUserEditor({
            user: null,
            form: { username: '', display_name: '', password: '', enabled: true, roles: [] }
          })}>添加成员</Button>
        ) : null}>
          {users.error && !users.loading ? <ErrorState error={users.error} onRetry={users.reload} /> : (
            <Table
              columns={[
                { key: 'username', label: '成员', ellipsis: true, render: row => (
                  <span>
                    <strong>{row.username}</strong>
                    <span className="muted small ellipsis" title={row.display_name || undefined}
                      style={{ display: 'block', maxWidth: 260 }}>{row.display_name || '—'}</span>
                  </span>
                ) },
                { key: 'roles', label: '角色', render: row => (
                  Array.isArray(row.roles) && row.roles.length ? (
                    <span style={{ display: 'flex', gap: 4, flexWrap: 'wrap' }}>
                      {row.roles.slice(0, 6).map(id => (
                        <Tag key={id} tone="brand">
                          <span className="ellipsis" title={roleNames.get(id) || id}
                            style={{ display: 'inline-block', maxWidth: 140, verticalAlign: 'bottom' }}>
                            {roleNames.get(id) || id}
                          </span>
                        </Tag>
                      ))}
                      {row.roles.length > 6
                        ? <span className="muted small">+{row.roles.length - 6}</span> : null}
                    </span>
                  ) : <span className="muted">未分配角色</span>
                ) },
                { key: 'enabled', label: '状态', width: 110, render: row => (
                  row.enabled === false ? <Tag>已禁用</Tag> : <Tag tone="success" dot>已启用</Tag>
                ) }
              ]}
              rows={userRows} rowKey={row => row.id} loading={users.loading}
              emptyTitle="暂无成员" emptyDescription="添加成员后，可为其分配角色与资源。"
              actions={row => (
                <>
                  <Button variant="text" size="sm"
                    onClick={() => setDetail({ title: `成员详情 · ${row.username}`, data: row })}>详情</Button>
                  {canWrite ? (
                    <>
                      <Button variant="text" size="sm" loading={busy === `user:${row.id}`}
                        onClick={() => (row.enabled === false
                          ? toggleUserEnabled(row)
                          : setConfirm({
                            title: '禁用成员', confirmLabel: '禁用',
                            successText: '成员已禁用', errorText: '禁用失败',
                            message: `确定禁用成员「${row.username}」吗？禁用后该成员将无法登录，其角色与授权保留，可随时重新启用。`,
                            run: () => api.put(`/rbac/users/${encodeURIComponent(row.id)}`, {
                              display_name: row.display_name || '',
                              enabled: false,
                              roles: row.roles || []
                            })
                          }))}>
                        {row.enabled === false ? '启用' : '禁用'}
                      </Button>
                      <Button variant="text" size="sm" onClick={() => setUserEditor({
                        user: row,
                        form: {
                          username: row.username || '', display_name: row.display_name || '',
                          password: '', enabled: row.enabled !== false,
                          roles: Array.isArray(row.roles) ? [...row.roles] : []
                        }
                      })}>编辑 / 分配角色</Button>
                      <Button variant="text" size="sm" className="danger" onClick={() => setConfirm({
                        title: '删除成员', confirmLabel: '删除成员',
                        message: `确定删除成员「${row.username}」吗？此操作不可恢复。`,
                        run: () => api.del(`/rbac/users/${encodeURIComponent(row.id)}`)
                      })}>删除</Button>
                    </>
                  ) : null}
                </>
              )}
            />
          )}
        </Card>
      ) : null}

      {tab === 'assignments' ? (
        <Card title="资源授权（数据范围）" extra={canWrite ? (
          <Button variant="primary" icon="plus" onClick={() => setGrantOpen(true)}>添加授权</Button>
        ) : null}>
          {assignments.error && !assignments.loading ? (
            <ErrorState error={assignments.error} onRetry={assignments.reload} />
          ) : (
            <Table
              columns={[
                { key: 'resourceType', label: '资源类型', width: 150,
                  render: row => <Tag>{resourceTypeLabel(row.resourceType || row.resource_type)}</Tag> },
                { key: 'resourceId', label: '资源', ellipsis: true,
                  render: row => row.resourceLabel || row.resourceId || row.resource_id || '—' },
                { key: 'userId', label: '成员', width: 200,
                  render: row => userNames.get(row.userId || row.user_id) || row.userId || row.user_id || '—' },
                { key: 'createdAt', label: '授权时间', width: 170,
                  render: row => formatTime(row.createdAt || row.created_at) }
              ]}
              rows={assignmentRows} rowKey={row => row.id} loading={assignments.loading}
              emptyTitle="暂无资源授权"
              emptyDescription="数据范围为「已分配数据」的成员，只能看到在此授权给他的资源。"
              actions={row => (
                <>
                  <Button variant="text" size="sm"
                    onClick={() => setDetail({ title: '授权详情', data: row })}>详情</Button>
                  {canWrite ? (
                    <Button variant="text" size="sm" className="danger" onClick={() => setConfirm({
                      title: '移除授权', confirmLabel: '移除授权',
                      successText: '授权已移除', errorText: '移除授权失败',
                      message: `确定移除该授权吗？成员将失去对该资源的访问（资源本身不会被删除）。${resourceTypeLabel(row.resourceType || row.resource_type)} · ${row.resourceLabel || row.resourceId || row.resource_id || ''}`,
                      run: () => api.del(`/rbac/resource-assignments/${encodeURIComponent(row.id)}`)
                    })}>移除</Button>
                  ) : null}
                </>
              )}
            />
          )}
        </Card>
      ) : null}

      {roleEditor ? (
        <RoleEditor editor={roleEditor} permissionOptions={permissionOptions} scopeOptions={scopeOptions}
          onClose={() => setRoleEditor(null)}
          onSaved={() => { setRoleEditor(null); roles.reload(); metadata.reload(); }} />
      ) : null}
      {userEditor ? (
        <UserEditor editor={userEditor} roleRows={roleRows}
          onClose={() => setUserEditor(null)}
          onSaved={() => { setUserEditor(null); users.reload(); }} />
      ) : null}
      {grantOpen ? (
        <ResourceGrant userRows={userRows} onClose={() => setGrantOpen(false)}
          onSaved={() => { setGrantOpen(false); assignments.reload(); }} />
      ) : null}

      <Drawer open={Boolean(detail)} wide title={detail?.title || '详情'} onClose={() => setDetail(null)}>
        {detail ? <JsonView value={detail.data} /> : null}
      </Drawer>

      <Confirm open={Boolean(confirm)} danger title={confirm?.title} message={confirm?.message}
        confirmLabel={confirm?.confirmLabel || '删除'} loading={busy === 'confirm'}
        onCancel={() => setConfirm(null)} onConfirm={runConfirm} />
    </div>
  );
}

function RoleEditor({ editor, permissionOptions, scopeOptions, onClose, onSaved }) {
  const toast = useToast();
  const [form, setForm] = useState(editor.form);
  const [permissions, setPermissions] = useState(editor.permissions);
  const [error, setError] = useState('');
  const [saving, setSaving] = useState(false);
  const [touched, setTouched] = useState(false);
  const save = async () => {
    setTouched(true);
    if (!form.name.trim() || !form.scope) {
      requestAnimationFrame(() =>
        document.querySelector('[aria-invalid="true"]')?.focus?.());
      return;
    }
    setSaving(true); setError('');
    try {
      const payload = {
        name: form.name.trim(), description: form.description || '',
        scope: form.scope || '', permissions
      };
      if (editor.role?.id) await api.put(`/rbac/roles/${encodeURIComponent(editor.role.id)}`, payload);
      else await api.post('/rbac/roles', payload);
      toast.success('角色已保存');
      onSaved();
    } catch (err) { setError(errorMessage(err, '保存失败')); }
    finally { setSaving(false); }
  };
  return (
    <Drawer open wide title={editor.role ? '编辑角色' : '新建角色'} onClose={onClose}
      footer={(
        <>
          <Button onClick={onClose} disabled={saving}>取消</Button>
          <Button variant="primary" loading={saving} onClick={save}>保存</Button>
        </>
      )}>
      {error ? <Alert tone="error">{error}</Alert> : null}
      <Field label="角色名称" required
        error={touched && !form.name.trim() ? '角色名称为必填项。' : undefined}>
        <Input value={form.name}
          invalid={Boolean(touched && !form.name.trim())}
          onBlur={() => setTouched(true)}
          onChange={e => setForm(f => ({ ...f, name: e.target.value }))} />
      </Field>
      <Field label="描述">
        <Input value={form.description} onChange={e => setForm(f => ({ ...f, description: e.target.value }))} />
      </Field>
      <Field label="数据范围" required
        error={touched && !form.scope ? '请选择数据范围（不能为空）。' : undefined}
        hint="全部数据：可见全部；已分配数据：仅资源授权的资源；仅本人数据：仅自己创建的资源。">
        <Select value={form.scope} placeholder="请选择数据范围" options={scopeOptions}
          invalid={Boolean(touched && !form.scope)}
          onChange={e => setForm(f => ({ ...f, scope: e.target.value }))} />
      </Field>
      <Field label={`权限键（已选 ${permissions.length} / ${permissionOptions.length}）`}>
        <PermissionPicker value={permissions} options={permissionOptions} onChange={setPermissions} />
      </Field>
    </Drawer>
  );
}

function UserEditor({ editor, roleRows, onClose, onSaved }) {
  const toast = useToast();
  const [form, setForm] = useState(editor.form);
  const [error, setError] = useState('');
  const [saving, setSaving] = useState(false);
  const [touched, setTouched] = useState(false);
  const isEdit = Boolean(editor.user);
  const usernameError = !isEdit && !form.username.trim() ? '用户名为必填项。' : '';
  const passwordError = (!isEdit && form.password.length < 8)
    || (isEdit && form.password && form.password.length < 8)
    ? '密码至少 8 位。' : '';
  const toggleRole = (id, checked) => setForm(f => ({
    ...f, roles: checked ? [...new Set([...f.roles, id])] : f.roles.filter(r => r !== id)
  }));
  const save = async () => {
    setTouched(true);
    if (usernameError || passwordError) {
      requestAnimationFrame(() =>
        document.querySelector('[aria-invalid="true"]')?.focus?.());
      return;
    }
    setSaving(true); setError('');
    try {
      const payload = {
        display_name: form.display_name || '',
        enabled: form.enabled !== false,
        roles: form.roles || []
      };
      if (isEdit) {
        if (form.password) payload.password = form.password;
        await api.put(`/rbac/users/${encodeURIComponent(editor.user.id)}`, payload);
      } else {
        await api.post('/rbac/users', { ...payload, username: form.username.trim(), password: form.password });
      }
      toast.success('成员已保存');
      onSaved();
    } catch (err) { setError(errorMessage(err, '保存失败')); }
    finally { setSaving(false); }
  };
  return (
    <Drawer open wide title={isEdit ? '编辑成员 / 分配角色' : '添加成员'} onClose={onClose}
      footer={(
        <>
          <Button onClick={onClose} disabled={saving}>取消</Button>
          <Button variant="primary" loading={saving} onClick={save}>保存</Button>
        </>
      )}>
      {error ? <Alert tone="error">{error}</Alert> : null}
      <div className="form-grid">
        <Field label="用户名" required
          error={touched ? usernameError || undefined : undefined}>
          <Input value={form.username} disabled={isEdit}
            invalid={Boolean(touched && usernameError)}
            onBlur={() => setTouched(true)}
            onChange={e => setForm(f => ({ ...f, username: e.target.value }))} />
        </Field>
        <Field label="显示名">
          <Input value={form.display_name}
            onChange={e => setForm(f => ({ ...f, display_name: e.target.value }))} />
        </Field>
      </div>
      <Field label={isEdit ? '重置密码（留空不改）' : '初始密码'} required={!isEdit}
        hint="至少 8 位。" error={touched ? passwordError || undefined : undefined}>
        <Input type="password" autoComplete="new-password" value={form.password}
          invalid={Boolean(touched && passwordError)}
          onBlur={() => setTouched(true)}
          onChange={e => setForm(f => ({ ...f, password: e.target.value }))} />
      </Field>
      <Field label="启用状态">
        <Switch checked={form.enabled} ariaLabel="成员启用状态"
          label={form.enabled ? '已启用' : '已禁用'}
          onChange={v => setForm(f => ({ ...f, enabled: v }))} />
      </Field>
      <Field label={`分配角色（已选 ${form.roles.length} 个）`}>
        {roleRows.length ? (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
            {roleRows.map(role => (
              <Checkbox key={role.id} checked={form.roles.includes(role.id)}
                onChange={checked => toggleRole(role.id, checked)}
                label={(
                  <span>
                    <strong className="small">{role.name || role.id}</strong>
                    {role.scope ? <> <Tag tone="info">{SCOPE_LABELS[role.scope] || role.scope}</Tag></> : null}
                    {role.description ? (
                      <span className="muted small ellipsis" title={role.description}
                        style={{ display: 'block', maxWidth: 520 }}>
                        {role.description}
                      </span>
                    ) : null}
                  </span>
                )} />
            ))}
          </div>
        ) : <p className="muted small">暂无可选角色，请先在「角色」页签新建。</p>}
      </Field>
    </Drawer>
  );
}

function ResourceGrant({ userRows, onClose, onSaved }) {
  const toast = useToast();
  const [userId, setUserId] = useState('');
  const [type, setType] = useState(RESOURCE_TYPES[0][0]);
  const [keyword, setKeyword] = useState('');
  const [applied, setApplied] = useState('');
  const [offset, setOffset] = useState(0);
  const [picked, setPicked] = useState(new Map()); // id -> label
  const [manualIds, setManualIds] = useState('');
  const [error, setError] = useState('');
  const [saving, setSaving] = useState(false);
  const [touched, setTouched] = useState(false);

  const resources = useLoader(
    () => api.get('/rbac/resources', { type, q: applied || undefined, limit: 20, offset }),
    [type, applied, offset]
  );
  const rows = Array.isArray(resources.data?.resources) ? resources.data.resources : [];
  const total = Number(resources.data?.total ?? rows.length) || 0;

  const togglePicked = (item, checked) => setPicked(prev => {
    const next = new Map(prev);
    if (checked) next.set(item.id, item.label || item.id);
    else next.delete(item.id);
    return next;
  });

  const manualList = manualIds.split(/[\s,，;；]+/).filter(Boolean);
  const pickedCount = new Set([...picked.keys(), ...manualList]).size;
  const userError = !userId ? '请选择成员。' : '';
  const resourcesError = !pickedCount || pickedCount > 100
    ? '请选择或填写 1–100 个资源。' : '';

  const save = async () => {
    setTouched(true);
    if (userError || resourcesError) {
      requestAnimationFrame(() =>
        document.querySelector('[aria-invalid="true"]')?.focus?.());
      return;
    }
    const ids = [...new Set([...picked.keys(), ...manualList])];
    setSaving(true); setError('');
    try {
      await api.post('/rbac/resource-assignments', {
        user_id: userId, resource_type: type, resource_ids: ids
      });
      toast.success('授权已保存');
      onSaved();
    } catch (err) { setError(errorMessage(err, '授权失败')); }
    finally { setSaving(false); }
  };

  return (
    <Drawer open wide title="添加资源授权" onClose={onClose}
      footer={(
        <>
          <Button onClick={onClose} disabled={saving}>取消</Button>
          <Button variant="primary" loading={saving} onClick={save}>保存授权</Button>
        </>
      )}>
      {error ? <Alert tone="error">{error}</Alert> : null}
      <Field label="成员" required error={touched ? userError || undefined : undefined}>
        <Select value={userId} placeholder="请选择成员"
          invalid={Boolean(touched && userError)}
          options={userRows.map(u => ({ value: u.id, label: u.display_name || u.username || u.id }))}
          onChange={e => setUserId(e.target.value)} />
      </Field>
      <Field label="资源类型">
        <Select value={type} options={RESOURCE_TYPES.map(([value, label]) => ({ value, label }))}
          onChange={e => { setType(e.target.value); setPicked(new Map()); setOffset(0); }} />
      </Field>
      <Field label="搜索资源">
        <Toolbar>
          <SearchInput value={keyword} placeholder="按名称或 ID 搜索…" onChange={setKeyword}
            onSubmit={v => { setApplied(v.trim()); setOffset(0); }} />
          <Button icon="search" onClick={() => { setApplied(keyword.trim()); setOffset(0); }}>搜索</Button>
        </Toolbar>
      </Field>
      {resources.error && !resources.loading ? (
        <ErrorState error={resources.error} onRetry={resources.reload} />
      ) : resources.loading && !resources.data ? <SkeletonRows rows={5} /> : (
        <>
          <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
            {rows.map(item => (
              <Checkbox key={item.id} checked={picked.has(item.id)}
                onChange={checked => togglePicked(item, checked)}
                label={(
                  <span>
                    <span className="ellipsis" title={item.label || item.id}
                      style={{ display: 'inline-block', maxWidth: 360, verticalAlign: 'bottom' }}>
                      {item.label || item.id}
                    </span>
                    {' '}<span className="muted small mono">{item.id}</span>
                  </span>
                )} />
            ))}
            {!rows.length ? <p className="muted small">没有可选资源，可在下方手动填写资源 ID。</p> : null}
          </div>
          <Toolbar>
            <span className="muted small">已选 {picked.size} 个 · 共 {total} 个</span>
            <Toolbar.Spacer />
            <Button size="sm" disabled={offset === 0 || resources.loading}
              onClick={() => setOffset(o => Math.max(0, o - 20))}>上一页</Button>
            <Button size="sm" disabled={!resources.data?.has_more || resources.loading}
              onClick={() => setOffset(o => o + 20)}>下一页</Button>
          </Toolbar>
        </>
      )}
      {picked.size ? (
        <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap', margin: '10px 0' }}>
          {[...picked.entries()].map(([id, label]) => (
            <Tag key={id} tone="brand">
              <span className="ellipsis" title={label}
                style={{ display: 'inline-block', maxWidth: 180, verticalAlign: 'bottom' }}>
                {label}
              </span>
              <button type="button" aria-label={`移除 ${label}`}
                style={{ border: 0, background: 'none', cursor: 'pointer', color: 'inherit', padding: 0 }}
                onClick={() => togglePicked({ id }, false)}>×</button>
            </Tag>
          ))}
        </div>
      ) : null}
      <Field label="手动填写资源 ID"
        error={touched ? resourcesError || undefined : undefined}
        hint="多个 ID 用逗号、空格或分号分隔，与上方勾选合并提交（共 1–100 个）。">
        <Textarea rows={2} value={manualIds} onChange={e => setManualIds(e.target.value)} />
      </Field>
    </Drawer>
  );
}
