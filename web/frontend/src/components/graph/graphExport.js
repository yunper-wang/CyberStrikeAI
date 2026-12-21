import { translate } from '../../lib/messages.js';
import { downloadTextFile } from '../../lib/table-files.js';

const ILLEGAL_XML_CHARS = /[\u0000-\u0008\u000B\u000C\u000E-\u001F\uFFFE\uFFFF]/g;
const WIDE_CHAR = /[\u1100-\u115F\u2E80-\uA4CF\uAC00-\uD7A3\uF900-\uFAFF\uFE10-\uFE6F\uFF00-\uFF60\uFFE0-\uFFE6]/;

export function cleanXmlText(value) {
    return String(value ?? '').replace(ILLEGAL_XML_CHARS, '');
}

export function escapeXml(value) {
    return cleanXmlText(value)
        .replaceAll('&', '&amp;')
        .replaceAll('<', '&lt;')
        .replaceAll('>', '&gt;')
        .replaceAll('"', '&quot;')
        .replaceAll("'", '&apos;');
}

function charUnits(ch) {
    return WIDE_CHAR.test(ch) ? 2 : 1.06;
}

export function wrapCardLines(text, maxUnits = 26, maxLines = 3) {
    const normalized = cleanXmlText(text).replace(/\s+/g, ' ').trim();
    if (!normalized) return ['—'];
    const chars = Array.from(normalized);
    const lines = [];
    let index = 0;

    while (index < chars.length && lines.length < maxLines) {
        let units = 0;
        let end = index;
        let lastBreak = -1;
        while (end < chars.length) {
            const next = units + charUnits(chars[end]);
            if (next > maxUnits && end > index) break;
            units = next;
            if (/[\s/·,:;_-]/.test(chars[end])) lastBreak = end + 1;
            end += 1;
        }
        if (end < chars.length && lines.length === maxLines - 1) {
            let trimmed = end;
            while (trimmed > index + 1 && units > maxUnits - 1.5) {
                trimmed -= 1;
                units -= charUnits(chars[trimmed]);
            }
            lines.push(chars.slice(index, trimmed).join('').trimEnd() + '…');
            break;
        }
        if (end < chars.length && lastBreak > index + Math.floor((end - index) * 0.55)) {
            lines.push(chars.slice(index, lastBreak).join('').trim());
            index = lastBreak;
            while (index < chars.length && chars[index] === ' ') index += 1;
        } else {
            lines.push(chars.slice(index, end).join(''));
            index = end;
        }
    }
    return lines.length ? lines : ['—'];
}

function fallbackEdgePath(a, b, sibling = 0) {
    const forward = a.x <= b.x;
    const x1 = a.x + (forward ? a.width : 0);
    const y1 = a.y + a.height / 2;
    const x2 = b.x + (forward ? 0 : b.width);
    const y2 = b.y + b.height / 2;
    const bend = sibling * 22;
    const dx = Math.max(44, Math.min(120, Math.abs(x2 - x1) * 0.42)) * (forward ? 1 : -1);
    return {
        d: `M ${x1} ${y1} C ${x1 + dx} ${y1 + bend}, ${x2 - dx} ${y2 + bend}, ${x2} ${y2}`,
        x: (x1 + x2) / 2,
        y: (y1 + y2) / 2 + bend * 0.75
    };
}

function toneColor(tone, active, dark) {
    if (active) return dark ? '#5c8dff' : '#3266e3';
    if (tone === 'evidence') return dark ? '#3fb984' : '#2a8f63';
    if (tone === 'result') return dark ? '#e06c75' : '#c44756';
    if (tone === 'reference') return dark ? '#9d7fe8' : '#7356bf';
    return dark ? '#6f829e' : '#647792';
}

export function isDarkTheme() {
    if (typeof document === 'undefined') return false;
    return document.documentElement.getAttribute('data-theme') === 'dark'
        || document.body?.getAttribute('theme-mode') === 'dark';
}

