import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { api, errorMessage } from '../../lib/http.js';
import { useAuth } from '../../lib/auth.jsx';
import {
  Alert, Button, Card, Checkbox, Confirm, Drawer, ErrorState, Field, Input,
  PageHeader, SearchInput, Select, SkeletonRows, Switch, Table, Tag, Textarea,
  Toolbar, useToast
} from '../../components/ui.jsx';
import '../pages-b.css';

/**
 * 角色管理（Agent 角色，非平台 RBAC）：列表 / 编辑器 / 删除，以 name 为键。
 * 编辑器含工具勾选（/config/tools）、工作流绑定与平台权限键勾选（70 键全集，
 * 盘点 §1.4）；权限键仅在被修改时随保存提交 permissions 字段（该字段后端
 * 是否接收未在盘点中确认，平台权限的正式分配在「平台权限」页）。
 */

const DEFAULT_ROLE_NAME = '默认';

/** 权限键全集（盘点 §1.4：src 判断 61 + fixtures 只读 9 = 70）。 */
export const PERMISSION_KEYS = [
  'agent:execute',
  'agents:read', 'agents:write', 'agents:delete',
  'assessments:read', 'assessments:write', 'assessments:delete',
  'asset:read', 'asset:write', 'asset:delete',
  'attackchain:read', 'attackchain:write',
  'audit:read', 'auth:self',
  'c2:read', 'c2:write', 'c2:delete',
  'chat:read', 'chat:write', 'chat:delete',
  'config:read', 'config:write',
  'dashboard:read',
  'files:read', 'files:write', 'files:delete',
  'fofa:execute',
  'hitl:read', 'hitl:write',
  'knowledge:read', 'knowledge:write', 'knowledge:delete',
  'mcp:read', 'mcp:write',
  'monitor:read', 'monitor:write', 'monitor:delete',
  'notification:read', 'openapi:read',
  'plugins:read', 'plugins:use', 'plugins:manage',
  'project:read', 'project:write', 'project:delete',
  'rbac:read', 'rbac:write',
  'roles:read', 'roles:write', 'roles:delete',
  'skills:read', 'skills:write', 'skills:delete',
  'storage:read', 'storage:write',
  'tasks:read', 'tasks:write', 'tasks:delete',
  'update:read', 'update:apply',
  'vulnerability:read', 'vulnerability:write', 'vulnerability:delete',
  'webshell:read', 'webshell:write', 'webshell:delete',
  'workflow:read', 'workflow:write', 'workflow:execute', 'workflow:delete'
];

const MODULE_LABELS = {
  agent: '智能体执行', agents: '智能体', assessments: '深度测评', asset: '资产',
  attackchain: '攻击链', audit: '审计', auth: '账号', c2: 'C2', chat: '对话',
  config: '配置', dashboard: '仪表盘', files: '文件', fofa: '信息收集',
  hitl: '人机协同', knowledge: '知识', mcp: 'MCP', monitor: '监控',
  notification: '通知', openapi: 'API 文档', plugins: '能力平台', project: '项目',
  rbac: '平台权限', roles: '角色', skills: '技能', storage: '存储', tasks: '任务',
  update: '更新', vulnerability: '漏洞', webshell: 'WebShell', workflow: '工作流'
};
const ACTION_LABELS = {
  read: '查看', write: '编辑', delete: '删除', execute: '执行',
  use: '使用', manage: '管理', apply: '应用', self: '本人'
};

