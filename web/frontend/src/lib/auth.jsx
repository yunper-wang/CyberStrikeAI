import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react';
import {
  api, readStoredAuth, setAuthToken, UNAUTHORIZED_EVENT, writeStoredAuth
} from './http.js';

/**
 * 会话结构（本地存储键 cyberstrike-auth）：
 * { token, expiresAt(ISO), appVersion, user, roles[], permissions[], scope }
 * 后端字段 expires_at / app_version 在此归一，页面只见驼峰。
 */
function normalizeSession(payload, fallbackToken) {
  if (!payload || typeof payload !== 'object') return null;
  const token = payload.token || fallbackToken;
  if (!token) return null;
  return {
    token,
    expiresAt: payload.expiresAt || payload.expires_at || null,
    appVersion: payload.appVersion || payload.app_version || null,
    user: payload.user || null,
    roles: Array.isArray(payload.roles) ? payload.roles : [],
    permissions: Array.isArray(payload.permissions) ? payload.permissions : [],
    scope: payload.scope ?? null
  };
}

const AuthContext = createContext(null);

export function AuthProvider({ children }) {
  const [session, setSession] = useState(() => readStoredAuth());
  const [checking, setChecking] = useState(() => Boolean(readStoredAuth()));
  const sessionRef = useRef(session);
  sessionRef.current = session;

  const applySession = useCallback(next => {
    setSession(next);
    setAuthToken(next?.token || null);
    writeStoredAuth(next);
  }, []);

  const clearSession = useCallback(() => applySession(null), [applySession]);

  // 启动时若有本地会话，立即校验并刷新 roles/permissions；失败清会话。
  useEffect(() => {
    const stored = readStoredAuth();
    if (!stored) { setChecking(false); return; }
    setAuthToken(stored.token);
    let cancelled = false;
    api.get('/auth/validate')
      .then(payload => {
        if (cancelled) return;
        const next = normalizeSession(payload, stored.token);
        if (next) applySession(next); else clearSession();
      })
      .catch(() => { if (!cancelled) clearSession(); })
      .finally(() => { if (!cancelled) setChecking(false); });
    return () => { cancelled = true; };
  }, [applySession, clearSession]);

  // 任意请求 401 → 全局清会话，App 回登录页（无静默刷新）。
  useEffect(() => {
    const onUnauthorized = () => clearSession();
    window.addEventListener(UNAUTHORIZED_EVENT, onUnauthorized);
    return () => window.removeEventListener(UNAUTHORIZED_EVENT, onUnauthorized);
  }, [clearSession]);

  const login = useCallback(async (username, password) => {
    const payload = await api.post('/auth/login', { username: String(username || '').trim(), password });
    const next = normalizeSession(payload);
    if (!next) throw new Error('登录响应缺少令牌，请联系管理员');
    applySession(next);
    return next;
  }, [applySession]);

  const logout = useCallback(async () => {
    try { await api.post('/auth/logout', {}); } catch { /* 失败也清本地会话 */ }
    clearSession();
  }, [clearSession]);

  const refresh = useCallback(async () => {
    const current = sessionRef.current;
    if (!current) return null;
    const payload = await api.get('/auth/validate');
    const next = normalizeSession(payload, current.token);
    if (next) applySession(next);
    return next;
  }, [applySession]);

  /** 改密：字段为驼峰 oldPassword/newPassword（契约特例），前端校验 ≥8 位。 */
  const changePassword = useCallback(async (oldPassword, newPassword) => {
    await api.post('/auth/change-password', { oldPassword, newPassword });
  }, []);

  const value = useMemo(() => {
    const permissions = new Set(session?.permissions || []);
    // hasPermission('a b')：空格分隔、任一命中即真；空参为真（与旧契约一致）。
    const hasPermission = (...keys) => {
      const list = keys.flatMap(k => String(k || '').split(/\s+/)).filter(Boolean);
      if (!list.length) return true;
      return list.some(k => permissions.has(k));
    };
    const hasAnyPermission = list => hasPermission(...(Array.isArray(list) ? list : [list]));
    return {
      session,
      user: session?.user || null,
      roles: session?.roles || [],
      permissions,
      scope: session?.scope ?? null,
      appVersion: session?.appVersion || null,
      checking,
      authenticated: Boolean(session?.token),
      hasPermission,
      hasAnyPermission,
      login,
      logout,
      refresh,
      changePassword
    };
  }, [session, checking, login, logout, refresh, changePassword]);

  return <AuthContext.Provider value={value}>{children}</AuthContext.Provider>;
}

export function useAuth() {
  const ctx = useContext(AuthContext);
  if (!ctx) throw new Error('useAuth 必须在 AuthProvider 内使用');
  return ctx;
}
