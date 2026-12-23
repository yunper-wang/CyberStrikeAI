import {
  Children, cloneElement, createContext, isValidElement, useCallback, useContext,
  useEffect, useId, useLayoutEffect, useMemo, useRef, useState
} from 'react';
import { marked } from 'marked';
import DOMPurify from 'dompurify';
import { Icon } from './icons.jsx';
import { severityMeta, statusMeta } from '../lib/format.js';
import { errorMessage } from '../lib/http.js';

/**
 * 通用组件库 v2。所有 v1 导出名与 props 保持兼容，新增 props 全部可选：
 * - Table/Pagination 转出自 DataTable.jsx（列显隐/密度/排序/批量条/虚拟滚动）。
 * - Toast 支持撤销：toast.success(msg, { actionLabel:'撤销', onAction, duration })。
 * - Drawer/Modal 焦点陷阱 + Esc + 返回焦点 + aria-modal；initialFocus 选择器可选。
 * - Tabs 方向键/Home/End 切换（roving tabindex）。
 * - 新增 Menu（Esc/方向键/点外关闭）与 Tooltip（hover/聚焦显示，Esc 关闭）。
 * - MarkdownView 代码块复制按钮；JsonView 可折叠树 + 展开/折叠全部 + 复制。
 * 内嵌样式只用令牌变量，深色 html[data-theme=dark] 随令牌自动适配。
 */
export { DataTable, DataTable as Table, Pagination } from './DataTable.jsx';

/* 内嵌样式（ui- 前缀，自洽不依赖 base.css 新增类） */
const UI_CSS = `
.ui-sr-only{position:absolute;width:1px;height:1px;overflow:hidden;clip:rect(0 0 0 0);white-space:nowrap}
.tab:focus-visible,.switch:focus-visible,.check-row input[type=checkbox]:focus-visible,
.icon-btn:focus-visible,.ui-menu-item:focus-visible,.ui-menu-btn:focus-visible,
.toast-action:focus-visible,.md-copy-btn:focus-visible,.json-toggle:focus-visible,
.json-tool:focus-visible,.search-clear:focus-visible{outline:2px solid var(--focus);outline-offset:2px}
.icon-btn:disabled{opacity:.45;cursor:not-allowed}
.btn[aria-busy=true]{cursor:progress}
.search-input .input{padding-right:38px}
.search-input input::-webkit-search-cancel-button{display:none}
.search-clear{position:absolute;right:5px;top:50%;transform:translateY(-50%);display:inline-grid;
  place-items:center;width:28px;height:28px;border:0;border-radius:50%;background:none;color:var(--text-3)}
.search-clear:hover{background:var(--surface-hover);color:var(--text)}
.toast-action{flex:none;border:0;background:none;padding:2px 4px;color:var(--brand);
  font:inherit;font-weight:650;cursor:pointer;border-radius:4px}
.toast-action:hover{text-decoration:underline}
.ui-menu-wrap{position:relative;display:inline-block}
.ui-menu{position:fixed;z-index:200;min-width:200px;max-width:min(300px,calc(100vw - 24px));
  max-height:340px;overflow:auto;
  background:var(--surface);border:1px solid var(--hairline);border-radius:var(--radius-xl);
  box-shadow:var(--shadow);padding:6px;animation:pop-in .15s ease}
.ui-menu[data-pos=false]{opacity:0;pointer-events:none}
.ui-menu-item{display:flex;align-items:center;gap:9px;width:100%;min-height:34px;padding:7px 10px;border:0;
  border-radius:var(--radius);background:none;color:var(--text);font-size:var(--fs-sm);line-height:1.35;
  text-align:left;cursor:pointer;white-space:nowrap;
  transition:background var(--dur-fast),color var(--dur-fast)}
.ui-menu-slot{flex:none;width:16px;display:inline-grid;place-items:center;color:var(--text-3)}
.ui-menu-item.danger .ui-menu-slot{color:var(--danger)}
.ui-menu-label{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.ui-menu-item:hover:not(:disabled),.ui-menu-item.ui-active{background:var(--surface-hover)}
.ui-menu-item:active:not(:disabled){background:var(--surface-active)}
.switch-wrap{display:inline-flex;align-items:center;gap:8px;border:0;background:none;padding:0;
  font:inherit;color:inherit;cursor:pointer;min-height:28px;text-align:left;border-radius:var(--radius-sm)}
.switch-wrap:disabled{opacity:.55;cursor:not-allowed}
.switch-wrap:focus-visible{outline:2px solid var(--focus);outline-offset:2px}
.btn{position:relative}
.btn .btn-spinner-abs{position:absolute;left:50%;top:50%;transform:translate(-50%,-50%);display:inline-grid;place-items:center}
.btn .btn-label-hidden{visibility:hidden}
.ui-menu-item:disabled{opacity:.45;cursor:not-allowed}
.ui-menu-item.danger{color:var(--danger)}
.ui-menu-sep{height:1px;background:var(--hairline-2);margin:5px 8px}
.ui-tooltip-wrap{position:relative;display:inline-flex}
.ui-tooltip{position:absolute;bottom:calc(100% + 7px);left:50%;transform:translateX(-50%);
  z-index:60;max-width:280px;padding:6px 10px;border-radius:var(--radius);
  background:var(--text);color:var(--surface);font-size:var(--fs-xs);line-height:1.45;
  white-space:normal;width:max-content;box-shadow:var(--shadow);pointer-events:none}
.markdown pre.md-has-copy{position:relative;padding-right:64px}
.md-copy-btn{position:absolute;top:8px;right:8px;border:0;
  background:var(--surface-2);color:var(--text-2);border-radius:var(--radius-pill);
  padding:3px 9px;font-size:var(--fs-xs);cursor:pointer}
.md-copy-btn:hover{background:var(--surface-hover);color:var(--text)}
.json-tree{font-family:var(--font-mono);font-size:var(--fs-sm);line-height:1.65}
.json-tools{display:flex;gap:6px;justify-content:flex-end;margin-bottom:6px}
.json-tool{border:0;background:var(--surface-2);color:var(--text-2);
  border-radius:var(--radius-pill);padding:3px 9px;font-size:var(--fs-xs);cursor:pointer}
.json-tool:hover{background:var(--surface-hover);color:var(--text)}
.json-node{white-space:pre-wrap;word-break:break-all}
.json-children{margin-left:18px;border-left:1px solid var(--hairline);padding-left:10px}
.json-toggle{border:0;background:none;color:inherit;cursor:pointer;padding:0 3px;
  font:inherit;border-radius:4px}
.json-key{color:color-mix(in srgb,var(--accent) 50%,#fff)}
.json-string{color:color-mix(in srgb,var(--success) 55%,#fff)}
.json-number{color:color-mix(in srgb,var(--warning) 60%,#fff)}
.json-bool{color:color-mix(in srgb,var(--info) 55%,#fff)}
.json-null{opacity:.6}
.json-summary{opacity:.65;font-style:italic}
`;
let uiStyleInjected = false;
function ensureUiStyle() {
  if (uiStyleInjected || typeof document === 'undefined') return;
  uiStyleInjected = true;
  if (document.getElementById('cs-ui-v2')) return;
  const el = document.createElement('style');
  el.id = 'cs-ui-v2';
  el.textContent = UI_CSS;
  document.head.appendChild(el);
}

