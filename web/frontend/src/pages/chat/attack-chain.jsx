import { useEffect, useMemo, useRef, useState } from 'react';
import {
  Alert, Button, Empty, ErrorState, IconBtn, JsonView, MarkdownView,
  SeverityTag, SkeletonRows, StatusTag, Tag
} from '../../components/ui.jsx';
import { navigate } from '../../lib/router.js';

/**
 * 攻击链呈现组件（图谱 / 列表双视图）。
 *
 * 数据形状（后端 attack_chain.rs）：
 *   { nodes: [{ id, type: 'tool'|'target'|'vulnerability', label,
 *               metadata: { tool_name, status, arguments, result_preview, error
 *                           | target
 *                           | vulnerability_id, severity, status, target },
 *               risk_score, tool_execution_id? }],
 *     edges: [{ id, source, target,
 *               type: 'leads_to'|'depends_on'|'exploits', weight }],
 *     context_summaries: [] }
 * 同时兼容旧形状：summary / steps / items / links / relations / kind /
 * title / name / from / to 等字段（见 normalizeChain）。
 *
 * Props：
 *   chain        攻击链数据（可为 null；也可带 attackChain/chain/data 包装层）
 *   loading      首次加载 / 刷新中
 *   error        加载错误（Error / 字符串 / { message } 均可，英文会被映射为中文说明）
 *   onRetry      重试加载（可选，缺省不显示重试按钮）
 *   onRegenerate 重新生成攻击链（可选，缺省不显示重新生成按钮）
 *   regenerating 重新生成进行中
 *
 * 关系一律以节点标签呈现，原始 ID 只出现在详情底部折叠的「原始标识」里。
 * 样式全部走设计令牌（暖灰发丝线、状态色点+文字、胶囊按钮），不改全局 CSS。
 */

/* ================= 纯函数：类型与标签 ================= */

/** 节点类型元信息：中文名、Tag tone、图谱/图例颜色令牌。 */
export const NODE_TYPE_META = {
  target: { label: '目标', tone: 'info', colorVar: '--info', shape: 'round-rectangle' },
  tool: { label: '工具', tone: 'brand', colorVar: '--brand', shape: 'ellipse' },
  vulnerability: { label: '漏洞', tone: 'danger', colorVar: '--danger', shape: 'diamond' },
  other: { label: '节点', tone: 'neutral', colorVar: '--neutral', shape: 'ellipse' }
};

/** 阶段分组顺序：目标 → 工具执行 → 漏洞发现 → 其他。 */
const STAGE_ORDER = [
  { key: 'target', label: '目标' },
  { key: 'tool', label: '工具执行' },
  { key: 'vulnerability', label: '漏洞发现' },
  { key: 'other', label: '其他节点' }
];

const NODE_TYPE_ALIASES = {
  tool: 'tool', tool_execution: 'tool', tool_call: 'tool', execution: 'tool',
  action: 'tool', step: 'tool', command: 'tool',
  target: 'target', host: 'target', asset: 'target', service: 'target',
  endpoint: 'target', url: 'target', domain: 'target', ip: 'target',
  vulnerability: 'vulnerability', vuln: 'vulnerability', finding: 'vulnerability',
  cve: 'vulnerability', weakness: 'vulnerability', issue: 'vulnerability'
};

/** 原始节点类型 → 归一化类型（tool/target/vulnerability/other）。 */
export function normalizeNodeType(rawType, metadata = {}) {
  const key = String(rawType || '').trim().toLowerCase().replace(/[\s-]+/g, '_');
  if (NODE_TYPE_ALIASES[key]) return NODE_TYPE_ALIASES[key];
  // 类型缺失/未知时按 metadata 特征推断，避免整图一片灰。
  if (metadata && (metadata.vulnerability_id || metadata.vuln_id || metadata.severity)) {
    return 'vulnerability';
  }
  if (metadata && (metadata.tool_name || metadata.toolName || metadata.arguments
    || metadata.result_preview)) return 'tool';
  if (metadata && metadata.target) return 'target';
  return 'other';
}

export function nodeTypeLabel(type) {
  return (NODE_TYPE_META[type] || NODE_TYPE_META.other).label;
}

const EDGE_TYPE_LABELS = {
  leads_to: '推进到',
  depends_on: '作用于',
  exploits: '利用',
  related_to: '关联',
  related: '关联',
  contains: '包含',
  discovers: '发现',
  found: '发现',
  targets: '指向',
  uses: '使用',
  causes: '导致'
};

/** 边类型 → 中文标签；未知英文枚举转成可读词组，中文原样保留。 */
export function edgeTypeLabel(rawType) {
  const text = String(rawType || '').trim();
  if (!text) return '关联';
  const key = text.toLowerCase().replace(/[\s-]+/g, '_');
  if (EDGE_TYPE_LABELS[key]) return EDGE_TYPE_LABELS[key];
  if (/[\u4e00-\u9fff]/.test(text)) return text;
  return key.replace(/_/g, ' ');
}

/** 标签截断（按字符数，图谱标签与列表标题共用）；全文由 title/详情承载。 */
export function truncateLabel(text, max = 24) {
  const s = String(text ?? '').replace(/\s+/g, ' ').trim();
  if (s.length <= max) return s;
  return `${s.slice(0, Math.max(1, max - 1))}…`;
}

/* ================= 纯函数：字段提取 ================= */

function asObject(value) {
  if (!value) return {};
  if (typeof value === 'string') {
    try {
      const parsed = JSON.parse(value);
      return parsed && typeof parsed === 'object' ? parsed : {};
    } catch { return {}; }
  }
  return typeof value === 'object' ? value : {};
}

function firstText(...values) {
  for (const value of values) {
    if (value === null || value === undefined) continue;
    const text = typeof value === 'object'
      ? (value.message || value.label || value.name || '')
      : String(value);
    if (text.trim()) return text.trim();
  }
  return '';
}

function textOf(value, max = 1200) {
  if (value === null || value === undefined || value === '') return '';
  const text = typeof value === 'string'
    ? value
    : (() => { try { return JSON.stringify(value, null, 2); } catch { return String(value); } })();
  return text.length > max ? `${text.slice(0, max)}…` : text;
}

const SENSITIVE_KEY = /(pass(word)?|token|secret|api[_-]?key|authorization|cookie|credential|private[_-]?key)/i;

