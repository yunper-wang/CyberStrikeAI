import { useEffect, useMemo, useRef, useState } from 'react';
import { api, errorMessage } from '../../lib/http.js';
import { useAuth } from '../../lib/auth.jsx';
import {
  Alert, Button, Card, Confirm, Drawer, Empty, ErrorState, IconBtn, Input,
  JsonView, Select, SkeletonRows, Switch, Table, Tag, Toolbar, useToast
} from '../../components/ui.jsx';
import { formatNumber } from '../../lib/format.js';
import { listOf, nodeColor, nodeTypeLabel, useResource, ConfidenceTag } from './shared.jsx';

/**
 * 项目攻击路径图谱：GET /projects/{id}/fact-graph（view/reader/exclude_deprecated）
 * 以 cytoscape 渲染节点/边；关系边管理走 GET/DELETE fact-edges。
 * 无节点时显示空态，不渲染空画布。
 */
export default function FactGraph({ projectId }) {
  const toast = useToast();
  const { hasPermission } = useAuth();
  const canWrite = hasPermission('project:write');
  const [view, setView] = useState('path');
  const [hideDeprecated, setHideDeprecated] = useState(true);
  const [selectedId, setSelectedId] = useState('');
  const [search, setSearch] = useState('');
  const [showEdges, setShowEdges] = useState(false);
  const [edgeToDelete, setEdgeToDelete] = useState(null);
  const [deletingEdge, setDeletingEdge] = useState(false);
  const canvasRef = useRef(null);
  const cyRef = useRef(null);

  const graph = useResource(
    () => api.get(`/projects/${encodeURIComponent(projectId)}/fact-graph`, {
      view: view === 'canvas' ? 'path' : view,
      reader: view === 'canvas' ? '0' : '1',
      exclude_deprecated: hideDeprecated ? '1' : '0'
    }),
    [projectId, view, hideDeprecated]
  );
  const edgesRes = useResource(
    () => (showEdges
      ? api.get(`/projects/${encodeURIComponent(projectId)}/fact-edges`)
      : Promise.resolve(null)),
    [projectId, showEdges]
  );

  const nodes = useMemo(() => listOf(graph.data, 'nodes'), [graph.data]);
  const nodeIds = useMemo(() => new Set(nodes.map(n => n.id)), [nodes]);
  const edges = useMemo(
    () => listOf(graph.data, 'edges').filter(e => nodeIds.has(e.source) && nodeIds.has(e.target)),
    [graph.data, nodeIds]
  );
  const selected = nodes.find(n => n.id === selectedId) || null;
  const relations = selected
    ? edges.filter(e => e.source === selected.id || e.target === selected.id)
    : [];
  const typesPresent = useMemo(() => {
    const byLabel = new Map();
    for (const n of nodes) {
      const label = nodeTypeLabel(n);
      const entry = byLabel.get(label) || { label, color: nodeColor(n), count: 0 };
      entry.count += 1;
      byLabel.set(label, entry);
    }
    return [...byLabel.values()];
  }, [nodes]);
  const [zoom, setZoom] = useState(1);
  const [searchOpen, setSearchOpen] = useState(false);
  const searchWrapRef = useRef(null);
  useEffect(() => {
    if (!searchOpen) return undefined;
    const onDoc = e => {
      if (!searchWrapRef.current?.contains(e.target)) setSearchOpen(false);
    };
    const onKey = e => { if (e.key === 'Escape') setSearchOpen(false); };
    document.addEventListener('mousedown', onDoc);
    document.addEventListener('keydown', onKey);
    return () => {
      document.removeEventListener('mousedown', onDoc);
      document.removeEventListener('keydown', onKey);
    };
  }, [searchOpen]);
  const applyZoom = factor => {
    const cy = cyRef.current;
    if (!cy) return;
    const next = Math.min(3, Math.max(0.2, cy.zoom() * factor));
    cy.zoom({ level: next, renderedPosition: {
      x: cy.width() / 2, y: cy.height() / 2
    } });
    setZoom(next);
  };
  const searchHits = useMemo(() => {
    const q = search.trim().toLowerCase();
    if (!q) return [];
    return nodes.filter(n => [n.fact_key, n.label, n.summary, n.category]
      .some(v => String(v || '').toLowerCase().includes(q))).slice(0, 8);
  }, [nodes, search]);

  /* cytoscape 渲染：数据或选中变化时重建（节点量为项目级事实，可接受） */
  useEffect(() => {
    if (!canvasRef.current || !nodes.length) return undefined;
    let cancelled = false;
    import('cytoscape').then(({ default: cytoscape }) => {
      if (cancelled || !canvasRef.current) return;
      cyRef.current?.destroy();
      const css = getComputedStyle(document.documentElement);
      const cssVar = (name, fallback) =>
        css.getPropertyValue(name).trim() || fallback;
      const textColor = cssVar('--text-2', cssVar('--text', '#334155'));
      const mutedColor = cssVar('--text-3', cssVar('--neutral', '#64748b'));
      const surfaceColor = cssVar('--surface', '#ffffff');
      const brandColor = cssVar('--brand', '#0f766e');
      const edgeColor = cssVar('--border-strong', '#94a3b8');
      const cy = cytoscape({
        container: canvasRef.current,
        elements: [
          ...nodes.map(n => ({
            data: {
              id: String(n.id),
              label: String(n.fact_key || n.label || n.id).slice(0, 28),
              color: nodeColor(n),
              selected: n.id === selectedId ? 1 : 0
            }
          })),
          ...edges.map((e, i) => ({
            data: {
              id: `e${i}-${e.id || ''}`,
              source: String(e.source),
              target: String(e.target),
              label: e.edge_type || e.type || '',
              tentative: e.confidence === 'tentative' ? 1 : 0
            }
          }))
        ],
        style: [
          {
            selector: 'node',
            style: {
              'background-color': 'data(color)', label: 'data(label)',
              'font-size': 10, color: textColor, 'text-valign': 'bottom',
              'text-margin-y': 4, width: 26, height: 26,
              'border-width': 2, 'border-color': surfaceColor
            }
          },
          {
            selector: 'node[selected = 1]',
            style: { 'border-color': brandColor, 'border-width': 4, width: 34, height: 34 }
          },
          {
            selector: 'edge',
            style: {
              width: 1.6, 'line-color': edgeColor, 'target-arrow-color': edgeColor,
              'target-arrow-shape': 'triangle', 'curve-style': 'bezier',
              label: 'data(label)', 'font-size': 9, color: mutedColor
            }
          },
          { selector: 'edge[tentative = 1]', style: { 'line-style': 'dashed' } }
        ],
        layout: { name: 'cose', animate: false, padding: 30, nodeRepulsion: 9000 },
        wheelSensitivity: 0.25
      });
      cy.on('tap', 'node', evt => setSelectedId(evt.target.id()));
      cy.on('tap', evt => { if (evt.target === cy) setSelectedId(''); });
      cyRef.current = cy;
    }).catch(err => toast.error(errorMessage(err, '图谱渲染库加载失败')));
    return () => { cancelled = true; };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [nodes, edges, selectedId, themeTick]);

  const [themeTick, setThemeTick] = useState(0);
  useEffect(() => {
    const observer = new MutationObserver(() => setThemeTick(t => t + 1));
    observer.observe(document.documentElement,
      { attributes: true, attributeFilter: ['data-theme', 'class', 'style'] });
    return () => observer.disconnect();
  }, []);

  useEffect(() => () => { cyRef.current?.destroy(); cyRef.current = null; }, []);

  const deleteEdge = async () => {
    if (!edgeToDelete) return;
    setDeletingEdge(true);
    try {
      await api.del(`/projects/${encodeURIComponent(projectId)}/fact-edges/${encodeURIComponent(edgeToDelete.id)}`);
      toast.success('关系边已删除');
      setEdgeToDelete(null);
      edgesRes.reload(true);
      graph.reload(true);
    } catch (err) {
      toast.error(errorMessage(err, '删除关系边失败'));
    } finally {
      setDeletingEdge(false);
    }
  };

  const edgeRows = listOf(edgesRes.data, 'edges');

  return (
    <Card title="攻击路径" extra={(
      <span className="muted small">{formatNumber(nodes.length)} 个节点 · {formatNumber(edges.length)} 条关系</span>
    )}>
      <div>
        <Toolbar>
          <Select value={view} onChange={e => setView(e.target.value)} aria-label="关系范围"
            options={[
              { value: 'path', label: '攻击路径' },
              { value: 'full', label: '全图' },
              { value: 'canvas', label: '画布' }
            ]} />
          <Switch checked={hideDeprecated} onChange={setHideDeprecated}
            ariaLabel="隐藏已废弃" label="隐藏已废弃" />
          <span ref={searchWrapRef} style={{ position: 'relative' }}>
            <Input value={search} placeholder="搜索节点 fact_key / 摘要…"
              aria-label="搜索图谱节点" role="combobox" aria-expanded={searchOpen}
              aria-controls="graph-node-search-list"
              onFocus={() => setSearchOpen(true)}
              onChange={e => { setSearch(e.target.value); setSearchOpen(true); }}
              onKeyDown={e => { if (e.key === 'Escape') setSearchOpen(false); }}
              style={{ width: 240 }} />
            {searchOpen && search.trim() ? (
              <div id="graph-node-search-list" role="listbox" aria-label="节点搜索结果"
                style={{
                  position: 'absolute', top: 'calc(100% + 4px)', left: 0, zIndex: 30,
                  background: 'var(--surface)',
                  borderRadius: 'var(--radius-lg)', boxShadow: 'var(--shadow)',
                  minWidth: 280, padding: 6
                }}>
                {searchHits.length ? searchHits.map(n => (
                  <button key={n.id} type="button" role="option" aria-selected={selectedId === n.id}
                    className="menu-item"
                    style={{ display: 'block', width: '100%', textAlign: 'left' }}
                    title={`${n.fact_key || n.id} · ${n.summary || nodeTypeLabel(n)}`}
                    onClick={() => { setSelectedId(n.id); setSearch(''); setSearchOpen(false); }}>
                    <span className="mono">{n.fact_key || n.id}</span>
                    <span className="muted small"> · {n.summary || nodeTypeLabel(n)}</span>
                  </button>
                )) : (
                  <p className="muted small" style={{ margin: 0, padding: '6px 8px' }}>
                    没有符合条件的结果
                  </p>
                )}
              </div>
            ) : null}
          </span>
          <Toolbar.Spacer />
          <Button icon="refresh" loading={graph.loading} onClick={() => graph.reload()}>刷新</Button>
          <button type="button" className="icon-btn" aria-label="缩小图谱" title="缩小图谱"
            disabled={!nodes.length} onClick={() => applyZoom(0.8)}>−</button>
          <span className="muted small" aria-label="当前缩放">{(zoom * 100).toFixed(1)}%</span>
          <IconBtn icon="plus" label="放大图谱" disabled={!nodes.length}
            onClick={() => applyZoom(1.25)} />
          <Button onClick={() => { cyRef.current?.fit(undefined, 30); setZoom(cyRef.current?.zoom() || 1); }}>
            适配视图
          </Button>
          <Button aria-expanded={showEdges} onClick={() => setShowEdges(v => !v)}>
            {showEdges ? '收起关系边' : '管理关系边'}
          </Button>
        </Toolbar>
        {typesPresent.length ? (
          <div style={{ display: 'flex', gap: 12, flexWrap: 'wrap', marginBottom: 10 }}>
            {typesPresent.map(({ label, color, count }) => (
              <span key={label} className="small muted" style={{ display: 'inline-flex', gap: 5, alignItems: 'center' }}>
                <span style={{ width: 10, height: 10, borderRadius: '50%', background: color, display: 'inline-block', border: '1px solid var(--border-strong)' }} />
                {label}（{formatNumber(count)}）
              </span>
            ))}
            <span className="small faint">虚线 = 待确认关系 · 点选节点查看详情</span>
          </div>
        ) : null}
      </div>

      {graph.error && !graph.loading ? (
        <ErrorState error={graph.error} onRetry={() => graph.reload()} />
      ) : graph.loading && !graph.data ? (
        <SkeletonRows rows={6} />
      ) : !nodes.length ? (
        <Empty icon="graph" title="暂无图谱数据"
          description="项目事实黑板中还没有可成图的事实，或当前筛选下无节点。先在「事实黑板」添加事实并填写关系边。" />
      ) : (
        <div style={{ display: 'flex', gap: 0, alignItems: 'stretch', flexWrap: 'wrap' }}>
          <div ref={canvasRef} role="img" aria-label="项目攻击路径图谱"
            style={{ flex: '1 1 520px', minWidth: 0, height: 520 }} />
          {selected ? (
            <Drawer open title="节点详情" onClose={() => setSelectedId('')}>
              <div style={{ display: 'flex', gap: 8, alignItems: 'center', flexWrap: 'wrap' }}>
                <Tag tone="info">{nodeTypeLabel(selected)}</Tag>
                {selected.confidence ? <ConfidenceTag value={selected.confidence} /> : null}
              </div>
              <p className="mono" style={{ margin: '10px 0 4px', wordBreak: 'break-all' }}>
                {selected.fact_key || selected.id}
              </p>
              <p style={{ margin: 0 }}>{selected.summary || selected.label || '—'}</p>
              <h4 style={{ margin: '16px 0 8px' }}>直接关系（{formatNumber(relations.length)}）</h4>
              {relations.length ? relations.map((e, i) => {
                const outgoing = e.source === selected.id;
                const peer = nodes.find(n => n.id === (outgoing ? e.target : e.source));
                return (
                  <div key={e.id || i} className="small" style={{ marginBottom: 8 }}>
                    <Tag>{e.edge_type || e.type || '关联'}</Tag>{' '}
                    <span className="muted">{outgoing ? '→' : '←'}</span>{' '}
                    <button type="button" className="btn btn-text btn-sm"
                      onClick={() => peer && setSelectedId(peer.id)}>
                      {peer?.fact_key || peer?.id || (outgoing ? e.target : e.source)}
                    </button>
                    {peer?.summary ? <div className="muted">{peer.summary}</div> : null}
                  </div>
                );
              }) : <p className="muted small">该节点暂无直接关系。</p>}
              <details style={{ marginTop: 14 }}>
                <summary className="muted small" style={{ cursor: 'pointer' }}>
                  原始节点数据（JSON）
                </summary>
                <JsonView value={selected} maxHeight={260} />
              </details>
              <div style={{ marginTop: 14 }}>
                <Button size="sm" onClick={() => setSelectedId('')}>关闭并返回全图</Button>
              </div>
            </Drawer>
          ) : null}
        </div>
      )}

      {showEdges ? (
        <div style={{ borderTop: '1px solid var(--border)' }}>
          {edgesRes.error && !edgesRes.loading ? (
            <ErrorState error={edgesRes.error} onRetry={() => edgesRes.reload()} />
          ) : (
            <Table
              columns={[
                {
                  key: 'source_fact_key', label: '来源事实', ellipsis: true,
                  title: r => r.source_fact_key || r.source || '',
                  render: r => <span className="mono">{r.source_fact_key || r.source || '—'}</span>
                },
                { key: 'edge_type', label: '关系类型', width: 150, render: r => <Tag>{r.edge_type || r.type || '—'}</Tag> },
                {
                  key: 'target_fact_key', label: '目标事实', ellipsis: true,
                  title: r => r.target_fact_key || r.target || '',
                  render: r => <span className="mono">{r.target_fact_key || r.target || '—'}</span>
                },
                { key: 'confidence', label: '置信度', width: 110, render: r => <ConfidenceTag value={r.confidence} /> }
              ]}
              rows={edgeRows} rowKey={r => r.id || `${r.source}-${r.target}`}
              loading={edgesRes.loading}
              emptyTitle="暂无关系边" emptyDescription="在事实编辑中填写关系边后，这里会出现可管理的边。"
              actions={canWrite ? r => (
                <Button variant="text" size="sm" className="danger"
                  onClick={() => setEdgeToDelete(r)}>删除</Button>
              ) : undefined}
            />
          )}
        </div>
      ) : null}

      <Confirm open={Boolean(edgeToDelete)} title="删除关系边" danger confirmLabel="删除"
        message={`确定删除关系边「${edgeToDelete?.source_fact_key || edgeToDelete?.source || ''} → ${edgeToDelete?.target_fact_key || edgeToDelete?.target || ''}」吗？`}
        loading={deletingEdge} onConfirm={deleteEdge} onCancel={() => setEdgeToDelete(null)} />
      {graph.data && !nodes.length && !graph.loading ? (
        <div style={{ padding: '0 16px 14px' }}>
          <Alert tone="info">后端已返回图谱数据但节点为空；若刚添加事实，请刷新或检查是否被「隐藏已废弃」过滤。</Alert>
        </div>
      ) : null}
    </Card>
  );
}