/** 复制到剪贴板；失败返回 false（调用方必须给用户可见反馈，见 copyToClipboard）。 */
export async function copyText(text) {
  // R9: http://127.0.0.1 等非安全上下文/后台失焦时 clipboard API 常拒绝；
  // 先试 Clipboard API，失败走可见但移出视口的 textarea + execCommand。
  if (window.isSecureContext && navigator.clipboard?.writeText) {
    try { await navigator.clipboard.writeText(text); return true; } catch { /* 落 fallback */ }
  }
  const prevFocus = document.activeElement;
  const ta = document.createElement('textarea');
  ta.value = text;
  ta.setAttribute('readonly', '');
  ta.style.cssText = 'position:fixed;top:0;left:-9999px;width:2em;height:2em;';
  document.body.appendChild(ta);
  try {
    ta.focus({ preventScroll: true });
    ta.select();
    ta.setSelectionRange(0, ta.value.length);
    return document.execCommand('copy');
  } catch { return false; } finally {
    ta.remove();
    prevFocus?.focus?.({ preventScroll: true });
  }
}

/** 统一复制反馈：成功/失败都走 toast（失败必提示，不静默）。toast 可为 null。 */
export async function copyToClipboard(text, toast, okText = '已复制') {
  const ok = await copyText(text);
  if (ok) toast?.success(okText);
  else toast?.error('复制失败，请手动选择文本复制');
  return ok;
}

/* ================= 按钮 ================= */
export function Button({
  variant = 'default', size, icon, loading, disabled, className = '',
  type = 'button', children, onClick, ...rest
}) {
  ensureUiStyle();
  const cls = ['btn',
    variant === 'primary' ? 'btn-primary' : variant === 'danger' ? 'btn-danger'
      : variant === 'ghost' ? 'btn-ghost'
        : variant === 'text' || variant === 'link' ? 'btn-text' : '',
    size === 'sm' ? 'btn-sm' : '', className].join(' ');
  // loading 不用 disabled（会丢焦点）：aria-busy + 拦截点击；无图标时
  // spinner 绝对居中、文案占位隐藏，按钮宽度不跳。
  return (
    <button type={type} className={cls} disabled={disabled}
      aria-busy={loading || undefined} aria-disabled={loading || undefined}
      onClick={e => { if (loading) { e.preventDefault(); e.stopPropagation(); return; } onClick?.(e); }}
      {...rest}>
      {loading && icon ? <Icon name="refresh" size={15} className="spin" />
        : icon ? <Icon name={icon} size={15} /> : null}
      {loading && !icon ? (
        <span className="btn-spinner-abs" aria-hidden="true">
          <Icon name="refresh" size={15} className="spin" />
        </span>
      ) : null}
      <span className={loading && !icon ? 'btn-label-hidden' : undefined}>{children}</span>
    </button>
  );
}

export function IconBtn({ icon, label, plain, size = 17, className = '', ...rest }) {
  ensureUiStyle();
  return (
    <button type="button" title={label} aria-label={label}
      className={`icon-btn${plain ? ' plain' : ''} ${className}`} {...rest}>
      <Icon name={icon} size={size} />
    </button>
  );
}

/* ================= 菜单 / 提示 ================= */
/**
 * items: [{key,label,icon,danger,disabled,checked,onClick} | {separator:true}]
 * trigger: 自定义触发节点（需可聚焦）；缺省 label+icon 按钮。
 */
