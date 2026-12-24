import {
  useCallback, useEffect, useMemo, useRef, useState
} from 'react';
import { api, assertUploadSize, errorMessage, postStream, uploadTimeoutMs } from '../../lib/http.js';
import { navigate, patchQuery, useQuery } from '../../lib/router.js';
import { useAuth } from '../../lib/auth.jsx';
import { formatNumber, formatRelative } from '../../lib/format.js';
import {
  Alert, Button, Card, Confirm, Drawer, Empty, ErrorState, Field, IconBtn,
  Input, JsonView, MarkdownView, Menu, PageHeader, SearchInput, Select, SkeletonRows,
  Tag, Textarea, useToast
} from '../../components/ui.jsx';
import { Icon } from '../../components/icons.jsx';
import {
  applyStreamEvent, createStreamState, formatElapsed, isRunPersisted,
  terminalRunEvent
} from './stream.js';
import { BlocksView, HitlCard, MessageView } from './blocks.jsx';
import AttackChainView from './attack-chain.jsx';

/**
 * 对话（契约盘点 §5 chat / §6.1）：会话列表 + 消息流 + 流式发送。
 * 单智能体 POST /agent/stream，多智能体 POST /multi-agent/stream
 * （body 带 orchestration）；停止先 POST /agent-loop/cancel 再 abort 本地流；
 * 流结束后回拉会话详情对账，未落库时保留本地流式结果并提示。
 */

const MODES = [
  { value: 'single', label: '模式：单智能体' },
  { value: 'deep', label: '模式：深度探索（多智能体）' },
  { value: 'plan_execute', label: '模式：计划执行（多智能体）' },
  { value: 'supervisor', label: '模式：监督协作（多智能体）' }
];
const REASONING_MODES = [
  { value: 'default', label: '推理：默认' },
  { value: 'off', label: '推理：关闭' },
  { value: 'on', label: '推理：开启' },
  { value: 'auto', label: '推理：自动' }
];
const REASONING_EFFORTS = ['', 'low', 'medium', 'high', 'xhigh', 'max'];
const HITL_MODES = [
  { value: 'off', label: '人工审核：关闭' },
  { value: 'approval', label: '人工审核：审批' },
  { value: 'review_edit', label: '人工审核：审批可改参' }
];
const PAGE_SIZE = 50;
const EXAMPLE_PROMPTS = [
  '帮我梳理当前项目的资产与已确认漏洞，按风险排序给出下一步建议',
  '总结最近一次测评的关键发现与证据，列出待复测项',
  '解释一个常见 Web 漏洞的成因、影响与修复方法'
];

function Highlighted({ text, query }) {
  const value = String(text || '');
  const q = String(query || '').trim();
  if (!q) return value;
  const idx = value.toLowerCase().indexOf(q.toLowerCase());
  if (idx < 0) return value;
  return (
    <>
      {value.slice(0, idx)}
      <mark style={{ background: 'var(--warning-soft)', color: 'inherit', padding: '0 1px', borderRadius: 2 }}>
        {value.slice(idx, idx + q.length)}
      </mark>
      {value.slice(idx + q.length)}
    </>
  );
}

/** 设置胶囊：原生 select 收成小型胶囊（功能/键盘语义不变）。 */
function PillSelect({ value, options, ariaLabel, disabled, onChange, on }) {
  return (
    <span className={`pill-select${on ? ' on' : ''}`}>
      {on ? <span className="pill-dot" aria-hidden="true" /> : null}
      <Select value={value} options={options} aria-label={ariaLabel}
        disabled={disabled} onChange={onChange} />
      <span className="pill-chev" aria-hidden="true"><Icon name="chevronDown" size={12} /></span>
    </span>
  );
}

/** 会话按置顶/今天/本周/更早分组（仅呈现，顺序保持接口返回）。 */
function groupConversations(items) {
  const now = new Date();
  const startOfDay = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
  const weekAgo = startOfDay - 6 * 86400000;
  const groups = [
    { label: '置顶', items: [] },
    { label: '今天', items: [] },
    { label: '本周', items: [] },
    { label: '更早', items: [] }
  ];
  for (const item of items) {
    if (item.pinned) { groups[0].items.push(item); continue; }
    const t = new Date(item.updatedAt || item.createdAt || '').getTime();
    if (Number.isFinite(t) && t >= startOfDay) groups[1].items.push(item);
    else if (Number.isFinite(t) && t >= weekAgo) groups[2].items.push(item);
    else groups[3].items.push(item);
  }
  return groups.filter(g => g.items.length);
}

