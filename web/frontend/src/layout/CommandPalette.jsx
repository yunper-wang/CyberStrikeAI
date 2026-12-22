import { useEffect, useMemo, useRef, useState } from 'react';
import { Icon } from '../components/icons.jsx';

/** 最近访问页面（命令面板置顶），只存 pageId 数组。 */
const RECENT_KEY = 'cyberstrike-recent-pages';
const RECENT_MAX = 6;

export function recordRecentPage(pageId) {
  if (!pageId) return;
  try {
    const prev = readRecentPages().filter(id => id !== pageId);
    localStorage.setItem(RECENT_KEY, JSON.stringify([pageId, ...prev].slice(0, RECENT_MAX)));
  } catch { /* 隐私模式忽略 */ }
}

export function readRecentPages() {
  try {
    const parsed = JSON.parse(localStorage.getItem(RECENT_KEY) || '[]');
    return Array.isArray(parsed) ? parsed.filter(id => typeof id === 'string') : [];
  } catch {
    return [];
  }
}

/**
 * 模态焦点管理（命令面板/快捷键帮助共用）：打开时聚焦初始元素、
 * Tab 在容器内循环、关闭时把焦点还给打开前的元素。
 */
export function useDialogFocus(open, containerRef, initialRef, onClose) {
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;
  useEffect(() => {
    if (!open) return undefined;
    const previouslyFocused = document.activeElement;
    const focusTimer = setTimeout(() => initialRef.current?.focus(), 0);
    const onKeyDown = e => {
      if (e.key === 'Escape' && onCloseRef.current) {
        e.preventDefault();
        e.stopPropagation();
        onCloseRef.current();
        return;
      }
      if (e.key !== 'Tab' || !containerRef.current) return;
      const focusables = containerRef.current.querySelectorAll(
        'button:not(:disabled):not([tabindex="-1"]), input:not(:disabled), [href], [tabindex]:not([tabindex="-1"])'
      );
      if (!focusables.length) return;
      const first = focusables[0];
      const last = focusables[focusables.length - 1];
      if (e.shiftKey && document.activeElement === first) {
        e.preventDefault();
        last.focus();
      } else if (!e.shiftKey && document.activeElement === last) {
        e.preventDefault();
        first.focus();
      }
    };
    document.addEventListener('keydown', onKeyDown, true);
    return () => {
      clearTimeout(focusTimer);
      document.removeEventListener('keydown', onKeyDown, true);
      if (previouslyFocused && document.contains(previouslyFocused)) {
        previouslyFocused.focus();
      }
    };
  }, [open, containerRef, initialRef]);
}

/** 页面常用别名（中文口语 + 英文缩写），只用于搜索匹配，不改页面契约。 */
const PAGE_ALIASES = {
  dashboard: '首页 概览 总览 home overview',
  chat: '对话 聊天 新建对话 ai assistant',
  'deep-assessments': '测评 评估 渗透 assessment',
  security: '防护 审批 hitl guard',
  projects: '项目 project',
  assets: '资产 asset cmdb',
  vulnerabilities: '漏洞 vuln vulnerability cve',
  tasks: '任务 task job',
  workflows: '工作流 编排 workflow',
  webshell: 'webshell shell 终端',
  c2: 'c2 会话 session',
  'chat-files': '文件 file',
  'plugin-hub': '插件 能力 plugin',
  mcp: 'mcp 工具 tool',
  knowledge: '知识库 文档 knowledge',
  skills: '技能 skill',
  agents: '智能体 agent',
  'roles-management': '角色 role',
  'platform-rbac': '权限 rbac 授权',
  settings: '设置 配置 setting config',
  'api-docs': 'api 接口 文档 docs'
};

function scoreMatch(query, fields) {
  let best = -1;
  for (const field of fields) {
    const value = field.toLowerCase();
    if (value.startsWith(query)) best = Math.max(best, 3);
    else if (value.includes(query)) best = Math.max(best, 2);
  }
  return best;
}

/**
 * ⌘K 命令面板：搜全部可见页面 + 常用动作，空查询时置顶最近访问。
 * aria combobox/listbox 语义，↑↓/Enter/Esc 全键盘可用，焦点陷阱与返回焦点。
 * pages: [{id,label,icon,group}]（已按权限过滤）；actions: [{id,label,icon,hint,keywords,run}]。
 */