export function Menu({ label, icon, items = [], align = 'right', trigger, size, className = '' }) {
  ensureUiStyle();
  const [open, setOpen] = useState(false);
  const [active, setActive] = useState(-1);
  const [pos, setPos] = useState(null);
  const wrapRef = useRef(null);
  const menuRef = useRef(null);
  const btnRef = useRef(null);
  const itemRefs = useRef([]);
  const pendingFocus = useRef(null); // 方向键打开后待聚焦的项下标
  // BUG-37: 无 onClick 的菜单项视为未接线——禁用并告警，不再静默关闭冒充已执行。
  const enabled = items.map((it, i) => (it.separator || it.disabled || typeof it.onClick !== 'function' ? -1 : i)).filter(i => i >= 0);
  useEffect(() => {
    items.forEach(it => {
      if (!it.separator && !it.disabled && typeof it.onClick !== 'function') {
        console.warn(`[Menu] 菜单项「${it.label}」未绑定 onClick，已禁用`);
      }
    });
  }, [items]);

  const close = useCallback((refocus = true) => {
    setOpen(false);
    setActive(-1);
    if (refocus) btnRef.current?.focus();
  }, []);

  // 固定定位 + 视口钳制：避免被窄列/滚动容器裁切，边缘碰撞翻转
  useEffect(() => {
    if (!open) { setPos(null); return undefined; }
    const place = () => {
      const btn = btnRef.current; const menu = menuRef.current;
      if (!btn || !menu) return;
      const rect = btn.getBoundingClientRect();
      const menuW = menu.offsetWidth;
      const menuH = Math.min(menu.scrollHeight, 340);
      let left = align === 'right' ? rect.right - menuW : rect.left;
      left = Math.max(12, Math.min(left, window.innerWidth - menuW - 12));
      const flipY = window.innerHeight - rect.bottom < menuH + 12
        && rect.top > menuH + 12;
      const top = flipY ? rect.top - menuH - 6 : rect.bottom + 6;
      setPos({ left, top: Math.max(12, top) });
    };
    const raf = requestAnimationFrame(place);
    window.addEventListener('resize', place);
    window.addEventListener('scroll', place, true);
    return () => {
      cancelAnimationFrame(raf);
      window.removeEventListener('resize', place);
      window.removeEventListener('scroll', place, true);
    };
  }, [open, align]);

  useEffect(() => {
    if (!open) return undefined;
    const onDoc = e => { if (!wrapRef.current?.contains(e.target)) close(false); };
    document.addEventListener('mousedown', onDoc);
    return () => document.removeEventListener('mousedown', onDoc);
  }, [open, close]);

  // 方向键打开：DOM 提交后立即聚焦首/末项，避免可见性与焦点之间的竞态。
  useLayoutEffect(() => {
    if (!open || pendingFocus.current === null) return;
    const target = pendingFocus.current;
    pendingFocus.current = null;
    setActive(target);
    itemRefs.current[target]?.focus();
  }, [open]);

  const move = dir => {
    if (!enabled.length) return;
    const pos = enabled.indexOf(active);
    const next = enabled[(pos + dir + enabled.length) % enabled.length];
    setActive(next);
    itemRefs.current[next]?.focus();
  };
  const onKeyDown = e => {
    if (e.key === 'Escape' && open) { e.stopPropagation(); close(); }
    else if (e.key === 'ArrowDown') {
      e.preventDefault();
      if (!open) { pendingFocus.current = enabled[0] ?? null; setOpen(true); } else move(1);
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      if (!open) { pendingFocus.current = enabled[enabled.length - 1] ?? null; setOpen(true); } else move(-1);
    }
    else if (e.key === 'Home' && open) { e.preventDefault(); setActive(enabled[0]); itemRefs.current[enabled[0]]?.focus(); }
    else if (e.key === 'End' && open) {
      e.preventDefault();
      const last = enabled[enabled.length - 1];
      setActive(last); itemRefs.current[last]?.focus();
    }
  };

  return (
    <span className={`ui-menu-wrap ${className}`} ref={wrapRef} onKeyDown={onKeyDown}>
      {trigger
        ? cloneElement(trigger, {
          ref: btnRef, 'aria-haspopup': 'menu', 'aria-expanded': open,
          onClick: e => { trigger.props.onClick?.(e); setOpen(v => !v); }
        })
        : (
          <button type="button" ref={btnRef} className={`btn${size === 'sm' ? ' btn-sm' : ''}`}
            aria-haspopup="menu" aria-expanded={open}
            onClick={() => setOpen(v => !v)}>
            {icon ? <Icon name={icon} size={15} /> : null}{label}
            <Icon name="chevronDown" size={14} />
          </button>
        )}
      {open ? (
        <div className="ui-menu" role="menu" ref={menuRef} data-align={align}
          data-pos={pos ? 'true' : 'false'}
          style={pos ? { left: pos.left, top: pos.top } : undefined}
          aria-label={label || '菜单'}>
          {items.map((item, i) => (item.separator
            ? <div key={`sep-${i}`} className="ui-menu-sep" role="separator" />
            : (
              <button key={item.key ?? item.label} type="button"
                role={item.checked !== undefined ? 'menuitemcheckbox' : 'menuitem'}
                aria-checked={item.checked !== undefined ? Boolean(item.checked) : undefined}
                ref={node => { itemRefs.current[i] = node; }}
                disabled={item.disabled || typeof item.onClick !== 'function'}
                title={typeof item.onClick !== 'function' && !item.disabled ? `${item.label}（未接线）` : item.label}
                className={`ui-menu-item${item.danger ? ' danger' : ''}${active === i ? ' ui-active' : ''}`}
                onMouseEnter={() => setActive(i)}
                onClick={() => { close(false); item.onClick?.(); }}>
                <span className="ui-menu-slot" aria-hidden="true">
                  {item.checked !== undefined
                    ? (item.checked ? <Icon name="check" size={14} /> : null)
                    : item.icon ? <Icon name={item.icon} size={15} /> : null}
                </span>
                <span className="ui-menu-label">{item.label}</span>
              </button>
            )))}
        </div>
      ) : null}
    </span>
  );
}

export function Tooltip({ label, children }) {
  ensureUiStyle();
  const [visible, setVisible] = useState(false);
  const tipId = useId();
  if (!label) return children;
  const child = isValidElement(children)
    ? cloneElement(children, { 'aria-describedby': visible ? tipId : undefined })
    : children;
  return (
    <span className="ui-tooltip-wrap"
      onMouseEnter={() => setVisible(true)}
      onMouseLeave={() => setVisible(false)}
      onFocus={() => setVisible(true)}
      onBlur={() => setVisible(false)}
      onKeyDown={e => { if (e.key === 'Escape') setVisible(false); }}>
      {child}
      {visible ? <span className="ui-tooltip" role="tooltip" id={tipId}>{label}</span> : null}
    </span>
  );
}

/* ================= 卡片 / 指标 ================= */
export function Card({ title, extra, pad, className = '', children, ...rest }) {
  return (
    <section className={`card ${className}`} {...rest}>
      {(title || extra) && (
        <header className="card-head">
          {title ? <h3>{title}</h3> : <span style={{ flex: 1 }} />}
          {extra}
        </header>
      )}
      {pad ? <div className="card-pad">{children}</div> : children}
    </section>
  );
}