function formatBytes(n) {
  if (!Number.isFinite(Number(n))) return '';
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / 1024 / 1024).toFixed(1)} MB`;
}

/** 用量对象 → 格式化文案（不直出 JSON）。 */
function formatUsage(usage) {
  if (!usage || typeof usage !== 'object') return String(usage ?? '');
  const pick = (...keys) => keys.map(k => usage[k]).find(v => v !== undefined && v !== null);
  const parts = [];
  const input = pick('input_tokens', 'inputTokens', 'prompt_tokens', 'promptTokens');
  const output = pick('output_tokens', 'outputTokens', 'completion_tokens', 'completionTokens');
  const total = pick('total_tokens', 'totalTokens', 'total');
  if (input !== undefined) parts.push(`输入 ${formatNumber(input)}`);
  if (output !== undefined) parts.push(`输出 ${formatNumber(output)}`);
  if (total !== undefined) parts.push(`合计 ${formatNumber(total)}`);
  if (parts.length) return `${parts.join(' · ')} tokens`;
  return Object.entries(usage)
    .filter(([, v]) => ['string', 'number'].includes(typeof v))
    .map(([k, v]) => `${k} ${typeof v === 'number' ? formatNumber(v) : v}`)
    .join(' · ') || '—';
}

function listOf(payload, ...keys) {
  if (Array.isArray(payload)) return payload;
  for (const key of keys) if (Array.isArray(payload?.[key])) return payload[key];
  return [];
}

/** 会话列表兼容扁平 items 与按项目分组 projectGroups 两种形状。 */
function flattenConversations(payload) {
  const flat = listOf(payload, 'items', 'conversations', 'list');
  if (flat.length) return { items: flat, total: payload?.total ?? flat.length };
  const groups = listOf(payload, 'projectGroups', 'groups');
  const items = [];
  for (const group of groups) {
    const groupItems = listOf(group, 'items', 'conversations', 'list');
    for (const item of groupItems) {
      items.push({ ...item, _group: group.title || group.name || group.projectName || '' });
    }
  }
  return { items, total: payload?.total ?? items.length };
}

function stored(key, fallback) {
  try {
    const raw = localStorage.getItem(key);
    if (!raw) return fallback;
    // 旧版 mode/role 经 useLocalStorage 以 JSON 编码存储（带引号），
    // 原样发送会变成 orchestration:'"deep"' 被后端拒绝，须解码。
    if (raw.startsWith('"')) {
      const parsed = JSON.parse(raw);
      return typeof parsed === 'string' ? parsed : fallback;
    }
    return raw;
  } catch { return fallback; }
}
function store(key, value) {
  try { localStorage.setItem(key, value); } catch { /* 存储不可用时静默 */ }
}

export default function ChatPage() {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const [query] = useQuery();
  const canRead = hasPermission('chat:read');
  const canWrite = hasPermission('chat:write');
  const canDelete = hasPermission('chat:delete');
  const canExecute = hasPermission('agent:execute');
  const canDecideHitl = hasPermission('hitl:write');
  const canReadHitl = hasPermission('hitl:read');

  const conversationId = query.conversation || '';
  const newDraftMark = query.new || '';
  const [conversations, setConversations] = useState([]);
  const [convTotal, setConvTotal] = useState(0);
  const [convLoading, setConvLoading] = useState(true);
  const [convError, setConvError] = useState(null);
  const [search, setSearch] = useState('');
  const [appliedSearch, setAppliedSearch] = useState('');
  const [projectFilter, setProjectFilter] = useState('');
  const [offset, setOffset] = useState(0);

  const [detail, setDetail] = useState(null);
  const [detailLoading, setDetailLoading] = useState(false);
  const [detailError, setDetailError] = useState(null);
  const [projects, setProjects] = useState([]);
  const [roles, setRoles] = useState([]);
  const [rolesLoaded, setRolesLoaded] = useState(false);
  const [channels, setChannels] = useState([]);
  const [defaultChannel, setDefaultChannel] = useState('');
  const [activeTasks, setActiveTasks] = useState([]);
  const [pendingHitl, setPendingHitl] = useState([]);
  const [attackChain, setAttackChain] = useState(null);
  const [chainLoading, setChainLoading] = useState(false);
  const [chainRegenerating, setChainRegenerating] = useState(false);
  const [chainError, setChainError] = useState(null);
  const [showChain, setShowChain] = useState(false);

  const [input, setInput] = useState('');
  const [attachments, setAttachments] = useState([]);
  const [mode, setMode] = useState(() => {
    const v = stored('csai-chat-agent-mode', 'single');
    return MODES.some(o => o.value === v) ? v : 'single';
  });
  const [role, setRole] = useState(() => stored('csai-chat-role', ''));
  const [channel, setChannel] = useState(() => stored('cyberstrike-chat-ai-channel', ''));
  const [reasoningMode, setReasoningMode] = useState(() => {
    const v = stored('cyberstrike-chat-reasoning-mode', 'default');
    return REASONING_MODES.some(o => o.value === v) ? v : 'default';
  });
  const [reasoningEffort, setReasoningEffort] = useState(() => {
    const v = stored('cyberstrike-chat-reasoning-effort', '');
    return REASONING_EFFORTS.includes(v) ? v : '';
  });
  const [configLoaded, setConfigLoaded] = useState(false);
  const [hitlMode, setHitlMode] = useState('off');
  const [hitlReviewer, setHitlReviewer] = useState('human');
  const [hitlTimeout, setHitlTimeout] = useState(0);
  const [newProjectId, setNewProjectId] = useState('');

  const [live, setLive] = useState(null);
  const [sending, setSending] = useState(false);
  // notice: { tone: 'info'|'warning'|'error', text, retry?: boolean } | null
  const [streamNotice, setStreamNotice] = useState(null);
  const [confirming, setConfirming] = useState(false);
  const recheckRef = useRef(null);
  const [stopping, setStopping] = useState(false);
  const [renameTarget, setRenameTarget] = useState(null);
  const [renameTitle, setRenameTitle] = useState('');
  const [deleteTarget, setDeleteTarget] = useState(null);
  const [deleteTurnTarget, setDeleteTurnTarget] = useState(null);
  const [busyAction, setBusyAction] = useState(false);
  const [showToBottom, setShowToBottom] = useState(false);
  const [sessCollapsed, setSessCollapsed] = useState(false);
  const [dragOver, setDragOver] = useState(false);
  const nearBottomRef = useRef(true);

  // 已用时时钟：流式发送或断线续看期间每秒刷新，结束即停。
  const [nowTick, setNowTick] = useState(() => Date.now());
  const liveActive = Boolean(live && (sending || confirming));
  useEffect(() => {
    if (!liveActive) return undefined;
    setNowTick(Date.now());
    const timer = setInterval(() => setNowTick(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [liveActive]);

  const runRef = useRef(null);
  const scrollRef = useRef(null);
  const fileRef = useRef(null);
  const composerRef = useRef(null);
  const conversationRef = useRef(conversationId);
  conversationRef.current = conversationId;

  /* ---------- 会话列表 ---------- */
  const loadConversations = useCallback(async (nextOffset = 0, append = false) => {
    setConvLoading(true);
    try {
      const payload = await api.get('/conversations', {
        limit: PAGE_SIZE,
        offset: nextOffset,
        search: appliedSearch || undefined,
        project_id: projectFilter && projectFilter !== '__unassigned__' ? projectFilter : undefined,
        project_unassigned: projectFilter === '__unassigned__' ? 1 : undefined
      });
      const { items, total } = flattenConversations(payload);
      setConversations(prev => (append ? [...prev, ...items] : items));
      setConvTotal(total);
      setOffset(nextOffset);
      setConvError(null);
    } catch (err) {
      setConvError(err);
    } finally {
      setConvLoading(false);
    }
  }, [appliedSearch, projectFilter]);

  useEffect(() => { loadConversations(0, false); }, [loadConversations]);

  /* ---------- 选项数据（项目/角色/模型通道） ---------- */
  useEffect(() => {
    let cancelled = false;
    api.get('/projects', { limit: 200 })
      .then(p => { if (!cancelled) setProjects(listOf(p, 'projects', 'items')); })
      .catch(() => { if (!cancelled) setProjects([]); });
    api.get('/roles')
      .then(p => {
        if (cancelled) return;
        const list = listOf(p, 'roles', 'items');
        setRoles(list);
        setRolesLoaded(true);
        // 已存角色可能已被删除/改名（旧版遗留值）：不在列表中则重置默认
        // 并清存储，否则下拉显示「默认」却发送旧 role，后端整轮拒绝。
        setRole(prev => {
          const names = list.map(r => (typeof r === 'string' ? r : r.name || r.id))
            .filter(Boolean);
          const valid = !prev || prev.trim() === '默认' || names.includes(prev.trim());
          if (valid) return prev.trim() === '默认' ? '' : prev;
          store('csai-chat-role', '');
          return '';
        });
      })
      .catch(() => { if (!cancelled) { setRoles([]); setRolesLoaded(true); } });
    if (hasPermission('config:read')) {
      api.get('/config', { include_tools: 0 })
        .then(p => {
          if (cancelled) return;
          const ai = p?.ai || {};
          setDefaultChannel(ai.default_channel || '');
          setChannels(Object.entries(ai.channels || {}).map(([id, cfg]) => ({
            value: id,
            label: cfg?.name || cfg?.model || id,
            reasoningBlocked: cfg?.reasoning?.allow_client_reasoning === false
          })));
          setConfigLoaded(true);
        })
        .catch(() => { if (!cancelled) { setChannels([]); setConfigLoaded(true); } });
    }
    return () => { cancelled = true; };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  /* ---------- 会话详情 / HITL 配置 / 待审批 ---------- */
  const detailSeqRef = useRef(0);
  const loadDetail = useCallback(async id => {
    const seq = ++detailSeqRef.current;
    if (!id) { setDetail(null); return null; }
    setDetailLoading(true);
    try {
      const payload = await api.get(
        `/conversations/${encodeURIComponent(id)}`,
        { include_process_details: 1 });
      if (seq !== detailSeqRef.current) return null; // BUG-07 慢响应不覆盖新会话
      const conv = payload?.conversation || payload;
      setDetail(conv);
      setDetailError(null);
      return conv;
    } catch (err) {
      if (seq === detailSeqRef.current) setDetailError(err);
      return null;
    } finally {
      if (seq === detailSeqRef.current) setDetailLoading(false);
    }
  }, []);

  const hitlSeqRef = useRef(0);
  const loadPendingHitl = useCallback(async id => {
    const seq = ++hitlSeqRef.current;
    if (!id || !canReadHitl) { setPendingHitl([]); return; }
    try {
      const payload = await api.get('/hitl/pending', { conversationId: id, pageSize: 50 });
      if (seq === hitlSeqRef.current) setPendingHitl(listOf(payload, 'items', 'pending', 'list'));
    } catch {
      // BUG-11: 失败保留旧待审批，不伪装成清零。
    }
  }, [canReadHitl]);


  useEffect(() => {
    // 流式中绑定新会话 ID（首发 '' 路径）时不冲掉本地流与提示。
    const run = runRef.current;
    const streamingBind = run && !run.finished
      && run.state.conversationId === conversationId && conversationId;
    if (!streamingBind) {
      setLive(null);
      setStreamNotice(null);
    }
    setAttackChain(null);
    if (!conversationId) {
      setDetail(null);
      setPendingHitl([]);
      return;
    }
    loadDetail(conversationId);
    loadPendingHitl(conversationId);
    let hitlCancelled = false;
    if (canReadHitl) {
      api.get(`/hitl/config/${encodeURIComponent(conversationId)}`)
        .then(cfg => {
          if (hitlCancelled) return; // BUG-07
          const c = cfg?.hitl || cfg?.config || cfg || {};
          setHitlMode(['off', 'approval', 'review_edit'].includes(c.mode)
            ? c.mode : (c.enabled ? 'approval' : 'off'));
          if (c.reviewer) setHitlReviewer(c.reviewer);
          setHitlTimeout(Number(c.timeoutSeconds) || 0);
        })
        .catch(() => { /* 无会话级配置时保持当前选择 */ });
    }
    return () => { hitlCancelled = true; };
  }, [conversationId, loadDetail, loadPendingHitl, canReadHitl]);

  /* ---------- 活跃任务轮询 ---------- */
  useEffect(() => {
    let cancelled = false;
    const poll = () => api.get('/agent-loop/tasks')
      .then(p => { if (!cancelled) setActiveTasks(listOf(p, 'tasks', 'items')); })
      .catch(() => { /* BUG-11: 轮询失败保留旧活跃任务，不伪装空闲 */ });
    poll();
    const timer = setInterval(() => { if (!document.hidden) poll(); }, 10000); // BUG-44
    return () => { cancelled = true; clearInterval(timer); };
  }, []);

  const messages = useMemo(
    () => listOf(detail, 'messages', 'items'), [detail]);
  const runningIds = useMemo(() => new Set(activeTasks
    .map(t => String(t.conversationId || t.conversation_id || ''))
    .filter(Boolean)), [activeTasks]);

  // 流式跟随：仅当用户在底部附近时自动滚动，否则显示「回到底部」胶囊
  useEffect(() => { nearBottomRef.current = true; setShowToBottom(false); }, [conversationId]);
  // BUG-20 命令面板「新建对话」带 new 标记：清草稿与附件（hash 相同也生效）
  const newMarkRef = useRef('');
  useEffect(() => {
    if (newDraftMark && newDraftMark !== newMarkRef.current) {
      newMarkRef.current = newDraftMark;
      setInput('');
      setAttachments([]);
      setDetail(null);
      setLive(null);
      setStreamNotice(null);
    }
  }, [newDraftMark]);
  useEffect(() => {
    const el = scrollRef.current;
    if (!el) return;
    if (nearBottomRef.current) {
      el.scrollTop = el.scrollHeight;
      setShowToBottom(false);
    } else if (live || messages.length) {
      setShowToBottom(true);
    }
  }, [messages.length, live?.text, live?.blocks?.length, pendingHitl.length, live]);
  const onThreadScroll = () => {
    const el = scrollRef.current;
    if (!el) return;
    const near = el.scrollHeight - el.scrollTop - el.clientHeight < 120;
    nearBottomRef.current = near;
    if (near) setShowToBottom(false);
  };
  const scrollToBottom = () => {
    const el = scrollRef.current;
    if (el) el.scrollTo({ top: el.scrollHeight, behavior: 'smooth' });
    nearBottomRef.current = true;
    setShowToBottom(false);
  };
  // 输入框自适应增高（上限 180，超出内部滚动）
  useEffect(() => {
    const el = composerRef.current;
    if (!el) return;
    el.style.height = 'auto';
    el.style.height = `${Math.min(el.scrollHeight, 180)}px`;
  }, [input]);

  /* ---------- 会话操作 ---------- */
  const selectConversation = id => patchQuery({ conversation: id || null });

  // 与旧版一致：新建先进入本地草稿态，首发 conversationId:'' 由后端
  // 建会话并存首条消息；预建空会话再带 ID 首发无契约证据，可能不落库。
  const createConversation = () => {
    if (!canWrite) return;
    selectConversation('');
    setDetail(null);
    setLive(null);
    setStreamNotice(null);
    setInput('');
    setAttachments([]);
    requestAnimationFrame(() => composerRef.current?.focus());
  };

  const renameConversation = async () => {
    const title = renameTitle.trim();
    if (!renameTarget || !title) return;
    setBusyAction(true);
    try {
      await api.put(`/conversations/${encodeURIComponent(renameTarget.id)}`, { title });
      toast.success('已重命名');
      setRenameTarget(null);
      loadConversations(0, false);
      if (String(renameTarget.id) === conversationId) loadDetail(conversationId);
    } catch (err) {
      toast.error(errorMessage(err, '重命名失败'));
    } finally {
      setBusyAction(false);
    }
  };

  const togglePinned = async item => {
    try {
      await api.put(`/conversations/${encodeURIComponent(item.id)}/pinned`,
        { pinned: !item.pinned });
      loadConversations(0, false);
    } catch (err) {
      toast.error(errorMessage(err, '置顶操作失败'));
    }
  };

  const assignProject = async (item, projectId) => {
    try {
      await api.put(`/conversations/${encodeURIComponent(item.id)}/project`,
        { projectId: projectId || null });
      toast.success('已更新所属项目');
      loadConversations(0, false);
    } catch (err) {
      toast.error(errorMessage(err, '更新所属项目失败'));
    }
  };

  const deleteConversation = async () => {
    if (!deleteTarget) return;
    setBusyAction(true);
    try {
      await api.del(`/conversations/${encodeURIComponent(deleteTarget.id)}`);
      toast.success('已删除对话');
      if (String(deleteTarget.id) === conversationId) selectConversation('');
      setDeleteTarget(null);
      loadConversations(0, false);
    } catch (err) {
      toast.error(errorMessage(err, '删除对话失败'));
    } finally {
      setBusyAction(false);
    }
  };

  const deleteTurn = async () => {
    if (!deleteTurnTarget || !conversationId) return;
    setBusyAction(true);
    try {
      await api.post(`/conversations/${encodeURIComponent(conversationId)}/delete-turn`,
        { messageId: deleteTurnTarget.id });
      toast.success('已删除本轮对话');
      setDeleteTurnTarget(null);
      loadDetail(conversationId);
    } catch (err) {
      toast.error(errorMessage(err, '删除本轮失败'));
    } finally {
      setBusyAction(false);
    }
  };

  const exportMarkdown = () => {
    const title = detail?.title || '对话导出';
    const lines = [`# ${title}`, ''];
    for (const m of messages) {
      lines.push(`## ${m.role === 'user' ? '我' : '智能体'}`, '', String(m.content || ''), '');
    }
    const blob = new Blob([lines.join('\n')], { type: 'text/markdown;charset=utf-8' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = `${title}.md`;
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
    toast.success('已导出 Markdown');
  };

  /* ---------- 附件 ---------- */
  const uploadFiles = async files => {
    for (const file of files) {
      try { assertUploadSize(file, 50 * 1024 * 1024); } catch (err) { // BUG-22
        toast.error(errorMessage(err)); continue;
      }
      const entry = {
        id: `${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
        fileName: file.name, mimeType: file.type || '', size: file.size,
        serverPath: '',
        uploading: true, error: false
      };
      setAttachments(prev => [...prev, entry]);
      try {
        const form = new FormData();
        form.append('file', file);
        if (conversationRef.current) form.append('conversationId', conversationRef.current);
        const payload = await api.post('/chat-uploads', form, { timeout: uploadTimeoutMs(file) });
        const serverPath = String(payload?.absolutePath || payload?.path || '').trim();
        if (!serverPath) throw new Error('上传响应缺少文件路径');
        setAttachments(prev => prev.map(a => (a.id === entry.id
          ? { ...a, serverPath, uploading: false } : a)));
      } catch (err) {
        setAttachments(prev => prev.map(a => (a.id === entry.id
          ? { ...a, uploading: false, error: true } : a)));
        toast.error(`附件 ${file.name} 上传失败：${errorMessage(err)}`);
      }
    }
  };

  /* ---------- 流式发送 / 停止 ---------- */
  // 回拉对账：后端落库可能有延迟，流结束后按 0.8s/2s/4s 重试回拉，
  // 期间只显示克制的「正在确认结果…」；确认落库以历史为准清本地流；
  // 多次仍未确认才警告（带手动「刷新确认」），本地结果始终保留展示。
  const confirmRun = useCallback(async (run, boundId) => {
    const state = run.state;
    const seq = (run.confirmSeq = (run.confirmSeq || 0) + 1);
    const stillCurrent = () => run.confirmSeq === seq
      && conversationRef.current === boundId
      && runRef.current === run;
    const disconnected = () => state.status === 'disconnected'
      || state.status === 'streaming';
    const canPoll = () => disconnected() && Boolean(state.runId);
    setConfirming(true);
    setStreamNotice({
      tone: 'info',
      text: canPoll() ? '连接已断开，正在向后端确认任务进度…' : '正在确认结果…'
    });
    try {
      // 断线续看路径只做一次即时对账，随后转轮询；正常终态保持原重试节奏。
      const delays = canPoll() ? [] : [800, 2000, 4000];
      for (let attempt = 0; attempt <= delays.length; attempt += 1) {
        if (attempt > 0) {
          await new Promise(resolve => setTimeout(resolve, delays[attempt - 1]));
          if (!stillCurrent()) return false;
        }
        const conv = await loadDetail(boundId);
        if (!stillCurrent()) return false;
        if (conv && isRunPersisted(conv, state)) {
          setLive(null);
          setStreamNotice(null);
          recheckRef.current = null;
          loadConversations(0, false);
          return true;
        }
        // 历史尚未包含本轮用户消息时，补回本地用户气泡，避免回拉把
        // 刚发送的消息冲掉（回复区空白的另一来源）。
        if (conv && state.userText) {
          const msgs = listOf(conv, 'messages', 'items');
          const hasUser = msgs.some(m => m?.role === 'user'
            && String(m.content ?? m.text ?? m.message ?? '').trim()
              === state.userText.trim());
          if (!hasUser) {
            setDetail({
              ...conv,
              messages: [...msgs, {
                id: `local-user-${run.startedAt || ''}`,
                role: 'user', content: state.userText,
                createdAt: new Date(run.startedAt || Date.now()).toISOString()
              }]
            });
          }
        }
      }
      // SSE 断开但任务可能仍在后端执行：轮询 run 状态续看进度，
      // 直到终态（上限 60 分钟，覆盖绝大多数长任务），不再 7 秒放弃。
      if (canPoll()) {
        const deadline = Date.now() + 60 * 60 * 1000;
        let applied = 0;
        let rebuilt = false;
        let delay = 2000;
        while (Date.now() < deadline) {
          if (!stillCurrent()) return false;
          let payload = null;
          try {
            payload = await api.get(
              `/agent/runs/${encodeURIComponent(state.runId)}`);
          } catch { /* 瞬时失败下一轮重试 */ }
          if (!stillCurrent()) return false;
          if (payload) {
            const streamEvents = Array.isArray(payload.streamEvents)
              ? payload.streamEvents : [];
            if (!rebuilt && streamEvents.length) {
              // 以后端事件历史重建本地状态，避免与已收到的 SSE 事件重复应用。
              const fresh = createStreamState({ conversationId: boundId });
              fresh.runId = state.runId;
              fresh.userText = state.userText;
              fresh.userMessageId = state.userMessageId;
              fresh.startedAt = state.startedAt;
              Object.assign(state, fresh);
              rebuilt = true;
              applied = 0;
            }
            for (; applied < streamEvents.length; applied += 1) {
              applyStreamEvent(state, streamEvents[applied]);
            }
            const terminal = terminalRunEvent(payload);
            if (terminal) {
              applyStreamEvent(state, terminal);
              setLive({ ...state });
              const conv = await loadDetail(boundId);
              if (!stillCurrent()) return false;
              if (conv && isRunPersisted(conv, state)) {
                setLive(null);
                setStreamNotice(null);
                recheckRef.current = null;
                loadConversations(0, false);
                return true;
              }
              loadConversations(0, false);
              setStreamNotice(state.status === 'error'
                ? {
                  tone: 'error', retry: true,
                  text: `执行失败：${state.error || state.notice || '未知错误'}`
                }
                : {
                  tone: 'warning', retry: true,
                  text: '任务已结束，本地结果保留在上方；可刷新确认是否已保存。'
                });
              return false;
            }
            if (!state.statusText) state.statusText = '后端执行中…';
            setLive({ ...state });
            setStreamNotice({
              tone: 'info',
              text: '连接已断开，任务仍在后端执行，正在续看进度…'
            });
          }
          await new Promise(resolve => setTimeout(resolve, delay));
          delay = Math.min(Math.round(delay * 1.5), 10000);
        }
      }
      loadConversations(0, false);
      const hasLocal = Boolean(state.text.trim() || state.blocks.length);
      if (state.status === 'error' && !state.text.trim()) {
        // 本地也为空：显示真实错误，不用泛化「尚未确认」掩盖。
        setStreamNotice({
          tone: 'error', retry: true,
          text: `执行失败：${state.error || state.notice || '未知错误'}`
        });
      } else if (disconnected()) {
        const lastType = state.events.length
          ? state.events[state.events.length - 1].type : '';
        setStreamNotice({
          tone: 'warning', retry: true,
          text: lastType
            ? `连接已结束（最后事件：${lastType}），结果尚未确认；任务可能仍在后端执行，本地结果保留在上方。`
            : '连接已结束且未收到任何事件，后端可能未开始执行（模型通道或服务异常）；本地消息保留在上方，可刷新确认。'
        });
      } else if (!hasLocal) {
        setStreamNotice({
          tone: 'warning', retry: true,
          text: '本轮未收到回复内容，结果尚未确认；可刷新确认是否已保存。'
        });
      } else {
        setStreamNotice({
          tone: 'warning', retry: true,
          text: '本轮结果尚未确认，本地结果保留在上方；可刷新确认是否已保存。'
        });
      }
      return false;
    } finally {
      if (run.confirmSeq === seq) setConfirming(false);
    }
  }, [loadDetail, loadConversations]);

  // BUG-21 发送失败且无回复时把草稿/附件回填（输入框已被用户改动则不覆盖）
  const restoreDraft = useCallback(run => {
    if (!run?.draft || run.draftRestored) return;
    run.draftRestored = true;
    setInput(prev => (prev ? prev : run.draft.input));
    setAttachments(prev => (prev.length ? prev : run.draft.attachments));
  }, []);

  const finishRun = useCallback(async run => {
    if (run.finished) return;
    run.finished = true;
    setSending(false);
    setStopping(false);
    const state = run.state;
    const boundId = state.conversationId || conversationRef.current;
    loadPendingHitl(boundId);
    if (!boundId) {
      if (state.status === 'error' && !state.text.trim()) {
        restoreDraft(run); // BUG-21
        setStreamNotice({
          tone: 'error',
          text: `执行失败：${state.error || state.notice || '未知错误'}`
        });
      }
      return;
    }
    recheckRef.current = () => confirmRun(run, boundId);
    const persisted = await confirmRun(run, boundId);
    if (!persisted && state.status === 'error' && !state.text.trim()) restoreDraft(run); // BUG-21
  }, [confirmRun, loadPendingHitl, restoreDraft]);

  const send = () => {
    if (!canExecute) {
      toast.warning('当前账号没有智能体执行权限（agent:execute）');
      return;
    }
    if (waitingForChannel) {
      toast.warning('正在确认模型通道，请稍候再发送');
      return;
    }
    const message = input.trim();
    const ready = attachments.filter(a => a.serverPath && !a.error);
    if ((!message && !ready.length) || sending || !canWrite) return;
    const state = createStreamState({ conversationId: conversationRef.current });
    const run = {
      state, finished: false, abort: null, stopRequested: false,
      startedAt: Date.now(),
      draft: { input, attachments: ready } // BUG-21 失败回填快照
    };
    runRef.current = run;
    nearBottomRef.current = true;
    setShowToBottom(false);
    setLive({ ...state });
    setStreamNotice(null);
    setSending(true);
    setInput('');
    setAttachments([]);

    // 与旧契约一致：hitl 只在新建会话时随发送带上；已有会话走会话级配置。
    const hitl = !conversationRef.current && hitlMode !== 'off' && canDecideHitl ? {
      enabled: true, mode: hitlMode, reviewer: hitlReviewer,
      timeoutSeconds: Math.max(0, Number(hitlTimeout) || 0)
    } : undefined;
    // reasoning 旧语义：default 不带 mode、off 不带 effort；
    // 通道锁定客户端推理（allow_client_reasoning=false）时整体不带，
    // 避免后端拒绝推理覆盖导致整轮不落库（旧版此时禁用选择器）。
    const reasoning = reasoningBlocked ? undefined : {
      mode: reasoningMode === 'default' ? undefined : reasoningMode,
      effort: reasoningMode === 'off' ? undefined : reasoningEffort || undefined
    };
    const body = {
      message: ready.length
        ? `${message}\n${ready.map(a => `[附件] ${a.fileName}`).join('\n')}`.trim()
        : message,
      conversationId: conversationRef.current || '',
      aiChannelId: effectiveChannel || undefined,
      reasoning: reasoning && (reasoning.mode || reasoning.effort) ? reasoning : undefined,
      hitl,
    };
    if (!conversationRef.current && newProjectId) body.projectId = newProjectId;
    const roleNames = roles.map(r => (typeof r === 'string' ? r : r.name || r.id))
      .filter(Boolean);
    const roleTrimmed = typeof role === 'string' ? role.trim() : '';
    const roleValue = roleTrimmed && roleTrimmed !== '默认'
      && (!rolesLoaded || roleNames.includes(roleTrimmed)) ? roleTrimmed : '';
    if (roleValue) body.role = roleValue;
    if (mode !== 'single') body.orchestration = mode;
    state.userText = body.message;
    if (ready.length) {
      body.attachments = ready.map(a => ({
        fileName: a.fileName, mimeType: a.mimeType || '', serverPath: a.serverPath
      }));
    }
    // 本地先展示用户消息（历史回拉后以服务端为准）。
    setDetail(prev => {
      const base = prev && String(prev.id) === conversationRef.current
        ? prev : { id: conversationRef.current, messages: [] };
      return {
        ...base,
        messages: [...listOf(base, 'messages', 'items'), {
          id: `local-${Date.now()}`, role: 'user', content: body.message,
          createdAt: new Date().toISOString()
        }]
      };
    });

    let renderTimer = null;
    const scheduleRender = () => {
      if (renderTimer) return;
      renderTimer = setTimeout(() => {
        renderTimer = null;
        if (runRef.current === run && !run.finished) setLive({ ...state });
      }, 80);
    };
    const cancelRender = () => {
      if (!renderTimer) return;
      clearTimeout(renderTimer);
      renderTimer = null;
    };
    run.abort = postStream(mode !== 'single' ? '/multi-agent/stream' : '/agent/stream', body, {
      onEvent: event => {
        if (run.finished || runRef.current !== run) return;
        applyStreamEvent(state, event);
        if (event?.type === 'conversation' && state.conversationId
          && state.conversationId !== conversationRef.current) {
          patchQuery({ conversation: state.conversationId }, { replace: true });
        }
        if (String(event?.type || '').startsWith('hitl_')) {
          loadPendingHitl(state.conversationId || conversationRef.current);
        }
        scheduleRender();
        if (['done', 'error', 'cancelled', 'timeout'].includes(state.status)) {
          cancelRender();
          setLive({ ...state });
          // 与旧版一致：终态事件即收尾对账，不等后端关流。
          finishRun(run);
        }
      },
      onError: err => {
        if (run.finished) return;
        if (!run.stopRequested) {
          if (state.runId && state.status === 'streaming') {
            // 已拿到 runId：任务可能仍在后端执行，转断线续看而非直接报错。
            state.status = 'disconnected';
            state.statusText = '连接已断开，正在续看后端进度…';
          } else {
            state.status = 'error';
            state.error = errorMessage(err, '流式连接失败');
          }
          setLive({ ...state });
        }
        finishRun(run);
      },
      onClose: () => {
        if (run.finished) return;
        cancelRender();
        if (state.status === 'streaming' && !run.stopRequested) {
          state.status = 'disconnected';
        }
        setLive({ ...state });
        finishRun(run);
      }
    });
  };

  const stop = async () => {
    const run = runRef.current;
    if (!run || run.finished || stopping) return;
    setStopping(true);
    run.stopRequested = true;
    const target = run.state.conversationId || conversationRef.current;
    try {
      if (target) await api.post('/agent-loop/cancel', { conversationId: target });
    } catch (err) {
      toast.warning(`取消请求未确认：${errorMessage(err)}，已断开本地流`);
    }
    run.abort?.();
    run.state.status = 'cancelled';
    run.state.notice = '已停止生成';
    setLive({ ...run.state });
    setStopping(false);
    setTimeout(() => finishRun(run), 900);
  };

  const saveHitlConfig = async () => {
    if (!conversationId) {
      toast.warning('请先选择或创建会话，再保存会话级审核配置');
      return;
    }
    try {
      await api.put('/hitl/config', {
        conversationId,
        enabled: hitlMode !== 'off',
        mode: hitlMode,
        reviewer: hitlReviewer,
        timeoutSeconds: Math.max(0, Number(hitlTimeout) || 0)
      });
      toast.success('已保存本会话的人工审核配置');
    } catch (err) {
      toast.error(errorMessage(err, '保存审核配置失败'));
    }
  };

  const chainSeqRef = useRef(0);
  const loadAttackChain = async regenerate => {
    if (!conversationId) return;
    const chainSeq = ++chainSeqRef.current; // BUG-23 慢响应不覆盖新会话
    const chainConv = conversationId;
    if (regenerate) setChainRegenerating(true);
    else setChainLoading(true);
    setChainError(null);
    setShowChain(true);
    try {
      const payload = regenerate
        ? await api.post(`/attack-chain/${encodeURIComponent(conversationId)}/regenerate`,
          {}, { timeout: 310000 })
        : await api.get(`/attack-chain/${encodeURIComponent(conversationId)}`,
          null, { timeout: 310000 });
      if (chainSeq !== chainSeqRef.current || conversationRef.current !== chainConv) return;
      setAttackChain(payload?.attackChain || payload?.chain || payload);
      if (regenerate) toast.success('攻击链已重新生成');
    } catch (err) {
      if (chainSeq !== chainSeqRef.current) return;
      // 错误在抽屉内以中文可读形式呈现（带重试/重新生成），不再只弹英文 toast。
      setChainError(err);
    } finally {
      if (chainSeq === chainSeqRef.current) {
        setChainLoading(false);
        setChainRegenerating(false);
      }
    }
  };

  const projectOptions = [
    { value: '', label: '全部项目' },
    { value: '__unassigned__', label: '未归属项目' },
    ...projects.map(p => ({ value: String(p.id), label: p.name || String(p.id) }))
  ];
  const roleOptions = [
    { value: '', label: '角色：默认' },
    ...roles.map(r => {
      const name = typeof r === 'string' ? r : r.name || r.id;
      return { value: name, label: (typeof r === 'object' && (r.label || r.display_name)) || name };
    }).filter(o => o.value)
  ];
  const channelOptions = [
    { value: '', label: defaultChannel ? `通道：跟随默认（${defaultChannel}）` : '通道：跟随默认' },
    ...channels
  ];

  // 通道校验与旧版一致：存储值须命中配置通道（或归一化后命中），
  // 失效/未知通道不发送 aiChannelId，避免后端按不存在通道执行失败。
  const normalizedChannel = channel.trim().toLowerCase()
    .replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '');
  const effectiveChannel = channels.find(c => c.value === channel)?.value
    || channels.find(c => c.value === normalizedChannel)?.value || '';
  const activeChannelCfg = channels.find(c => c.value === (effectiveChannel || defaultChannel));
  const reasoningBlocked = Boolean(activeChannelCfg?.reasoningBlocked);
  const waitingForChannel = Boolean(hasPermission('config:read') && channel && !configLoaded);

  const groupedConversations = groupConversations(conversations);
  const threadProjectName = projects.find(
    p => String(p.id) === String(detail?.projectId || detail?.project_id || ''))?.name
    || conversations.find(c => String(c.id) === conversationId)?._group || '';

  if (!canRead) {
    return (
      <div>
        <PageHeader title="对话" description="与智能体对话并调用工具完成安全作业。" />
        <Card pad>
          <Empty icon="lock" title="无权访问对话"
            description="当前账号没有对话读取权限（chat:read），请联系管理员开通。" />
        </Card>
      </div>
    );
  }

  return (
    <div className="chat-page">
      {activeTasks.length > 0 ? (
        <div className="chat-active-strip" role="status">
          <span className="run-dot" aria-hidden="true" />
          <strong>活跃任务 {activeTasks.length} 个</strong>
          {activeTasks.slice(0, 5).map((task, i) => {
            const cid = task.conversationId || task.conversation_id;
            return (
              <Button key={task.id || i} variant="text" size="sm" disabled={!cid}
                onClick={() => cid && selectConversation(String(cid))}>
                {task.title || task.name || (cid ? `会话 ${String(cid).slice(0, 8)}` : '运行中任务')}
              </Button>
            );
          })}
        </div>
      ) : null}

      <div className="chat-layout">
        {/* 会话列表：极简行 + 时间分组 */}
        <section className={`chat-sessions${sessCollapsed ? ' sess-collapsed' : ''}`} aria-label="会话列表">
          <div className="chat-sess-head">
            <h1 className="chat-sess-title-h">对话</h1>
            <button type="button" className="icon-btn chat-sess-collapse"
              aria-expanded={!sessCollapsed}
              aria-label={sessCollapsed ? '展开会话列表' : '折叠会话列表'}
              onClick={() => setSessCollapsed(v => !v)}>
              <Icon name={sessCollapsed ? 'chevronDown' : 'chevronUp'} size={16} />
            </button>
            <button type="button" className="chat-new-btn" disabled={!canWrite || busyAction}
              onClick={createConversation}>
              <Icon name="plus" size={13} strokeWidth={2.4} />新建对话
            </button>
          </div>
          <div className="chat-sess-tools">
            <SearchInput value={search} placeholder="搜索会话…"
              onChange={setSearch}
              onSubmit={v => setAppliedSearch(v.trim())} />
            <div className="chat-sess-filter">
              <Select value={projectFilter} options={projectOptions}
                onChange={e => setProjectFilter(e.target.value)} aria-label="按项目筛选" />
              <Select value={newProjectId} aria-label="新对话所属项目"
                title="新建对话归属的项目"
                options={[{ value: '', label: '不归属项目' },
                  ...projects.map(p => ({ value: String(p.id), label: `新对话：${p.name || p.id}` }))]}
                onChange={e => setNewProjectId(e.target.value)} />
              <IconBtn icon="refresh" label="刷新会话列表" onClick={() => loadConversations(0, false)} />
            </div>
            {appliedSearch ? (
              <div className="small" role="status" style={{ display: 'flex', gap: 8, alignItems: 'center' }}>
                <span className="muted">搜索「{appliedSearch}」· 共 {convTotal} 个会话</span>
                <Button variant="text" size="sm"
                  onClick={() => { setSearch(''); setAppliedSearch(''); }}>清除搜索</Button>
              </div>
            ) : null}
          </div>
          <div className="chat-sess-list">
            {convError && !convLoading ? (
              <ErrorState error={convError} onRetry={() => loadConversations(0, false)} />
            ) : convLoading && !conversations.length ? (
              <SkeletonRows rows={6} />
            ) : !conversations.length ? (
              <Empty title={appliedSearch ? '没有匹配的会话' : '暂无历史对话'}
                description={appliedSearch
                  ? `没有标题包含「${appliedSearch}」的会话，试试更短的关键词或清除搜索。`
                  : '点击「新建对话」开始第一次对话。'}
                action={appliedSearch ? (
                  <Button size="sm" onClick={() => { setSearch(''); setAppliedSearch(''); }}>
                    清除搜索
                  </Button>
                ) : null} />
            ) : (
              <>
                {groupedConversations.map(group => (
                  <div key={group.label}>
                    <div className="chat-sess-group">{group.label}</div>
                    {group.items.map(item => {
                      const active = String(item.id) === conversationId;
                      const running = runningIds.has(String(item.id));
                      const projectName = item._group
                        || projects.find(p => String(p.id) === String(item.projectId || ''))?.name;
                      return (
                        <div key={item.id} className={`chat-sess${active ? ' active' : ''}`}
                          onClick={() => selectConversation(String(item.id))}>
                          <button type="button" className="chat-sess-main"
                            aria-current={active ? 'true' : undefined}
                            onClick={() => selectConversation(String(item.id))}>
                            <span className="chat-sess-title" title={item.title || '未命名对话'}>
                              {item.pinned ? (
                                <span className="pin-mark" role="img" aria-label="已置顶" title="已置顶">
                                  <Icon name="star" size={12} />
                                </span>
                              ) : null}
                              <Highlighted text={item.title || '未命名对话'} query={appliedSearch} />
                            </span>
                            <span className="chat-sess-meta">
                              {running ? (
                                <><span className="run-dot" aria-hidden="true" /><span>运行中</span></>
                              ) : (
                                <span>{formatRelative(item.updatedAt || item.createdAt)}</span>
                              )}
                              {projectName ? (
                                <>
                                  <span className="sep-dot" aria-hidden="true" />
                                  <span className="meta-ellipsis">{projectName}</span>
                                </>
                              ) : null}
                            </span>
                          </button>
                          <span className="chat-sess-menu"
                            onClick={e => e.stopPropagation()}>
                            <Menu
                              label={`会话操作：${item.title || '未命名对话'}`}
                              align="right"
                              trigger={(
                                <button type="button" className="icon-btn chat-sess-more"
                                  aria-label={`会话操作：${item.title || '未命名对话'}`}
                                  title="会话操作">
                                  <Icon name="dots" size={16} />
                                </button>
                              )}
                              items={[
                                {
                                  key: 'rename', label: '重命名', icon: 'edit', disabled: !canWrite,
                                  onClick: () => { setRenameTarget(item); setRenameTitle(item.title || ''); }
                                },
                                {
                                  key: 'pin', label: item.pinned ? '取消置顶' : '置顶', disabled: !canWrite,
                                  onClick: () => togglePinned(item)
                                },
                                { separator: true },
                                {
                                  key: 'proj-none', label: '归属项目：未归属',
                                  checked: !item.projectId, disabled: !canWrite,
                                  onClick: () => assignProject(item, '')
                                },
                                ...projects.map(proj => ({
                                  key: `proj-${proj.id}`,
                                  label: `归属项目：${proj.name || proj.id}`,
                                  checked: String(item.projectId || '') === String(proj.id),
                                  disabled: !canWrite,
                                  onClick: () => assignProject(item, String(proj.id))
                                })),
                                { separator: true },
                                {
                                  key: 'delete', label: '删除', icon: 'trash', danger: true,
                                  disabled: !canDelete, onClick: () => setDeleteTarget(item)
                                }
                              ]}
                            />
                          </span>
                        </div>
                      );
                    })}
                  </div>
                ))}
                {conversations.length < convTotal ? (
                  <Button variant="ghost" size="sm" loading={convLoading}
                    onClick={() => loadConversations(offset + PAGE_SIZE, true)}
                    style={{ margin: '10px 6px' }}>
                    加载更多（{conversations.length} / {convTotal}）
                  </Button>
                ) : null}
              </>
            )}
          </div>
          <div className="chat-sess-foot">
            <span>共 {convTotal} 个会话 · 已加载 {conversations.length} 个</span>
            {appliedSearch ? <span>搜索中</span> : null}
          </div>
        </section>

        {/* 消息流 + 输入坞 */}
        <section className="chat-thread" aria-label="对话内容">
          <div className="chat-thread-head">
            {detail?.title ? (
              <>
                <span className="chat-thread-title" title={detail.title}>{detail.title}</span>
                {threadProjectName ? <span className="chat-proj-tag">{threadProjectName}</span> : null}
              </>
            ) : <span className="meta">{conversationId ? '加载会话…' : '新对话'}</span>}
            {conversationId ? (
              <span className="chat-thread-actions">
                <Button variant="ghost" size="sm" icon="graph" onClick={() => loadAttackChain(false)}>攻击链</Button>
                <Button variant="ghost" size="sm" icon="download" onClick={exportMarkdown}>导出</Button>
              </span>
            ) : null}
          </div>
          <div className="chat-scroll-wrap">
          <div className="chat-scroll" ref={scrollRef} onScroll={onThreadScroll}>
            <div className="chat-column">
              {detailLoading && !messages.length ? <SkeletonRows rows={6} />
                : detailError && !messages.length ? (
                  <ErrorState error={detailError} onRetry={() => loadDetail(conversationId)} />
                ) : !conversationId && !messages.length && !live ? (
                  <div>
                    <Empty icon="chat" title="开始一次新对话"
                      description="在下方输入目标或问题，智能体将调用工具逐步完成；也可以从左侧选择历史会话继续，或点选示例填入输入框（不会自动发送）。" />
                    <div className="chat-examples">
                      {EXAMPLE_PROMPTS.map(prompt => (
                        <Button key={prompt} size="sm" disabled={!canWrite}
                          onClick={() => {
                            // 有草稿时追加而非覆盖；光标置于末尾
                            const next = input.trim() ? `${input.replace(/\s+$/, '')}\n\n${prompt}` : prompt;
                            setInput(next);
                            requestAnimationFrame(() => {
                              const el = composerRef.current;
                              if (!el) return;
                              el.focus();
                              el.setSelectionRange(next.length, next.length);
                            });
                          }}>
                          {prompt}
                        </Button>
                      ))}
                    </div>
                  </div>
                ) : !messages.length && !live ? (
                  <Empty icon="chat" title="该会话暂无消息"
                    description="在下方输入第一条消息开始对话。" />
                ) : (
                  <>
                    {messages.map(message => (
                      <MessageView key={message.id || `${message.role}-${message.createdAt}`}
                        message={message} canWrite={canWrite}
                        onDeleteTurn={setDeleteTurnTarget} />
                    ))}
                    {live ? (
                      <div className="msg">
                        <div className="msg-head">
                          <span className="msg-agent-mark" aria-hidden="true">
                            <Icon name="shield" size={13} strokeWidth={2.2} />
                          </span>
                          <span className="msg-agent-name">智能体</span>
                          {(sending || confirming)
                            && (live.statusText || live.startedAt) ? (
                              <span className="msg-time">
                                {live.statusText}
                                {live.startedAt
                                  ? ` · 已用时 ${formatElapsed(live.startedAt, nowTick)}`
                                  : ''}
                              </span>
                            ) : null}
                        </div>
                        <div className="msg-prose">
                          <BlocksView blocks={live.blocks} />
                          {live.text ? (
                            <MarkdownView source={live.text} />
                          ) : null}
                          {(sending || confirming) && live.status === 'streaming' ? (
                            <span aria-label="正在生成" className="chat-stream-cursor" />
                          ) : null}
                        </div>
                        {live.status === 'cancelled' ? (
                          <p className="muted small" role="status" style={{ marginTop: 10 }}>
                            <Tag tone="neutral" dot>已停止生成</Tag>
                            {' '}已生成内容保留在上方，未完成部分不会继续执行。
                          </p>
                        ) : null}
                        {(sending || confirming) && !live.text && !live.blocks.length ? (
                          <p className="muted" style={{ marginTop: 6 }}>
                            <Icon name="refresh" size={15} className="spin" />
                            {' '}{live.statusText || '正在思考…'}
                          </p>
                        ) : null}
                        {live.usage ? (
                          <p className="meta" style={{ marginTop: 10 }}>
                            用量：{formatUsage(live.usage)}
                          </p>
                        ) : null}
                        {live.events.length ? (
                          <details className="fold-line" style={{ marginTop: 8 }}>
                            <summary>原始事件（{live.events.length} 条）</summary>
                            <div className="fold-body">
                              <JsonView value={live.events} maxHeight={240} />
                            </div>
                          </details>
                        ) : null}
                      </div>
                    ) : null}
                  </>
                )}
              {pendingHitl.map(item => (
                <HitlCard key={item.id || item.interruptId} item={item}
                  canDecide={canDecideHitl}
                  onDone={() => loadPendingHitl(conversationId)} />
              ))}
            </div>
          </div>
          {showToBottom ? (
            <button type="button" className="chat-to-bottom" onClick={scrollToBottom}>
              <Icon name="arrowDown" size={14} />回到底部
            </button>
          ) : null}
          </div>

          <div className="chat-dock-wrap">
            <div className="chat-dock-col">
              {streamNotice?.tone === 'info' ? (
                <p className="muted small" role="status" style={{ margin: '0 0 8px' }}>
                  <Icon name="refresh" size={13} className="spin" /> {streamNotice.text}
                </p>
              ) : streamNotice ? (
                <Alert tone={streamNotice.tone}
                  action={streamNotice.retry ? (
                    <Button size="sm" variant="ghost" icon="refresh"
                      loading={confirming}
                      onClick={() => recheckRef.current?.()}>
                      刷新确认
                    </Button>
                  ) : null}>
                  {streamNotice.text}
                </Alert>
              ) : null}
              <div className="chat-pills" role="group" aria-label="对话设置">
                <PillSelect value={mode} options={MODES} ariaLabel="执行模式" disabled={sending}
                  onChange={e => { setMode(e.target.value); store('csai-chat-agent-mode', e.target.value); }} />
                <PillSelect value={rolesLoaded && role && !roleOptions.some(o => o.value === role) ? '' : role} options={roleOptions} ariaLabel="角色" disabled={sending}
                  onChange={e => { setRole(e.target.value); store('csai-chat-role', e.target.value); }} />
                <PillSelect value={configLoaded ? effectiveChannel : channel} options={channelOptions} ariaLabel="AI 通道" disabled={sending}
                  onChange={e => { setChannel(e.target.value); store('cyberstrike-chat-ai-channel', e.target.value); }} />
                <PillSelect value={reasoningBlocked ? 'default' : reasoningMode} options={REASONING_MODES} ariaLabel="推理模式" disabled={sending || reasoningBlocked}
                  onChange={e => { setReasoningMode(e.target.value); store('cyberstrike-chat-reasoning-mode', e.target.value); }} />
                <PillSelect value={reasoningBlocked ? '' : reasoningEffort} ariaLabel="推理强度"
                  disabled={sending || reasoningBlocked || reasoningMode === 'off'}
                  options={REASONING_EFFORTS.map(v => ({ value: v, label: v ? `强度：${v}` : '强度：默认' }))}
                  onChange={e => { setReasoningEffort(e.target.value); store('cyberstrike-chat-reasoning-effort', e.target.value); }} />
                {reasoningBlocked ? (
                  <span className="chat-pill-hint" title="此通道使用系统设置中的推理强度">
                    通道锁定推理
                  </span>
                ) : null}
                <PillSelect value={hitlMode} options={HITL_MODES} ariaLabel="人工审核模式"
                  on={hitlMode !== 'off'}
                  disabled={sending || !canDecideHitl}
                  onChange={e => setHitlMode(e.target.value)} />
                {hitlMode !== 'off' ? (
                  <>
                    <PillSelect value={hitlReviewer} ariaLabel="审核方" disabled={sending}
                      options={[{ value: 'human', label: '审核方：人工' },
                        { value: 'audit_agent', label: '审核方：审计智能体' }]}
                      onChange={e => setHitlReviewer(e.target.value)} />
                    <span className={`pill-input-wrap${Number(hitlTimeout) > 0 ? ' on' : ''}`}
                      title="审核超时（0 表示不超时）">
                      <input type="number" min="0" value={hitlTimeout} aria-label="审核超时秒数"
                        className="pill-input" disabled={sending}
                        onChange={e => setHitlTimeout(e.target.value)} />
                      秒
                    </span>
                    <Button variant="ghost" size="sm" disabled={!canDecideHitl} onClick={saveHitlConfig}>
                      保存审核配置
                    </Button>
                  </>
                ) : null}
              </div>

              <div className={`chat-dock${dragOver ? ' drag-over' : ''}`}
                onDragOver={e => {
                  if (canWrite && e.dataTransfer?.types?.includes('Files')) {
                    e.preventDefault(); setDragOver(true);
                  }
                }}
                onDragLeave={e => {
                  if (!e.currentTarget.contains(e.relatedTarget)) setDragOver(false);
                }}
                onDrop={e => {
                  e.preventDefault(); setDragOver(false);
                  if (canWrite && e.dataTransfer?.files?.length) {
                    uploadFiles([...e.dataTransfer.files]);
                  }
                }}>
                {attachments.length ? (
                  <div className="chat-attachments">
                    {attachments.map(a => (
                      <span key={a.id} className={`chat-attach-chip${a.error ? ' error' : ''}`}>
                        <Icon name="paperclip" size={13} />
                        <span className="ellipsis" style={{ maxWidth: 260 }}>{a.fileName}</span>
                        {formatBytes(a.size) ? <span>· {formatBytes(a.size)}</span> : null}
                        <span>{a.uploading ? '· 上传中…' : a.error ? '· 上传失败' : '· 已就绪'}</span>
                        <button type="button" aria-label={`移除附件 ${a.fileName}`}
                          onClick={() => setAttachments(prev => prev.filter(x => x.id !== a.id))}>
                          <Icon name="x" size={12} />
                        </button>
                      </span>
                    ))}
                  </div>
                ) : null}
                <Textarea ref={composerRef} rows={2} value={input} disabled={!canWrite}
                  className="chat-composer"
                  aria-label="消息输入框"
                  placeholder={canWrite
                    ? '输入目标或问题，Enter 发送，Shift+Enter 换行…'
                    : '当前账号无对话写入权限（chat:write）'}
                  onChange={e => setInput(e.target.value)}
                  onPaste={e => {
                    const files = [...(e.clipboardData?.files || [])];
                    if (canWrite && files.length) {
                      e.preventDefault();
                      uploadFiles(files);
                    }
                  }}
                  onKeyDown={e => {
                    if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent?.isComposing) {
                      e.preventDefault();
                      send();
                    }
                  }} />
                <div className="chat-dock-row">
                  <input ref={fileRef} type="file" multiple hidden
                    onChange={e => {
                      uploadFiles([...e.target.files]);
                      e.target.value = '';
                    }} />
                  <button type="button" className="chat-attach-btn" aria-label="添加附件"
                    title="添加附件" disabled={!canWrite || sending}
                    onClick={() => fileRef.current?.click()}>
                    <Icon name="plus" size={17} />
                  </button>
                  <span className="chat-dock-hint">
                    {input.length ? `${input.length} 字` : ''}
                    {input.length && attachments.some(a => a.uploading)
                      ? <span className="hint-sep" aria-hidden="true">·</span> : null}
                    {attachments.some(a => a.uploading) ? '附件上传中，发送将只包含已就绪附件' : ''}
                  </span>
                  {sending ? (
                    <Button variant="danger" size="sm" icon="stop" loading={stopping}
                      className="chat-stop-btn"
                      disabled={stopping} onClick={stop}>
                      {stopping ? '正在停止…' : '停止生成'}
                    </Button>
                  ) : (
                    <button type="button" className="chat-send-btn" aria-label="发送" title="发送"
                      disabled={!canWrite
                        || (!input.trim() && !attachments.some(a => a.serverPath))}
                      onClick={send}>
                      <Icon name="send" size={16} strokeWidth={2.1} />
                    </button>
                  )}
                </div>
              </div>
              <p className="chat-dock-foot">Enter 发送 · Shift+Enter 换行 · 智能体生成内容请人工核验后再执行</p>
            </div>
          </div>
        </section>
      </div>

      {/* 重命名 */}
      <Drawer open={Boolean(renameTarget)} title="重命名会话"
        onClose={() => setRenameTarget(null)}
        footer={(
          <>
            <Button onClick={() => setRenameTarget(null)}>取消</Button>
            <Button variant="primary" loading={busyAction} disabled={!renameTitle.trim()}
              onClick={renameConversation}>保存</Button>
          </>
        )}>
        <Field label="会话标题" required>
          <Input value={renameTitle} autoFocus onChange={e => setRenameTitle(e.target.value)}
            onKeyDown={e => { if (e.key === 'Enter') renameConversation(); }} />
        </Field>
      </Drawer>


      {/* 攻击链 */}
      <Drawer open={showChain} wide title="攻击链" onClose={() => setShowChain(false)}
        footer={<Button onClick={() => setShowChain(false)}>关闭</Button>}>
        <AttackChainView
          chain={attackChain}
          conversationId={conversationId}
          loading={chainLoading}
          error={chainError}
          regenerating={chainRegenerating}
          onRetry={() => loadAttackChain(false)}
          onRegenerate={() => loadAttackChain(true)} />
      </Drawer>

      <Confirm open={Boolean(deleteTarget)} title="删除会话" danger confirmLabel="删除"
        message={`确定删除会话「${deleteTarget?.title || '未命名对话'}」吗？删除后不可恢复。`}
        loading={busyAction} onConfirm={deleteConversation}
        onCancel={() => setDeleteTarget(null)} />
      <Confirm open={Boolean(deleteTurnTarget)} title="删除本轮" danger confirmLabel="删除本轮"
        message="确定删除这一轮对话吗？该轮消息将被移除。"
        loading={busyAction} onConfirm={deleteTurn}
        onCancel={() => setDeleteTurnTarget(null)} />
    </div>
  );
}
