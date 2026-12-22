import { useEffect, useRef, useState } from 'react';
import { Button, useToast } from '../../components/ui.jsx';
import { errorMessage } from '../../lib/http.js';

/**
 * 自绘终端（无 xterm / 无 WebSocket，契约盘点 §6.2）：输出区追加条目 + 单行输入逐条发送。
 * - Enter 执行，↑/↓ 翻命令历史（history 由父级持有，可持久化），Ctrl+L 清屏。
 * - onExecute(command) 返回 { ok, output, error } 或字符串；抛错显示为错误行。
 * - queuedCommand { command, nonce } 变化时自动执行一次（历史重跑用）。
 */
export default function Terminal({
  prompt = '$',
  disabled = false,
  disabledHint = '当前账号没有执行命令的权限',
  placeholder = '输入命令，Enter 执行，↑/↓ 翻历史',
  history = [],
  onCommand,
  onExecute,
  queuedCommand,
  welcome,
  connectionState = 'unknown',
  connectionLabel,
  lastActivityAt,
  latencyMs,
  onReconnect
}) {
  const toast = useToast();
  const [entries, setEntries] = useState(() =>
    welcome ? [{ kind: 'sys', text: welcome }] : []);
  const [input, setInput] = useState('');
  const [running, setRunning] = useState(false);
  const [lastRunMs, setLastRunMs] = useState(null);
  const [localActivityAt, setLocalActivityAt] = useState(null);
  const [failed, setFailed] = useState(false);
  const [atBottom, setAtBottom] = useState(true);
  const scrollRef = useRef(null);
  const inputRef = useRef(null);
  const historyIndexRef = useRef(-1);
  const draftRef = useRef('');
  const lastQueuedRef = useRef(null);

  const atBottomRef = useRef(true);
  const scrollToBottom = () => {
    const el = scrollRef.current;
    if (el) el.scrollTop = el.scrollHeight;
    atBottomRef.current = true;
    setAtBottom(true);
  };
  /* 仅当用户停留在底部时跟随新输出；上翻查看历史时不打断 */
  useEffect(() => {
    if (atBottomRef.current) scrollToBottom();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [entries, running]);
  const onScroll = () => {
    const el = scrollRef.current;
    if (!el) return;
    const near = el.scrollHeight - el.scrollTop - el.clientHeight < 48;
    atBottomRef.current = near;
    setAtBottom(near);
  };

  const append = entry => setEntries(list => [...list.slice(-499), entry]);

  const run = async raw => {
    const command = String(raw ?? '').trim();
    if (!command || running) return;
    if (disabled) { toast.warning(disabledHint); return; }
    atBottomRef.current = true;
    append({ kind: 'cmd', text: command });
    setInput('');
    historyIndexRef.current = -1;
    draftRef.current = '';
    onCommand?.(command);
    setRunning(true);
    setFailed(false);
    const startedAt = Date.now();
    try {
      const result = await onExecute(command);
      const output = typeof result === 'string' ? result : result?.output;
      const error = typeof result === 'object' ? result?.error : '';
      if (output) append({ kind: 'out', text: String(output).replace(/\n$/, '') });
      if (error) append({ kind: 'err', text: String(error) });
      if (!output && !error) {
        append({
          kind: result?.ok === false ? 'err' : 'sys',
          text: result?.ok === false ? '执行失败（无输出）' : '（无输出）'
        });
      }
    } catch (err) {
      setFailed(true);
      append({ kind: 'err', text: errorMessage(err, '执行失败') });
    } finally {
      setLastRunMs(Date.now() - startedAt);
      setLocalActivityAt(new Date().toISOString());
      setRunning(false);
      inputRef.current?.focus();
    }
  };

  useEffect(() => {
    if (!queuedCommand?.command || queuedCommand.nonce === lastQueuedRef.current) return;
    lastQueuedRef.current = queuedCommand.nonce;
    run(queuedCommand.command);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [queuedCommand]);

  const onKeyDown = e => {
    if (e.key === 'Enter') {
      e.preventDefault();
      run(input);
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      if (!history.length) return;
      if (historyIndexRef.current === -1) draftRef.current = input;
      const next = historyIndexRef.current === -1
        ? history.length - 1
        : Math.max(0, historyIndexRef.current - 1);
      historyIndexRef.current = next;
      setInput(history[next] || '');
    } else if (e.key === 'ArrowDown') {
      e.preventDefault();
      if (historyIndexRef.current === -1) return;
      const next = historyIndexRef.current + 1;
      if (next >= history.length) {
        historyIndexRef.current = -1;
        setInput(draftRef.current);
      } else {
        historyIndexRef.current = next;
        setInput(history[next] || '');
      }
    } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'l') {
      e.preventDefault();
      setEntries([]);
    }
  };

  const copyAll = async () => {
    if (!entries.length) { toast.info('终端暂无内容可复制'); return; }
    const text = entries
      .map(en => (en.kind === 'cmd' ? `${prompt} ${en.text}` : en.text))
      .join('\n');
    try {
      await navigator.clipboard.writeText(text);
      toast.success('终端内容已复制');
    } catch {
      toast.error('复制失败，请手动选择文本');
    }
  };

  const colorOf = kind => (kind === 'cmd' ? 'var(--terminal-cmd, #5fd3bf)'
    : kind === 'err' ? 'var(--terminal-error, #fca5a5)'
      : kind === 'sys' ? 'var(--terminal-muted, #a8a499)'
        : 'var(--terminal-text, #ece9e0)');
  const stateMeta = {
    online: ['已连接', '#4ade80'],
    offline: ['已断线', '#f87171'],
    probing: ['连接检测中', '#7dd3fc'],
    unknown: ['连接状态未检测', '#a8a499']
  }[connectionState] || ['连接状态未检测', '#a8a499'];
  const activityAt = localActivityAt || lastActivityAt;
  const activityText = activityAt
    ? new Date(activityAt).toLocaleTimeString('zh-CN', { hour12: false }) : '';

  return (
    <div className="csai-term" style={{
      '--terminal-bg': 'var(--code-bg, #201e1a)',
      '--terminal-text': '#ece9e0',
      '--terminal-text-strong': '#f7f5ee',
      '--terminal-muted': '#b3afa2',
      '--terminal-cmd': '#5fd3bf',
      '--terminal-error': '#fca5a5',
      '--terminal-border': 'rgba(236, 233, 224, .16)',
      '--terminal-hover': 'rgba(236, 233, 224, .14)',
      display: 'flex', flexDirection: 'column', minHeight: 0, flex: 1,
      background: 'var(--terminal-bg)', color: 'var(--terminal-text)', borderRadius: 'var(--radius-lg)', overflow: 'hidden', border: '1px solid var(--code-border, var(--terminal-border))', fontFamily: 'var(--font-mono)'
    }}>
      <style>{`
        .csai-term .btn-ghost{color:var(--terminal-text)}
        .csai-term .btn-ghost:hover:not(:disabled){background:var(--terminal-hover);color:var(--terminal-text-strong)}
        .csai-term .btn-ghost:active:not(:disabled){background:rgba(236,233,224,.22);color:var(--terminal-text-strong)}
        .csai-term .btn-ghost:focus-visible,.csai-term .btn-primary:focus-visible{outline:2px solid var(--terminal-cmd);outline-offset:1px}
        .csai-term .term-scroll:focus-visible{outline:2px solid var(--terminal-cmd);outline-offset:-2px}
        .csai-term .term-input-row:focus-within{box-shadow:inset 0 0 0 2px var(--terminal-cmd)}
        .csai-term .term-input::placeholder{color:var(--terminal-muted);opacity:.85}
      `}</style>
      <div style={{
        display: 'flex', alignItems: 'center', gap: 8, padding: '6px 10px',
        borderBottom: '1px solid var(--terminal-border)', color: 'var(--terminal-muted)', fontSize: 'var(--fs-sm)'
      }}>
        <span className="mono">{prompt}</span>
        <span role="status" style={{ display: 'inline-flex', gap: 6, alignItems: 'center', flexWrap: 'wrap' }}>
          <span aria-hidden="true" style={{ width: 8, height: 8, borderRadius: '50%', background: stateMeta[1], display: 'inline-block' }} />
          {connectionLabel || stateMeta[0]}
          {' · '}{running ? '执行中…' : disabled ? disabledHint : '就绪'}
          {latencyMs !== undefined && latencyMs !== null && latencyMs !== ''
            && Number.isFinite(Number(latencyMs))
            ? ` · 延迟 ${Math.round(Number(latencyMs))} 毫秒` : ''}
          {lastRunMs !== null && !running
            ? ` · 上条耗时 ${lastRunMs < 1000 ? `${lastRunMs} 毫秒` : `${(lastRunMs / 1000).toFixed(1)} 秒`}` : ''}
          {activityText ? ` · 最后活动 ${activityText}` : ''}
        </span>
        <span style={{ flex: 1 }} />
        {!atBottom ? (
          <Button variant="ghost" size="sm" icon="chevronDown" onClick={scrollToBottom}>回到底部</Button>
        ) : null}
        <Button variant="ghost" size="sm" icon="copy" onClick={copyAll}
          disabled={!entries.length}>复制</Button>
        <Button variant="ghost" size="sm" title="清屏（Ctrl+L）"
          disabled={!entries.length}
          onClick={() => { setEntries([]); scrollToBottom(); }}>清屏</Button>
      </div>
      {(connectionState === 'offline' || failed) ? (
        <div role="alert" style={{
          display: 'flex', gap: 10, alignItems: 'center', flexWrap: 'wrap',
          padding: '8px 12px', fontSize: 'var(--fs-sm)',
          color: 'var(--terminal-error, #fca5a5)',
          borderBottom: '1px solid var(--terminal-border)',
          background: 'rgba(220, 38, 38, .18)'
        }}>
          <span>{connectionState === 'offline'
            ? '连接已断开，命令可能无法送达。'
            : '上一条命令执行失败，可能是连接已断开。'}</span>
          {onReconnect ? (
            <Button variant="ghost" size="sm" icon="refresh" onClick={onReconnect}>
              重新检测连接
            </Button>
          ) : <span>请用上方「测试连接」或刷新会话状态后重试。</span>}
        </div>
      ) : null}
      <div ref={scrollRef} className="term-scroll" role="log" aria-label="终端输出"
        aria-live="off" tabIndex={0} onScroll={onScroll}
        onClick={() => inputRef.current?.focus()}
        style={{
          flex: 1, minHeight: 260, overflowY: 'auto', padding: '12px 14px',
          fontFamily: 'var(--font-mono)', fontSize: 'var(--fs-sm)', lineHeight: 1.65,
          whiteSpace: 'pre-wrap', wordBreak: 'break-all', cursor: 'text'
        }}>
        {entries.length === 0 && !running ? (
          <div style={{ color: 'var(--terminal-muted, #8a877c)' }}>暂无输出，在下方输入命令开始。</div>
        ) : null}
        {entries.map((en, i) => (
          <div key={i} style={{ color: colorOf(en.kind) }}>
            {en.kind === 'cmd' ? `${prompt} ${en.text}` : en.text}
          </div>
        ))}
        {running ? <div style={{ color: 'var(--terminal-muted, #a8a499)' }}>执行中…</div> : null}
      </div>
      <div className="term-input-row" style={{
        display: 'flex', alignItems: 'center', gap: 8, padding: '8px 12px',
        borderTop: '1px solid var(--terminal-border)'
      }}>
        <span className="mono" style={{ color: 'var(--terminal-cmd, #5fd3bf)', flex: 'none' }}>{prompt}</span>
        <input ref={inputRef} className="term-input" value={input} disabled={disabled || running}
          placeholder={disabled ? disabledHint : placeholder}
          onChange={e => setInput(e.target.value)} onKeyDown={onKeyDown}
          aria-label="命令输入" autoComplete="off" spellCheck={false}
          style={{
            flex: 1, minWidth: 0, background: 'transparent', border: 0, outline: 'none',
            color: 'var(--terminal-text-strong, #f2f0ea)', fontFamily: 'var(--font-mono)', fontSize: 'var(--fs-md)'
          }} />
        <Button variant="primary" size="sm" icon="send" loading={running}
          disabled={disabled || !input.trim()} onClick={() => run(input)}>执行</Button>
      </div>
    </div>
  );
}