/** KPI 卡：标签 + 数字 + 一行副信息，高度收敛（修旧版半截空白）。 */
export function Stat({ label, value, sub, icon, tone }) {
  return (
    <div className="card stat">
      <span className="stat-label">
        {icon ? <Icon name={icon} size={15} /> : null}{label}
      </span>
      <span className="stat-value" style={tone ? { color: `var(--${tone})` } : undefined}>
        {value ?? '—'}
      </span>
      <span className="stat-sub">{sub || ''}</span>
    </div>
  );
}

/* ================= 页头 / 工具栏 / 页签 ================= */
/** 页面内标题唯一出处：标题 + 说明 + 主操作区（顶栏只显示当前页名，不重复）。 */
export function PageHeader({ title, description, actions, children }) {
  return (
    <div className="page-head">
      <div className="page-head-text">
        <h1>{title}</h1>
        {description ? <p className="page-desc">{description}</p> : null}
        {children}
      </div>
      {actions ? <div className="page-head-actions">{actions}</div> : null}
    </div>
  );
}

export function Toolbar({ children, className = '' }) {
  return <div className={`toolbar ${className}`}>{children}</div>;
}
Toolbar.Spacer = function Spacer() { return <span className="spacer" />; };

/** tabs: [{key,label,disabled}]；value/onChange 受控。←/→/Home/End 键盘切换。 */
export function Tabs({ tabs, value, onChange, ariaLabel }) {
  ensureUiStyle();
  const refs = useRef([]);
  const enabled = tabs.map((t, i) => (t.disabled ? -1 : i)).filter(i => i >= 0);
  const focusTab = index => {
    refs.current[index]?.focus();
    onChange(tabs[index].key);
  };
  const onKeyDown = (e, index) => {
    const pos = enabled.indexOf(index);
    if (e.key === 'ArrowRight') { e.preventDefault(); focusTab(enabled[(pos + 1) % enabled.length]); }
    else if (e.key === 'ArrowLeft') {
      e.preventDefault();
      focusTab(enabled[(pos - 1 + enabled.length) % enabled.length]);
    } else if (e.key === 'Home') { e.preventDefault(); focusTab(enabled[0]); }
    else if (e.key === 'End') { e.preventDefault(); focusTab(enabled[enabled.length - 1]); }
  };
  return (
    <div className="tabs" role="tablist" aria-label={ariaLabel}>
      {tabs.map((t, i) => (
        <button key={t.key} type="button" role="tab" disabled={t.disabled}
          ref={node => { refs.current[i] = node; }}
          aria-selected={value === t.key}
          tabIndex={value === t.key || (!tabs.some(x => x.key === value) && i === enabled[0]) ? 0 : -1}
          className={`tab${value === t.key ? ' active' : ''}`}
          onKeyDown={e => onKeyDown(e, i)}
          onClick={() => onChange(t.key)}>
          {t.label}
        </button>
      ))}
    </div>
  );
}

/* ================= 标签 ================= */
export function Tag({ tone = 'neutral', dot, className, children }) {
  return (
    <span className={`tag tag-${tone}${className ? ` ${className}` : ''}`}>
      {dot ? <span className="dot" /> : null}{children}
    </span>
  );
}

/** 原始状态枚举 → 中文标签（未知值原样显示，避免信息丢失）。 */
export function StatusTag({ status }) {
  const meta = statusMeta(status);
  return <Tag tone={meta.tone} dot>{meta.label}</Tag>;
}

export function SeverityTag({ severity }) {
  const meta = severityMeta(severity);
  return <span className={`tag tag-sev-${meta.key}`}>{meta.label}</span>;
}

/* ================= 表单控件 ================= */
const CONTROL_TAGS = new Set(['input', 'select', 'textarea']);
/** 在子元素树中找第一个真实控件并注入 id/aria（包裹 div 时 label 仍关联控件）。
 *  字符串标签只穿透容器（div/span 等）；函数组件视为控件本身（Input/Select/Switch…）。 */
function injectControlProps(node, props, state) {
  if (state.done || !isValidElement(node)) return node;
  const isControl = CONTROL_TAGS.has(node.type) || typeof node.type === 'function'
    || (typeof node.type === 'object' && node.type !== null);
  if (isControl) {
    state.done = true;
    return cloneElement(node, {
      id: node.props.id || props.id,
      'aria-invalid': props.invalid ? true : node.props['aria-invalid'],
      'aria-describedby': props.descId || node.props['aria-describedby']
    });
  }
  if (node.props?.children) {
    return cloneElement(node, null,
      Children.map(node.props.children, child => injectControlProps(child, props, state)));
  }
  return node;
}

export function Field({ label, required, hint, error, children, htmlFor, inputId }) {
  ensureUiStyle();
  const autoId = useId();
  const controlId = inputId || htmlFor || autoId;
  const descId = `${autoId}-desc`;
  const state = { done: false };
  const control = Children.map(children, child => injectControlProps(child,
    { id: controlId, invalid: Boolean(error), descId: (error || hint) ? descId : undefined },
    state));
  return (
    <div className="field">
      {label ? (
        <label className="field-label" htmlFor={controlId}>
          {label}{required ? <span className="req" aria-hidden="true">*</span> : null}
          {required ? <span className="ui-sr-only">（必填）</span> : null}
        </label>
      ) : null}
      {control}
      {error ? <span className="field-error" id={descId} role="alert">{error}</span>
        : hint ? <span className="field-hint" id={descId}>{hint}</span> : null}
    </div>
  );
}

export function Input({ invalid, className = '', ...rest }) {
  return (
    <input className={`input${invalid ? ' invalid' : ''} ${className}`}
      aria-invalid={invalid || undefined} {...rest} />
  );
}

export function Textarea({ invalid, code, className = '', ...rest }) {
  return (
    <textarea className={`textarea${code ? ' code' : ''}${invalid ? ' invalid' : ''} ${className}`}
      aria-invalid={invalid || undefined} {...rest} />
  );
}