/**
 * 工具参数 → 一行/多行可读摘要。对象按 key: value 列出（敏感键打码），
 * 字符串尝试按 JSON 解析；超长截断。返回空串表示无参数。
 */
export function summarizeArguments(args, maxLength = 600) {
  if (args === null || args === undefined || args === '') return '';
  let value = args;
  if (typeof value === 'string') {
    const trimmed = value.trim();
    if (!trimmed) return '';
    try { value = JSON.parse(trimmed); } catch { return truncateLabel(trimmed, maxLength); }
  }
  if (Array.isArray(value)) {
    return truncateLabel(value.map(item => textOf(item, 120)).join('、'), maxLength);
  }
  if (typeof value === 'object') {
    const entries = Object.entries(value);
    if (!entries.length) return '';
    const shown = entries.slice(0, 8).map(([key, item]) => {
      const rendered = SENSITIVE_KEY.test(key)
        ? '••••••'
        : truncateLabel(textOf(item, 160).replace(/\s+/g, ' '), 90);
      return `${key}: ${rendered}`;
    });
    if (entries.length > shown.length) shown.push(`…等 ${entries.length} 项`);
    return truncateLabel(shown.join('\n'), maxLength);
  }
  return truncateLabel(String(value), maxLength);
}

/**
 * 风险分展示：0–1 视为比例转百分比，>1 原样保留一位小数。
 * 返回 null 表示无风险分（不展示，不编造）。
 */
export function formatRiskScore(score) {
  const value = Number(score);
  if (score === null || score === undefined || score === '' || !Number.isFinite(value)) {
    return null;
  }
  if (value >= 0 && value <= 1) return `${Math.round(value * 100)}%`;
  return Number.isInteger(value) ? String(value) : value.toFixed(1);
}

/** 风险分 → Tag tone（按 0–1 / 0–10 / 0–100 三种量纲归一后分档）。 */
export function riskTone(score) {
  const value = Number(score);
  if (!Number.isFinite(value)) return 'neutral';
  const ratio = value <= 1 ? value : value <= 10 ? value / 10 : value / 100;
  if (ratio >= 0.75) return 'danger';
  if (ratio >= 0.45) return 'warning';
  if (ratio > 0) return 'info';
  return 'neutral';
}

/* ================= 纯函数：归一化 ================= */

/**
 * 单个节点归一化。输出字段：
 * { id, index, type, label, riskScore, status, severity, target, toolName,
 *   arguments, resultPreview, error, description, vulnerabilityId,
 *   toolExecutionId, metadata, raw }
 * label 优先取 label/title/name，其次工具名/目标/漏洞编号，
 * 最后用「未命名工具 N」等占位，绝不把原始 ID 当标题。
 */
export function normalizeNode(raw, index = 0) {
  const node = asObject(raw);
  const metadata = { ...asObject(node.metadata), ...asObject(node.meta) };
  const type = normalizeNodeType(node.type || node.kind || node.category, metadata);
  const toolName = firstText(metadata.tool_name, metadata.toolName, node.tool_name, node.toolName);
  const target = firstText(metadata.target, node.target, metadata.host, metadata.url);
  const vulnerabilityId = firstText(
    metadata.vulnerability_id, metadata.vuln_id, node.vulnerability_id, node.cve
  );
  const rawLabel = firstText(node.label, node.title, node.name);
  const id = firstText(node.id, node.node_id, node.key) || `node-${index + 1}`;
  // label 与 id 相同多半是后端回填的原始标识，换成更有信息量的字段。
  const label = (rawLabel && rawLabel !== id ? rawLabel : '')
    || toolName || target || vulnerabilityId
    || `未命名${nodeTypeLabel(type)} ${index + 1}`;
  const riskRaw = node.risk_score ?? node.riskScore ?? node.risk ?? metadata.risk_score;
  return {
    id,
    index,
    type,
    label,
    riskScore: riskRaw === null || riskRaw === undefined || riskRaw === ''
      || !Number.isFinite(Number(riskRaw)) ? null : Number(riskRaw),
    status: firstText(metadata.status, node.status, metadata.state, node.state),
    severity: firstText(metadata.severity, node.severity),
    target,
    toolName,
    arguments: metadata.arguments ?? metadata.args ?? metadata.params
      ?? metadata.input ?? node.arguments ?? node.args ?? null,
    resultPreview: textOf(
      metadata.result_preview ?? metadata.resultPreview ?? metadata.result
      ?? metadata.output ?? node.result_preview ?? node.result ?? ''
    ),
    error: textOf(metadata.error ?? metadata.error_message ?? node.error ?? '', 600),
    description: firstText(
      node.description, node.summary, metadata.description, metadata.summary
    ),
    vulnerabilityId,
    toolExecutionId: firstText(node.tool_execution_id, node.toolExecutionId),
    metadata,
    raw: node
  };
}

/** 单条边归一化；source/target 缺失时返回 null（调用方过滤）。 */
export function normalizeEdge(raw, index = 0) {
  const edge = asObject(raw);
  const source = firstText(edge.source, edge.from, edge.source_id, edge.sourceId);
  const target = firstText(edge.target, edge.to, edge.target_id, edge.targetId);
  if (!source || !target) return null;
  const rawType = firstText(edge.type, edge.kind, edge.relation, edge.label);
  const weight = Number(edge.weight);
  return {
    id: firstText(edge.id) || `edge-${index + 1}`,
    index,
    source,
    target,
    type: rawType.toLowerCase().replace(/[\s-]+/g, '_') || 'related_to',
    label: edgeTypeLabel(rawType),
    weight: Number.isFinite(weight) && weight > 0 ? weight : 1,
    raw: edge
  };
}

function listFrom(payload, keys) {
  for (const key of keys) {
    if (Array.isArray(payload?.[key])) return payload[key];
  }
  return [];
}

/**
 * 整条攻击链归一化：解包装层、节点去重、边过滤（悬空/自环/重复边）、计数。
 * 输出 { summary, contextSummaries, nodes, edges, counts }，
 * counts = { total, target, tool, vulnerability, other, edges }。
 */
