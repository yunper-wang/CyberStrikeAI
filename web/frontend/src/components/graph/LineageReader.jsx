import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { Button } from '@douyinfe/semi-ui';
import { useT } from '../../lib/i18n';
import { readLineage } from './lineage';
import DagCanvas from './DagCanvas';

export default function LineageReader({graph, secondaryKind, secondaryLabel, kindLabel, overview = false,
    selectedId, onSelect, locate, exportFilename = 'relationship-graph'}) {
    const t = useT();
    const [kind, setKind] = useState('');
    const [targets, setTargets] = useState({});
    const [history, setHistory] = useState([]);
    const [expanded, setExpanded] = useState(false);
    const memory = useRef(new Map());
    const root = useRef(null);
    const lastLocate = useRef(null);
    const all = useMemo(() => {
        const order = node => node.group === '已确认' ? 0 : node.group === '待确认' ? 1 : 2;
        return [...graph.byId.values()].sort((a,b) => order(a)-order(b) || a.title.localeCompare(b.title,'zh') || a.id.localeCompare(b.id));
    }, [graph]);
    const results = all.filter(n => n.result);
    const secondary = all.filter(n => n.kind === secondaryKind);
    const active = kind || (overview ? 'all' : results.length ? 'result' : secondary.length ? secondaryKind : 'all');
    const choices = active === 'result' ? results : secondary;
    const target = targets[active];
    const chosen = active !== 'all' && (choices.find(n => n.id === target) || choices[0]);
    useEffect(() => {
        if (chosen && chosen.id !== target) setTargets(prev => ({...prev,[active]:chosen.id}));
        if (!kind && all.length) setKind(active);
    }, [active,all.length,chosen,kind,target]);

    const focusId = history.filter(entry => graph.byId.has(entry.id)).at(-1)?.id;
    const anchor = focusId || chosen?.id;
    const view = useMemo(() => {
        if (anchor) return readLineage(graph,anchor,Boolean(focusId),expanded,t);
        if (active === 'all') return {nodes:all,links:graph.links};
        return null;
    }, [graph,all,active,anchor,focusId,expanded,t]);
    const focus = id => {
        if (!graph.byId.has(id) || id === focusId) return;
        setHistory(h => [...h,{id,expanded}]); setExpanded(false); onSelect('');
        requestAnimationFrame(() => root.current?.querySelector('.lineage-heading strong')?.focus({preventScroll:true}));
    };
    useLayoutEffect(() => {
        if (!locate || lastLocate.current === locate || !graph.byId.has(locate.id)) return;
        lastLocate.current = locate;
        setHistory([{id:locate.id,expanded:false}]); setExpanded(false);
    }, [locate,graph]);
    const back = () => {
        const prior = history.at(-1);
        setHistory(h => h.slice(0,-1)); setExpanded(prior?.expanded || false); onSelect('');
        requestAnimationFrame(() => {
            const nodes = root.current?.querySelectorAll('[data-node-id]') || [];
            const previous = [...nodes].find(node => node.dataset.nodeId === prior?.id);
            (previous || root.current?.querySelector('.dag-viewport'))?.focus({preventScroll:true});
        });
    };
    const reset = () => { setHistory([]); setExpanded(false); onSelect(''); };
    const showResult = () => {
        setKind('result'); setTargets(prev => ({...prev,result:selectedId})); reset();
    };
    const selected = graph.byId.get(selectedId);
    const viewKey = JSON.stringify([active,anchor || '',Boolean(focusId),expanded]);
    const findingLabel = t('graph.filterFinding', null, '漏洞');
    const filters = [
        ['all', t('graph.filterAll', null, '全图'), all.length],
        ['result', findingLabel, results.length],
        [secondaryKind, secondaryLabel, secondary.length]
    ];
    const headingText = focusId
        ? t('graph.nodeFocus', { title: graph.byId.get(focusId)?.title || focusId }, '节点聚焦 · ' + (graph.byId.get(focusId)?.title || focusId))
        : active === 'all'
            ? t('graph.allRelations', null, '全部关联')
            : active === 'result'
                ? t('graph.findingSources', null, '漏洞来源')
                : t('graph.secondarySources', { label: secondaryLabel }, secondaryLabel + '来源');
    const footSummary = view ? (
        (focusId
            ? t('graph.focusStats', {
                sources: view.sourceCount,
                confirmed: view.outcomes.confirmed,
                pending: view.outcomes.pending
            }, `上游来源 ${view.sourceCount} 项 · 下游已确认 ${view.outcomes.confirmed} 项 · 待确认 ${view.outcomes.pending} 项`)
            : t('graph.overviewStats', {
                nodes: view.nodes.length,
                links: view.links.length
            }, `${view.nodes.length} 个节点 · ${view.links.length} 条关系`))
        + (view.links.some(e => e.indirect) ? t('graph.indirectSuffix', null, '（含间接关联）') : '')
    ) : '';
    const emptyText = active === 'result'
        ? t('graph.emptyFinding', null, '暂无可见漏洞记录')
        : t('graph.emptySecondary', { label: secondaryLabel }, `暂无${secondaryLabel}记录`);

    return <section className="lineage-reader" ref={root} aria-label={t('graph.relationshipDiagram', null, '关系图')}>
        <div className="lineage-toolbar">
            <div role="group" aria-label={t('graph.nodeTypes', null, '节点类型')} className="lineage-filters">
                {filters.map(([key,labelText,n]) => <Button key={key} size="small" aria-pressed={active === key}
                    theme={active === key ? 'solid' : 'light'} onClick={() => {setKind(key); reset();}}>{`${labelText} · ${n}`}</Button>)}
            </div>
            {active !== 'all' && choices.length > 0 && <select
                aria-label={t('graph.selectTarget', { target: active === 'result' ? findingLabel : secondaryLabel }, '选择' + (active === 'result' ? '漏洞' : secondaryLabel))}
                className="lineage-picker lineage-select" value={chosen.id} onChange={e => {
                    const id = e.target.value; setTargets(prev => ({...prev,[active]:id})); reset();
                }}>
                {choices.map(n => <option key={n.id} value={n.id}>{(n.status ? n.status+' · ' : '')+n.title}</option>)}
            </select>}
        </div>
        {view ? <>
            <div className="lineage-heading"><strong tabIndex={-1}>{headingText}</strong>
                {focusId && <Button size="small" onClick={back}>{t('graph.backPrevious', null, '返回上一视图')}</Button>}
                {view.moreSources && <Button size="small" onClick={() => setExpanded(v => !v)}>{expanded ? t('graph.directUpstreamOnly', null, '只看直接上游') : t('graph.expandAllUpstream', null, '展开全部上游')}</Button>}
            </div>
            <DagCanvas key={viewKey} viewKey={viewKey} memory={memory} nodes={view.nodes} links={view.links} anchor={anchor} groupDetails={active === 'all' && !focusId}
                selectedId={selectedId} onSelect={onSelect} onFocus={focus} kindLabel={kindLabel} label={t('graph.canvasLabel', null, '关系路径画布')}
                exportFilename={exportFilename} />
            <div className="lineage-foot"><span aria-live="polite">{footSummary}</span>
                {selected ? <div className="lineage-filters">
                    {selected.result && (focusId || anchor !== selected.id) && <Button size="small" onClick={showResult}>{t('graph.viewFindingSources', null, '查看漏洞来源')}</Button>}
                    {selected.id !== focusId && <Button size="small" onClick={() => focus(selected.id)}>{t('graph.focusThisNode', null, '聚焦此节点')}</Button>}
                </div> : <span>{t('graph.dragHint', null, '拖动画布或节点 · 单击查看详情 · 双击聚焦')}</span>}</div>
        </> : <p>{emptyText}</p>}
    </section>;
}