/** options: [{value,label,disabled}] / [{label,options:[...]}] 分组 / 字符串数组。 */
export function Select({ options = [], placeholder, invalid, className = '', children, value, defaultValue, ...rest }) {
  // BUG-32 state 值不在选项内时显式展示该旧值，避免显示与提交不一致
  const flatValues = [];
  const collect = list => {
    for (const o of list || []) {
      const opt = typeof o === 'object' ? o : { value: o };
      if (Array.isArray(opt.options)) collect(opt.options);
      else flatValues.push(String(opt.value));
    }
  };
  collect(options);
  const current = value ?? defaultValue;
  const staleValue = current !== undefined && current !== null && current !== ''
    && !flatValues.includes(String(current)) && !children ? String(current) : null;
  const renderOption = o => {
    const opt = typeof o === 'object' ? o : { value: o, label: o };
    if (Array.isArray(opt.options)) {
      return (
        <optgroup key={opt.label} label={opt.label}>
          {opt.options.map(renderOption)}
        </optgroup>
      );
    }
    return (
      <option key={String(opt.value)} value={opt.value} disabled={opt.disabled}>
        {opt.label}
      </option>
    );
  };
  return (
    <select className={`select${invalid || staleValue ? ' invalid' : ''} ${className}`}
      aria-invalid={invalid || staleValue ? true : undefined}
      title={staleValue ? `当前值「${staleValue}」不在可选范围内，请重新选择` : rest.title}
      value={value} defaultValue={defaultValue} {...rest}>
      {staleValue ? <option value={staleValue}>{staleValue}（已失效，请重选）</option> : null}
      {placeholder !== undefined ? <option value="">{placeholder}</option> : null}
      {options.map(renderOption)}
      {children}
    </select>
  );
}

export function Switch({ checked, onChange, disabled, label, ariaLabel, id }) {
  ensureUiStyle();
  // 轨道+标签同在一个 role=switch 按钮内：标签键盘可达、只有一个 Tab 停靠点
  return (
    <button type="button" id={id} role="switch" aria-checked={Boolean(checked)} disabled={disabled}
      aria-label={ariaLabel || (typeof label === 'string' ? label : undefined)}
      className="switch-wrap"
      onClick={() => onChange?.(!checked)}>
      <span className={`switch${checked ? ' on' : ''}`} aria-hidden="true" />
      {label ? <span>{label}</span> : null}
    </button>
  );
}

export function Checkbox({ checked, onChange, disabled, label, indeterminate, ariaLabel, id }) {
  ensureUiStyle();
  const ref = useRef(null);
  useEffect(() => {
    if (ref.current) ref.current.indeterminate = Boolean(indeterminate);
  }, [indeterminate]);
  return (
    <label className="check-row">
      <input ref={ref} id={id} type="checkbox" checked={Boolean(checked)} disabled={disabled}
        aria-label={ariaLabel}
        onChange={e => onChange?.(e.target.checked)} />
      {label ? <span>{label}</span> : null}
    </label>
  );
}

export function SearchInput({
  value, onChange, placeholder = '搜索…', width, onSubmit,
  clearable = true, onClear, ariaLabel, id
}) {
  ensureUiStyle();
  const clear = () => {
    if (onClear) onClear();
    else { onChange?.(''); onSubmit?.(''); }
  };
  return (
    <span className="search-input" role="search" style={width ? { width } : undefined}>
      <Icon name="search" size={16} />
      <input id={id} className="input" type="search" value={value ?? ''} placeholder={placeholder}
        aria-label={ariaLabel || placeholder}
        onChange={e => onChange?.(e.target.value)}
        onKeyDown={e => {
          if (e.key === 'Enter') onSubmit?.(e.target.value);
          else if (e.key === 'Escape' && value) { e.stopPropagation(); clear(); }
        }} />
      {clearable && value ? (
        <button type="button" className="search-clear" aria-label="清除搜索" onClick={clear}>
          <Icon name="x" size={14} />
        </button>
      ) : null}
    </span>
  );
}

/* ================= 空态 / 错误 / 提示 ================= */
export function Empty({ title = '暂无数据', description, icon = 'inbox', action }) {
  return (
    <div className="empty">
      <span className="empty-icon"><Icon name={icon} size={22} strokeWidth={1.6} /></span>
      <h3>{title}</h3>
      {description ? <p>{description}</p> : null}
      {action}
    </div>
  );
}

export function Alert({ tone = 'info', children, action }) {
  const icon = tone === 'error' || tone === 'warning' ? 'alert' : tone === 'success' ? 'check' : 'info';
  return (
    <div className={`alert alert-${tone}`}
      role={tone === 'error' ? 'alert' : 'status'}>
      <Icon name={icon} size={17} style={{ flex: 'none', marginTop: 2 }} />
      <div style={{ flex: 1, minWidth: 0 }}>{children}</div>
      {action}
    </div>
  );
}

export function ErrorState({ error, onRetry, title = '加载失败' }) {
  return (
    <div className="empty" role="alert">
      <span className="empty-icon" style={{ color: 'var(--danger)' }}>
        <Icon name="alert" size={22} strokeWidth={1.6} />
      </span>
      <h3>{title}</h3>
      <p>{errorMessage(error, '未知错误')}</p>
      {onRetry ? <Button icon="refresh" onClick={onRetry}>重试</Button> : null}
    </div>
  );
}

export function SkeletonRows({ rows = 5 }) {
  return (
    <div className="skeleton-rows" role="status" aria-busy="true" aria-label="加载中">
      {Array.from({ length: rows }, (_, i) => (
        <div key={i} className="skeleton" aria-hidden="true"
          style={{ height: 20, width: `${92 - (i % 3) * 14}%` }} />
      ))}
    </div>
  );
}

/* ================= 抽屉 / 弹窗 / 确认（焦点陷阱） ================= */
const FOCUSABLE = 'a[href],button:not(:disabled),input:not(:disabled),'
  + 'select:not(:disabled),textarea:not(:disabled),[tabindex]:not([tabindex="-1"])';
let scrollLockCount = 0;
const trapStack = [];

/**
 * 焦点陷阱：打开时记住触发元素并聚焦首个可聚焦项（优先 [data-autofocus] /
 * autoFocus / 正文区控件，避免先落在关闭按钮）；Tab 在容器内循环；
 * Esc 关闭；关闭后焦点返回触发元素；期间锁定 body 滚动（可嵌套计数）。
 */