export function normalizeChain(chain) {
  let payload = asObject(chain);
  // 兼容 { attackChain } / { chain } / { data } / { result } 包装层（最多解两层）。
  for (let depth = 0; depth < 2; depth += 1) {
    const inner = payload.attackChain || payload.chain || payload.data || payload.result;
    if (!inner || typeof inner !== 'object' || Array.isArray(inner)) break;
    if (listFrom(payload, ['nodes', 'steps', 'items']).length) break;
    payload = inner;
  }
  const seen = new Set();
  const nodes = [];
  listFrom(payload, ['nodes', 'steps', 'items']).forEach((raw, i) => {
    const node = normalizeNode(raw, i);
    if (seen.has(node.id)) return;
    seen.add(node.id);
    nodes.push(node);
  });
  const edgeKeys = new Set();
  const edges = [];
  listFrom(payload, ['edges', 'links', 'relations']).forEach((raw, i) => {
    const edge = normalizeEdge(raw, i);
    if (!edge || edge.source === edge.target) return;
    if (!seen.has(edge.source) || !seen.has(edge.target)) return;
    const key = `${edge.source}→${edge.target}:${edge.type}`;
    if (edgeKeys.has(key)) return;
    edgeKeys.add(key);
    edges.push(edge);
  });
  const contextSummaries = listFrom(payload, ['context_summaries', 'contextSummaries'])
    .map(item => (typeof item === 'string'
      ? item
      : firstText(item?.summary, item?.text, item?.title, item?.description)))
    .filter(Boolean);
  const counts = { total: nodes.length, target: 0, tool: 0, vulnerability: 0, other: 0, edges: edges.length };
  nodes.forEach(node => { counts[node.type] += 1; });
  return {
    summary: firstText(payload.summary, payload.description, payload.overview),
    contextSummaries,
    nodes,
    edges,
    counts
  };
}

/** 按阶段分组（目标 → 工具执行 → 漏洞发现 → 其他），组内保持链上顺序。 */
export function groupNodesByStage(nodes = []) {
  return STAGE_ORDER
    .map(stage => ({ ...stage, nodes: nodes.filter(node => node.type === stage.key) }))
    .filter(group => group.nodes.length > 0);
}

/** 某节点的直接关系，peer 为对端节点对象（用标签呈现，不露原始 ID）。 */
export function relationsForNode(nodeId, nodes = [], edges = []) {
  const byId = new Map(nodes.map(node => [node.id, node]));
  const outgoing = [];
  const incoming = [];
  edges.forEach(edge => {
    if (edge.source === nodeId && byId.has(edge.target)) {
      outgoing.push({ edge, peer: byId.get(edge.target) });
    } else if (edge.target === nodeId && byId.has(edge.source)) {
      incoming.push({ edge, peer: byId.get(edge.source) });
    }
  });
  return { outgoing, incoming };
}

/* ================= 纯函数：错误映射 ================= */

const ERROR_PATTERNS = [
  [/attack chain cache could not be reloaded|cache.*(reload|stale|invalid|expired)/i,
    '缓存的攻击链未能重新加载',
    '会话数据可能已变更，或缓存已失效。可以先重试加载；若仍失败，重新生成一条新的攻击链。'],
  [/timed?\s?out|timeout|deadline/i,
    '攻击链生成超时',
    '生成最长约需 5 分钟，本次已超时。可以重试，或稍后再打开查看。'],
  [/not found|404|no such conversation|conversation.*(missing|deleted)/i,
    '未找到该会话的攻击链',
    '该会话可能已被删除，或尚未生成攻击链。确认会话仍在后重试，或重新生成。'],
  [/unauthorized|forbidden|permission|401|403/i,
    '无权查看该攻击链',
    '当前账号缺少查看权限，或登录状态已失效。请确认权限后重试。'],
  [/already (generating|running)|in progress|conflict|409/i,
    '攻击链正在生成',
    '已有一次生成任务在进行中，请稍等片刻再重试，避免重复生成。'],
  [/no (tool|execution)|insufficient|not enough|empty chain/i,
    '暂无足够执行记录',
    '本会话还没有工具执行或漏洞发现，无法构成攻击链。先在对话中执行任务，再回来生成。'],
  [/failed to fetch|network|econn|connection (refused|reset|closed)|offline/i,
    '网络连接失败',
    '未能连上服务端，请检查网络或服务状态后重试。'],
  [/internal server|500|502|503|bad gateway|service unavailable/i,
    '服务端处理失败',
    '服务端暂时无法处理该请求，请稍后重试；若持续失败，可重新生成。']
];

/**
 * 错误 → 中文可读说明 { title, message, raw }。
 * 已是中文的错误原样保留；已知英文错误映射为中文；未知英文不直接抛给用户，
 * 原文放在 raw 里供折叠查看。
 */
export function mapChainError(error) {
  const raw = firstText(
    typeof error === 'string' ? error : error?.message || error?.error || error?.detail
  );
  if (!raw) {
    return { title: '加载攻击链失败', message: '发生未知错误，请重试；若持续失败，可重新生成。', raw: '' };
  }
  for (const [pattern, title, message] of ERROR_PATTERNS) {
    if (pattern.test(raw)) return { title, message, raw };
  }
  if (/[\u4e00-\u9fff]/.test(raw)) {
    return { title: '加载攻击链失败', message: raw, raw };
  }
  return {
    title: '加载攻击链失败',
    message: '服务端返回了无法识别的错误，请重试；若持续失败，可重新生成。',
    raw
  };
}

/* ================= 视图小件 ================= */

const dotStyle = type => ({
  width: 9, height: 9, borderRadius: '50%', flex: 'none',
  background: `var(${(NODE_TYPE_META[type] || NODE_TYPE_META.other).colorVar})`
});

function Legend({ counts }) {
  const items = STAGE_ORDER.filter(stage => counts[stage.key] > 0);
  if (!items.length) return null;
  return (
    <div style={{
      display: 'flex', gap: '6px 14px', flexWrap: 'wrap', alignItems: 'center',
      fontSize: 'var(--fs-sm)', color: 'var(--text-2)'
    }}>
      {items.map(stage => (
        <span key={stage.key} style={{ display: 'inline-flex', gap: 6, alignItems: 'center' }}>
          <span style={dotStyle(stage.key)} aria-hidden="true" />
          {nodeTypeLabel(stage.key)} {counts[stage.key]}
        </span>
      ))}
      <span style={{ color: 'var(--text-3)' }}>共 {counts.total} 个节点 · {counts.edges} 条关系</span>
    </div>
  );
}

