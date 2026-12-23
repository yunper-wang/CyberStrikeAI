import { useCallback, useEffect, useRef, useState } from 'react';
import { api, errorMessage } from '../../lib/http.js';
import { Alert, Button, Card, ErrorState, SkeletonRows } from '../../components/ui.jsx';

/** 设置页共享小件：数据加载、无权限提示、配置应用、探测结果。 */

export function useLoader(loader, deps = [], { skip = false } = {}) {
  const [state, setState] = useState({ data: null, loading: !skip, error: null });
  const seq = useRef(0);
  const load = useCallback(async () => {
    if (skip) { seq.current += 1; setState({ data: null, loading: false, error: null }); return null; } // BUG-24
    const id = ++seq.current;
    setState(s => ({ ...s, loading: true }));
    try {
      const data = await loader();
      if (id === seq.current) setState({ data, loading: false, error: null });
      return data;
    } catch (error) {
      if (id === seq.current) setState(s => ({ ...s, loading: false, error }));
      return null;
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [...deps, skip]);
  useEffect(() => { load(); }, [load]);
  const setData = useCallback(data => {
    setState(s => ({ ...s, data: typeof data === 'function' ? data(s.data) : data, error: null }));
  }, []);
  return { ...state, reload: load, setData };
}

/* 未保存守卫注册表：各分区把 dirty 状态登记进来，切分区前由 index 统一确认。
   模块级 Set 按组件实例 id 区分，卸载自动注销。 */
const dirtyRegistry = new Map();
let dirtySeq = 0;
export function useDirtyGuard(dirty, label) {
  const idRef = useRef(null);
  if (idRef.current === null) { dirtySeq += 1; idRef.current = dirtySeq; }
  useEffect(() => {
    installSettingsBeforeUnload();
    if (dirty) dirtyRegistry.set(idRef.current, label || '当前分区');
    else dirtyRegistry.delete(idRef.current);
  }, [dirty, label]);
  useEffect(() => () => { dirtyRegistry.delete(idRef.current); }, []);
}
export function settingsDirtyLabels() {
  return [...new Set(dirtyRegistry.values())];
}
// BUG-27 刷新/关闭标签页时拦截未保存修改（只注册一次）
let beforeUnloadInstalled = false;
export function installSettingsBeforeUnload() {
  if (beforeUnloadInstalled || typeof window === 'undefined') return;
  beforeUnloadInstalled = true;
  window.addEventListener('beforeunload', e => {
    if (dirtyRegistry.size) { e.preventDefault(); e.returnValue = ''; }
  });
}

/** 校验失败后聚焦第一个 aria-invalid 控件（Field error 已标红时）。 */
export function focusFirstInvalid() {
  requestAnimationFrame(() => {
    document.querySelector('[aria-invalid="true"]')?.focus?.();
  });
}

export function PermissionGate({ permission, label }) {
  return (
    <Card pad>
      <Alert tone="warning">
        当前账号无 {permission} 权限，无法{label || '查看此分区'}。请联系管理员开通后重试。
      </Alert>
    </Card>
  );
}

export function SectionState({ resource, children, rows = 6 }) {
  if (resource.loading && !resource.data) return <SkeletonRows rows={rows} />;
  if (resource.error && !resource.data) {
    return <ErrorState error={resource.error} onRetry={resource.reload} />;
  }
  return children;
}

/**
 * 保存后应用配置：PUT 已完成时调用 POST /config/apply。
 * 返回 true 表示应用成功；失败时 toast 警告并返回 false（调用方保留重试入口）。
 */
export async function applyConfig(toast, successMessage) {
  try {
    await api.post('/config/apply', {});
    if (successMessage) toast.success(successMessage);
    return true;
  } catch (err) {
    toast.warning(`配置已写入，但应用失败：${errorMessage(err)}。部分改动需要重启后才能生效，可重试应用。`);
    return false;
  }
}

export function ApplyRetry({ pending, busy, onRetry }) {
  if (!pending) return null;
  return (
    <Alert tone="warning" action={(
      <Button size="sm" loading={busy} onClick={onRetry}>重试应用</Button>
    )}>
      配置已写入 config.yaml，但尚未成功应用。
    </Alert>
  );
}

/** 连接探测结果（test-openai / test-embedding / test-vision 等统一形状）。 */
export function ProbeResult({ probe, modelLabel = '模型' }) {
  if (!probe) return null;
  const elapsed = probe.elapsedMs !== undefined && probe.elapsedMs !== null
    ? `（本地计时 ${probe.elapsedMs < 1000 ? `${Math.round(probe.elapsedMs)} 毫秒` : `${(probe.elapsedMs / 1000).toFixed(1)} 秒`}）` : '';
  if (probe.error) {
    return <Alert tone="error">连接测试失败{elapsed}：{errorMessage(probe.error, '连接测试失败')}</Alert>;
  }
  const payload = probe.payload;
  if (!payload) return null;
  if (payload.success === false) {
    return <Alert tone="error">连接失败{elapsed}：{payload.error || '服务端返回失败'}</Alert>;
  }
  const models = Array.isArray(payload.models) ? payload.models : null;
  return (
    <Alert tone="success">
      <div>
        <strong>连接成功</strong>
        {payload.model ? ` · ${modelLabel} ${payload.model}` : ''}
        {payload.latency_ms != null && Number.isFinite(Number(payload.latency_ms)) ? ` · 服务端响应耗时 ${payload.latency_ms} 毫秒` : elapsed ? ` · ${elapsed}` : ''}
        {payload.dimensions ? ` · 向量维度 ${payload.dimensions}` : ''}
        {models ? ` · 已获取 ${payload.count ?? models.length} 个模型` : ''}
        {payload.context_window ? ` · 上下文窗口 ${payload.context_window}` : ''}
      </div>
      {Array.isArray(payload.context_warnings) && payload.context_warnings.length ? (
        <div className="small" style={{ marginTop: 4 }}>
          上下文提示：{payload.context_warnings.join('、')}
        </div>
      ) : null}
    </Alert>
  );
}

export const numOr0 = raw => {
  const n = Number(String(raw ?? '').trim());
  return Number.isSafeInteger(n) && n >= 0 ? n : null;
};

export const PROVIDER_OPTIONS = [
  { value: 'openai_compatible', label: '兼容 OpenAI 的接口' },
  { value: 'claude', label: 'Claude（Anthropic Messages）' }
];

export function normalizeProvider(raw) {
  const value = String(raw || '').trim().toLowerCase();
  if (!value || value === 'openai' || value === 'openai_compatible') return 'openai_compatible';
  if (value === 'anthropic' || value === 'claude') return 'claude';
  return String(raw).trim();
}