function useFocusTrap(open, containerRef, onClose, initialFocus) {
  const restoreRef = useRef(null);
  const trapId = useId();
  // 回调走 ref：父级每次渲染传新 onClose 不重跑 effect，避免表单打字时抢焦点
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;
  const initialFocusRef = useRef(initialFocus);
  initialFocusRef.current = initialFocus;
  useEffect(() => {
    if (!open) return undefined;
    trapStack.push(trapId);
    restoreRef.current = document.activeElement;
    scrollLockCount += 1;
    const prevOverflow = document.body.style.overflow;
    document.body.style.overflow = 'hidden';
    const timer = setTimeout(() => {
      const root = containerRef.current;
      if (!root) return;
      const target = (initialFocusRef.current && root.querySelector(initialFocusRef.current))
        || root.querySelector('[data-autofocus]')
        || root.querySelector('.sheet-body input,.sheet-body select,.sheet-body textarea')
        || root.querySelector(FOCUSABLE)
        || root;
      target.focus?.();
    }, 0);
    const onKey = e => {
      if (trapStack[trapStack.length - 1] !== trapId) return; // 只处理最上层
      if (e.key === 'Escape') { e.stopPropagation(); onCloseRef.current?.(); return; }
      if (e.key !== 'Tab') return;
      const root = containerRef.current;
      if (!root) return;
      const items = [...root.querySelectorAll(FOCUSABLE)]
        .filter(el => el.offsetParent !== null || el === document.activeElement);
      if (!items.length) { e.preventDefault(); return; }
      const first = items[0]; const last = items[items.length - 1];
      if (e.shiftKey && document.activeElement === first) {
        e.preventDefault(); last.focus();
      } else if (!e.shiftKey && document.activeElement === last) {
        e.preventDefault(); first.focus();
      }
    };
    document.addEventListener('keydown', onKey, true);
    return () => {
      const idx = trapStack.indexOf(trapId);
      if (idx >= 0) trapStack.splice(idx, 1);
      clearTimeout(timer);
      document.removeEventListener('keydown', onKey, true);
      scrollLockCount = Math.max(0, scrollLockCount - 1);
      if (scrollLockCount === 0) document.body.style.overflow = prevOverflow;
      const restore = restoreRef.current;
      if (restore && document.contains(restore)) restore.focus?.();
    };
  }, [open, containerRef, trapId]);
}

export function Drawer({ open, title, onClose, footer, wide, initialFocus, dirty, children }) {
  ensureUiStyle();
  const ref = useRef(null);
  const titleId = useId();
  // BUG-27 脏表单关闭需确认（遮罩/Esc/× 同口径）
  const guardedClose = () => {
    if (dirty && !window.confirm('有未保存的修改，确定关闭并放弃吗？')) return;
    onClose?.();
  };
  useFocusTrap(open, ref, guardedClose, initialFocus);
  if (!open) return null;
  return (
    <div className="overlay" onMouseDown={e => { if (e.target === e.currentTarget) guardedClose(); }}>
      <aside ref={ref} className={`drawer${wide ? ' wide' : ''}`}
        role="dialog" aria-modal="true" aria-labelledby={titleId} tabIndex={-1}>
        <header className="sheet-head">
          <h3 className="ellipsis" id={titleId} title={typeof title === 'string' ? title : undefined}>{title}</h3>
          <IconBtn icon="x" label="关闭" plain onClick={guardedClose} />
        </header>
        <div className="sheet-body">{children}</div>
        {footer ? <footer className="sheet-foot">{footer}</footer> : null}
      </aside>
    </div>
  );
}

export function Modal({ open, title, onClose, footer, wide, initialFocus, closeDisabled, children }) {
  ensureUiStyle();
  const ref = useRef(null);
  const titleId = useId();
  // BUG-14: loading 中 Esc/遮罩/× 均不可关闭。
  const guardedClose = closeDisabled ? undefined : onClose;
  useFocusTrap(open, ref, guardedClose, initialFocus);
  if (!open) return null;
  return (
    <div className="overlay modal-wrap"
      onMouseDown={e => { if (e.target === e.currentTarget) guardedClose?.(); }}>
      <div ref={ref} className={`modal${wide ? ' wide' : ''}`}
        role="dialog" aria-modal="true" aria-labelledby={titleId} tabIndex={-1}>
        <header className="sheet-head">
          <h3 className="ellipsis" id={titleId} title={typeof title === 'string' ? title : undefined}>{title}</h3>
          <IconBtn icon="x" label="关闭" plain disabled={closeDisabled} onClick={guardedClose} />
        </header>
        <div className="sheet-body">{children}</div>
        {footer ? <footer className="sheet-foot">{footer}</footer> : null}
      </div>
    </div>
  );
}

/** 危险操作确认：requireText 需二次输入；默认聚焦「取消」防误触。 */
export function Confirm({
  open, title = '确认操作', message, confirmLabel = '确认', danger,
  loading, requireText, onConfirm, onCancel
}) {
  const [typed, setTyped] = useState('');
  useEffect(() => { if (open) setTyped(''); }, [open ]);
  return (
    <Modal open={open} title={title} onClose={onCancel} closeDisabled={loading}
      footer={(
        <>
          <Button onClick={onCancel} disabled={loading}
            {...(requireText ? {} : { 'data-autofocus': true })}>取消</Button>
          <Button variant={danger ? 'danger' : 'primary'} loading={loading}
            disabled={requireText ? typed !== requireText : false}
            onClick={onConfirm}>{confirmLabel}</Button>
        </>
      )}>
      <p>{message}</p>
      {requireText ? (
        <div style={{ marginTop: 16 }}>
          <Field label={`输入「${requireText}」以确认`}>
            <Input value={typed} onChange={e => setTyped(e.target.value)} autoFocus
              onKeyDown={e => {
                if (e.key === 'Enter' && typed === requireText && !loading) onConfirm?.(); // BUG-14 防重复提交
              }} />
          </Field>
        </div>
      ) : null}
    </Modal>
  );
}

/* ================= Toast（支持撤销动作） ================= */
const ToastContext = createContext(null);