function ViewSwitch({ view, onChange }) {
  const options = [
    { key: 'graph', label: '图谱' },
    { key: 'list', label: '列表' }
  ];
  return (
    <div role="group" aria-label="攻击链视图" style={{
      display: 'inline-flex', gap: 2, padding: 3, borderRadius: 'var(--radius-pill)',
      background: 'var(--surface-2)'
    }}>
      {options.map(option => {
        const active = view === option.key;
        return (
          <button key={option.key} type="button" aria-pressed={active}
            onClick={() => onChange(option.key)}
            style={{
              border: 0, cursor: 'pointer', minHeight: 28, padding: '0 16px',
              borderRadius: 'var(--radius-pill)', font: 'inherit',
              fontSize: 'var(--fs-sm)', fontWeight: active ? 650 : 550,
              background: active ? 'var(--surface)' : 'transparent',
              color: active ? 'var(--text)' : 'var(--text-2)',
              boxShadow: active ? 'var(--shadow-sm)' : 'none'
            }}>
            {option.label}
          </button>
        );
      })}
    </div>
  );
}

function DetailField({ label, children }) {
  if (children === null || children === undefined || children === '') return null;
  return (
    <div style={{ minWidth: 0 }}>
      <div style={{ fontSize: 'var(--fs-meta)', color: 'var(--text-3)', marginBottom: 2 }}>{label}</div>
      <div style={{ fontSize: 'var(--fs-sm)', color: 'var(--text)', wordBreak: 'break-word' }}>
        {children}
      </div>
    </div>
  );
}

function RelationLines({ title, relations, direction, onSelect }) {
  if (!relations.length) return null;
  return (
    <div style={{ marginTop: 12 }}>
      <div style={{ fontSize: 'var(--fs-meta)', color: 'var(--text-3)', marginBottom: 6 }}>{title}</div>
      {relations.map(({ edge, peer }) => (
        <div key={edge.id} style={{
          display: 'flex', gap: 7, alignItems: 'baseline', flexWrap: 'wrap',
          padding: '4px 0', fontSize: 'var(--fs-sm)'
        }}>
          <Tag>{edge.label}</Tag>
          <span style={{ color: 'var(--text-3)' }} aria-hidden="true">
            {direction === 'out' ? '→' : '←'}
          </span>
          <button type="button" className="btn btn-text btn-sm"
            style={{ padding: '0 2px', minHeight: 24, textAlign: 'left' }}
            title={peer.label} onClick={() => onSelect(peer.id)}>
            {truncateLabel(peer.label, 36)}
          </button>
          <span style={{ color: 'var(--text-3)', fontSize: 'var(--fs-meta)' }}>
            {nodeTypeLabel(peer.type)}
          </span>
        </div>
      ))}
    </div>
  );
}

/** 节点详情面板：图谱侧栏与列表行内展开共用。 */
function NodeDetail({ node, nodes, edges, onSelect, onClose, conversationId }) {
  const relations = relationsForNode(node.id, nodes, edges);
  const argsSummary = summarizeArguments(node.arguments);
  const risk = formatRiskScore(node.riskScore);
  return (
    <section aria-label={`节点详情：${node.label}`} style={{ minWidth: 0 }}>
      <div style={{ display: 'flex', gap: 8, alignItems: 'flex-start' }}>
        <span style={{ ...dotStyle(node.type), marginTop: 7 }} aria-hidden="true" />
        <div style={{ flex: 1, minWidth: 0 }}>
          <div style={{
            fontSize: 'var(--fs-md)', fontWeight: 650, color: 'var(--text)',
            lineHeight: 1.4, wordBreak: 'break-word'
          }} title={node.label}>
            {node.label}
          </div>
          <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap', marginTop: 6 }}>
            <Tag tone={(NODE_TYPE_META[node.type] || NODE_TYPE_META.other).tone}>
              {nodeTypeLabel(node.type)}
            </Tag>
            {node.status ? <StatusTag status={node.status} /> : null}
            {node.severity ? <SeverityTag severity={node.severity} /> : null}
            {risk !== null ? <Tag tone={riskTone(node.riskScore)} dot>风险分 {risk}</Tag> : null}
          </div>
        </div>
        {onClose ? <IconBtn icon="x" label="关闭节点详情" plain size={15} onClick={onClose} /> : null}
      </div>

      {node.description && node.description !== node.label ? (
        <p style={{
          margin: '10px 0 0', fontSize: 'var(--fs-sm)', lineHeight: 1.6,
          color: 'var(--text-2)', wordBreak: 'break-word'
        }}>
          {node.description}
        </p>
      ) : null}

      <div style={{
        display: 'grid', gridTemplateColumns: 'repeat(auto-fit, minmax(118px, 1fr))',
        gap: '10px 16px', marginTop: 14
      }}>
        <DetailField label="类型">{nodeTypeLabel(node.type)}</DetailField>
        <DetailField label="风险分">{risk}</DetailField>
        <DetailField label="状态">
          {node.status ? <StatusTag status={node.status} /> : null}
        </DetailField>
        <DetailField label="严重度">
          {node.severity ? <SeverityTag severity={node.severity} /> : null}
        </DetailField>
        <DetailField label="目标">{node.target && node.target !== node.label ? node.target : null}</DetailField>
        <DetailField label="工具">{node.toolName && node.toolName !== node.label ? node.toolName : null}</DetailField>
        <DetailField label="漏洞编号">{node.vulnerabilityId || null}</DetailField>
      </div>

      {argsSummary ? (
        <div style={{ marginTop: 14 }}>
          <div style={{ fontSize: 'var(--fs-meta)', color: 'var(--text-3)', marginBottom: 6 }}>
            参数摘要
          </div>
          <pre style={{
            margin: 0, padding: '10px 12px', borderRadius: 'var(--radius)',
            background: 'var(--surface-2)', color: 'var(--text-2)',
            fontFamily: 'var(--font-mono)', fontSize: 12, lineHeight: 1.6,
            whiteSpace: 'pre-wrap', wordBreak: 'break-word',
            maxHeight: 180, overflow: 'auto'
          }}>
            {argsSummary}
          </pre>
        </div>
      ) : null}

      {node.resultPreview ? (
        <div style={{ marginTop: 14 }}>
          <div style={{ fontSize: 'var(--fs-meta)', color: 'var(--text-3)', marginBottom: 6 }}>
            结果预览
          </div>
          <pre style={{
            margin: 0, padding: '10px 12px', borderRadius: 'var(--radius)',
            background: 'var(--surface-2)', color: 'var(--text-2)',
            fontFamily: 'var(--font-mono)', fontSize: 12, lineHeight: 1.6,
            whiteSpace: 'pre-wrap', wordBreak: 'break-word',
            maxHeight: 220, overflow: 'auto'
          }}>
            {node.resultPreview}
          </pre>
        </div>
      ) : null}

      {node.error ? (
        <div style={{ marginTop: 14 }}>
          <Alert tone="error">{node.error}</Alert>
        </div>
      ) : null}

      {(node.type === 'vulnerability' && node.vulnerabilityId)
        || (node.type === 'tool' && node.toolExecutionId)
        || conversationId ? (
        <div style={{
          display: 'flex', gap: 8, flexWrap: 'wrap', marginTop: 14
        }}>
          {node.type === 'vulnerability' && node.vulnerabilityId ? (
            <Button size="sm" variant="primary"
              onClick={() => navigate('vulnerabilities', { id: node.vulnerabilityId })}>
              打开漏洞详情（血缘）
            </Button>
          ) : null}
          {node.type === 'tool' && node.toolExecutionId ? (
            <Button size="sm" variant="primary"
              onClick={() => navigate('mcp', { tab: 'monitor', id: node.toolExecutionId })}>
              查看工具执行
            </Button>
          ) : null}
          {node.type === 'tool' && node.toolExecutionId ? (
            <Button size="sm"
              onClick={() => navigate('mcp', { tab: 'evidence', execution: node.toolExecutionId })}>
              查看执行证据
            </Button>
          ) : null}
          {conversationId ? (
            <Button size="sm"
              onClick={() => navigate('chat', { conversation: conversationId })}>
              回到来源会话
            </Button>
          ) : null}
        </div>
      ) : (
        <p style={{ margin: '12px 0 0', fontSize: 'var(--fs-sm)', color: 'var(--text-3)' }}>
          该节点无可跳转的漏洞/工具执行记录。
        </p>
      )}

      <RelationLines title="后续关系" relations={relations.outgoing}
        direction="out" onSelect={onSelect} />
      <RelationLines title="来源关系" relations={relations.incoming}
        direction="in" onSelect={onSelect} />
      {!relations.outgoing.length && !relations.incoming.length ? (
        <p style={{ margin: '12px 0 0', fontSize: 'var(--fs-sm)', color: 'var(--text-3)' }}>
          该节点暂无直接关系。
        </p>
      ) : null}

      <details style={{ marginTop: 14 }}>
        <summary style={{
          cursor: 'pointer', fontSize: 'var(--fs-meta)', color: 'var(--text-3)'
        }}>
          原始标识
        </summary>
        <div style={{
          marginTop: 6, fontFamily: 'var(--font-mono)', fontSize: 11.5,
          color: 'var(--text-3)', wordBreak: 'break-all', lineHeight: 1.7
        }}>
          <div>节点：{node.id}</div>
          {node.toolExecutionId ? <div>工具执行：{node.toolExecutionId}</div> : null}
        </div>
      </details>
    </section>
  );
}

