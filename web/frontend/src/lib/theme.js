import { useEffect, useState } from 'react';

/**
 * 主题三态：'light'（默认）/ 'dark' / 'system'（跟随系统）。
 * 偏好存 localStorage 键 cyberstrike-theme；实际生效值写 html[data-theme]
 * 并同步 color-scheme（CSS 令牌 + meta）。index.html 内联脚本在首帧前
 * 做同样的事防闪烁，本模块负责运行时切换、系统变化与跨标签页同步。
 */
export const THEME_STORAGE_KEY = 'cyberstrike-theme';
export const THEME_CHANGE_EVENT = 'cyberstrike-theme-change';
export const THEME_OPTIONS = [
  { value: 'light', label: '浅色', icon: 'sun' },
  { value: 'dark', label: '深色', icon: 'moon' },
  { value: 'system', label: '跟随系统', icon: 'monitor' }
];

const VALID = new Set(THEME_OPTIONS.map(o => o.value));
const media = () => window.matchMedia('(prefers-color-scheme: dark)');

export function getThemePreference() {
  try {
    const stored = localStorage.getItem(THEME_STORAGE_KEY);
    return VALID.has(stored) ? stored : 'light';
  } catch {
    return 'light';
  }
}

export function resolveTheme(preference = getThemePreference()) {
  if (preference === 'system') return media().matches ? 'dark' : 'light';
  return preference === 'dark' ? 'dark' : 'light';
}

/** 把生效主题落到 DOM：data-theme 驱动令牌，color-scheme 同步原生控件。 */
export function applyTheme(preference = getThemePreference()) {
  const resolved = resolveTheme(preference);
  const root = document.documentElement;
  root.dataset.theme = resolved;
  root.style.colorScheme = resolved;
  document.querySelector('meta[name="color-scheme"]')
    ?.setAttribute('content', resolved);
  return resolved;
}

export function setThemePreference(preference) {
  const next = VALID.has(preference) ? preference : 'light';
  try { localStorage.setItem(THEME_STORAGE_KEY, next); } catch { /* 隐私模式忽略 */ }
  const resolved = applyTheme(next);
  window.dispatchEvent(new CustomEvent(THEME_CHANGE_EVENT, {
    detail: { preference: next, resolved }
  }));
  return next;
}

let initialized = false;

/** 启动时调用一次（main.jsx，渲染前）：应用偏好 + 监听系统/跨标签变化。 */
export function initTheme() {
  applyTheme();
  if (initialized) return;
  initialized = true;
  media().addEventListener?.('change', () => {
    if (getThemePreference() === 'system') {
      const resolved = applyTheme('system');
      window.dispatchEvent(new CustomEvent(THEME_CHANGE_EVENT, {
        detail: { preference: 'system', resolved }
      }));
    }
  });
  window.addEventListener('storage', e => {
    if (e.key !== THEME_STORAGE_KEY) return;
    const preference = getThemePreference();
    const resolved = applyTheme(preference);
    window.dispatchEvent(new CustomEvent(THEME_CHANGE_EVENT, {
      detail: { preference, resolved }
    }));
  });
  // 设置页外观区会直接写 localStorage + data-theme（不经本模块）：
  // 监听属性变化，补齐 color-scheme/meta 同步并广播，让顶栏主题菜单不 stale。
  new MutationObserver(() => {
    const preference = getThemePreference();
    const resolved = resolveTheme(preference);
    if (document.documentElement.dataset.theme !== resolved) {
      applyTheme(preference);
    } else {
      document.documentElement.style.colorScheme = resolved;
      document.querySelector('meta[name="color-scheme"]')
        ?.setAttribute('content', resolved);
    }
    window.dispatchEvent(new CustomEvent(THEME_CHANGE_EVENT, {
      detail: { preference, resolved }
    }));
  }).observe(document.documentElement, {
    attributes: true, attributeFilter: ['data-theme']
  });
}

/** React 订阅：{ preference, resolved, setPreference }。 */
export function useTheme() {
  const [state, setState] = useState(() => {
    const preference = getThemePreference();
    return { preference, resolved: resolveTheme(preference) };
  });
  useEffect(() => {
    const onChange = e => setState({
      preference: e.detail.preference,
      resolved: e.detail.resolved
    });
    window.addEventListener(THEME_CHANGE_EVENT, onChange);
    return () => window.removeEventListener(THEME_CHANGE_EVENT, onChange);
  }, []);
  return { ...state, setPreference: setThemePreference };
}
