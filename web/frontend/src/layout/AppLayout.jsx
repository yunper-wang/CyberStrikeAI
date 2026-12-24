import {
  useCallback, useEffect, useMemo, useRef, useState
} from 'react';
import { useAuth } from '../lib/auth.jsx';
import { api, errorMessage } from '../lib/http.js';
import { formatRelative } from '../lib/format.js';
import { findPage, NAV_GROUPS, navigate } from '../lib/router.js';
import { NAV_GROUP_I18N_KEYS, NAV_I18N_KEYS, useI18n } from '../lib/i18n.js';
import { THEME_OPTIONS, useTheme } from '../lib/theme.js';
import { Icon } from '../components/icons.jsx';
import { Button, Field, IconBtn, Input, Modal, useToast } from '../components/ui.jsx';
import { BrandMark } from './LoginPage.jsx';
import CommandPalette, { recordRecentPage } from './CommandPalette.jsx';
import ShortcutsHelp from './ShortcutsHelp.jsx';

const COLLAPSED_KEY = 'csai-nav-collapsed';
const IS_MAC = typeof navigator !== 'undefined'
  && /Mac|iPhone|iPad/.test(navigator.platform || navigator.userAgent || '');
const PALETTE_KEY_LABEL = IS_MAC ? '⌘K' : 'Ctrl K';

function ChangePasswordModal({ open, onClose }) {
  const { changePassword } = useAuth();
  const toast = useToast();
  const [oldPassword, setOldPassword] = useState('');
  const [newPassword, setNewPassword] = useState('');
  const [confirm, setConfirm] = useState('');
  const [error, setError] = useState('');
  const [saving, setSaving] = useState(false);
  const [show, setShow] = useState({});

  useEffect(() => {
    if (open) {
      setOldPassword(''); setNewPassword(''); setConfirm(''); setError(''); setShow({});
    }
  }, [open ]);

  const submit = async () => {
    if (!oldPassword) { setError('请输入当前密码'); return; }
    if (newPassword.length < 8) { setError('新密码至少 8 位'); return; }
    if (newPassword !== confirm) { setError('两次输入的新密码不一致'); return; }
    setSaving(true);
    setError('');
    try {
      await changePassword(oldPassword, newPassword);
      toast.success('密码已修改');
      onClose();
    } catch (err) {
      setError(errorMessage(err, '修改密码失败'));
    } finally {
      setSaving(false);
    }
  };

  const passwordField = (key, label, value, setValue, autoComplete, hint) => (
    <Field label={label} required hint={hint} inputId={`change-pwd-${key}`}>
      <div className="login-password">
        <Input type={show[key] ? 'text' : 'password'} autoComplete={autoComplete} value={value}
          invalid={Boolean(error)}
          aria-describedby={error ? 'change-pwd-error' : undefined}
          onChange={e => setValue(e.target.value)} />
        <button type="button" className="login-password-toggle"
          aria-label={show[key] ? `隐藏${label}` : `显示${label}`}
          aria-pressed={Boolean(show[key])}
          onClick={() => setShow(prev => ({ ...prev, [key]: !prev[key] }))}>
          <Icon name={show[key] ? 'eyeOff' : 'eye'} size={17} />
        </button>
      </div>
    </Field>
  );

  return (
    <Modal open={open} title="修改密码" onClose={onClose}
      footer={(
        <>
          <Button onClick={onClose} disabled={saving}>取消</Button>
          <Button variant="primary" type="submit" form="change-password-form"
            loading={saving}>确认修改</Button>
        </>
      )}>
      <form id="change-password-form"
        onSubmit={e => { e.preventDefault(); if (!saving) submit(); }}>
        {error ? (
          <p className="field-error" id="change-pwd-error" role="alert"
            style={{ marginBottom: 12 }}>{error}</p>
        ) : null}
        {passwordField('old', '当前密码', oldPassword, setOldPassword, 'current-password')}
        {passwordField('new', '新密码', newPassword, setNewPassword, 'new-password', '至少 8 位')}
        {passwordField('confirm', '确认新密码', confirm, setConfirm, 'new-password')}
      </form>
    </Modal>
  );
}

