import { useId, useMemo, useRef, useState } from 'react';
import { Button, Space } from '@douyinfe/semi-ui';
import { layoutDag } from './dagLayout';
import { downloadSvgOrPng } from './graphExport';
import { toastError } from '../../components/ui';
import { useT } from '../../lib/i18n';

export default function RecordGraph({ nodes: inputNodes, edges: inputEdges, filename, onLayoutChange }) {
    const t = useT();
    const nodes = useMemo(() => Array.from(new Map(inputNodes.filter(node => typeof node?.id === 'string' && node.id)
        .map(node => [node.id, node])).values()), [inputNodes]);
    const edges = useMemo(() => inputEdges.filter(edge => typeof edge?.source === 'string' && typeof edge?.target === 'string'), [inputEdges]);
    const automatic = useMemo(() => layoutDag(nodes, edges), [nodes, edges]);
    const [positions, setPositions] = useState(() => new Map());
    const svg = useRef(null);
    const drag = useRef(null);
    const arrow = useId().replace(/:/g, '');
    const layout = useMemo(() => {
        const boxes = new Map(automatic.boxes);
        let left = 0, top = 0, right = automatic.width, bottom = automatic.height;
        for (const node of nodes) {
            const initial = automatic.boxes.get(node.id);
            const saved = node.position;
            const hasPosition = Number.isFinite(saved?.x) && Number.isFinite(saved?.y);
            // Workflow files store node centres. The SVG and layout engine use top-left coordinates.
            const b = positions.get(node.id) || (hasPosition ? { ...initial, x: saved.x - initial.width / 2, y: saved.y - initial.height / 2 } : initial);
            boxes.set(node.id, b);
            left = Math.min(left, b.x - 16);
            top = Math.min(top, b.y - 16);
            right = Math.max(right, b.x + b.width + 16);
            bottom = Math.max(bottom, b.y + b.height + 16);
        }
        return { boxes, left, top, width: right - left, height: bottom - top };
    }, [automatic, nodes, positions]);
    const box = id => layout.boxes.get(id);
    function applyLayout(boxes) {
        if (onLayoutChange) {
            onLayoutChange(new Map(Array.from(boxes, ([id, b]) => [id, { x: b.x + b.width / 2, y: b.y + b.height / 2 }])));
            setPositions(new Map());
        } else setPositions(new Map(boxes));
    }

    async function download(format) {
        try {
            const xml = new XMLSerializer().serializeToString(svg.current);
            await downloadSvgOrPng({
                xml,
                width: layout.width,
                height: layout.height,
                filename,
                format,
                errorMessage: t('graph.exportFailed', null, 'PNG 导出失败')
            });
        } catch (error) { toastError(error); }
    }
    if (!nodes.length) return <p>{t('common.noData', null, '暂无记录')}</p>;
    return (
        <div>
            <Space wrap>
                <Button onClick={() => applyLayout(automatic.boxes)}>{t('workflows.autoLayout', null, '自动布局')}</Button>
                {filename && ['png', 'svg'].map(format => (
                    <Button key={format} onClick={() => download(format)}>{format.toUpperCase()}</Button>
                ))}
            </Space>
            <div style={{ overflow: 'auto', maxHeight: '60vh', marginBlock: 12 }}>
                <svg xmlns="http://www.w3.org/2000/svg" role="img" aria-label={filename || t('graph.relationships')} ref={svg}
                    width={layout.width} height={layout.height} viewBox={`${layout.left} ${layout.top} ${layout.width} ${layout.height}`}>
                    <defs><marker id={arrow} viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse">
                        <path d="M0 0 L10 5 L0 10 Z" fill="#64748b" />
                    </marker></defs>
                    <rect x={layout.left} y={layout.top} width={layout.width} height={layout.height} fill="white" />
                    {edges.map((edge, index) => {
                        const a = box(edge.source), b = box(edge.target);
                        if (!a || !b) return null;
                        const right = a.x <= b.x;
                        const x1 = a.x + (right ? a.width : 0), x2 = b.x + (right ? 0 : b.width);
                        const y1 = a.y + a.height / 2, y2 = b.y + b.height / 2;
                        return <path key={edge.id || index} d={`M ${x1} ${y1} C ${x1 + (right ? 48 : -48)} ${y1}, ${x2 - (right ? 48 : -48)} ${y2}, ${x2} ${y2}`}
                            fill="none" stroke="#64748b" strokeWidth="2" markerEnd={`url(#${arrow})`}><title>{String(edge.label || edge.type || '')}</title></path>;
                    })}
                    {nodes.map(node => {
                        const b = box(node.id);
                        return <g key={node.id} transform={`translate(${b.x} ${b.y})`} style={{ cursor: 'grab', touchAction: 'none' }}
                            onPointerDown={e => {
                                if (e.button !== 0) return;
                                drag.current = { x: e.clientX, y: e.clientY, box: b, id: node.id,
                                    left: layout.left + 16, top: layout.top + 16,
                                    right: layout.left + layout.width - b.width - 16, bottom: layout.top + layout.height - b.height - 16 };
                                e.currentTarget.setPointerCapture(e.pointerId);
                            }}
                            onPointerMove={e => {
                                const d = drag.current;
                                if (d?.id !== node.id) return;
                                const x = Math.max(d.left, Math.min(d.right, d.box.x + e.clientX - d.x));
                                const y = Math.max(d.top, Math.min(d.bottom, d.box.y + e.clientY - d.y));
                                setPositions(prev => new Map(prev).set(node.id, { ...b, x, y }));
                            }}
                            onLostPointerCapture={() => {
                                if (drag.current && onLayoutChange && positions.has(node.id)) applyLayout(layout.boxes);
                                drag.current = null;
                            }}>
                            <title>{String(node.label || node.id)}</title>
                            <rect width={b.width} height={b.height} rx="8" fill="#eff6ff" stroke="#7198bf" />
                            <text x="12" y="28" fill="#475569" fontFamily="sans-serif" fontSize="13">{String(node.type || '')}</text>
                            <text x="12" y="60" fill="#162b46" fontFamily="sans-serif" fontSize="15">
                                {(String(node.label || node.id).match(/.{1,14}/gu) || []).slice(0, 2).map((line, i) =>
                                    <tspan key={i} x="12" dy={i ? 21 : 0}>{line}</tspan>)}
                            </text>
                        </g>;
                    })}
                </svg>
            </div>
        </div>
    );
}