export function PermissionPicker({ value, options, onChange, disabled }) {
  const [keyword, setKeyword] = useState('');
  const groups = useMemo(() => {
    const needle = keyword.trim().toLowerCase();
    const map = new Map();
    for (const key of options) {
      const mod = key.split(':')[0];
      const action = ACTION_LABELS[key.split(':')[1]] || key.split(':')[1];
      if (needle && !key.toLowerCase().includes(needle)
        && !(MODULE_LABELS[mod] || mod).includes(needle)
        && !action.includes(needle)) continue;
      if (!map.has(mod)) map.set(mod, []);
      map.get(mod).push(key);
    }
    return [...map.entries()];
  }, [options, keyword]);
  const toggle = (key, checked) => {
    const next = new Set(value);
    if (checked) next.add(key); else next.delete(key);
    onChange([...next]);
  };
  const visibleCount = groups.reduce((sum, [, keys]) => sum + keys.length, 0);
  return (
    <div>
      <Toolbar>
        <SearchInput value={keyword} placeholder="搜索权限键 / 模块 / 动作…"
          ariaLabel="搜索权限键" onChange={setKeyword} />
        <span className="muted small">
          已选 {value.length} / {options.length}
          {keyword.trim() ? ` · 匹配 ${visibleCount} 个` : ''}
        </span>
      </Toolbar>
      <div style={{
        maxHeight: 340, overflow: 'auto',
        borderRadius: 'var(--radius-lg)', padding: '16px 18px', background: 'var(--surface-2)'
      }}>
        {groups.length ? groups.map(([mod, keys]) => {
          const allKeys = options.filter(k => k.split(':')[0] === mod);
          const selectedInGroup = allKeys.filter(k => value.includes(k)).length;
          return (
            <div key={mod} style={{ marginBottom: 14 }}>
              <div className="muted small" style={{ fontWeight: 600, marginBottom: 4 }}>
                {MODULE_LABELS[mod] || mod}
                <span style={{ fontWeight: 400 }}>
                  {' '}（已选 {selectedInGroup}/{allKeys.length}）
                </span>
              </div>
              <div style={{ display: 'flex', flexWrap: 'wrap', gap: '6px 14px' }}>
                {keys.map(key => (
                  <Checkbox key={key} checked={value.includes(key)} disabled={disabled}
                    onChange={checked => toggle(key, checked)}
                    label={(
                      <span title={key}>
                        {ACTION_LABELS[key.split(':')[1]] || key.split(':')[1]}
                        <span className="muted mono small"> {key}</span>
                      </span>
                    )} />
                ))}
              </div>
            </div>
          );
        }) : <p className="muted small">没有匹配的权限键，换个关键词试试。</p>}
      </div>
    </div>
  );
}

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

const toolKeyOf = tool => (tool?.is_external && tool?.external_mcp
  ? `${tool.external_mcp}::${tool.name}` : tool?.name || '');