/** 顶栏下拉菜单通用行为：点外关闭、Esc 关闭并把焦点还给触发按钮、↑↓ 在菜单项间移动。 */
function useMenuDismiss(open, setOpen, wrapRef, triggerRef) {
  useEffect(() => {
    if (!open) return undefined;
    const onDoc = e => { if (!wrapRef.current?.contains(e.target)) setOpen(false); };
    const onKey = e => {
      if (e.key === 'Escape') {
        e.stopPropagation();
        setOpen(false);
        triggerRef.current?.focus();
      }
    };
    document.addEventListener('mousedown', onDoc);
    document.addEventListener('keydown', onKey);
    return () => {
      document.removeEventListener('mousedown', onDoc);
      document.removeEventListener('keydown', onKey);
    };
  }, [open, setOpen, wrapRef, triggerRef]);
}

/** 触发按钮方向键打开菜单后，下一帧聚焦首个菜单项。返回触发键处理函数。 */
function useMenuOpenFocus(open, wrapRef, setOpen) {
  const pending = useRef(false);
  useEffect(() => {
    if (!open || !pending.current) return undefined;
    pending.current = false;
    const raf = requestAnimationFrame(() => {
      wrapRef.current?.querySelector(
        '[role="menuitem"]:not(:disabled), [role="menuitemradio"]:not(:disabled)')?.focus();
    });
    return () => cancelAnimationFrame(raf);
  }, [open, wrapRef]);
  return e => {
    if ((e.key === 'ArrowDown' || e.key === 'ArrowUp') && !open) {
      e.preventDefault();
      pending.current = true;
      setOpen(true);
    }
  };
}

function menuArrowKeys(e) {
  if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp') return;
  const items = [...e.currentTarget.querySelectorAll(
    '[role="menuitem"]:not(:disabled), [role="menuitemradio"]:not(:disabled)'
  )];
  if (!items.length) return;
  e.preventDefault();
  const current = items.indexOf(document.activeElement);
  const delta = e.key === 'ArrowDown' ? 1 : -1;
  const next = current < 0
    ? (delta > 0 ? 0 : items.length - 1)
    : (current + delta + items.length) % items.length;
  items[next].focus();
}

/** 主题切换菜单：浅色（默认）/ 深色 / 跟随系统，偏好存 cyberstrike-theme。 */
function ThemeMenu() {
  const { preference, resolved, setPreference } = useTheme();
  const [open, setOpen] = useState(false);
  const ref = useRef(null);
  const triggerRef = useRef(null);
  useMenuDismiss(open, setOpen, ref, triggerRef);
  const onTriggerKey = useMenuOpenFocus(open, ref, setOpen);
  const current = THEME_OPTIONS.find(o => o.value === preference) || THEME_OPTIONS[0];

  return (
    <div ref={ref} style={{ position: 'relative' }}>
      <button type="button" ref={triggerRef} className="bell-btn"
        aria-label={`主题：${current.label}，点击切换`}
        aria-haspopup="menu" aria-expanded={open}
        title={`主题：${current.label}${preference === 'system' ? `（当前${resolved === 'dark' ? '深色' : '浅色'}）` : ''}`}
        onKeyDown={onTriggerKey}
        onClick={() => setOpen(v => !v)}>
        <Icon name={current.icon} size={18} />
      </button>
      {open ? (
        <div className="user-menu" role="menu" aria-label="主题" onKeyDown={menuArrowKeys}>
          {THEME_OPTIONS.map(option => (
            <button key={option.value} type="button" role="menuitemradio"
              aria-checked={preference === option.value} className="menu-item"
              onClick={() => { setPreference(option.value); setOpen(false); triggerRef.current?.focus(); }}>
              <Icon name={option.icon} size={16} />{option.label}
              {preference === option.value ? (
                <span className="menu-item-check"><Icon name="check" size={15} /></span>
              ) : null}
            </button>
          ))}
        </div>
      ) : null}
    </div>
  );
}

