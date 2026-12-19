/** 只把能逐字还原的 RE2 识别为简易规则。其他表达式不做推断或改写。 */
const boundary = String.raw`[^\p{L}\p{M}\p{N}_.-]`;
const label = String.raw`[\p{L}\p{M}\p{N}_*-]+`;
const domainStart = `(?i)(?:^|${boundary})(?P<match>`;
const domainEnd = `\\.?)(?:$|${boundary})`;
const domainPrefix = `${domainStart}(?:${label}\\.)*`;

// 与 Rust ToolGuardConfig::default_policy 对照。不能仅按 id 判断，用户可能已改过模式。
function domainLabelPattern(part) {
    const rest = `(?:\\.${label})`;
    return `${domainStart}(?:(?:${label}\\.)+${part}${rest}*|${part}${rest}+|\\.${part}${rest}*)${domainEnd}`;
}

const presets = new Map([
    [domainLabelPattern('gov'), 'government'],
    [domainLabelPattern('edu'), 'education'],
    [String.raw`(?i)https?://[^\s"'<>?#]+(?P<match>/(?:delete|del|remove|unlink|erase|destroy))(?:[/?#&"'\s]|$)`, 'deletePaths']
]);

function escapeLiteral(text) {
    return text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

export function isDomain(value) {
    const parts = value.split('.');
    return value.length <= 253 && parts.length > 1 && !/^\d+$/.test(parts.at(-1))
        && parts.every(part => /^[\p{L}\p{N}](?:[\p{L}\p{M}\p{N}-]{0,61}[\p{L}\p{M}\p{N}])?$/u.test(part));
}

export function buildPattern(mode, value) {
    if (mode === 'regex' || mode === 'preset') return value;
    const text = value.trim();
    if (!text) return '';
    if (mode === 'domain') {
        if (!isDomain(text)) return '';
        return domainPrefix + escapeLiteral(text) + domainEnd;
    }
    return `(?i:${escapeLiteral(text)})`;
}

export function describePattern(pattern) {
    const preset = presets.get(pattern);
    if (preset) return { mode: 'preset', value: pattern, preset };
    for (const [mode, prefix, suffix] of [['domain', domainPrefix, domainEnd], ['keyword', '(?i:', ')']]) {
        if (pattern.startsWith(prefix) && pattern.endsWith(suffix)) {
            const value = pattern.slice(prefix.length, -suffix.length).replace(/\\(.)/g, '$1');
            if (!/[\r\n]/.test(value) && buildPattern(mode, value) === pattern) return { mode, value };
        }
    }
    return { mode: 'regex', value: pattern };
}