export default function RolesManagementPage() {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const canWrite = hasPermission('roles:write');
  const canDelete = hasPermission('roles:delete');
  const [keyword, setKeyword] = useState('');
  const [editor, setEditor] = useState(null); // {role|null}
  const [confirmDelete, setConfirmDelete] = useState(null);
  const [deleting, setDeleting] = useState(false);

  const list = useLoader(() => api.get('/roles'), []);
  const allRows = useMemo(() => {
    const roles = Array.isArray(list.data?.roles) ? [...list.data.roles] : [];
    roles.sort((a, b) => {
      if (a?.name === DEFAULT_ROLE_NAME && b?.name !== DEFAULT_ROLE_NAME) return -1;
      if (b?.name === DEFAULT_ROLE_NAME && a?.name !== DEFAULT_ROLE_NAME) return 1;
      return String(a?.name || '').localeCompare(String(b?.name || ''), 'zh-CN');
    });
    return roles;
  }, [list.data]);
  const rows = useMemo(() => {
    const needle = keyword.trim().toLowerCase();
    if (!needle) return allRows;
    return allRows.filter(role => [role.name, role.description, role.workflow_id]
      .some(v => String(v || '').toLowerCase().includes(needle)));
  }, [allRows, keyword]);

  return (
    <div className="pgb pgb-roles">
      <PageHeader title="角色管理"
        description="Agent 角色决定对话时可用的工具、工作流与提示词；平台账号权限请在「平台权限」页分配。"
        actions={(
          <>
            <Button icon="refresh" loading={list.loading} onClick={list.reload}>刷新</Button>
            {canWrite ? (
              <Button variant="primary" icon="plus" onClick={() => setEditor({ role: null })}>新建角色</Button>
            ) : null}
          </>
        )} />
      <Card title={`角色（${rows.length}）`}>
        <div>
          <Toolbar>
            <SearchInput value={keyword} placeholder="搜索角色…" onChange={setKeyword} />
          </Toolbar>
        </div>
        {list.error && !list.loading ? (
          <ErrorState error={list.error} onRetry={list.reload} />
        ) : (
          <Table
            columns={[
              { key: 'name', label: '角色', ellipsis: true, render: row => (
                <span>
                  <strong>{row.icon ? `${row.icon} ` : ''}{row.name}</strong>
                  {row.name === DEFAULT_ROLE_NAME ? <> <Tag tone="brand">默认角色</Tag></> : null}
                  {row.enabled === false ? <> <Tag>已停用</Tag></> : null}
                  <span className="muted small ellipsis" title={row.description || undefined}
                    style={{ display: 'block', maxWidth: 420 }}>{row.description || '—'}</span>
                </span>
              ) },
              { key: 'tools', label: '可用工具', width: 280, render: row => {
                if (row.name === DEFAULT_ROLE_NAME || !Array.isArray(row.tools) || !row.tools.length) {
                  return <span className="muted">全部工具（不限制）</span>;
                }
                return (
                  <span style={{ display: 'flex', gap: 4, flexWrap: 'wrap' }}>
                    {row.tools.slice(0, 4).map(tool => (
                      <Tag key={tool}>
                        <span className="ellipsis" title={tool}
                          style={{ display: 'inline-block', maxWidth: 120, verticalAlign: 'bottom' }}>
                          {tool}
                        </span>
                      </Tag>
                    ))}
                    {row.tools.length > 4 ? <span className="muted small">+{row.tools.length - 4}</span> : null}
                  </span>
                );
              } },
              { key: 'workflow_id', label: '绑定工作流', width: 200, render: row => (
                row.workflow_id ? (
                  <span>{row.workflow_id}
                    {row.workflow_policy === 'off' ? <> <Tag>手动触发</Tag></> : null}
                  </span>
                ) : '—'
              ) },
              { key: 'permissions', label: '权限键', width: 100,
                render: row => (Array.isArray(row.permissions) ? `${row.permissions.length} 个` : '—') }
            ]}
            rows={rows} rowKey={row => row.name} loading={list.loading}
            emptyTitle={keyword ? '没有匹配的角色' : '暂无角色'}
            emptyDescription={canWrite ? '新建角色后，可为其勾选工具与工作流。' : '当前账号只能查看。'}
            actions={row => (
              <>
                {canWrite ? (
                  <Button variant="text" size="sm" onClick={() => setEditor({ role: row })}>编辑</Button>
                ) : <span className="faint">只读</span>}
                {canDelete && row.name !== DEFAULT_ROLE_NAME ? (
                  <Button variant="text" size="sm" className="danger"
                    onClick={() => setConfirmDelete(row)}>删除</Button>
                ) : null}
              </>
            )}
          />
        )}
      </Card>

      {editor ? (
        <RoleEditor role={editor.role} onClose={() => setEditor(null)}
          onSaved={() => { setEditor(null); list.reload(); }} />
      ) : null}

      <Confirm open={Boolean(confirmDelete)} danger title="删除角色"
        message={`确定删除角色「${confirmDelete?.name || ''}」吗？绑定该角色的智能体将解除关联，此操作不可恢复。`}
        confirmLabel="删除" loading={deleting}
        onCancel={() => setConfirmDelete(null)}
        onConfirm={async () => {
          setDeleting(true);
          try {
            await api.del(`/roles/${encodeURIComponent(confirmDelete.name)}`);
            toast.success('已删除');
            setConfirmDelete(null);
            list.reload();
          } catch (err) { toast.error(errorMessage(err, '删除失败')); }
          finally { setDeleting(false); }
        }} />
    </div>
  );
}