function UserMenu({ onOpenPalette, onOpenShortcuts }) {
  const { user, roles, logout, appVersion } = useAuth();
  const [open, setOpen] = useState(false);
  const [pwdOpen, setPwdOpen] = useState(false);
  const ref = useRef(null);
  const triggerRef = useRef(null);
  const displayName = user?.display_name || user?.username || '用户';
  useMenuDismiss(open, setOpen, ref, triggerRef);
  const onTriggerKey = useMenuOpenFocus(open, ref, setOpen);

  return (
    <div ref={ref} style={{ position: 'relative' }}>
      <button type="button" ref={triggerRef} className="user-chip" onClick={() => setOpen(v => !v)}
        onKeyDown={onTriggerKey}
        aria-haspopup="menu" aria-expanded={open} aria-label={`用户菜单：${displayName}`}>
        <span className="avatar" aria-hidden="true">{displayName.slice(0, 1).toUpperCase()}</span>
        <span className="ellipsis user-chip-name" style={{ maxWidth: 140 }}>{displayName}</span>
        <span className="user-chip-caret" aria-hidden="true"><Icon name="chevronDown" size={15} /></span>
      </button>
      {open ? (
        <div className="user-menu" role="menu" aria-label="用户菜单" onKeyDown={menuArrowKeys}>
          <div className="menu-head">
            <div style={{ fontWeight: 650 }}>{displayName}</div>
            <div className="small muted">
              {user?.username || ''}{roles.length ? ` · ${roles.join('、')}` : ''}
            </div>
            {appVersion ? <div className="small faint">版本 {appVersion}</div> : null}
          </div>
          <button type="button" role="menuitem" className="menu-item"
            onClick={() => { setOpen(false); setPwdOpen(true); }}>
            <Icon name="key" size={16} />修改密码
          </button>
          <button type="button" role="menuitem" className="menu-item"
            onClick={() => { setOpen(false); onOpenPalette(); }}>
            <Icon name="command" size={16} />命令面板
            <span className="menu-item-hint">{PALETTE_KEY_LABEL}</span>
          </button>
          <button type="button" role="menuitem" className="menu-item"
            onClick={() => { setOpen(false); onOpenShortcuts(); }}>
            <Icon name="keyboard" size={16} />键盘快捷键
            <span className="menu-item-hint">?</span>
          </button>
          <hr className="menu-sep" />
          <button type="button" role="menuitem" className="menu-item danger"
            onClick={() => { setOpen(false); logout(); }}>
            <Icon name="logout" size={16} />退出登录
          </button>
        </div>
      ) : null}
      <ChangePasswordModal open={pwdOpen} onClose={() => setPwdOpen(false)} />
    </div>
  );
}

const NOTIFICATION_LABELS = {
  vulnerability_created: '新漏洞',
  task_completed: '任务完成',
  task_failed: '任务失败',
  long_running_tasks: '长时任务',
  hitl_pending: '待审批',
  c2_session_online: 'C2 会话上线'
};

/** 通知点击跳转（契约盘点 §4.2 旧行为）：按 type 去对应页面，未知类型不跳。 */
function notificationTarget(item) {
  const type = item.type || item.eventType || '';
  const refId = item.refId || item.resourceId || item.targetId || '';
  switch (type) {
    case 'vulnerability_created':
      return ['vulnerabilities', refId ? { id: refId } : undefined];
    case 'task_completed':
    case 'long_running_tasks':
      return ['chat', item.conversationId ? { conversation: item.conversationId } : undefined];
    case 'task_failed':
      return ['mcp', { tab: 'monitor' }];
    case 'hitl_pending':
      return ['security', undefined];
    case 'c2_session_online':
      return ['c2', { tab: 'sessions' }];
    default:
      return null;
  }
}