export function sanitizeFilename(name, fallback = 'relationship-graph') {
    const cleaned = cleanXmlText(name)
        .trim()
        .replace(/[<>:"/\\|?*]+/g, '-')
        .replace(/\s+/g, '-')
        .replace(/-+/g, '-')
        .replace(/^-|-$/g, '');
    return cleaned || fallback;
}

/**
 * 构建独立完整的 SVG 字符串（不依赖外部 CSS 变量或 foreignObject，避免 Canvas 污染），
 * 同时支持暗色/亮色主题、多行节点卡片、有向边箭头及关系文字。
 */
export function buildGraphSvg({ nodes = [], edges = [], dark = false, label = 'Relationship Graph', padding = 32 }) {
    const palette = dark
        ? {
            bg: '#141923',
            grid: '#283142',
            cardBg: '#1d2432',
            cardSelectedBg: '#222e45',
            cardBorder: '#334056',
            primary: '#5c8dff',
            textMain: '#e8edf6',
            textSub: '#9aa7bd',
            labelHalo: '#141923'
        }
        : {
            bg: '#f8fafc',
            grid: '#dbe3ef',
            cardBg: '#ffffff',
            cardSelectedBg: '#f0f5ff',
            cardBorder: '#cfd8e6',
            primary: '#3266e3',
            textMain: '#192438',
            textSub: '#5a6880',
            labelHalo: '#f8fafc'
        };

    const boxMap = new Map();
    let minX = Infinity;
    let minY = Infinity;
    let maxX = -Infinity;
    let maxY = -Infinity;

    for (const node of nodes) {
        if (!node || !Number.isFinite(node.x) || !Number.isFinite(node.y)) continue;
        const width = Number(node.width) || 216;
        const height = Number(node.height) || 98;
        const box = { ...node, width, height };
        boxMap.set(node.id, box);
        minX = Math.min(minX, box.x);
        minY = Math.min(minY, box.y);
        maxX = Math.max(maxX, box.x + width);
        maxY = Math.max(maxY, box.y + height);
    }

    if (!boxMap.size) {
        minX = 0;
        minY = 0;
        maxX = 320;
        maxY = 160;
    }

    const left = Math.floor(minX - padding);
    const top = Math.floor(minY - padding);
    const width = Math.max(64, Math.ceil(maxX - minX + padding * 2));
    const height = Math.max(64, Math.ceil(maxY - minY + padding * 2));

    const markers = new Map();
    const markerIdFor = color => {
        const normalized = color || palette.textSub;
        if (!markers.has(normalized)) {
            markers.set(normalized, `csai-arrow-${markers.size + 1}`);
        }
        return markers.get(normalized);
    };

    const pairCounts = new Map();
    const showAllEdgeLabels = edges.length <= 28;
    const renderedEdges = [];

    for (const edge of edges) {
        if (!edge) continue;
        const a = boxMap.get(edge.source);
        const b = boxMap.get(edge.target);
        if (!edge.d && (!a || !b)) continue;
        const pairKey = JSON.stringify([edge.source, edge.target]);
        const idx = pairCounts.get(pairKey) || 0;
        pairCounts.set(pairKey, idx + 1);
        const sibling = Math.ceil(idx / 2) * (idx % 2 ? 1 : -1);
        const geom = edge.d
            ? { d: edge.d, x: edge.labelX ?? 0, y: edge.labelY ?? 0, hasLabelPos: Number.isFinite(edge.labelX) && Number.isFinite(edge.labelY) }
            : { ...fallbackEdgePath(a, b, sibling), hasLabelPos: true };
        const stroke = edge.color || toneColor(edge.tone, edge.active, dark);
        const markerId = markerIdFor(stroke);
        const strokeWidth = edge.active ? 2.8 : 2.2;
        const dash = edge.dashed ? ' stroke-dasharray="6 4"' : '';
        const caption = cleanXmlText(edge.label || '').trim();
        renderedEdges.push(
            `<g>`
            + (caption ? `<title>${escapeXml(caption)}</title>` : '')
            + `<path d="${escapeXml(geom.d)}" fill="none" stroke="${escapeXml(stroke)}" stroke-width="${strokeWidth}"${dash} marker-end="url(#${markerId})"/>`
            + (caption && (showAllEdgeLabels || edge.active) && geom.hasLabelPos
                ? `<text x="${Math.round(geom.x * 10) / 10}" y="${Math.round((geom.y - 6) * 10) / 10}" text-anchor="middle" font-family="-apple-system,BlinkMacSystemFont,'Segoe UI','PingFang SC','Microsoft YaHei',sans-serif" font-size="12" font-weight="500" fill="${palette.textSub}" stroke="${palette.labelHalo}" stroke-width="4" paint-order="stroke" stroke-linejoin="round">${escapeXml(caption)}</text>`
                : '')
            + `</g>`
        );
    }

    const renderedNodes = [];
    for (const node of boxMap.values()) {
        const accent = node.color || '#647792';
        const borderColor = node.selected ? palette.primary : (node.anchor ? accent : palette.cardBorder);
        const borderWidth = node.selected || node.anchor ? 1.8 : 1.2;
        const bg = node.selected ? palette.cardSelectedBg : palette.cardBg;
        const dash = node.dashed ? ' stroke-dasharray="5 3"' : '';
        const maxUnits = Math.max(10, Math.floor((node.width - 28) / 7.2));
        const hasSubkey = Boolean(node.subkey && node.subkey !== node.title && node.height >= 92);
        const lines = wrapCardLines(node.title || node.id, maxUnits, hasSubkey ? 2 : 3);
        const category = cleanXmlText(node.category || '').trim();
        const status = cleanXmlText(node.status || '').trim();

        const headerText = category
            ? `<text x="24" y="25" font-family="-apple-system,BlinkMacSystemFont,'Segoe UI','PingFang SC','Microsoft YaHei',sans-serif" font-size="12" font-weight="600" fill="${palette.textSub}">${escapeXml(truncateUnits(category, status ? Math.max(6, maxUnits - 10) : maxUnits))}</text>`
            : '';
        const statusText = status
            ? `<text x="${node.width - 14}" y="25" text-anchor="end" font-family="-apple-system,BlinkMacSystemFont,'Segoe UI','PingFang SC','Microsoft YaHei',sans-serif" font-size="11" font-weight="600" fill="${escapeXml(accent)}">${escapeXml(truncateUnits(status, 12))}</text>`
            : '';
        const titleStartY = category || status ? 49 : 34;
        const titleSpans = lines.map((line, idx) => (
            `<tspan x="14" dy="${idx === 0 ? 0 : 19}">${escapeXml(line)}</tspan>`
        )).join('');
        const subkeyLine = hasSubkey
            ? `<text x="14" y="${node.height - 11}" font-family="ui-monospace,SFMono-Regular,Menlo,Consolas,monospace" font-size="11" fill="${palette.textSub}">${escapeXml(truncateUnits(node.subkey, maxUnits + 2))}</text>`
            : '';

        renderedNodes.push(
            `<g transform="translate(${Math.round(node.x * 10) / 10} ${Math.round(node.y * 10) / 10})">`
            + `<title>${escapeXml(node.title || node.id)}</title>`
            + `<rect width="${node.width}" height="${node.height}" rx="10" fill="${bg}" stroke="${escapeXml(borderColor)}" stroke-width="${borderWidth}"${dash}/>`
            + `<circle cx="15" cy="21" r="4" fill="${escapeXml(accent)}"/>`
            + headerText
            + statusText
            + `<text x="14" y="${titleStartY}" font-family="-apple-system,BlinkMacSystemFont,'Segoe UI','PingFang SC','Microsoft YaHei',sans-serif" font-size="14" font-weight="600" fill="${palette.textMain}">${titleSpans}</text>`
            + subkeyLine
            + `</g>`
        );
    }

    const defs = [
        `<pattern id="csai-grid" width="18" height="18" patternUnits="userSpaceOnUse">`
        + `<circle cx="1" cy="1" r="0.9" fill="${palette.grid}"/>`
        + `</pattern>`,
        ...[...markers.entries()].map(([color, id]) => (
            `<marker id="${id}" markerWidth="6" markerHeight="6" viewBox="0 0 8 8" refX="7.5" refY="4" orient="auto">`
            + `<path d="M0 0 L8 4 L0 8 Z" fill="${escapeXml(color)}"/>`
            + `</marker>`
        ))
    ].join('');

    const xml = `<?xml version="1.0" encoding="UTF-8"?>`
        + `<svg xmlns="http://www.w3.org/2000/svg" role="img" aria-label="${escapeXml(label)}" width="${width}" height="${height}" viewBox="${left} ${top} ${width} ${height}">`
        + `<defs>${defs}</defs>`
        + `<rect x="${left}" y="${top}" width="${width}" height="${height}" fill="${palette.bg}"/>`
        + `<rect x="${left}" y="${top}" width="${width}" height="${height}" fill="url(#csai-grid)"/>`
        + renderedEdges.join('')
        + renderedNodes.join('')
        + `</svg>`;

    return { xml, width, height, left, top };
}

function truncateUnits(text, maxUnits) {
    const chars = Array.from(cleanXmlText(text));
    let units = 0;
    for (let i = 0; i < chars.length; i += 1) {
        units += charUnits(chars[i]);
        if (units > maxUnits && i > 0) {
            return chars.slice(0, Math.max(1, i - 1)).join('') + '…';
        }
    }
    return chars.join('');
}

export async function downloadSvgOrPng({ xml, width, height, filename, format = 'png', errorMessage = translate('graph.exportFailed') }) {
    const base = sanitizeFilename(filename);
    const cleanedXml = cleanXmlText(xml);
    if (format === 'svg') {
        downloadTextFile(`${base}.svg`, cleanedXml, 'image/svg+xml;charset=utf-8');
        return;
    }
    const url = URL.createObjectURL(new Blob([cleanedXml], { type: 'image/svg+xml;charset=utf-8' }));
    try {
        const img = new Image();
        img.src = url;
        await img.decode();
        const safeW = Math.max(1, Number(width) || img.naturalWidth || 640);
        const safeH = Math.max(1, Number(height) || img.naturalHeight || 480);
        const scale = Math.min(2, 8192 / Math.max(safeW, safeH), Math.sqrt(16_000_000 / (safeW * safeH)));
        const canvas = document.createElement('canvas');
        canvas.width = Math.max(1, Math.round(safeW * scale));
        canvas.height = Math.max(1, Math.round(safeH * scale));
        const ctx = canvas.getContext('2d');
        if (!ctx) throw new Error(errorMessage);
        ctx.drawImage(img, 0, 0, canvas.width, canvas.height);
        const png = await new Promise(resolve => canvas.toBlob(resolve, 'image/png'));
        if (!png) throw new Error(errorMessage);
        downloadTextFile(`${base}.png`, png, 'image/png');
    } finally {
        URL.revokeObjectURL(url);
    }
}

export async function exportGraphImage({ nodes, edges, filename, format = 'png', dark = isDarkTheme(), label, errorMessage }) {
    const built = buildGraphSvg({ nodes, edges, dark, label });
    await downloadSvgOrPng({ ...built, filename, format, errorMessage });
}