/**
 * toast.success('已删除', { actionLabel: '撤销', onAction: restore, duration: 8000 })
 * duration 缺省：error/带动作 8000ms、warning 6000ms、普通 4200ms；0 = 不自动消失。
 * 悬停或键盘焦点在 toast 内（focus-within）暂停计时。
 */
export function ToastProvider({ children }) {
  ensureUiStyle();
  const [toasts, setToasts] = useState([]);
  const seq = useRef(0);
  const timers = useRef(new Map());

  const dismiss = useCallback(id => {
    const timer = timers.current.get(id);
    if (timer) { clearTimeout(timer); timers.current.delete(id); }
    setToasts(list => list.filter(t => t.id !== id));
  }, []);
  const armTimer = useCallback((id, duration) => {
    if (!duration) return;
    const old = timers.current.get(id); // BUG-36 重 arm 前清旧计时器
    if (old) clearTimeout(old);
    const timer = setTimeout(() => dismiss(id), duration);
    timers.current.set(id, timer);
  }, [dismiss]);
  const push = useCallback((message, tone = 'info', options = {}) => {
    const id = ++seq.current;
    const duration = options.duration
      ?? (options.onAction || tone === 'error' ? 8000 : tone === 'warning' ? 6000 : 4200);
    setToasts(list => {
      // BUG-36 上限 5：优先挤掉普通 info/success，保留 error/undo
      const next = [...list, {
        id, message, tone, duration,
        actionLabel: options.actionLabel, onAction: options.onAction
      }];
      while (next.length > 5) {
        const idx = next.findIndex(t => t.tone !== 'error' && !t.onAction);
        const [removed] = next.splice(idx >= 0 ? idx : 0, 1);
        const timer = timers.current.get(removed.id);
        if (timer) { clearTimeout(timer); timers.current.delete(removed.id); }
      }
      return next;
    });
    armTimer(id, duration);
    return id;
  }, [armTimer]);

  const toast = useMemo(() => ({
    info: (m, o) => push(m, 'info', o),
    success: (m, o) => push(m, 'success', o),
    warning: (m, o) => push(m, 'warning', o),
    error: (m, o) => push(m, 'error', o),
    /** 撤销型提示快捷方式：toast.undo('已删除', restore) */
    undo: (m, onAction, o = {}) => push(m, 'success', { actionLabel: '撤销', onAction, ...o }),
    dismiss
  }), [push, dismiss]);

  return (
    <ToastContext.Provider value={toast}>
      {children}
      <div className="toast-stack" aria-live="polite">
        {toasts.map(t => (
          <div key={t.id} className={`toast toast-${t.tone}`}
            role={t.tone === 'error' ? 'alert' : 'status'}
            onMouseEnter={() => {
              const timer = timers.current.get(t.id);
              if (timer) { clearTimeout(timer); timers.current.delete(t.id); }
            }}
            onMouseLeave={() => armTimer(t.id, t.duration)}
            onFocus={() => {
              const timer = timers.current.get(t.id);
              if (timer) { clearTimeout(timer); timers.current.delete(t.id); }
            }}
            onBlur={e => { if (!e.currentTarget.contains(e.relatedTarget)) armTimer(t.id, t.duration); }}>
            <Icon name={t.tone === 'success' ? 'check' : t.tone === 'info' ? 'info' : 'alert'}
              size={16}
              style={{
                flex: 'none', marginTop: 2,
                color: t.tone === 'success' ? 'var(--success)'
                  : t.tone === 'error' ? 'var(--danger)'
                    : t.tone === 'warning' ? 'var(--warning)' : 'var(--info)'
              }} />
            <span className="toast-message">{t.message}</span>
            {t.onAction ? (
              <button type="button" className="toast-action"
                onClick={() => { dismiss(t.id); t.onAction(); }}>
                {t.actionLabel || '撤销'}
              </button>
            ) : null}
            <IconBtn icon="x" label="关闭提示" plain size={14}
              onClick={() => dismiss(t.id)} />
          </div>
        ))}
      </div>
    </ToastContext.Provider>
  );
}

export function useToast() {
  const ctx = useContext(ToastContext);
  if (!ctx) throw new Error('useToast 必须在 ToastProvider 内使用');
  return ctx;
}

/* ================= JSON 查看器（可折叠） ================= */
function countNodes(value, cap = 3000) {
  if (!value || typeof value !== 'object') return 1;
  let n = 1;
  for (const v of Object.values(value)) {
    n += countNodes(v, cap);
    if (n > cap) return n;
  }
  return n;
}

function JsonNode({ name, value, path, collapsed, onToggle, depth }) {
  const isObject = value !== null && typeof value === 'object';
  const keyLabel = name !== undefined
    ? <><span className="json-key">"{name}"</span>: </> : null;
  if (!isObject) {
    const cls = value === null ? 'json-null'
      : typeof value === 'string' ? 'json-string'
        : typeof value === 'number' ? 'json-number' : 'json-bool';
    const text = typeof value === 'string' ? `"${value}"` : String(value);
    return (
      <div className="json-node">{keyLabel}<span className={cls} title={text}>{text}</span></div>
    );
  }
  const entries = Array.isArray(value)
    ? value.map((v, i) => [i, v]) : Object.entries(value);
  const openBracket = Array.isArray(value) ? '[' : '{';
  const closeBracket = Array.isArray(value) ? ']' : '}';
  const isCollapsed = collapsed.has(path);
  const summary = Array.isArray(value) ? `${entries.length} 项` : `${entries.length} 个字段`;
  return (
    <div className="json-node">
      {keyLabel}
      <button type="button" className="json-toggle" aria-expanded={!isCollapsed}
        aria-label={`${isCollapsed ? '展开' : '折叠'}${name !== undefined ? ` ${name}` : ' JSON'}`}
        onClick={() => onToggle(path)}>
        {isCollapsed ? '▸' : '▾'} {openBracket}
      </button>
      {isCollapsed ? (
        <span className="json-summary"> … {closeBracket}（{summary}）</span>
      ) : entries.length === 0 ? (
        <span>{closeBracket}</span>
      ) : (
        <>
          <div className="json-children">
            {entries.map(([k, v]) => (
              <JsonNode key={k} name={Array.isArray(value) ? undefined : k} value={v}
                path={`${path}.${k}`} collapsed={collapsed} onToggle={onToggle}
                depth={depth + 1} />
            ))}
          </div>
          <div>{closeBracket}</div>
        </>
      )}
    </div>
  );
}