/**
 * 通知铃：GET /notifications/summary 60 秒轮询 + 未读徽标，
 * 下拉列表点击跳转并标记已读，全部已读走 POST /notifications/read {eventIds}。
 * items 字段以后端为准做防御性兼容（id/eventId、title/message、read/unread）。
 * v2 只精修外壳呈现（未读底色/空态/Esc 返回焦点），接口调用语义不变。
 */
function NotificationBell() {
  const toast = useToast();
  const seqRef = useRef(0); // BUG-19 请求序号防旧响应覆盖
  const [items, setItems] = useState([]);
  const [unread, setUnread] = useState(0);
  const [open, setOpen] = useState(false);
  const [marking, setMarking] = useState(false);
  const [loadState, setLoadState] = useState('loading'); // loading | ok | error
  const ref = useRef(null);
  const triggerRef = useRef(null);
  useMenuDismiss(open, setOpen, ref, triggerRef);
  const onTriggerKey = useMenuOpenFocus(open, ref, setOpen);

  const load = async () => {
    const seq = ++seqRef.current;
    setLoadState(prev => (prev === 'ok' ? 'ok' : 'loading'));
    try {
      const payload = await api.get('/notifications/summary', { limit: 80 });
      if (seq !== seqRef.current) return;
      const list = Array.isArray(payload?.items) ? payload.items : [];
      setItems(list);
      const count = payload?.unread ?? payload?.unreadCount
        ?? list.filter(item => item.read === false || item.unread).length;
      setUnread(Number(count) || 0);
      setLoadState('ok');
    } catch {
      if (seq === seqRef.current) setLoadState('error'); // 保留上次结果
    }
  };

  useEffect(() => {
    load();
    const timer = setInterval(() => { if (!document.hidden) load(); }, 60000);
    return () => clearInterval(timer);
  }, []);

  const markRead = async ids => {
    if (!ids.length) return;
    setMarking(true);
    try {
      await api.post('/notifications/read', { eventIds: ids });
      setItems(list => list.map(item => (
        ids.includes(item.id ?? item.eventId) ? { ...item, read: true, unread: false } : item
      )));
      // BUG-19 不按 ids 本地扣减（列表可能只拉 80 条），以服务端为准回读
      await load();
    } catch (err) {
      toast.error(errorMessage(err, '标记已读失败，请重试'));
    } finally {
      setMarking(false);
    }
  };

  const onItemClick = item => {
    const id = item.id ?? item.eventId;
    if (id !== undefined && (item.read === false || item.unread)) markRead([id]);
    const target = notificationTarget(item);
    setOpen(false);
    if (target) navigate(target[0], target[1]);
  };

  return (
    <div ref={ref} style={{ position: 'relative' }}>
      <button type="button" ref={triggerRef} className="bell-btn"
        aria-label={unread > 0 ? `通知，${unread} 条未读` : '通知，无未读'}
        aria-haspopup="menu" aria-expanded={open}
        onKeyDown={onTriggerKey}
        onClick={() => { setOpen(v => !v); if (!open) load(); }}>
        <Icon name="bell" size={18} />
        {unread > 0 ? (
          <span className="bell-badge" aria-hidden="true">{unread > 99 ? '99+' : unread}</span>
        ) : null}
      </button>
      {open ? (
        <div className="user-menu notification-menu" role="menu" aria-label="通知列表"
          onKeyDown={menuArrowKeys}>
          <div className="menu-head notification-head">
            <span style={{ fontWeight: 650 }}>
              通知{unread > 0 ? <span className="small muted"> · {unread} 条未读</span> : null}
            </span>
            <button type="button" className="notification-mark-all" disabled={marking || !unread}
              onClick={() => markRead(items
                .filter(item => item.read === false || item.unread)
                .map(item => item.id ?? item.eventId)
                .filter(id => id !== undefined))}>
              全部标记已读
            </button>
          </div>
          {loadState === 'error' && items.length > 0 ? (
            <div className="notification-empty" role="alert" style={{ padding: '10px 16px' }}>
              <span>通知刷新失败，显示上次结果。</span>
              <button type="button" className="notification-mark-all" onClick={load}>重试</button>
            </div>
          ) : null}
          {items.length === 0 ? (
            loadState === 'loading' ? (
              <div className="notification-empty" role="status">
                <Icon name="refresh" size={22} className="spin" />
                <span>正在加载通知…</span>
              </div>
            ) : loadState === 'error' ? (
              <div className="notification-empty" role="alert">
                <Icon name="alert" size={22} strokeWidth={1.6} />
                <span>通知加载失败</span>
                <button type="button" className="notification-mark-all" onClick={load}>重试</button>
              </div>
            ) : (
              <div className="notification-empty">
                <Icon name="inbox" size={22} strokeWidth={1.6} />
                <span>暂无新通知</span>
              </div>
            )
          ) : items.slice(0, 20).map((item, i) => {
            const isUnread = item.read === false || item.unread;
            const title = item.title || NOTIFICATION_LABELS[item.type || item.eventType]
              || '系统通知';
            const body = item.message || item.content || item.summary || '';
            const time = item.createdAt || item.created_at || item.time;
            return (
              <button key={item.id ?? item.eventId ?? i} type="button" role="menuitem"
                className={`menu-item notification-item${isUnread ? ' unread' : ''}`}
                onClick={() => onItemClick(item)}>
                <span className="notification-dot" aria-hidden="true" />
                <span style={{ minWidth: 0 }}>
                  <span className="notification-title" title={title}>
                    {title}
                    {isUnread ? <span className="visually-hidden">（未读）</span> : null}
                  </span>
                  {body ? <span className="notification-body" title={body}>{body}</span> : null}
                  {time ? <span className="notification-time">{formatRelative(time)}</span> : null}
                </span>
              </button>
            );
          })}
        </div>
      ) : null}
    </div>
  );
}

