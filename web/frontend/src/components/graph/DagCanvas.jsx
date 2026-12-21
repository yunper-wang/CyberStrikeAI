import { memo, useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { GraphNodeIcon } from '../../components/graph-card';
import { toastError } from '../../components/ui';
import { useT } from '../../lib/i18n';
import { foldDagRecords, groupDagRecords, layoutDag } from './dagLayout';
import { exportGraphImage } from './graphExport';
import './lineage.css';

const COLORS = {
    goal: '#356bd8', target: '#356bd8', domain: '#356bd8', subdomain: '#356bd8', ip: '#5284ac',
    step: '#087d80', service: '#087d80', infra: '#087d80', fact: '#368248',
    receipt: '#61718e', endpoint: '#61718e', finding: '#ae7217', vulnerability: '#b7485d',
    application: '#7951b4', guidance: '#9360af'
};

const ASSET_ICON = {domain:'target', subdomain:'target', ip:'infra', service:'infra', endpoint:'fact', application:'infra'};
const EDGE_TONE = {produces:'evidence', supports:'evidence', derives:'evidence', reviews:'result', links_vuln:'result',
    informs:'reference', guides:'reference', exposes:'evidence', serves:'evidence'};

function edgeGeometry(a, b, vertical, back, sibling) {
    const source = vertical ? [a.x + a.width/2, a.y + a.height] : [a.x+a.width, a.y+a.height/2];
    const target = vertical ? [b.x + b.width/2, b.y] : [b.x, b.y+b.height/2];
    const [x,y] = source, [u,v] = target;
    if (back || b.rank > a.rank + 1 || (vertical ? v <= y : u <= x)) {
        const gap = 28 + Math.abs(sibling) * 16;
        const rail = vertical ? Math.min(a.x,b.x)-gap : Math.min(a.y,b.y)-gap;
        const points = vertical ? [source,[x,y+12],[rail,y+12],[rail,v-12],[u,v-12],target]
            : [source,[x+14,y],[x+14,rail],[u-14,rail],[u-14,v],target];
        return {d: 'M' + points.join(' L'), x: vertical ? rail : (x+u)/2, y: vertical ? (y+v)/2 : rail};
    }
    const midX = (x+u)/2, midY = (y+v)/2;
    const bend = sibling * 23;
    const controls = vertical ? [x+bend,midY,u+bend,midY] : [midX,y+bend,midX,v+bend];
    return {d: 'M' + source + ' C' + controls + ' ' + target, x: midX + (vertical ? bend*.75 : 0), y: midY + (vertical ? 0 : bend*.75)};
}

function edgeCaption(edge, back, t) {
    return [
        edge.label + (edge.count > 1 ? ' × ' + edge.count : ''),
        back && t('graph.backEdge', null, '回边'),
        edge.tentative && t('graph.tentativeEdge', null, '关系待核对')
    ].filter(Boolean).join(' · ');
}

const Scene = memo(function Scene({nodes, links, layout, boxes, paths, selectedId, anchor, kindLabel, onSelect, onFocus, onExpand, t}) {
    const marker = useId().replace(/:/g, '');
    const pendingWord = t('graph.verdicts.open', null, '待确认');
    return <>
        <svg className="dag-wires" aria-label={t('graph.directedRelations', null, '有向关系')} width={layout.width} height={layout.height}>
            <defs><marker id={marker} markerWidth="6" markerHeight="6" viewBox="0 0 8 8" refX="8" refY="4" orient="auto">
                <path d="M0 0 L8 4 L0 8Z" fill="context-stroke" />
            </marker></defs>
            {paths.map(({edge,back,d,x,y,active,caption},i) => (
                <g key={i} data-link-source={edge.source} data-link-target={edge.target} data-related={active} data-tone={EDGE_TONE[edge.type]}>
                    <title>{caption}</title>
                    <path d={d} fill="none" stroke="currentColor" strokeWidth={active ? 3 : 2.3} strokeDasharray={edge.tentative || back ? '6 4' : undefined} markerEnd={'url(#'+marker+')'} />
                    {(links.length <= 22 || active) && <text x={x} y={y-6} textAnchor="middle">{caption}</text>}
                </g>
            ))}
        </svg>
        {nodes.map(n => {
            const box = boxes.get(n.id);
            if (!box) return null;
            const type = n.result ? 'vulnerability' : n.kind;
            const groupTitle = n.members ? t('graph.groupTitle', { kind: kindLabel(n.kind), count: n.members.length }, kindLabel(n.kind)+' · '+n.members.length+' 项') : '';
            const color = n.group === '待确认' ? '#ad791b' : COLORS[type] || '#647792';
            const verdictText = n.status
                ? `${n.group === '待确认' && n.status !== pendingWord ? t('graph.pendingPrefix', null, '待确认 · ') : ''}${n.status}`
                : '';
            return <button key={n.id} type="button" className="lineage-node" data-node-id={n.id}
                data-anchor={n.id === anchor} data-group={n.members ? true : undefined}
                aria-label={n.members ? t('graph.expandGroupAria', { title: groupTitle }, '展开'+groupTitle) : n.title} aria-pressed={n.id === selectedId} title={groupTitle || n.title}
                style={{left:box.x,top:box.y,width:box.width,height:box.height,'--graph-node-color':color}}
                onClick={e => { if (e.detail < 2) { if (n.members) onExpand(n); else onSelect(n.id); } }} onDoubleClick={() => { if (!n.members) onFocus(n.id); }}>
                <span className="dag-node-head"><GraphNodeIcon type={ASSET_ICON[type] || type} /><span>{groupTitle || kindLabel(n.kind)}</span>
                    {n.members && <small className="dag-verdict">{t('graph.expandBadge', null, '展开 ›')}</small>}
                    {verdictText && <small className="dag-verdict">{verdictText}</small>}
                </span>
                <span className="dag-node-title" dir="auto">{n.members ? t('graph.groupExample', { title: n.title }, '例如：'+n.title) : n.title}</span>
            </button>;
        })}
    </>;
});

function zoomAt(camera, factor, point, dest = point) {
    const zoom = Math.max(.015, Math.min(2.25, camera.zoom * factor));
    return {zoom, x: dest.x - (point.x-camera.x)*zoom/camera.zoom, y: dest.y - (point.y-camera.y)*zoom/camera.zoom};
}

// A single transform moves cards, arrowheads and labels together. Layout uses the
// stored topology; gesture state and hand-arranged positions belong to this view.
export default function DagCanvas({nodes: sourceNodes, links: sourceLinks, anchor, selectedId, onSelect, onFocus, kindLabel, label, memory, viewKey, groupDetails = false, exportFilename = 'relationship-graph'}) {
    const t = useT();
    const area = useRef(null);
    const groups = useMemo(() => groupDetails ? groupDagRecords(sourceNodes,sourceLinks) : [], [groupDetails,sourceNodes,sourceLinks]);
    const [expanded, setExpanded] = useState(() => memory?.current.get(viewKey)?.expanded || new Set());
    const {nodes,links} = useMemo(() => foldDagRecords(sourceNodes,sourceLinks,groups,expanded),[sourceNodes,sourceLinks,groups,expanded]);
    const pendingCenter = useRef('');
    const expandGroup = useCallback(group => {
        pendingCenter.current = group.members[Math.floor(group.members.length/2)].id;
        setExpanded(last => new Set(last).add(group.id));
    }, []);
    const pointers = useRef(new Map());
    const gesture = useRef(null);
    const didDrag = useRef(false);
    const [size, setSize] = useState({width:0,height:0});
    const vertical = size.width > 0 && size.width < 560;
    const layout = useMemo(() => layoutDag(nodes,links,vertical), [nodes,links,vertical]);
    const [camera, setCamera] = useState({x:0,y:0,zoom:1});
    const [moved, setMoved] = useState(() => new Map());
    const manual = useRef(false);
    const previous = useRef(null);
    const cameraRef = useRef(camera);
    const move = useCallback((next, user = true) => {
        if (user) manual.current = true;
        cameraRef.current = next;
        setCamera(next);
    }, []);

    const boxes = useMemo(() => {
        const result = new Map(layout.boxes);
        for (const [id, pos] of moved) {
            if (result.has(id)) result.set(id, {...result.get(id), ...pos});
        }
        return result;
    }, [layout,moved]);

    const paths = useMemo(() => {
        const counts = new Map();
        return links.flatMap(edge => {
            const sourceBox = boxes.get(edge.source);
            const targetBox = boxes.get(edge.target);
            if (!sourceBox || !targetBox) return [];
            const key = JSON.stringify([edge.source,edge.target]);
            const n = counts.get(key) || 0;
            counts.set(key,n+1);
            const back = layout.feedback.has(edge);
            const active = Boolean(selectedId && (selectedId === edge.source || selectedId === edge.target));
            const caption = edgeCaption(edge, back, t);
            return [{edge, back, active, caption, ...edgeGeometry(sourceBox,targetBox,layout.vertical,back,
                Math.ceil(n/2) * (n % 2 ? 1 : -1))}];
        });
    }, [boxes,links,layout,selectedId,t]);

    useLayoutEffect(() => {
        const el = area.current;
        if (!el) return undefined;
        const measure = () => setSize(old => old.width === el.clientWidth && old.height === el.clientHeight
            ? old : {width:el.clientWidth, height:el.clientHeight});
        measure();
        const observer = new ResizeObserver(measure);
        observer.observe(el);
        return () => observer.disconnect();
    }, []);
    const bounds = useMemo(() => {
        let left = 0, top = 0, right = layout.width, bottom = layout.height;
        for (const [id,p] of moved) {
            const box = layout.boxes.get(id);
            if (!box) continue;
            left = Math.min(left,p.x-32); top = Math.min(top,p.y-32);
            right = Math.max(right,p.x+box.width+32); bottom = Math.max(bottom,p.y+box.height+32);
        }
        return {left,top,width:Math.max(1,right-left),height:Math.max(1,bottom-top)};
    }, [layout,moved]);
    const frame = (readable, includeMoves) => {
        const b = includeMoves ? bounds : {left:0,top:0,width:Math.max(1,layout.width),height:Math.max(1,layout.height)};
        const availH = Math.max(1, size.height - 34);
        const fit = Math.max(.015, Math.min(1, size.width / b.width, availH / b.height));
        const minimum = layout.vertical ? .72 : .84;
        const zoom = readable && fit < minimum - .06 ? minimum : fit;
        let x = (size.width-b.width*zoom)/2-b.left*zoom, y = (availH-b.height*zoom)/2-b.top*zoom;
        if (zoom > fit && nodes.length) {
            const id = (anchor && layout.boxes.has(anchor)) ? anchor : layout.boxes.keys().next().value;
            const box = layout.boxes.get(id);
            if (box) {
                const pos = (includeMoves && moved.get(id)) || box;
                x = size.width/2-(pos.x+box.width/2)*zoom;
                y = availH/2-(pos.y+box.height/2)*zoom;
                if (!layout.vertical && !anchor) x = 24 - pos.x*zoom;
                // Keep the result near the right edge when its sources occupy the rest of the screen.
                const contain = (pan, origin, length, available) => length*zoom <= available
                    ? (available-length*zoom)/2-origin*zoom
                    : Math.min(-origin*zoom,Math.max(available-(origin+length)*zoom,pan));
                x = contain(x,b.left,b.width,size.width);
                y = contain(y,b.top,b.height,availH);
            }
        }
        move({x,y,zoom}, false);
    };
    useLayoutEffect(() => {
        if (!size.width || !size.height) return;
        const saved = memory?.current.get(viewKey);
        const last = previous.current;
        previous.current = {size,vertical:layout.vertical};
        const center = layout.boxes.get(pendingCenter.current);
        if (center) {
            pendingCenter.current = '';
            const zoom = Math.max(.84,cameraRef.current.zoom);
            move({zoom,x:size.width/2-(center.x+center.width/2)*zoom,y:(size.height-34)/2-(center.y+center.height/2)*zoom});
        } else if (!last && saved?.vertical === layout.vertical) {
            setMoved(saved.moved);
            manual.current = true;
            move(saved.camera,false);
        } else if (!last || last.vertical !== layout.vertical || !manual.current) {
            if (last?.vertical !== layout.vertical) setMoved(new Map());
            frame(true,false);
        } else if (last.size !== size) {
            const c = cameraRef.current;
            move({...c,x:c.x+(size.width-last.size.width)/2,y:c.y+(size.height-last.size.height)/2},false);
        }
    }, [size,layout]); // Refit untouched views; a data refresh keeps a reader's camera.
    useEffect(() => {
        if (size.width && memory) {
            memory.current.set(viewKey,{camera,moved,expanded,vertical:layout.vertical});
            if (memory.current.size > 40) memory.current.delete(memory.current.keys().next().value);
        }
    }, [camera,moved,expanded,layout.vertical,memory,viewKey,size.width]);
    useEffect(() => {
        const el = area.current;
        if (!el) return undefined;
        const wheel = e => {
            e.preventDefault();
            const rect = el.getBoundingClientRect();
            const delta = e.deltaY * (e.deltaMode === 1 ? 16 : 1);
            move(zoomAt(cameraRef.current,Math.exp(-Math.max(-300,Math.min(300,delta))*.002),
                {x:e.clientX-rect.left,y:e.clientY-rect.top}));
        };
        el.addEventListener('wheel',wheel,{passive:false});
        return () => el.removeEventListener('wheel',wheel);
    }, [move]);
    const point = e => {
        const rect = area.current.getBoundingClientRect();
        return {x:e.clientX-rect.left,y:e.clientY-rect.top};
    };
    const start = e => {
        if (e.button !== 0 || e.target.closest('[data-camera-control]')) return;
        const p = point(e);
        pointers.current.set(e.pointerId,p);
        const hit = e.target.closest('[data-node-id]');
        (hit || area.current).setPointerCapture(e.pointerId);
        if (pointers.current.size === 1) {
            didDrag.current = false;
            const id = hit?.dataset.nodeId;
            gesture.current = {start:p,camera:cameraRef.current,id,box:moved.get(id) || layout.boxes.get(id)};
        } else {
            didDrag.current = true;
            gesture.current = null;
        }
    };
    const drag = e => {
        const pts = pointers.current;
        if (!pts.has(e.pointerId)) return;
        const old = pts.get(e.pointerId), p = point(e);
        pts.set(e.pointerId,p);
        if (pts.size === 2) {
            const other = [...pts].find(([id]) => id !== e.pointerId)[1];
            const dist = v => Math.hypot(v.x-other.x,v.y-other.y);
            const mid = v => ({x:(v.x+other.x)/2,y:(v.y+other.y)/2});
            move(zoomAt(cameraRef.current,dist(p)/Math.max(1,dist(old)),mid(old),mid(p)));
            return;
        }
        const g = gesture.current;
        if (!g || pts.size !== 1) return;
        const dx = p.x-g.start.x, dy = p.y-g.start.y;
        if (!didDrag.current && Math.hypot(dx,dy) < 5) return;
        didDrag.current = true;
        if (g.id && g.box) {
            manual.current = true;
            setMoved(last => new Map(last).set(g.id,{x:g.box.x+dx/g.camera.zoom,y:g.box.y+dy/g.camera.zoom}));
        } else if (!g.id) {
            move({...g.camera,x:g.camera.x+dx,y:g.camera.y+dy});
        }
    };
    const end = e => {
        pointers.current.delete(e.pointerId);
        const remaining = pointers.current.values().next().value;
        gesture.current = remaining ? {start:remaining,camera:cameraRef.current} : null;
    };
    const zoom = factor => move(zoomAt(cameraRef.current,factor,{x:size.width/2,y:size.height/2}));

    const handleExport = async format => {
        const pendingWord = t('graph.verdicts.open', null, '待确认');
        try {
            const exportNodes = nodes.map(n => {
                const box = boxes.get(n.id);
                if (!box) return null;
                const type = n.result ? 'vulnerability' : n.kind;
                const groupTitle = n.members ? t('graph.groupTitle', { kind: kindLabel(n.kind), count: n.members.length }, kindLabel(n.kind)+' · '+n.members.length+' 项') : '';
                const color = n.group === '待确认' ? '#ad791b' : COLORS[type] || '#647792';
                const verdictText = n.status
                    ? `${n.group === '待确认' && n.status !== pendingWord ? t('graph.pendingPrefix', null, '待确认 · ') : ''}${n.status}`
                    : '';
                return {
                    id: n.id,
                    x: box.x,
                    y: box.y,
                    width: box.width,
                    height: box.height,
                    category: groupTitle || kindLabel(n.kind),
                    status: n.members ? t('graph.expandBadge', null, '展开 ›') : verdictText,
                    title: n.members ? t('graph.groupExample', { title: n.title }, '例如：'+n.title) : n.title,
                    color,
                    selected: n.id === selectedId,
                    anchor: n.id === anchor,
                    dashed: Boolean(n.members)
                };
            }).filter(Boolean);
            const exportEdges = paths.map(({edge, back, d, x, y, active, caption}) => ({
                source: edge.source,
                target: edge.target,
                d,
                label: caption,
                labelX: x,
                labelY: y,
                tone: EDGE_TONE[edge.type],
                active,
                dashed: Boolean(edge.tentative || back)
            }));
            await exportGraphImage({
                nodes: exportNodes,
                edges: exportEdges,
                filename: exportFilename || 'relationship-graph',
                format,
                label: label || t('graph.relationshipDiagram', null, '关系图'),
                errorMessage: t('graph.exportFailed', null, 'PNG 导出失败')
            });
        } catch (error) {
            toastError(error, t('graph.exportFailed', null, 'PNG 导出失败'));
        }
    };

    return <div className="dag-viewport" ref={area} role="group" aria-label={label} tabIndex={0}
        onPointerDown={start} onPointerMove={drag} onPointerUp={end} onPointerCancel={end}
        onClickCapture={e => { if (didDrag.current && e.detail > 0 && !e.target.closest('[data-camera-control]')) {e.stopPropagation(); e.preventDefault();} }}
        onKeyDown={e => {
            if (e.target !== area.current) return;
            const delta = {ArrowRight:[-64,0],ArrowLeft:[64,0],ArrowDown:[0,-64],ArrowUp:[0,64]}[e.key];
            if (delta) {e.preventDefault();move({...camera,x:camera.x+delta[0],y:camera.y+delta[1]});}
        }}
        onFocusCapture={e => {
            const id = e.target.dataset.nodeId;
            if (!id || !e.target.matches(':focus-visible')) return;
            const b = layout.boxes.get(id);
            if (!b) return;
            const p = moved.get(id) || b, c = cameraRef.current;
            const x = c.x+p.x*c.zoom, y = c.y+p.y*c.zoom;
            if (x < 0 || y < 0 || x+b.width*c.zoom > size.width || y+b.height*c.zoom > size.height)
                move({...c,x:size.width/2-(p.x+b.width/2)*c.zoom,y:(size.height-32)/2-(p.y+b.height/2)*c.zoom});
        }}>
        <div className="dag-world" style={{transform:'translate('+camera.x+'px,'+camera.y+'px) scale('+camera.zoom+')'}}>
            <Scene {...{nodes,links,layout,boxes,paths,selectedId,anchor,kindLabel,onSelect,onFocus,t}} onExpand={expandGroup} />
        </div>
        <div className="dag-controls" data-camera-control>
            <button type="button" aria-label={t('graph.zoomOut', null, '缩小图谱')} onClick={() => zoom(1/1.25)}>−</button>
            <span aria-label={t('graph.zoomScale', null, '图谱缩放比例')}>{`${Math.round(camera.zoom*100)}%`}</span>
            <button type="button" aria-label={t('graph.zoomIn', null, '放大图谱')} onClick={() => zoom(1.25)}>＋</button>
            <button type="button" onClick={() => {manual.current=true; frame(false,true);}}>{t('graph.fitAll', null, '适应全图')}</button>
            <button type="button" onClick={() => {manual.current=false; frame(true,true);}}>{t('graph.readableSize', null, '可读大小')}</button>
            {nodes.length > 0 && <>
                <button type="button" title={t('graph.exportPng', null, '导出 PNG')} onClick={() => handleExport('png')}>PNG</button>
                <button type="button" title={t('graph.exportSvg', null, '导出 SVG')} onClick={() => handleExport('svg')}>SVG</button>
            </>}
        </div>
        {groups.length > 0 && <button type="button" className="dag-group-toggle" data-camera-control
            onClick={() => {
                manual.current = false;
                setExpanded(expanded.size ? new Set() : new Set(groups.map(g => g.id)));
            }}>{expanded.size ? t('graph.collapseGroups', null, '折叠同类明细') : t('graph.expandAllGroups', null, '展开全部分组')}</button>}
        {nodes.length > 16 && size.width >= 520 && <button type="button" className="dag-minimap" data-camera-control
            aria-label={t('graph.minimapAria', null, '全图导航')} title={t('graph.minimapTitle', null, '点击缩略图定位；按回车适应全图')}
            onClick={e => {
                if (!e.detail) {manual.current = true; frame(false,true); return;}
                const matrix = e.currentTarget.querySelector('svg')?.getScreenCTM();
                if (!matrix) return;
                const p = new DOMPoint(e.clientX,e.clientY).matrixTransform(matrix.inverse());
                move({zoom:camera.zoom,x:size.width/2-p.x*camera.zoom,y:size.height/2-p.y*camera.zoom});
            }}>
            <svg viewBox={[bounds.left,bounds.top,bounds.width,bounds.height].join(' ')} aria-hidden="true">
                {[...layout.boxes].map(([id,box]) => {
                    const pos = moved.get(id) || box;
                    return <rect key={id} x={pos.x} y={pos.y} width={box.width} height={box.height} />;
                })}
                <rect className="dag-minimap-frame" x={-camera.x/camera.zoom} y={-camera.y/camera.zoom}
                    width={size.width/camera.zoom} height={size.height/camera.zoom} vectorEffect="non-scaling-stroke" />
            </svg>
        </button>}
    </div>;
}
