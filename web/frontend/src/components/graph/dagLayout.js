// Rank the acyclic portion of each connected component. Back edges stay in
// the rendered graph, in their recorded direction, including self-references.
function componentLayers(ids, outgoing, incoming, feedback) {
    const state = new Map();
    for (const root of ids) {
        if (state.has(root)) continue;
        const stack = [{id: root, next: 0}];
        state.set(root, 1);
        while (stack.length) {
            const frame = stack.at(-1);
            const edge = outgoing.get(frame.id)[frame.next++];
            if (!edge) {
                state.set(frame.id, 2);
                stack.pop();
            } else if (state.get(edge.target) === 1) {
                feedback.add(edge);
            } else if (!state.has(edge.target)) {
                state.set(edge.target, 1);
                stack.push({id: edge.target, next: 0});
            }
        }
    }
    const degree = new Map(ids.map(id => [id, incoming.get(id).filter(e => !feedback.has(e)).length]));
    const queue = ids.filter(id => degree.get(id) === 0);
    const rank = new Map(ids.map(id => [id, 0]));
    for (const id of queue) {
        for (const e of outgoing.get(id)) {
            if (feedback.has(e)) continue;
            rank.set(e.target, Math.max(rank.get(e.target), rank.get(id) + 1));
            degree.set(e.target, degree.get(e.target) - 1);
            if (!degree.get(e.target)) queue.push(e.target);
        }
    }
    const layers = [];
    for (const id of ids) (layers[rank.get(id)] ??= []).push(id);
    // Order by neighbours in the preceding/following layer to keep branches legible.
    for (const forward of [true, false, true]) {
        const ordered = forward ? layers : [...layers].reverse();
        for (let i = 1; i < ordered.length; i++) {
            const prev = new Map(ordered[i-1].map((id, j) => [id, j]));
            const score = new Map(ordered[i].map((id, j) => {
                const edges = (forward ? incoming : outgoing).get(id);
                const places = edges.map(e => prev.get(forward ? e.source : e.target)).filter(p => p !== undefined);
                return [id, places.length ? places.reduce((a,b) => a+b, 0) / places.length : j];
            }));
            ordered[i].sort((a,b) => score.get(a) - score.get(b));
        }
    }
    return layers;
}

export function layoutDag(nodes, edges, vertical = false) {
    const cardWidth = vertical ? 184 : 232, cardHeight = 108;
    const outgoing = new Map(), incoming = new Map();
    const byId = new Map(nodes.map(node => [node.id, node]));
    const ids = [...byId.keys()].sort();
    for (const id of ids) { outgoing.set(id, []); incoming.set(id, []); }
    for (const e of edges) {
        if (!byId.has(e.source) || !byId.has(e.target)) continue;
        outgoing.get(e.source).push(e);
        incoming.get(e.target).push(e);
    }
    const seen = new Set(), components = [], isolated = [];
    for (const id of ids) {
        if (seen.has(id)) continue;
        if (!outgoing.get(id).length && !incoming.get(id).length) {
            isolated.push(id);
            continue;
        }
        const group = [id];
        seen.add(id);
        for (const item of group) {
            for (const e of [...incoming.get(item), ...outgoing.get(item)]) {
                const peer = e.source === item ? e.target : e.source;
                if (!seen.has(peer)) { seen.add(peer); group.push(peer); }
            }
        }
        components.push(group);
    }
    components.sort((a,b) => b.length - a.length);
    const boxes = new Map(), feedback = new Set();
    const crossStep = vertical ? cardWidth + 28 : cardHeight + 40;
    const rankStep = vertical ? cardHeight + 84 : cardWidth + 108;
    let crossStart = 32, width = 0, height = 0;
    function place(id, x, y, rank) {
        boxes.set(id, {x, y, rank, width: cardWidth, height: cardHeight});
        width = Math.max(width, x + cardWidth);
        height = Math.max(height, y + cardHeight);
    }
    for (const group of components) {
        // Start DFS from actual roots first; cyclic records follow deterministically.
        group.sort((a,b) => Number(incoming.get(a).length > 0) - Number(incoming.get(b).length > 0) || a.localeCompare(b));
        const layers = componentLayers(group, outgoing, incoming, feedback);
        const span = layers.reduce((max, layer) => Math.max(max, layer.length), 0);
        layers.forEach((layer, rank) => layer.forEach((id, row) => {
            const along = 32 + rank * rankStep;
            const cross = crossStart + ((span - layer.length) / 2 + row) * crossStep;
            place(id, vertical ? cross : along, vertical ? along : cross, rank);
        }));
        crossStart += span * crossStep + 32;
    }
    const perRow = Math.max(1, Math.ceil(Math.sqrt(isolated.length)));
    const offsetY = height ? height + 64 : 32;
    isolated.forEach((id, i) => place(id, 32 + (i % perRow) * (cardWidth + 30),
        offsetY + Math.floor(i / perRow) * (cardHeight + 30), 0));
    return {boxes, feedback, width: width + 32, height: height + 32, vertical};
}

const DETAIL_KINDS = new Set(['fact','receipt','observation','memory','note','missing','endpoint']);

// Fold only interchangeable graph positions. Using both sets of neighbours
// prevents the group from implying a route that no member actually has.
export function groupDagRecords(nodes, links) {
    if (nodes.length < 24) return [];
    const details = new Map(nodes.filter(n => DETAIL_KINDS.has(n.kind) && !n.result).map(n => [n.id, []]));
    for (const e of links) {
        const relation = [e.type || e.label, Boolean(e.tentative), Boolean(e.indirect)];
        details.get(e.source)?.push(JSON.stringify(['out',e.target,...relation]));
        details.get(e.target)?.push(JSON.stringify(['in',e.source,...relation]));
    }
    const buckets = new Map();
    for (const n of nodes) {
        const neighbors = details.get(n.id);
        if (!neighbors) continue;
        const key = JSON.stringify([n.kind,n.state,n.status,neighbors.sort()]);
        if (!buckets.has(key)) buckets.set(key,[]);
        buckets.get(key).push(n);
    }
    const occupied = new Set(nodes.map(n => n.id));
    const groups = [];
    for (const bucket of buckets.values()) {
        if (bucket.length < 4) continue;
        bucket.sort((a,b) => a.id.localeCompare(b.id));
        let id = 'group:' + bucket[0].id;
        while (occupied.has(id)) id = 'group:' + id;
        occupied.add(id);
        groups.push({id,kind:bucket[0].kind,title:bucket[0].title,members:bucket});
    }
    return groups;
}

export function foldDagRecords(nodes, links, groups, expanded) {
    const representative = new Map(), folded = [];
    for (const group of groups) {
        if (expanded.has(group.id)) continue;
        folded.push(group);
        for (const n of group.members) representative.set(n.id,group.id);
    }
    if (!folded.length) return {nodes,links};
    const kept = links.filter(e => !representative.has(e.source) && !representative.has(e.target));
    const grouped = new Map();
    for (const e of links) {
        if (!representative.has(e.source) && !representative.has(e.target)) continue;
        const source = representative.get(e.source) || e.source;
        const target = representative.get(e.target) || e.target;
        const key = JSON.stringify([source,target,e.type,e.label,e.tentative,e.indirect]);
        const existing = grouped.get(key);
        if (existing) existing.count++;
        else grouped.set(key,{...e,source,target,count:1});
    }
    return {nodes:[...nodes.filter(n => !representative.has(n.id)),...folded],links:[...kept,...grouped.values()]};
}