function isTypingTarget(target) {
  return Boolean(target?.closest?.('input, textarea, select, [contenteditable="true"]'));
}

/**
 * 应用外壳：浅色分组侧栏（独立滚动、当前项自动滚入视野、折叠记忆）、
 * 顶栏（面包屑 + ⌘K 搜索入口 + 主题/通知/用户）、命令面板与快捷键帮助、
 * 移动端抽屉导航。页面标题由各页 PageHeader 承担，面包屑与之同源（router 注册表）。
 */
export default function AppLayout({ pageId, children }) {
  const { t } = useI18n();
  const { hasAnyPermission } = useAuth();
  const { setPreference } = useTheme();
  const [collapsed, setCollapsed] = useState(() => {
    try { return localStorage.getItem(COLLAPSED_KEY) === '1'; } catch { return false; }
  });
  const [mobileOpen, setMobileOpen] = useState(false);
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [shortcutsOpen, setShortcutsOpen] = useState(false);
  const navRef = useRef(null);
  const mainRef = useRef(null);
  const page = findPage(pageId);
  const group = NAV_GROUPS.find(g => g.pages.includes(pageId));

  useEffect(() => { setMobileOpen(false); }, [pageId]);

  // 当前导航项滚入视野（修旧版平台管理组在折叠线以下、无高亮可见的缺陷）
  useEffect(() => {
    navRef.current?.querySelector('.nav-item.active')
      ?.scrollIntoView({ block: 'nearest' });
  }, [pageId]);

  // 最近访问（命令面板置顶）：只记合法页面
  useEffect(() => {
    if (page) recordRecentPage(pageId);
  }, [pageId, page]);

  const toggleCollapsed = useCallback(() => {
    setCollapsed(v => {
      try { localStorage.setItem(COLLAPSED_KEY, v ? '0' : '1'); } catch { /* 忽略 */ }
      return !v;
    });
  }, []);

  // 全局快捷键：⌘K/Ctrl+K 命令面板；? 快捷键帮助（输入框内不触发）；Esc 关移动端导航
  useEffect(() => {
    const onKeyDown = e => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault();
        setShortcutsOpen(false);
        setPaletteOpen(v => !v);
      } else if (e.key === '?' && !e.metaKey && !e.ctrlKey && !e.altKey
        && !paletteOpen && !shortcutsOpen && !isTypingTarget(e.target)) {
        e.preventDefault();
        setShortcutsOpen(true);
      } else if (e.key === 'Escape' && mobileOpen) {
        setMobileOpen(false);
      }
    };
    document.addEventListener('keydown', onKeyDown);
    return () => document.removeEventListener('keydown', onKeyDown);
  }, [paletteOpen, shortcutsOpen, mobileOpen]);

  const visiblePages = useMemo(() => NAV_GROUPS.flatMap(g => g.pages
    .map(id => findPage(id))
    .filter(p => p && (!p.anyPermission || hasAnyPermission(p.anyPermission)))
    .map(p => ({ ...p, group: g.label }))), [hasAnyPermission]);

  const paletteActions = useMemo(() => [
    {
      id: 'new-chat', label: '新建对话', icon: 'chat', hint: '对话',
      keywords: '新建 对话 chat new',
      run: () => navigate('chat', { new: String(Date.now()) }) // BUG-20 清会话+草稿
    },
    {
      id: 'refresh', label: '刷新页面', icon: 'refresh', hint: '动作',
      keywords: '刷新 reload refresh',
      run: () => window.location.reload()
    },
    ...THEME_OPTIONS.map(option => ({
      id: `theme-${option.value}`,
      label: `切换主题：${option.label}`,
      icon: option.icon,
      hint: '主题',
      keywords: `主题 ${option.label} theme ${option.value}`,
      run: () => setPreference(option.value)
    })),
    {
      id: 'settings', label: '打开系统设置', icon: 'settings', hint: '平台管理',
      keywords: '设置 配置 settings',
      run: () => navigate('settings')
    },
    {
      id: 'toggle-sidebar', label: collapsed ? '展开侧栏' : '折叠侧栏', icon: 'panelLeft',
      hint: '动作', keywords: '侧栏 折叠 展开 sidebar',
      run: toggleCollapsed
    },
    {
      id: 'shortcuts', label: '键盘快捷键', icon: 'keyboard', hint: '?',
      keywords: '快捷键 帮助 shortcut help',
      run: () => setShortcutsOpen(true)
    }
  ], [collapsed, setPreference, toggleCollapsed]);

  return (
    <div className="app-shell">
      {/* hash 路由下不能用 href="#main-content"（会被解析成页面），JS 落焦到 main */}
      <a className="skip-link" href="#main-content"
        onClick={e => {
          e.preventDefault();
          mainRef.current?.focus();
          mainRef.current?.scrollTo({ top: 0 });
        }}>
        跳到主内容
      </a>
      {mobileOpen ? (
        <button type="button" className="nav-scrim" aria-label="关闭导航"
          onClick={() => setMobileOpen(false)} />
      ) : null}
      <aside id="app-sidebar" aria-label="侧栏"
        className={`sidebar${collapsed ? ' collapsed' : ''}${mobileOpen ? ' open' : ''}`}>
        <div className="sidebar-brand">
          <span className="brand-mark"><BrandMark size={16} /></span>
          <span className="brand-text">
            <span className="brand-name">CyberStrikeAI</span>
            <span className="brand-sub" style={{ display: 'block' }}>安全作业平台</span>
          </span>
          <IconBtn icon="x" label="关闭导航" plain className="sidebar-close"
            onClick={() => setMobileOpen(false)} />
        </div>
        <nav className="sidebar-nav" ref={navRef} aria-label="主导航">
          {NAV_GROUPS.map(navGroup => {
            const pages = navGroup.pages
              .map(id => findPage(id))
              .filter(p => p && (!p.anyPermission || hasAnyPermission(p.anyPermission)));
            if (!pages.length) return null;
            return (
              <div key={navGroup.id}>
                <div className="nav-group-label">{t(NAV_GROUP_I18N_KEYS[navGroup.id], navGroup.label)}</div>
                {pages.map(p => (
                  <button key={p.id} type="button" title={t(NAV_I18N_KEYS[p.id], p.label)} aria-label={t(NAV_I18N_KEYS[p.id], p.label)}
                    className={`nav-item${p.id === pageId ? ' active' : ''}`}
                    aria-current={p.id === pageId ? 'page' : undefined}
                    onClick={() => navigate(p.id)}>
                    <Icon name={p.icon} size={17} />
                    <span className="nav-label">{t(NAV_I18N_KEYS[p.id], p.label)}</span>
                  </button>
                ))}
              </div>
            );
          })}
        </nav>
        <div className="sidebar-foot">
          <button type="button" className="collapse-btn" onClick={toggleCollapsed}
            aria-expanded={!collapsed}
            aria-label={collapsed ? '展开侧栏' : '折叠侧栏'}
            title={collapsed ? '展开侧栏' : '折叠侧栏'}>
            <Icon name={collapsed ? 'expand' : 'collapse'} size={16} />
            {!collapsed ? <span>折叠侧栏</span> : null}
          </button>
        </div>
      </aside>

      <div className="app-main">
        <header className="topbar">
          <IconBtn icon="menu" label="打开导航" className="menu-btn"
            aria-expanded={mobileOpen} aria-controls="app-sidebar"
            onClick={() => setMobileOpen(true)} />
          <nav className="breadcrumb" aria-label="面包屑">
            <ol>
              {group ? (
                <>
                  <li className="crumb-group">{t(NAV_GROUP_I18N_KEYS[group.id], group.label)}</li>
                  <li className="crumb-sep" aria-hidden="true">
                    <Icon name="chevronRight" size={13} />
                  </li>
                </>
              ) : null}
              <li className="crumb-page" aria-current="page">{page ? t(NAV_I18N_KEYS[page.id], page.label) : 'CyberStrikeAI'}</li>
            </ol>
          </nav>
          <span className="topbar-spacer" />
          <button type="button" className="topbar-search"
            aria-label={`打开命令面板（快捷键 ${PALETTE_KEY_LABEL}）`}
            aria-keyshortcuts={IS_MAC ? 'Meta+K' : 'Control+K'}
            onClick={() => setPaletteOpen(true)}>
            <Icon name="search" size={16} />
            <span className="topbar-search-label">搜索页面与动作</span>
            <span className="kbd" aria-hidden="true">{PALETTE_KEY_LABEL}</span>
          </button>
          <ThemeMenu />
          <NotificationBell />
          <UserMenu
            onOpenPalette={() => setPaletteOpen(true)}
            onOpenShortcuts={() => setShortcutsOpen(true)}
          />
        </header>
        <main className="app-content" id="main-content" ref={mainRef} tabIndex={-1}
          aria-label={page ? `${page.label}页面内容` : '页面内容'}>
          <div className="app-content-inner">{children}</div>
        </main>
      </div>

      <CommandPalette
        open={paletteOpen}
        onClose={() => setPaletteOpen(false)}
        pages={visiblePages}
        actions={paletteActions}
        currentPageId={pageId}
        onNavigate={id => navigate(id)}
      />
      <ShortcutsHelp open={shortcutsOpen} onClose={() => setShortcutsOpen(false)} />
    </div>
  );
}