/* ================= 图谱视图 ================= */

function layoutOptions(nodes, edges) {
  const indegree = new Map(nodes.map(node => [node.id, 0]));
  edges.forEach(edge => indegree.set(edge.target, (indegree.get(edge.target) || 0) + 1));
  const roots = nodes.filter(node => !indegree.get(node.id)).map(node => node.id);
  // 目标节点优先作根：链从目标出发向工具/漏洞推进。
  const targetRoots = nodes
    .filter(node => node.type === 'target' && !indegree.get(node.id))
    .map(node => node.id);
  return {
    name: 'breadthfirst',
    directed: true,
    roots: targetRoots.length ? targetRoots : (roots.length ? roots : undefined),
    padding: 40,
    spacingFactor: nodes.length > 40 ? 1.15 : 1.45,
    avoidOverlap: true,
    nodeDimensionsIncludeLabels: true,
    animate: false
  };
}

function GraphView({ nodes, edges, selectedId, onSelect }) {
  const canvasRef = useRef(null);
  const cyRef = useRef(null);
  const [zoom, setZoom] = useState(1);
  const [graphError, setGraphError] = useState('');
  const [themeTick, setThemeTick] = useState(0);
  const onSelectRef = useRef(onSelect);
  onSelectRef.current = onSelect;

  // 主题切换时重建画布，让令牌色跟随深/浅色。
  useEffect(() => {
    const observer = new MutationObserver(() => setThemeTick(tick => tick + 1));
    observer.observe(document.documentElement, {
      attributes: true, attributeFilter: ['data-theme']
    });
    return () => observer.disconnect();
  }, []);

  useEffect(() => {
    if (!canvasRef.current || !nodes.length) return undefined;
    let cancelled = false;
    setGraphError('');
    import('cytoscape').then(({ default: cytoscape }) => {
      if (cancelled || !canvasRef.current) return;
      cyRef.current?.destroy();
      const css = getComputedStyle(document.documentElement);
      const cssVar = (name, fallback) => css.getPropertyValue(name).trim() || fallback;
      const textColor = cssVar('--text', '#1c1b18');
      const text2Color = cssVar('--text-2', '#5f5d57');
      const surfaceColor = cssVar('--surface', '#ffffff');
      const brandColor = cssVar('--brand', '#0e7569');
      const edgeColor = cssVar('--border-strong', '#8a877c');
      const typeColor = type => cssVar(
        (NODE_TYPE_META[type] || NODE_TYPE_META.other).colorVar, '#5f5d57'
      );
      const cy = cytoscape({
        container: canvasRef.current,
        elements: [
          ...nodes.map(node => ({
            data: {
              id: node.id,
              label: truncateLabel(node.label, 22),
              nodeType: node.type,
              color: typeColor(node.type),
              shape: (NODE_TYPE_META[node.type] || NODE_TYPE_META.other).shape
            }
          })),
          ...edges.map(edge => ({
            data: {
              id: edge.id,
              source: edge.source,
              target: edge.target,
              label: edge.label,
              edgeType: edge.type,
              width: Math.min(3, 1.3 + Math.log10(edge.weight + 1))
            }
          }))
        ],
        style: [
          {
            selector: 'node',
            style: {
              'background-color': 'data(color)',
              shape: 'data(shape)',
              label: 'data(label)',
              'font-size': 12,
              'font-weight': 600,
              color: textColor,
              'text-valign': 'bottom',
              'text-halign': 'center',
              'text-margin-y': 6,
              'text-wrap': 'wrap',
              'text-max-width': 118,
              'text-background-color': surfaceColor,
              'text-background-opacity': 0.82,
              'text-background-padding': 2,
              'text-background-shape': 'roundrectangle',
              width: 30,
              height: 30,
              'border-width': 2,
              'border-color': surfaceColor,
              'overlay-opacity': 0
            }
          },
          { selector: 'node[nodeType = "target"]', style: { width: 36, height: 30 } },
          { selector: 'node[nodeType = "vulnerability"]', style: { width: 36, height: 36 } },
          {
            selector: 'node.ac-selected',
            style: {
              'border-color': brandColor, 'border-width': 4,
              width: 40, height: 40, 'z-index': 10
            }
          },
          { selector: 'node.ac-dim', style: { opacity: 0.32 } },
          {
            selector: 'edge',
            style: {
              width: 'data(width)',
              'line-color': edgeColor,
              'target-arrow-color': edgeColor,
              'target-arrow-shape': 'triangle',
              'arrow-scale': 0.95,
              'curve-style': 'bezier',
              label: 'data(label)',
              'font-size': 11,
              color: text2Color,
              'text-background-color': surfaceColor,
              'text-background-opacity': 0.88,
              'text-background-padding': 2,
              'text-background-shape': 'roundrectangle',
              'text-rotation': 'autorotate',
              'overlay-opacity': 0
            }
          },
          {
            selector: 'edge[edgeType = "depends_on"]',
            style: { 'line-style': 'dashed', 'line-dash-pattern': [6, 4] }
          },
          {
            selector: 'edge[edgeType = "exploits"]',
            style: {
              'line-color': cssVar('--danger', '#b42318'),
              'target-arrow-color': cssVar('--danger', '#b42318')
            }
          },
          { selector: 'edge.ac-dim', style: { opacity: 0.18 } },
          {
            selector: 'edge.ac-highlight',
            style: { 'line-color': brandColor, 'target-arrow-color': brandColor, opacity: 1 }
          }
        ],
        layout: layoutOptions(nodes, edges),
        minZoom: 0.2,
        maxZoom: 2.5,
        wheelSensitivity: 0.25
      });
      cy.on('tap', 'node', event => onSelectRef.current(event.target.id()));
      cy.on('tap', event => {
        if (event.target === cy) onSelectRef.current('');
      });
      cy.on('zoom', () => setZoom(cy.zoom()));
      cyRef.current = cy;
      // 适配视图，但节点少时不放大到失真。
      requestAnimationFrame(() => {
        if (cancelled || cy.destroyed()) return;
        cy.resize();
        cy.fit(undefined, 40);
        if (cy.zoom() > 1.25) {
          cy.zoom({
            level: 1.25,
            renderedPosition: { x: cy.width() / 2, y: cy.height() / 2 }
          });
          cy.center();
        }
        setZoom(cy.zoom());
      });
    }).catch(() => {
      if (!cancelled) setGraphError('图谱渲染库加载失败，请切换到列表视图查看，或刷新后重试。');
    });
    return () => { cancelled = true; };
  }, [nodes, edges, themeTick]);

  // 选中态只切换 class，不重建画布，保留用户的平移/缩放。
  useEffect(() => {
    const cy = cyRef.current;
    if (!cy || cy.destroyed()) return;
    cy.elements().removeClass('ac-selected ac-dim ac-highlight');
    if (!selectedId) return;
    const node = cy.getElementById(selectedId);
    if (!node.length) return;
    const neighborhood = node.closedNeighborhood();
    cy.elements().difference(neighborhood).addClass('ac-dim');
    node.connectedEdges().addClass('ac-highlight');
    node.addClass('ac-selected');
  }, [selectedId, nodes, edges, themeTick]);

  // 抽屉宽度变化时同步画布尺寸（不重排、不重置视角）。
  useEffect(() => {
    if (!canvasRef.current || typeof ResizeObserver === 'undefined') return undefined;
    const observer = new ResizeObserver(() => {
      const cy = cyRef.current;
      if (cy && !cy.destroyed()) cy.resize();
    });
    observer.observe(canvasRef.current);
    return () => observer.disconnect();
  }, []);

  useEffect(() => () => { cyRef.current?.destroy(); cyRef.current = null; }, []);

  const applyZoom = factor => {
    const cy = cyRef.current;
    if (!cy || cy.destroyed()) return;
    const next = Math.min(2.5, Math.max(0.2, cy.zoom() * factor));
    cy.zoom({ level: next, renderedPosition: { x: cy.width() / 2, y: cy.height() / 2 } });
    setZoom(next);
  };
  const fitView = () => {
    const cy = cyRef.current;
    if (!cy || cy.destroyed()) return;
    cy.fit(undefined, 40);
    setZoom(cy.zoom());
  };
  const resetView = () => {
    const cy = cyRef.current;
    if (!cy || cy.destroyed()) return;
    cy.layout(layoutOptions(nodes, edges)).run();
    cy.fit(undefined, 40);
    if (cy.zoom() > 1.25) {
      cy.zoom({ level: 1.25, renderedPosition: { x: cy.width() / 2, y: cy.height() / 2 } });
      cy.center();
    }
    setZoom(cy.zoom());
  };

  if (graphError) {
    return <Alert tone="warning">{graphError}</Alert>;
  }
  return (
    <div>
      <div style={{
        display: 'flex', gap: 6, alignItems: 'center', flexWrap: 'wrap',
        justifyContent: 'flex-end', marginBottom: 8
      }}>
        <span style={{ fontSize: 'var(--fs-meta)', color: 'var(--text-3)', marginRight: 2 }}
          aria-label={`当前缩放 ${Math.round(zoom * 100)}%`}>
          {Math.round(zoom * 100)}%
        </span>
        <Button size="sm" variant="ghost" aria-label="缩小图谱" onClick={() => applyZoom(0.8)}>
          缩小
        </Button>
        <Button size="sm" variant="ghost" aria-label="放大图谱" onClick={() => applyZoom(1.25)}>
          放大
        </Button>
        <Button size="sm" onClick={fitView}>适配视图</Button>
        <Button size="sm" onClick={resetView}>重置布局</Button>
      </div>
      <div ref={canvasRef} role="img"
        aria-label={`攻击链图谱：${nodes.length} 个节点、${edges.length} 条关系。点选节点查看详情，也可切换到列表视图逐项查看。`}
        style={{
          height: 440, minWidth: 0, borderRadius: 'var(--radius-lg)',
          background: 'var(--surface-2)', border: '1px solid var(--hairline-2)'
        }} />
      <p style={{
        margin: '8px 2px 0', fontSize: 'var(--fs-meta)', color: 'var(--text-3)'
      }}>
        箭头方向为推进方向；虚线表示「作用于」，红线表示「利用」。点选节点查看详情，点空白处取消选中。
      </p>
    </div>
  );
}

