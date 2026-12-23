import { useCallback, useEffect, useRef, useState } from 'react';
import { api, errorMessage } from '../../lib/http.js';
import { useAuth } from '../../lib/auth.jsx';
import {
  Alert, Button, Card, Confirm, Drawer, Empty, ErrorState, Field, Input,
  JsonView, Select, SkeletonRows, Switch, Table, Tag, Textarea, Toolbar,
  useToast
} from '../../components/ui.jsx';
import { formatNumber } from '../../lib/format.js';

/**
 * 工具防护（tool-guard）：规则暂存编辑，保存时 PUT /tool-guard 带
 * If-Match: <ETag> 乐观锁；冲突（tool_guard_conflict /
 * tool_guard_version_required）提示刷新后重做。
 * 读 scope：有 auth:self 用 GET /rbac/me，否则 GET /auth/validate，
 * 取 permission_scopes['config:write'] 或 scope（all/assigned/own）。
 * 规则形状 {id, name, enabled, pattern, message}；pattern 为正则，
 * 编辑器提供关键词/域名两种生成方式与试跑测试 POST /tool-guard/test。
 */

function escapeLiteral(text) {
  return text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}
function buildPattern(mode, value) {
  const text = String(value || '').trim();
  if (mode === 'regex') return value;
  if (!text) return '';
  if (mode === 'keyword') return `(?i:${escapeLiteral(text)})`;
  if (mode === 'domain') {
    const host = text.replace(/^https?:\/\//i, '').split('/')[0];
    return `(?:^|[\\s"'(=:/@.-])${escapeLiteral(host)}(?:$|[\\s"'):/.?#&=-])`;
  }
  return value;
}
function describePattern(pattern) {
  const text = String(pattern || '');
  const keyword = /^\(\?i:(.*)\)$/.exec(text);
  if (keyword && buildPattern('keyword', keyword[1].replace(/\\(.)/g, '$1')) === text) {
    return { mode: 'keyword', value: keyword[1].replace(/\\(.)/g, '$1') };
  }
  return { mode: 'regex', value: text };
}
function validateRule(rule) {
  if (!String(rule.name || '').trim()) return '请填写规则名称';
  if (!String(rule.pattern || '').trim()) return '请填写匹配内容';
  try {
    // 仅校验正则可编译（后端语义以服务端为准）。
    new RegExp(rule.pattern.replace(/^\(\?i:/, '(?:'));
  } catch {
    return '匹配模式不是合法正则，请检查';
  }
  return null;
}
function newRuleId() {
  return `rule-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
}
function normalizeConfig(raw) {
  if (!raw || typeof raw !== 'object') return { enabled: true, rules: [] };
  return {
    enabled: raw.enabled !== false,
    rules: (Array.isArray(raw.rules) ? raw.rules : []).map(rule => ({
      id: String(rule.id || newRuleId()),
      name: String(rule.name || ''),
      enabled: rule.enabled !== false,
      pattern: String(rule.pattern || ''),
      message: String(rule.message || '')
    }))
  };
}
function writeScopeOf(payload) {
  const scope = payload?.permission_scopes?.['config:write'] || payload?.scope;
  return ['all', 'assigned', 'own'].includes(scope) ? scope : null;
}

export default function ToolGuardPanel() {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const canWrite = hasPermission('config:write');
  const [config, setConfig] = useState(null);
  const [saved, setSaved] = useState(null);
  const [etag, setEtag] = useState('');
  const [writeScope, setWriteScope] = useState(undefined);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState(null);
  const [saving, setSaving] = useState(false);
  const [actionError, setActionError] = useState(null);
  const [editing, setEditing] = useState(null); // {index, rule}
  const [deleteIndex, setDeleteIndex] = useState(-1);
  const seqRef = useRef(0);

  const acceptResponse = useCallback(async response => {
    const nextEtag = response.headers.get('ETag') || response.headers.get('etag') || '';
    const payload = await response.json().catch(() => null);
    const normalized = normalizeConfig(payload?.config || payload);
    setConfig(normalized);
    setSaved(JSON.parse(JSON.stringify(normalized)));
    setEtag(nextEtag);
    return normalized;
  }, []);

  const load = useCallback(async () => {
    const seq = ++seqRef.current;
    setLoading(true);
    setLoadError(null);
    try {
      const accessPath = hasPermission('auth:self') ? '/rbac/me' : '/auth/validate';
      const [response, scope] = await Promise.all([
        api.raw('/tool-guard'),
        canWrite
          ? api.get(accessPath).then(writeScopeOf) // BUG-11: scope 拉取失败显式报错，不伪装无权限
          : Promise.resolve('none')
      ]);
      if (seq !== seqRef.current) return;
      await acceptResponse(response);
      setWriteScope(scope);
      setActionError(null);
    } catch (err) {
      if (seq === seqRef.current) setLoadError(err);
    } finally {
      if (seq === seqRef.current) setLoading(false);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [acceptResponse, canWrite]);

  useEffect(() => { load(); }, [load]);

  const dirty = config && saved
    && JSON.stringify(config) !== JSON.stringify(saved);
  const conflict = ['tool_guard_conflict', 'tool_guard_version_required']
    .includes(actionError?.payload?.code || actionError?.payload?.error?.code);

  const update = patch => setConfig(prev => ({ ...prev, ...patch }));
  const replaceRule = (index, rule) => {
    const rules = [...config.rules];
    rules[index] = rule;
    update({ rules });
  };
  const moveRule = (index, delta) => {
    const target = index + delta;
    if (target < 0 || target >= config.rules.length) return;
    const rules = [...config.rules];
    [rules[index], rules[target]] = [rules[target], rules[index]];
    update({ rules });
  };

  const save = async () => {
    if (!etag) {
      setActionError(new Error('缺少版本标识（ETag），请刷新后重新编辑再保存'));
      return;
    }
    for (const rule of config.rules) {
      const problem = validateRule(rule);
      if (problem) {
        toast.warning(`规则「${rule.name || '未命名'}」：${problem}`);
        return;
      }
    }
    setSaving(true);
    setActionError(null);
    try {
      const response = await api.raw('/tool-guard', {
        method: 'PUT',
        body: {
          enabled: Boolean(config.enabled),
          rules: config.rules.map(rule => ({
            id: rule.id, name: rule.name.trim(), enabled: Boolean(rule.enabled),
            pattern: rule.pattern, message: rule.message
          }))
        },
        headers: { 'If-Match': etag }
      });
      await acceptResponse(response);
      toast.success('工具防护规则已保存并生效');
    } catch (err) {
      setActionError(err);
      toast.error(errorMessage(err, '保存工具防护规则失败'));
    } finally {
      setSaving(false);
    }
  };

  if (loading && !config) {
    return (
      <Card pad>
        <SkeletonRows rows={6} />
      </Card>
    );
  }
  if (loadError && !config) {
    return (
      <Card pad>
        <ErrorState error={loadError} onRetry={load} title="工具防护加载失败" />
      </Card>
    );
  }
  if (!config) return null;

  const enabledCount = config.rules.filter(r => r.enabled).length;
  const scopeText = !canWrite
    ? '当前账号无配置写入权限（config:write），只读展示'
    : writeScope === null
      ? '写入范围未知，保存时以后端校验为准'
      : writeScope === 'all' ? '可修改全部规则'
        : writeScope === 'assigned' ? '仅可修改被分配范围内的规则'
          : writeScope === 'own' ? '仅可修改自己创建的规则' : '';

  return (
    <div className="grid" style={{ alignContent: 'start' }}>
      <Card pad>
        <div style={{
          display: 'flex', gap: 14, alignItems: 'center', flexWrap: 'wrap'
        }}>
          <span style={{ color: config.enabled ? 'var(--success)' : 'var(--text-3)' }}>
            <Tag tone={config.enabled ? 'success' : 'neutral'} dot>
              {config.enabled ? '防护已开启' : '防护已关闭'}
            </Tag>
          </span>
          <div style={{ flex: 1, minWidth: 200 }}>
            <strong>工具调用拦截</strong>
            <div className="muted small">
              命中启用规则的工具调用将被拦截并返回规则提示。{scopeText}
            </div>
          </div>
          <Switch checked={config.enabled} disabled={!canWrite || saving}
            ariaLabel="启用防护" label="启用防护"
            onChange={enabled => update({ enabled })} />
        </div>
        {dirty ? (
          <div style={{ marginTop: 12 }}>
            <Alert tone="warning"
              action={(
                <>
                  <Button size="sm" onClick={() => {
                    setConfig(JSON.parse(JSON.stringify(saved)));
                    setActionError(null);
                  }}>放弃修改</Button>
                  <Button size="sm" variant="primary" loading={saving}
                    disabled={!canWrite} onClick={save}>保存并生效</Button>
                </>
              )}>
              有未保存的修改（启停、规则增删改、排序），保存时将以版本标识校验并发冲突。
            </Alert>
          </div>
        ) : null}
        {actionError ? (
          <div style={{ marginTop: 12 }}>
            <Alert tone="error"
              action={conflict ? (
                <Button size="sm" icon="refresh" onClick={load}>刷新最新规则</Button>
              ) : null}>
              {conflict
                ? '版本冲突：规则已被其他人修改。刷新将丢弃本地未保存修改，请确认后重新编辑。'
                : errorMessage(actionError, '操作失败')}
            </Alert>
          </div>
        ) : null}
      </Card>

      <Card title={`拦截规则（启用 ${formatNumber(enabledCount)} / 共 ${formatNumber(config.rules.length)}）`} pad
        extra={(
          <span style={{ display: 'inline-flex', gap: 8 }}>
            <Button size="sm" icon="refresh" loading={loading} onClick={load}>刷新</Button>
            {canWrite ? (
              <Button size="sm" variant="primary" icon="plus"
                onClick={() => setEditing({
                  index: -1,
                  rule: { id: newRuleId(), name: '', enabled: true, pattern: '', message: '' }
                })}>
                新建规则
              </Button>
            ) : null}
          </span>
        )}>
        {!config.rules.length ? (
          <Empty icon="shield" title="暂无拦截规则"
            description={canWrite
              ? '点击「新建规则」添加第一条拦截规则，保存后生效。'
              : '当前没有配置拦截规则。'}
            action={canWrite ? (
              <Button size="sm" variant="primary" icon="plus"
                onClick={() => setEditing({
                  index: -1,
                  rule: { id: newRuleId(), name: '', enabled: true, pattern: '', message: '' }
                })}>新建规则</Button>
            ) : null} />
        ) : (
          <Table sortable={false} rows={config.rules} rowKey={row => row.id}
            columns={[
              {
                key: 'name', label: '规则', ellipsis: true,
                title: row => `${row.name || '未命名规则'}${row.message ? ` · 拦截提示：${row.message}` : ''}`,
                render: (row, i) => (
                  <span>
                    <strong>{row.name || '未命名规则'}</strong>
                    {saved?.rules[i] && JSON.stringify(saved.rules[i]) !== JSON.stringify(row)
                      ? <Tag tone="warning">未保存</Tag> : null}
                    {row.message ? (
                      <span className="muted small ellipsis" style={{ display: 'block' }}
                        title={row.message}>
                        拦截提示：{row.message}
                      </span>
                    ) : null}
                  </span>
                )
              },
              {
                key: 'pattern', label: '匹配模式', ellipsis: true, title: row => row.pattern,
                render: row => <span className="mono small">{row.pattern}</span>
              },
              {
                key: 'enabled', label: '启用', width: 110,
                render: (row, i) => (
                  <Switch checked={row.enabled} disabled={!canWrite || saving}
                    ariaLabel={`启用规则 ${row.name || '未命名规则'}`}
                    onChange={enabled => replaceRule(i, { ...row, enabled })} />
                )
              }
            ]}
            actions={(row, i) => (
              <>
                <Button variant="text" size="sm" disabled={!canWrite || i === 0}
                  onClick={() => moveRule(i, -1)}>上移</Button>
                <Button variant="text" size="sm"
                  disabled={!canWrite || i === config.rules.length - 1}
                  onClick={() => moveRule(i, 1)}>下移</Button>
                <Button variant="text" size="sm"
                  onClick={() => setEditing({ index: i, rule: { ...row } })}>
                  {canWrite ? '编辑' : '查看'}
                </Button>
                {canWrite ? (
                  <Button variant="text" size="sm" className="danger"
                    onClick={() => setDeleteIndex(i)}>删除</Button>
                ) : null}
              </>
            )} />
        )}
        <Toolbar>
          <span className="muted small">
            规则按顺序匹配；修改先暂存在本页，保存后统一生效。
          </span>
          <Toolbar.Spacer />
          <Button variant="primary" loading={saving}
            disabled={!canWrite || !dirty} onClick={save}>
            保存并生效
          </Button>
        </Toolbar>
      </Card>

      <RuleEditor
        editing={editing} canWrite={canWrite} config={config}
        onClose={() => setEditing(null)}
        onApply={rule => {
          if (editing.index < 0) update({ rules: [...config.rules, rule] });
          else replaceRule(editing.index, rule);
          setEditing(null);
          toast.info('规则已加入暂存列表，点击「保存并生效」后才真正生效');
        }} />
      <Confirm open={deleteIndex >= 0} title="删除规则" danger confirmLabel="删除"
        message={`确定删除规则「${config.rules[deleteIndex]?.name || '未命名规则'}」吗？删除先暂存，保存后生效。`}
        onConfirm={() => {
          update({ rules: config.rules.filter((_, i) => i !== deleteIndex) });
          setDeleteIndex(-1);
        }}
        onCancel={() => setDeleteIndex(-1)} />
    </div>
  );
}

function RuleEditor({ editing, canWrite, config, onClose, onApply }) {
  const toast = useToast();
  const [draft, setDraft] = useState(null);
  const [mode, setMode] = useState('keyword');
  const [content, setContent] = useState('');
  const [testTool, setTestTool] = useState('http_request');
  const [testArgs, setTestArgs] = useState('{}');
  const [testResult, setTestResult] = useState(null);
  const [testing, setTesting] = useState(false);

  useEffect(() => {
    if (!editing) { setDraft(null); return; }
    setDraft({ ...editing.rule });
    const described = describePattern(editing.rule.pattern);
    setMode(described.mode);
    setContent(described.value);
    setTestResult(null);
  }, [editing]);

  if (!editing || !draft) return null;
  const pattern = buildPattern(mode, content);
  const rule = { ...draft, pattern };
  const problem = validateRule(rule);

  const runTest = async () => {
    let args;
    try {
      args = JSON.parse(testArgs || '{}');
    } catch {
      toast.error('试跑参数不是合法 JSON');
      return;
    }
    setTesting(true);
    try {
      const payload = await api.post('/tool-guard/test', {
        config: {
          enabled: true,
          rules: [{ ...rule, enabled: true }]
        },
        toolName: testTool.trim(),
        arguments: args
      });
      setTestResult(payload);
    } catch (err) {
      toast.error(errorMessage(err, '试跑失败'));
    } finally {
      setTesting(false);
    }
  };

  const blocked = testResult?.blocked ?? testResult?.matched ?? testResult?.hit;
  return (
    <Drawer open title={editing.index < 0 ? '新建规则' : canWrite ? '编辑规则' : '查看规则'}
      onClose={onClose}
      footer={(
        <>
          <Button onClick={onClose}>取消</Button>
          {canWrite ? (
            <Button variant="primary" disabled={Boolean(problem)}
              onClick={() => onApply({ ...rule, name: rule.name.trim() })}>
              {editing.index < 0 ? '加入暂存列表' : '更新暂存列表'}
            </Button>
          ) : null}
        </>
      )}>
      <Field label="规则名称" required htmlFor="tg-rule-name"
        error={canWrite && !draft.name.trim() ? '请填写规则名称' : undefined}>
        <Input id="tg-rule-name" value={draft.name} disabled={!canWrite} maxLength={200}
          invalid={canWrite && !draft.name.trim()}
          placeholder="例如：禁止访问内网元数据地址"
          onChange={e => setDraft({ ...draft, name: e.target.value })} />
      </Field>
      <Field label="启用状态">
        <Switch checked={draft.enabled} disabled={!canWrite}
          ariaLabel="启用该规则" label="启用该规则"
          onChange={enabled => setDraft({ ...draft, enabled })} />
      </Field>
      <Field label="匹配方式">
        <Select value={mode} disabled={!canWrite}
          options={[{ value: 'keyword', label: '关键词（不区分大小写）' },
            { value: 'domain', label: '域名' },
            { value: 'regex', label: '自定义正则' }]}
          onChange={e => {
            const nextMode = e.target.value;
            setMode(nextMode);
            if (nextMode === 'regex') setContent(pattern);
          }} />
      </Field>
      <Field label={mode === 'regex' ? '正则模式' : '匹配内容'} required
        error={canWrite && problem && draft.name.trim() ? problem : undefined}
        hint={mode === 'keyword' ? '工具参数中出现该关键词即拦截'
          : mode === 'domain' ? '工具参数中出现该域名即拦截'
            : '直接填写正则表达式，后端按正则匹配工具参数'}>
        {mode === 'regex' ? (
          <Textarea code rows={3} value={content} disabled={!canWrite}
            onChange={e => setContent(e.target.value)} />
        ) : (
          <Input value={content} disabled={!canWrite}
            placeholder={mode === 'domain' ? 'example.com' : '输入关键词'}
            onChange={e => setContent(e.target.value)} />
        )}
      </Field>
      {mode !== 'regex' ? (
        <details style={{ marginBottom: 12 }}>
          <summary className="muted small" style={{ cursor: 'pointer' }}>
            生成的正则模式
          </summary>
          <code className="mono small" style={{ overflowWrap: 'anywhere' }}>{pattern || '—'}</code>
        </details>
      ) : null}
      <Field label="拦截提示（选填）" hint="命中时返回给智能体的说明">
        <Textarea rows={2} value={draft.message} disabled={!canWrite}
          onChange={e => setDraft({ ...draft, message: e.target.value })} />
      </Field>
      {problem && canWrite ? <Alert tone="warning">{problem}</Alert> : null}

      <h4 style={{ margin: '18px 0 8px' }}>试跑测试</h4>
      <p className="muted small" style={{ marginTop: 0 }}>
        用当前规则（强制启用）试跑一次工具调用，确认是否命中拦截；试跑不保存规则。
        当前防护总开关：{config?.enabled ? '开启' : '关闭'}。
      </p>
      <Field label="工具名">
        <Input value={testTool} onChange={e => setTestTool(e.target.value)} />
      </Field>
      <Field label="调用参数（JSON）">
        <Textarea code rows={4} value={testArgs}
          onChange={e => setTestArgs(e.target.value)} />
      </Field>
      <Button icon="play" loading={testing} disabled={Boolean(problem) || !testTool.trim()}
        onClick={runTest}>试跑</Button>
      {testResult ? (
        <div style={{ marginTop: 12 }}>
          <Alert tone={blocked ? 'warning' : 'success'}>
            {blocked ? '命中拦截：该调用将被阻止。' : '未命中：该调用不会被这条规则拦截。'}
            {testResult.message ? ` ${testResult.message}` : ''}
          </Alert>
          <div style={{ marginTop: 8 }}>
            <JsonView value={testResult} maxHeight={220} />
          </div>
        </div>
      ) : null}
    </Drawer>
  );
}
