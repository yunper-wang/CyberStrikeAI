import { useCallback, useEffect, useId, useRef, useState } from 'react';
import { Alert, Button, Card, Tag, Toolbar } from '../../components/ui.jsx';
import { pluginApi, pluginErrorText, pluginStateMeta } from './api.js';

/**
 * 插件工作区（embed）：POST /plugins/installs/{id}/embed-sessions 换取
 * { action, ticket }，以隐藏表单 POST ticket 到 action、目标为沙箱 iframe，
 * 由后端代理建立隔离会话（契约字段照盘点规格；代理内部细节未确认，见覆盖说明）。
 */

function submitTicketForm(action, ticket, target) {
  const form = document.createElement('form');
  form.method = 'POST';
  form.action = action;
  form.target = target;
  form.style.display = 'none';
  const input = document.createElement('input');
  input.type = 'hidden';
  input.name = 'ticket';
  input.value = ticket;
  form.appendChild(input);
  document.body.appendChild(form);
  form.submit();
  form.remove();
}

export default function PluginWorkspace({ install, onBack, onOpenDetail }) {
  const rawId = useId();
  const frameName = `csai-plugin-frame-${rawId.replace(/[^a-zA-Z0-9_-]/g, '')}`;
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');
  const [expanded, setExpanded] = useState(false);
  const wrapRef = useRef(null);

  const connect = useCallback(async () => {
    if (!install?.id) return;
    setLoading(true);
    setError('');
    try {
      const embed = await pluginApi.issueEmbedSession(install.id);
      if (!embed?.action || !embed?.ticket) {
        throw new Error('嵌入会话响应缺少 action/ticket，代理契约未确认');
      }
      requestAnimationFrame(() => submitTicketForm(embed.action, embed.ticket, frameName));
    } catch (err) {
      setError(pluginErrorText(err, '无法建立插件工作区会话'));
      setLoading(false);
    }
  }, [install?.id, frameName]);

  useEffect(() => { connect(); }, [connect]);

  const openStandalone = async () => {
    const winName = `${frameName}-window`;
    const win = window.open('', winName);
    try {
      const embed = await pluginApi.issueEmbedSession(install.id);
      if (!embed?.action || !embed?.ticket) {
        throw new Error('嵌入会话响应缺少 action/ticket，代理契约未确认');
      }
      submitTicketForm(embed.action, embed.ticket, winName);
    } catch (err) {
      win?.close();
      setError(pluginErrorText(err, '无法打开独立窗口'));
    }
  };

  const toggleFullscreen = async () => {
    try {
      if (document.fullscreenElement) await document.exitFullscreen();
      else await wrapRef.current?.requestFullscreen();
      setExpanded(Boolean(document.fullscreenElement));
    } catch { /* 全屏不可用时静默 */ }
  };

  const meta = pluginStateMeta(install.observed_state);

  return (
    <Card style={{ display: 'flex', flexDirection: 'column', minHeight: 560 }}>
      <div>
        <Toolbar>
          <Button size="sm" icon="chevronLeft" onClick={onBack}>返回列表</Button>
          <strong className="ellipsis" style={{ maxWidth: 360 }}>
            {install.title || install.plugin_id}
          </strong>
          <Tag tone={meta.tone} dot>{meta.label}</Tag>
          <Toolbar.Spacer />
          <Button size="sm" icon="refresh" loading={loading} onClick={connect}>重新连接</Button>
          <Button size="sm" icon="external" onClick={openStandalone}>独立窗口</Button>
          <Button size="sm" icon="expand" onClick={toggleFullscreen}>
            {expanded ? '退出全屏' : '全屏'}
          </Button>
          {onOpenDetail ? (
            <Button size="sm" icon="settings" onClick={() => onOpenDetail(install)}>详情</Button>
          ) : null}
        </Toolbar>
      </div>
      <div ref={wrapRef} className="pgb-workspace-frame" style={{
        position: 'relative', flex: 1, minHeight: 480,
        overflow: 'hidden', background: 'var(--surface)'
      }}>
        <iframe name={frameName} title={install.title || install.plugin_id}
          sandbox="allow-scripts allow-same-origin allow-forms allow-downloads allow-modals allow-popups"
          allow="clipboard-read; clipboard-write"
          onLoad={() => setLoading(false)}
          style={{ width: '100%', height: '100%', minHeight: 480, border: 0, display: 'block' }} />
        {loading && !error ? (
          <div style={{
            position: 'absolute', inset: 0, display: 'grid', placeItems: 'center',
            background: 'var(--surface)', color: 'var(--text-2)'
          }}>
            正在建立隔离代理会话并加载插件页面…
          </div>
        ) : null}
        {error ? (
          <div style={{
            position: 'absolute', inset: 0, display: 'grid', placeItems: 'center',
            background: 'var(--surface)', padding: 24
          }}>
            <div style={{ maxWidth: 520, width: '100%' }}>
              <Alert tone="error">{error}</Alert>
              <p className="muted small" style={{ marginBottom: 14 }}>
                请确认插件处于运行中状态；若浏览器限制跨站 Cookie，可点击「独立窗口」以首方会话打开。
              </p>
              <Toolbar>
                <Button variant="primary" icon="refresh" onClick={connect}>重试连接</Button>
                <Button icon="external" onClick={openStandalone}>独立窗口</Button>
              </Toolbar>
            </div>
          </div>
        ) : null}
      </div>
    </Card>
  );
}