/* ================= 列表视图 ================= */

function ListView({ nodes, edges, selectedId, onSelect, conversationId }) {
  const groups = groupNodesByStage(nodes);
  return (
    <div>
      {groups.map(group => (
        <section key={group.key} aria-label={group.label} style={{ marginTop: 18 }}>
          <h4 style={{
            display: 'flex', gap: 7, alignItems: 'center', margin: '0 0 4px',
            fontSize: 'var(--fs-sm)', fontWeight: 650, color: 'var(--text)'
          }}>
            <span style={dotStyle(group.key)} aria-hidden="true" />
            {group.label}
            <span style={{ color: 'var(--text-3)', fontWeight: 550 }}>{group.nodes.length}</span>
          </h4>
          {group.nodes.map(node => {
            const selected = node.id === selectedId;
            const relations = relationsForNode(node.id, nodes, edges);
            const risk = formatRiskScore(node.riskScore);
            const subtitle = [node.toolName, node.target]
              .filter(text => text && text !== node.label)
              .join(' · ');
            return (
              <div key={node.id} style={{
                borderBottom: '1px solid var(--hairline-2)',
                background: selected ? 'var(--surface-2)' : 'transparent',
                borderRadius: selected ? 'var(--radius)' : 0,
                padding: selected ? '2px 10px 10px' : '2px 2px 6px'
              }}>
                <button type="button" aria-expanded={selected}
                  onClick={() => onSelect(selected ? '' : node.id)}
                  style={{
                    display: 'flex', gap: 9, alignItems: 'center', width: '100%',
                    border: 0, background: 'none', cursor: 'pointer', textAlign: 'left',
                    padding: '8px 0 4px', font: 'inherit', minWidth: 0
                  }}>
                  <span style={dotStyle(node.type)} aria-hidden="true" />
                  <Tag tone={(NODE_TYPE_META[node.type] || NODE_TYPE_META.other).tone}>
                    {nodeTypeLabel(node.type)}
                  </Tag>
                  <span style={{ flex: 1, minWidth: 0 }}>
                    <span title={node.label} style={{
                      display: 'block', fontSize: 'var(--fs-md)', fontWeight: 600,
                      color: 'var(--text)', lineHeight: 1.4,
                      overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap'
                    }}>
                      {node.label}
                    </span>
                    {subtitle ? (
                      <span title={subtitle} style={{
                        display: 'block', fontSize: 'var(--fs-meta)', color: 'var(--text-3)',
                        overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap'
                      }}>
                        {subtitle}
                      </span>
                    ) : null}
                  </span>
                  {node.severity ? <SeverityTag severity={node.severity} /> : null}
                  {node.status ? <StatusTag status={node.status} /> : null}
                  {risk !== null ? (
                    <Tag tone={riskTone(node.riskScore)} dot>风险 {risk}</Tag>
                  ) : null}
                </button>

                {relations.outgoing.length || relations.incoming.length ? (
                  <div style={{
                    display: 'flex', gap: '4px 14px', flexWrap: 'wrap',
                    padding: '2px 0 4px 18px', fontSize: 'var(--fs-sm)',
                    color: 'var(--text-2)'
                  }}>
                    {relations.outgoing.map(({ edge, peer }) => (
                      <span key={edge.id} style={{ display: 'inline-flex', gap: 5, alignItems: 'baseline' }}>
                        <span style={{ color: 'var(--text-3)' }}>{edge.label}</span>
                        <button type="button" className="btn btn-text btn-sm"
                          style={{ padding: 0, minHeight: 22 }}
                          title={peer.label} onClick={() => onSelect(peer.id)}>
                          {truncateLabel(peer.label, 32)}
                        </button>
                      </span>
                    ))}
                    {relations.incoming.map(({ edge, peer }) => (
                      <span key={edge.id} style={{ display: 'inline-flex', gap: 5, alignItems: 'baseline' }}>
                        <span style={{ color: 'var(--text-3)' }}>来自</span>
                        <button type="button" className="btn btn-text btn-sm"
                          style={{ padding: 0, minHeight: 22 }}
                          title={peer.label} onClick={() => onSelect(peer.id)}>
                          {truncateLabel(peer.label, 32)}
                        </button>
                        <span style={{ color: 'var(--text-3)' }}>（{edge.label}）</span>
                      </span>
                    ))}
                  </div>
                ) : null}

                {selected ? (
                  <div style={{
                    margin: '8px 0 4px 18px', paddingTop: 12,
                    borderTop: '1px solid var(--hairline)'
                  }}>
                    <NodeDetail node={node} nodes={nodes} edges={edges}
                      conversationId={conversationId}
                      onSelect={onSelect} onClose={() => onSelect('')} />
                  </div>
                ) : null}
              </div>
            );
          })}
        </section>
      ))}
    </div>
  );
}

