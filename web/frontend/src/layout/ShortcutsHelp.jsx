import { useRef } from 'react';
import { Icon } from '../components/icons.jsx';
import { useDialogFocus } from './CommandPalette.jsx';

/** 快捷键清单：只列已实现的键（AppLayout 全局监听 + 命令面板内）。 */
const SHORTCUTS = [
  { keys: [['⌘', 'K'], ['Ctrl', 'K']], desc: '打开命令面板（搜索页面与动作）' },
  { keys: [['?']], desc: '打开快捷键帮助（输入框内不触发）' },
  { keys: [['↑'], ['↓']], desc: '命令面板内移动选择' },
  { keys: [['Enter']], desc: '命令面板内打开选中项' },
  { keys: [['Esc']], desc: '关闭命令面板 / 弹窗 / 菜单 / 移动端导航' },
  { keys: [['Tab']], desc: '在控件间移动焦点（弹窗内循环）' }
];

/** 快捷键帮助弹窗（? 打开）：焦点陷阱与返回焦点与命令面板一致。 */
export default function ShortcutsHelp({ open, onClose }) {
  const containerRef = useRef(null);
  const closeRef = useRef(null);
  useDialogFocus(open, containerRef, closeRef, onClose);

  if (!open) return null;

  return (
    <div className="overlay modal-wrap"
      onMouseDown={e => { if (e.target === e.currentTarget) onClose(); }}
      onKeyDown={e => { if (e.key === 'Escape') { e.stopPropagation(); onClose(); } }}>
      <div className="modal" ref={containerRef} role="dialog" aria-modal="true"
        aria-labelledby="shortcuts-help-title">
        <header className="sheet-head">
          <Icon name="keyboard" size={19} />
          <h3 id="shortcuts-help-title">键盘快捷键</h3>
          <button type="button" ref={closeRef} className="icon-btn plain"
            aria-label="关闭快捷键帮助" onClick={onClose}>
            <Icon name="x" size={17} />
          </button>
        </header>
        <div className="sheet-body">
          <div className="shortcut-list">
            {SHORTCUTS.map(shortcut => (
              <div className="shortcut-row" key={shortcut.desc}>
                <span className="shortcut-desc">{shortcut.desc}</span>
                <span className="shortcut-keys">
                  {shortcut.keys.map((combo, i) => (
                    <span key={combo.join('+')} style={{ display: 'inline-flex', gap: 4, alignItems: 'center' }}>
                      {i > 0 ? <span aria-hidden="true">或</span> : null}
                      {combo.map(key => <span className="kbd" key={key}>{key}</span>)}
                    </span>
                  ))}
                </span>
              </div>
            ))}
          </div>
        </div>
      </div>
    </div>
  );
}