/**
 * 对象/数组 → 可折叠树（默认全展开，工具条可折叠全部/复制）；
 * 字符串先尝试 JSON.parse；超大 JSON（>3000 节点）回退纯文本防卡死。
 * collapsible=false 时保持 v1 纯文本外观。
 */
export function JsonView({ value, maxHeight, collapsible = true }) {
  ensureUiStyle();
  const toast = useContext(ToastContext);
  const [collapsed, setCollapsed] = useState(() => new Set());
  const [copied, setCopied] = useState(false);
  const parsed = useMemo(() => {
    if (value === undefined || value === null) return { kind: 'empty' };
    if (typeof value === 'string') {
      try { return { kind: 'json', data: JSON.parse(value) }; }
      catch { return { kind: 'text', text: value }; }
    }
    return { kind: 'json', data: value };
  }, [value]);
  const pretty = useMemo(() => {
    if (parsed.kind !== 'json') return parsed.text || '—';
    try { return JSON.stringify(parsed.data, null, 2); } catch { return String(parsed.data); }
  }, [parsed]);

  if (parsed.kind === 'empty') return <span className="faint">—</span>;
  const isTree = collapsible && parsed.kind === 'json'
    && parsed.data !== null && typeof parsed.data === 'object'
    && countNodes(parsed.data) <= 3000;
  if (!isTree) {
    return <pre className="json-view" style={maxHeight ? { maxHeight } : undefined}>{pretty}</pre>;
  }

  const collectPaths = (node, path, depth, out) => {
    if (!node || typeof node !== 'object') return;
    if (depth >= 1) out.add(path);
    Object.entries(node).forEach(([k, v]) => collectPaths(v, `${path}.${k}`, depth + 1, out));
  };
  return (
    <div>
      <div className="json-tools">
        <button type="button" className="json-tool" onClick={() => setCollapsed(new Set())}>
          展开全部
        </button>
        <button type="button" className="json-tool" onClick={() => {
          const out = new Set();
          collectPaths(parsed.data, '$', 0, out);
          setCollapsed(out);
        }}>折叠全部</button>
        <button type="button" className="json-tool" onClick={async () => {
          if (await copyToClipboard(pretty, toast, 'JSON 已复制')) {
            setCopied(true);
            setTimeout(() => setCopied(false), 1600);
          }
        }}>{copied ? '已复制' : '复制'}</button>
      </div>
      <div className="json-view json-tree" style={maxHeight ? { maxHeight } : undefined}>
        <JsonNode value={parsed.data} path="$" collapsed={collapsed} depth={0}
          onToggle={path => setCollapsed(prev => {
            const next = new Set(prev);
            if (next.has(path)) next.delete(path); else next.add(path);
            return next;
          })} />
      </div>
    </div>
  );
}

/* ================= Markdown（代码块复制） ================= */
marked.setOptions({ gfm: true, breaks: true });

/** marked 渲染 + DOMPurify 净化；外链新窗口；代码块右上角复制按钮。 */
export function MarkdownView({ source, className = '' }) {
  ensureUiStyle();
  const ref = useRef(null);
  const toast = useContext(ToastContext);
  const toastRef = useRef(toast);
  toastRef.current = toast;
  // BUG-39: 长文流式更新节流渲染（>8000 字时最多每 250ms 全量解析一次，
  // 停止更新后 300ms 内刷到最新），避免每帧 marked+DOMPurify 的 O(n^2) 卡顿。
  const [displaySource, setDisplaySource] = useState(source);
  const lastRenderRef = useRef(0);
  useEffect(() => {
    const text = source ? String(source) : '';
    if (text.length <= 8000) { setDisplaySource(source); return undefined; }
    const wait = Math.max(0, 250 - (Date.now() - lastRenderRef.current));
    const timer = setTimeout(() => {
      lastRenderRef.current = Date.now();
      setDisplaySource(source);
    }, wait === 0 ? 0 : Math.min(wait, 300));
    return () => clearTimeout(timer);
  }, [source]);
  const html = useMemo(() => {
    if (!displaySource) return '';
    const raw = marked.parse(String(displaySource));
    return DOMPurify.sanitize(raw, { ADD_ATTR: ['target', 'rel'] });
  }, [displaySource]);

  useEffect(() => {
    const root = ref.current;
    if (!root) return undefined;
    root.querySelectorAll('a[href]').forEach(a => {
      if (/^https?:\/\//i.test(a.getAttribute('href') || '')) {
        a.setAttribute('target', '_blank');
        a.setAttribute('rel', 'noopener noreferrer');
      }
    });
    const buttons = [];
    root.querySelectorAll('pre').forEach(pre => {
      pre.classList.add('md-has-copy');
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'md-copy-btn';
      btn.textContent = '复制';
      btn.setAttribute('aria-label', '复制代码');
      btn.addEventListener('click', async () => {
        // BUG-39: 无 code 子元素时克隆并剔除复制按钮，避免把「复制」文案一并复制。
        let code = pre.querySelector('code')?.innerText;
        if (code === undefined) {
          const clone = pre.cloneNode(true);
          clone.querySelectorAll('.md-copy-btn').forEach(node => node.remove());
          code = clone.innerText;
        }
        const ok = await copyToClipboard(code.replace(/\n$/, ''), toastRef.current, '代码已复制');
        btn.textContent = ok ? '已复制' : '复制失败';
        setTimeout(() => { btn.textContent = '复制'; }, 1600);
      });
      pre.appendChild(btn);
      buttons.push(btn);
    });
    return () => buttons.forEach(b => b.remove());
  }, [html]);

  if (!source) return <span className="faint">—</span>;
  return (
    <div ref={ref} className={`markdown ${className}`}
      dangerouslySetInnerHTML={{ __html: html }} />
  );
}