/* ================= 主组件 ================= */

export default function AttackChainView({
  chain, loading, error, onRetry, onRegenerate, regenerating, conversationId
}) {
  const data = useMemo(() => normalizeChain(chain), [chain]);
  const [view, setView] = useState('graph');
  const [selectedId, setSelectedId] = useState('');
  const selected = data.nodes.find(node => node.id === selectedId) || null;
  const hasChain = data.nodes.length > 0;
  const busy = Boolean(loading || regenerating);

  // 数据刷新后选中节点不存在则清掉，避免详情指向已消失的节点。
  useEffect(() => {
    if (selectedId && !data.nodes.some(node => node.id === selectedId)) {
      setSelectedId('');
    }
  }, [data.nodes, selectedId]);

  const actionButtons = (
    <>
      {onRetry ? (
        <Button icon="refresh" loading={Boolean(loading)} onClick={onRetry}>重试</Button>
      ) : null}
      {onRegenerate ? (
        <Button icon="graph" loading={Boolean(regenerating)} onClick={onRegenerate}>
          重新生成
        </Button>
      ) : null}
    </>
  );

  if (loading && !hasChain) {
    return (
      <div>
        <p style={{
          margin: '0 0 14px', fontSize: 'var(--fs-sm)', color: 'var(--text-2)'
        }} role="status">
          正在加载攻击链，生成可能需要较长时间（最长约 5 分钟）…
        </p>
        <SkeletonRows rows={6} />
      </div>
    );
  }

  if (error && !hasChain) {
    const mapped = mapChainError(error);
    return (
      <div>
        <ErrorState title={mapped.title} error={mapped.message}
          onRetry={onRetry || undefined} />
        {onRegenerate || mapped.raw !== mapped.message ? (
          <div style={{
            display: 'flex', gap: 8, justifyContent: 'center', flexWrap: 'wrap',
            marginTop: 4
          }}>
            {onRegenerate ? (
              <Button icon="graph" loading={Boolean(regenerating)} onClick={onRegenerate}>
                重新生成
              </Button>
            ) : null}
          </div>
        ) : null}
        {mapped.raw && mapped.raw !== mapped.message ? (
          <details style={{ marginTop: 14, textAlign: 'center' }}>
            <summary style={{
              cursor: 'pointer', fontSize: 'var(--fs-meta)', color: 'var(--text-3)'
            }}>
              原始错误信息
            </summary>
            <div style={{
              marginTop: 6, fontFamily: 'var(--font-mono)', fontSize: 11.5,
              color: 'var(--text-3)', wordBreak: 'break-all'
            }}>
              {mapped.raw}
            </div>
          </details>
        ) : null}
      </div>
    );
  }

  if (!hasChain) {
    return (
      <Empty icon="graph" title="暂无攻击链"
        description="本会话还没有工具执行或漏洞发现，暂时无法构成攻击链。先在对话中执行任务（例如资产探测、漏洞验证），完成后再打开或重新生成。"
        action={(onRetry || onRegenerate) ? (
          <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', justifyContent: 'center' }}>
            {actionButtons}
          </div>
        ) : undefined} />
    );
  }

  const onlyTargets = data.counts.tool === 0 && data.counts.vulnerability === 0;

  return (
    <div style={{ minWidth: 0 }}>
      <div style={{
        display: 'flex', gap: '8px 14px', alignItems: 'center', flexWrap: 'wrap',
        marginBottom: 12
      }}>
        <ViewSwitch view={view} onChange={setView} />
        <Legend counts={data.counts} />
        <span style={{ flex: 1 }} />
        {onRegenerate ? (
          <Button size="sm" variant="ghost" icon="refresh"
            loading={Boolean(regenerating)} disabled={Boolean(loading)}
            onClick={onRegenerate}>
            重新生成
          </Button>
        ) : null}
      </div>

      {error ? (
        <div style={{ marginBottom: 12 }}>
          <Alert tone="warning" action={onRetry ? (
            <Button size="sm" onClick={onRetry}>重试</Button>
          ) : undefined}>
            {mapChainError(error).message}当前显示的是上一版攻击链。
          </Alert>
        </div>
      ) : busy ? (
        <div style={{ marginBottom: 12 }}>
          <Alert tone="info">
            {regenerating
              ? '正在重新生成攻击链（最长约 5 分钟），当前显示的是上一版。'
              : '正在刷新攻击链，当前显示的是上一版。'}
          </Alert>
        </div>
      ) : onlyTargets ? (
        <div style={{ marginBottom: 12 }}>
          <Alert tone="info">
            目前只有目标节点，尚无工具执行或漏洞发现。先在对话中执行任务，
            完成后再重新生成，链路会完整呈现。
          </Alert>
        </div>
      ) : null}

      {data.summary ? (
        <div style={{ marginBottom: 14 }}>
          <MarkdownView source={data.summary} />
        </div>
      ) : null}

      {view === 'graph' ? (
        <div style={{
          display: 'flex', gap: 0, alignItems: 'flex-start', flexWrap: 'wrap'
        }}>
          <div style={{ flex: '1 1 470px', minWidth: 0 }}>
            <GraphView nodes={data.nodes} edges={data.edges}
              selectedId={selectedId} onSelect={setSelectedId} />
          </div>
          {selected ? (
            <div style={{
              flex: '0 1 302px', minWidth: 262, marginLeft: 18, paddingLeft: 18,
              borderLeft: '1px solid var(--hairline)'
            }}>
              <NodeDetail node={selected} nodes={data.nodes} edges={data.edges}
                conversationId={conversationId}
                onSelect={setSelectedId} onClose={() => setSelectedId('')} />
            </div>
          ) : null}
        </div>
      ) : (
        <ListView nodes={data.nodes} edges={data.edges}
          conversationId={conversationId}
          selectedId={selectedId} onSelect={setSelectedId} />
      )}

      {data.contextSummaries.length ? (
        <details style={{ marginTop: 18 }}>
          <summary style={{
            cursor: 'pointer', fontSize: 'var(--fs-sm)', color: 'var(--text-2)',
            fontWeight: 600
          }}>
            上下文摘要（{data.contextSummaries.length}）
          </summary>
          {data.contextSummaries.map((text, i) => (
            <div key={i} style={{
              padding: '10px 0', borderBottom: '1px solid var(--hairline-2)'
            }}>
              <MarkdownView source={text} />
            </div>
          ))}
        </details>
      ) : null}

      {chain ? (
        <details style={{ marginTop: 14 }}>
          <summary style={{
            cursor: 'pointer', fontSize: 'var(--fs-meta)', color: 'var(--text-3)'
          }}>
            原始数据
          </summary>
          <div style={{ marginTop: 8 }}>
            <JsonView value={chain} maxHeight={320} />
          </div>
        </details>
      ) : null}
    </div>
  );
}
