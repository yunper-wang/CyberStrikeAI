import { useEffect, useState } from 'react';

/**
 * i18n 接入（小范围）：语言包在 web/static/i18n/{locale}.json，
 * 由后端 /static/i18n/ 托管（开发期 vite 中间件同路径）。
 * 当前接入面：侧栏导航组/页面名、登录页主要文案。页面内部文案
 * 仍以中文硬编码为主，逐页迁移时用 t('section.key', fallback) 替换即可，
 * 缺键/加载失败一律回退中文 fallback，绝不白屏。
 *
 * 语言选择：localStorage `cyberstrike-language` 优先，其次
 * navigator.language 归一（en*→en-US、ru*→ru-RU、ar*→ar-SA，其余 zh-CN）。
 */
export const SUPPORTED_LOCALES = ['zh-CN', 'en-US', 'ru-RU', 'ar-SA'];
export const LANGUAGE_STORAGE_KEY = 'cyberstrike-language';

export function normalizeLocale(value) {
  const raw = String(value || '').trim();
  if (SUPPORTED_LOCALES.includes(raw)) return raw;
  const lower = raw.toLowerCase();
  if (lower.startsWith('en')) return 'en-US';
  if (lower.startsWith('ru')) return 'ru-RU';
  if (lower.startsWith('ar')) return 'ar-SA';
  return 'zh-CN';
}

export function detectLocale() {
  try {
    const stored = localStorage.getItem(LANGUAGE_STORAGE_KEY);
    if (stored) return normalizeLocale(stored);
  } catch { /* 隐私模式忽略 */ }
  return normalizeLocale(
    typeof navigator !== 'undefined' ? navigator.language : 'zh-CN'
  );
}

/** 点分键查找 + {{name}} 插值；缺失返回 fallback。纯函数可测。 */
export function translate(messages, key, fallback, vars) {
  let node = messages;
  for (const part of String(key).split('.')) {
    if (!node || typeof node !== 'object') { node = undefined; break; }
    node = node[part];
  }
  const text = typeof node === 'string' && node ? node : fallback;
  if (!vars || typeof text !== 'string') return text;
  return text.replace(/\{\{(\w+)\}\}/g, (m, name) => (
    vars[name] === undefined ? m : String(vars[name])
  ));
}

const cache = new Map();

export function loadLocale(locale) {
  const normalized = normalizeLocale(locale);
  if (!cache.has(normalized)) {
    cache.set(normalized, fetch(`/static/i18n/${normalized}.json`)
      .then(res => (res.ok ? res.json() : null))
      .catch(() => null));
  }
  return cache.get(normalized);
}

/**
 * React hook：返回 { locale, t }。zh-CN 也加载语言包（键与 fallback
 * 同源时无可见变化），加载完成前 t 返回 fallback。
 */
export function useI18n() {
  const [locale] = useState(detectLocale);
  const [messages, setMessages] = useState(null);
  useEffect(() => {
    let alive = true;
    loadLocale(locale).then(data => { if (alive) setMessages(data); });
    try { document.documentElement.lang = locale; } catch { /* ignore */ }
    return () => { alive = false; };
  }, [locale]);
  const t = (key, fallback, vars) => translate(messages, key, fallback, vars);
  return { locale, messages, t };
}

/** 页面 id → 语言包 nav.* 键（无对应键的页面回退 router label）。 */
export const NAV_I18N_KEYS = {
  dashboard: 'nav.dashboard',
  chat: 'nav.chat',
  'deep-assessments': 'nav.deepAssessments',
  security: 'nav.security',
  projects: 'nav.projects',
  assets: 'nav.assets',
  vulnerabilities: 'nav.vulnerabilities',
  tasks: 'nav.tasks',
  workflows: 'nav.workflows',
  webshell: 'nav.webshell',
  c2: 'nav.c2',
  'chat-files': 'nav.chatFiles',
  'plugin-hub': 'nav.pluginHub',
  mcp: 'nav.mcp',
  knowledge: 'nav.knowledgeManagement',
  skills: 'nav.skillsManagement',
  agents: 'nav.agentsManagement',
  'roles-management': 'nav.rolesManagement',
  'platform-rbac': 'nav.platformRbac',
  settings: 'nav.settings'
};

export const NAV_GROUP_I18N_KEYS = {
  workbench: 'navGroups.workbench',
  operations: 'navGroups.operations',
  capabilities: 'navGroups.capabilities',
  platform: 'navGroups.administration'
};