function RoleEditor({ role, onClose, onSaved }) {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const canReadTools = hasPermission('mcp:read') || hasPermission('config:read');
  const canReadWorkflows = hasPermission('workflow:read');
  const isDefault = role?.name === DEFAULT_ROLE_NAME;
  const isEdit = Boolean(role);

  const [form, setForm] = useState({
    name: role?.name || '', icon: role?.icon || '', description: role?.description || '',
    user_prompt: role?.user_prompt || '', workflow_id: role?.workflow_id || '',
    workflow_policy: role?.workflow_policy || 'auto',
    enabled: role ? role.enabled !== false : true
  });
  const [selectedTools, setSelectedTools] = useState(
    Array.isArray(role?.tools) ? [...new Set(role.tools.filter(Boolean))] : []);
  const [manualTools, setManualTools] = useState(
    Array.isArray(role?.tools) ? role.tools.join(', ') : '');
  const initialPermissions = useMemo(
    () => (Array.isArray(role?.permissions) ? [...role.permissions] : []), [role]);
  const [permissions, setPermissions] = useState(initialPermissions);
  const [error, setError] = useState('');
  const [saving, setSaving] = useState(false);

  const [toolSearch, setToolSearch] = useState('');
  const [toolPage, setToolPage] = useState(1);
  const tools = useLoader(
    () => (canReadTools && !isDefault
      ? api.get('/config/tools', { page: toolPage, page_size: 20, search: toolSearch.trim() || undefined })
      : Promise.resolve(null)),
    [canReadTools, isDefault, toolPage, toolSearch]
  );
  const toolList = Array.isArray(tools.data?.tools) ? tools.data.tools : [];
  const toolTotal = Number(tools.data?.total || 0);

  const workflows = useLoader(
    () => (canReadWorkflows ? api.get('/workflows', { includeDisabled: 'true' }) : Promise.resolve(null)),
    [canReadWorkflows]
  );
  const workflowOptions = useMemo(() => {
    const opts = (Array.isArray(workflows.data?.workflows) ? workflows.data.workflows : [])
      .map(wf => ({ value: wf.id, label: wf.name ? `${wf.name}（${wf.id}）` : wf.id }));
    if (form.workflow_id && !opts.some(o => o.value === form.workflow_id)) {
      opts.unshift({ value: form.workflow_id, label: form.workflow_id });
    }
    return opts;
  }, [workflows.data, form.workflow_id]);

  const toggleTool = (key, checked) => setSelectedTools(prev => (
    checked ? [...new Set([...prev, key])] : prev.filter(k => k !== key)));

  const [touched, setTouched] = useState(false);
  const save = async () => {
    setTouched(true);
    if (!form.name.trim()) {
      requestAnimationFrame(() =>
        document.querySelector('[aria-invalid="true"]')?.focus?.());
      return;
    }
    setSaving(true); setError('');
    try {
      const payload = {
        name: isDefault ? DEFAULT_ROLE_NAME : form.name.trim(),
        description: form.description.trim(),
        user_prompt: form.user_prompt,
        icon: form.icon.trim(),
        tools: isDefault ? []
          : canReadTools ? selectedTools
            : [...new Set(manualTools.split(',').map(s => s.trim()).filter(Boolean))],
        enabled: Boolean(form.enabled)
      };
      const workflowId = form.workflow_id.trim();
      if (workflowId) {
        payload.workflow_id = workflowId;
        payload.workflow_policy = form.workflow_policy || 'auto';
        if (role?.workflow_id === workflowId && role?.workflow_version) {
          payload.workflow_version = role.workflow_version;
        }
      }
      const permissionsChanged = JSON.stringify([...permissions].sort())
        !== JSON.stringify([...initialPermissions].sort());
      if (permissionsChanged) payload.permissions = permissions;
      if (isEdit) await api.put(`/roles/${encodeURIComponent(role.name)}`, payload);
      else await api.post('/roles', payload);
      toast.success('角色已保存');
      onSaved();
    } catch (err) { setError(errorMessage(err, '保存失败')); }
    finally { setSaving(false); }
  };

  const set = patch => setForm(f => ({ ...f, ...patch }));

  return (
    <Drawer open wide title={isEdit ? `编辑角色 · ${role.name}` : '新建角色'} onClose={onClose}
      footer={(
        <>
          <Button onClick={onClose} disabled={saving}>取消</Button>
          <Button variant="primary" loading={saving} onClick={save}>保存</Button>
        </>
      )}>
      {error ? <Alert tone="error">{error}</Alert> : null}
      <div className="form-grid">
        <Field label="角色名称" required
          error={touched && !form.name.trim() ? '角色名称为必填项。' : undefined}>
          <Input value={form.name} disabled={isDefault}
            invalid={Boolean(touched && !form.name.trim())}
            onBlur={() => setTouched(true)}
            onChange={e => set({ name: e.target.value })} />
        </Field>
        <Field label="图标" hint="单个 emoji 或短文本，可留空。">
          <Input value={form.icon} placeholder="例如：🔍"
            onChange={e => set({ icon: e.target.value })} />
        </Field>
      </div>
      <Field label="描述">
        <Input value={form.description} placeholder="该角色的用途说明"
          onChange={e => set({ description: e.target.value })} />
      </Field>
      <Field label="角色提示词" hint="注入对话的角色设定，可留空。">
        <Textarea rows={5} value={form.user_prompt}
          onChange={e => set({ user_prompt: e.target.value })} />
      </Field>
      <div className="form-grid">
        <Field label="绑定工作流">
          {canReadWorkflows ? (
            <Select value={form.workflow_id} placeholder="不绑定工作流" options={workflowOptions}
              onChange={e => set({ workflow_id: e.target.value })} />
          ) : (
            <Input value={form.workflow_id} placeholder="工作流 ID（无查看权限，手动填写）"
              onChange={e => set({ workflow_id: e.target.value })} />
          )}
        </Field>
        <Field label="工作流触发策略">
          <Select value={form.workflow_policy} disabled={!form.workflow_id}
            onChange={e => set({ workflow_policy: e.target.value })}
            options={[
              { value: 'auto', label: '自动触发' },
              { value: 'off', label: '手动触发' }
            ]} />
        </Field>
      </div>
      <Field label="启用状态">
        <Switch checked={form.enabled} ariaLabel="角色启用状态"
          label={form.enabled ? '已启用' : '已停用'}
          onChange={v => set({ enabled: v })} />
      </Field>

      <h4 style={{ margin: '20px 0 8px' }}>可用工具</h4>
      {isDefault ? (
        <Alert tone="info">默认角色不限制工具，全部工具可用。</Alert>
      ) : canReadTools ? (
        <div>
          <Toolbar>
            <SearchInput value={toolSearch} placeholder="搜索工具…"
              onChange={v => { setToolSearch(v); setToolPage(1); }} />
            <Tag tone="brand">已选 {selectedTools.length} 个</Tag>
            {selectedTools.length === 0 ? <Tag>未选 = 不限制</Tag> : null}
            <Toolbar.Spacer />
            <Button size="sm" disabled={!toolList.length}
              onClick={() => setSelectedTools(prev => [...new Set([...prev, ...toolList.map(toolKeyOf).filter(Boolean)])])}>
              全选本页
            </Button>
            <Button size="sm" disabled={!toolList.length}
              onClick={() => {
                const pageKeys = new Set(toolList.map(toolKeyOf));
                setSelectedTools(prev => prev.filter(k => !pageKeys.has(k)));
              }}>取消本页</Button>
          </Toolbar>
          {selectedTools.length ? (
            <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap', marginBottom: 10 }}>
              {selectedTools.map(key => (
                <Tag key={key} tone="brand">
                  <span className="ellipsis" title={key}
                    style={{ display: 'inline-block', maxWidth: 180, verticalAlign: 'bottom' }}>
                    {key}
                  </span>
                  <button type="button" aria-label={`移除 ${key}`}
                    style={{ border: 0, background: 'none', cursor: 'pointer', color: 'inherit', padding: 0 }}
                    onClick={() => toggleTool(key, false)}>×</button>
                </Tag>
              ))}
            </div>
          ) : null}
          {tools.error && !tools.loading ? (
            <ErrorState error={tools.error} onRetry={tools.reload} />
          ) : tools.loading && !tools.data ? <SkeletonRows rows={5} /> : (
            <>
              <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                {toolList.map(tool => {
                  const key = toolKeyOf(tool);
                  return (
                    <Checkbox key={key} checked={selectedTools.includes(key)}
                      onChange={checked => toggleTool(key, checked)}
                      label={(
                        <span style={{ minWidth: 0 }}>
                          <strong className="small">{tool.name}</strong>
                          {tool.external_mcp ? <> <Tag tone="info">{tool.external_mcp}</Tag></> : null}
                          {tool.enabled === false ? <> <Tag tone="warning">已停用</Tag></> : null}
                          {tool.description ? (
                            <span className="muted small ellipsis" title={tool.description}
                              style={{ display: 'block', maxWidth: 560 }}>
                              {tool.description}
                            </span>
                          ) : null}
                        </span>
                      )} />
                  );
                })}
                {!toolList.length ? <p className="muted small">没有匹配的工具。</p> : null}
              </div>
              <Toolbar>
                <span className="muted small">共 {toolTotal} 个工具</span>
                <Toolbar.Spacer />
                <Button size="sm" disabled={toolPage <= 1} onClick={() => setToolPage(p => p - 1)}>上一页</Button>
                <span className="small">第 {toolPage} 页</span>
                <Button size="sm" disabled={toolPage * 20 >= toolTotal}
                  onClick={() => setToolPage(p => p + 1)}>下一页</Button>
              </Toolbar>
            </>
          )}
        </div>
      ) : (
        <Field label="可用工具" hint="当前账号无工具清单查看权限，请手动填写工具名，逗号分隔；留空表示不限制。">
          <Textarea rows={3} value={manualTools} placeholder="toolName, mcp::tool"
            onChange={e => setManualTools(e.target.value)} />
        </Field>
      )}

      <h4 style={{ margin: '20px 0 8px' }}>平台权限键（已选 {permissions.length} / {PERMISSION_KEYS.length}）</h4>
      <p className="muted small" style={{ marginBottom: 8 }}>
        全集 70 个权限键。修改后将随保存提交；平台账号的正式权限分配请在「平台权限」页完成。
      </p>
      <PermissionPicker value={permissions} options={PERMISSION_KEYS} onChange={setPermissions} />
    </Drawer>
  );
}