export default function CommandPalette({
  open, onClose, pages, actions, currentPageId, onNavigate
}) {
  const [query, setQuery] = useState('');
  const [activeIndex, setActiveIndex] = useState(0);
  const [recentIds, setRecentIds] = useState([]);
  const containerRef = useRef(null);
  const inputRef = useRef(null);
  const listRef = useRef(null);
  const suppressHover = useRef(false); // 滚动时抑制 hover 抢选中
  const mousePos = useRef(null);
  useDialogFocus(open, containerRef, inputRef, onClose);

  useEffect(() => {
    if (open) {
      setQuery('');
      setActiveIndex(0);
      setRecentIds(readRecentPages());
    }
  }, [open ]);

  const sections = useMemo(() => {
    const pageItem = (page, hint) => ({
      key: `page:${page.id}`,
      label: page.label,
      icon: page.icon,
      hint: page.id === currentPageId ? '当前页' : (hint || page.group),
      fields: [page.label, page.id, page.group || '', PAGE_ALIASES[page.id] || ''],
      run: () => onNavigate(page.id)
    });
    const actionItem = action => ({
      key: `action:${action.id}`,
      label: action.label,
      icon: action.icon,
      hint: action.hint || '动作',
      fields: [action.label, action.keywords || ''],
      run: action.run
    });

    const q = query.trim().toLowerCase();
    if (q) {
      const matched = [
        ...pages.map(p => pageItem(p)),
        ...actions.map(actionItem)
      ]
        .map(item => ({ item, score: scoreMatch(q, item.fields) }))
        .filter(entry => entry.score >= 0)
        .sort((a, b) => b.score - a.score)
        .map(entry => entry.item);
      return matched.length ? [{ id: 'results', label: '匹配结果', items: matched }] : [];
    }

    const byId = new Map(pages.map(p => [p.id, p]));
    // 最近访问排除当前页（当前页仍在下方分组中以「当前页」标注）
    const recent = recentIds.filter(id => id !== currentPageId)
      .map(id => byId.get(id)).filter(Boolean);
    const recentSet = new Set(recent.map(p => p.id));
    const result = [];
    if (recent.length) {
      result.push({ id: 'recent', label: '最近访问', items: recent.map(p => pageItem(p, '最近')) });
    }
    if (actions.length) {
      result.push({ id: 'actions', label: '常用动作', items: actions.map(actionItem) });
    }
    const groups = new Map();
    for (const page of pages) {
      if (recentSet.has(page.id)) continue;
      const group = page.group || '页面';
      if (!groups.has(group)) groups.set(group, []);
      groups.get(group).push(pageItem(page));
    }
    for (const [group, items] of groups) {
      result.push({ id: `group:${group}`, label: group, items });
    }
    return result;
  }, [query, pages, actions, currentPageId, onNavigate, recentIds]);

  const flatItems = useMemo(() => sections.flatMap(s => s.items), [sections]);

  useEffect(() => { setActiveIndex(0); }, [query]);
  useEffect(() => {
    if (activeIndex >= flatItems.length) setActiveIndex(Math.max(0, flatItems.length - 1));
  }, [flatItems.length, activeIndex]);
  useEffect(() => {
    listRef.current
      ?.querySelector(`[data-palette-index="${activeIndex}"]`)
      ?.scrollIntoView({ block: 'nearest' });
  }, [activeIndex]);

  if (!open) return null;

  const runItem = item => {
    if (!item) return;
    onClose();
    item.run();
  };

  const onInputKeyDown = e => {
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      if (!flatItems.length) return;
      const delta = e.key === 'ArrowDown' ? 1 : -1;
      setActiveIndex(i => (i + delta + flatItems.length) % flatItems.length);
    } else if (e.key === 'Home') {
      e.preventDefault();
      setActiveIndex(0);
    } else if (e.key === 'End') {
      e.preventDefault();
      setActiveIndex(Math.max(0, flatItems.length - 1));
    } else if (e.key === 'Enter') {
      e.preventDefault();
      runItem(flatItems[activeIndex]);
    } else if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      onClose();
    }
  };

  let index = -1;
  return (
    <div className="palette-overlay"
      onMouseDown={e => { if (e.target === e.currentTarget) onClose(); }}>
      <div className="palette" ref={containerRef} role="dialog" aria-modal="true"
        aria-label="命令面板">
        <div className="palette-input-row">
          <Icon name="search" size={19} />
          <input
            ref={inputRef}
            className="palette-input"
            type="text"
            role="combobox"
            aria-expanded="true"
            aria-controls="command-palette-listbox"
            aria-activedescendant={flatItems[activeIndex]
              ? `palette-item-${activeIndex}` : undefined}
            aria-autocomplete="list"
            aria-label="搜索页面与动作"
            placeholder="搜索页面与动作…"
            value={query}
            onChange={e => setQuery(e.target.value)}
            onKeyDown={onInputKeyDown}
          />
          <span className="kbd" aria-hidden="true">Esc</span>
        </div>
        <div className="palette-list" ref={listRef} role="listbox"
          id="command-palette-listbox" aria-label="页面与动作"
          onScroll={() => { suppressHover.current = true; }}
          onMouseMove={e => {
            const pos = mousePos.current;
            if (!pos || Math.abs(e.clientX - pos.x) + Math.abs(e.clientY - pos.y) > 2) {
              suppressHover.current = false;
            }
            mousePos.current = { x: e.clientX, y: e.clientY };
          }}>
          {sections.length === 0 ? (
            <p className="palette-empty" role="status">
              没有匹配「{query.trim()}」的页面或动作，换个关键词试试。
            </p>
          ) : sections.map(section => (
            <div key={section.id} role="group" aria-label={section.label}>
              <div className="palette-group-label" aria-hidden="true">{section.label}</div>
              {section.items.map(item => {
                index += 1;
                const itemIndex = index;
                const active = itemIndex === activeIndex;
                return (
                  <button
                    key={item.key}
                    type="button"
                    id={`palette-item-${itemIndex}`}
                    data-palette-index={itemIndex}
                    className={`palette-item${active ? ' active' : ''}`}
                    role="option"
                    aria-selected={active}
                    tabIndex={-1}
                    onMouseEnter={() => { if (!suppressHover.current) setActiveIndex(itemIndex); }}
                    onClick={() => runItem(item)}
                  >
                    <Icon name={item.icon} size={17} />
                    <span className="palette-label">{item.label}</span>
                    <span className="palette-hint">{item.hint}</span>
                    <span className="palette-enter" aria-hidden="true">
                      <Icon name="enter" size={15} />
                    </span>
                  </button>
                );
              })}
            </div>
          ))}
        </div>
        <div className="palette-foot" aria-hidden="true">
          <span><span className="kbd">↑</span><span className="kbd">↓</span> 选择</span>
          <span><span className="kbd">Enter</span> 打开</span>
          <span><span className="kbd">Esc</span> 关闭</span>
        </div>
      </div>
    </div>
  );
}
