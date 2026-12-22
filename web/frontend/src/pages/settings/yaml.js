/**
 * 配置 YAML 的读写子集（自有实现，无第三方依赖）。
 * dump：把 GET /config 的 JSON 对象渲染为可编辑 YAML；
 * parse：解析用户编辑后的 YAML 回对象，支持嵌套映射/列表/标量/
 * 引号字符串/块标量（| 与 >）/行内 JSON 风格集合/注释。
 * 不支持锚点、标签、多文档——遇到时抛错并提示改用 JSON 兼容写法。
 */

const NEEDS_QUOTE = /[:#{}[\],&*!|>'"%@`]|^\s|\s$|^[-?:](\s|$)|^(true|false|null|~|yes|no|on|off)$/i;
const NUMBER_LIKE = /^[+-]?(\d+\.?\d*|\.\d+)([eE][+-]?\d+)?$/;

function scalarToYaml(value) {
  if (value === null || value === undefined) return 'null';
  if (typeof value === 'boolean' || typeof value === 'number') return String(value);
  const s = String(value);
  if (s === '') return '""';
  if (s.includes('\n')) return JSON.stringify(s);
  if (NEEDS_QUOTE.test(s) || NUMBER_LIKE.test(s)) return JSON.stringify(s);
  return s;
}

function dumpLines(value, indent) {
  const pad = ' '.repeat(indent);
  const lines = [];
  if (Array.isArray(value)) {
    if (!value.length) return [`${pad}[]`];
    for (const item of value) {
      if (item && typeof item === 'object' && Object.keys(item).length) {
        const sub = dumpLines(item, indent + 2);
        sub[0] = `${pad}- ${sub[0].slice(indent + 2)}`;
        lines.push(...sub);
      } else if (item && typeof item === 'object') {
        lines.push(`${pad}- ${Array.isArray(item) ? '[]' : '{}'}`);
      } else {
        lines.push(`${pad}- ${scalarToYaml(item)}`);
      }
    }
    return lines;
  }
  if (value && typeof value === 'object') {
    const entries = Object.entries(value);
    if (!entries.length) return [`${pad}{}`];
    for (const [key, v] of entries) {
      const k = NEEDS_QUOTE.test(key) ? JSON.stringify(key) : key;
      if (v && typeof v === 'object' && Object.keys(v).length) {
        lines.push(`${pad}${k}:`);
        lines.push(...dumpLines(v, indent + 2));
      } else if (v && typeof v === 'object') {
        lines.push(`${pad}${k}: ${Array.isArray(v) ? '[]' : '{}'}`);
      } else {
        lines.push(`${pad}${k}: ${scalarToYaml(v)}`);
      }
    }
    return lines;
  }
  return [`${pad}${scalarToYaml(value)}`];
}

export function dumpYaml(value, header = '') {
  const lines = [];
  if (header) {
    for (const line of header.split('\n')) lines.push(line ? `# ${line}` : '#');
    lines.push('');
  }
  lines.push(...dumpLines(value, 0));
  return `${lines.join('\n')}\n`;
}

/* ---------------- parse ---------------- */

function stripComment(line) {
  let inSingle = false;
  let inDouble = false;
  for (let i = 0; i < line.length; i += 1) {
    const ch = line[i];
    if (ch === "'" && !inDouble) inSingle = !inSingle;
    else if (ch === '"' && !inSingle && line[i - 1] !== '\\') inDouble = !inDouble;
    else if (ch === '#' && !inSingle && !inDouble && (i === 0 || /\s/.test(line[i - 1]))) {
      return line.slice(0, i).trimEnd();
    }
  }
  return line;
}

function parseScalar(raw) {
  const s = raw.trim();
  if (s === '' || s === '~' || s.toLowerCase() === 'null') return null;
  if (s.toLowerCase() === 'true') return true;
  if (s.toLowerCase() === 'false') return false;
  if (s.startsWith('"')) {
    try { return JSON.parse(s); } catch { throw new Error(`字符串解析失败：${s}`); }
  }
  if (s.startsWith("'") && s.endsWith("'")) return s.slice(1, -1).replace(/''/g, "'");
  if (s.startsWith('[') || s.startsWith('{')) {
    try { return JSON.parse(s); } catch {
      // 宽松支持 YAML 行内写法 {x: 1, y: [a, b]}
      const relaxed = s
        .replace(/([{,]\s*)([A-Za-z0-9_-]+)\s*:/g, '$1"$2":')
        .replace(/'([^']*)'/g, '"$1"')
        // 裸词值加引号：{y: [a, b]} → {"y": ["a", "b"]}（true/false/null 保留）
        .replace(/([:[,]\s*)([A-Za-z_][\w-]*)(?=\s*[,}\]])/g,
          (m, pre, word) => (['true', 'false', 'null'].includes(word)
            ? m : `${pre}"${word}"`));
      try { return JSON.parse(relaxed); } catch {
        throw new Error(`行内集合解析失败：${s}`);
      }
    }
  }
  if (/^[+-]?\d+$/.test(s)) {
    const n = Number(s);
    if (Number.isSafeInteger(n)) return n;
    return s;
  }
  if (NUMBER_LIKE.test(s)) return Number(s);
  if (/^[&*!]/.test(s)) throw new Error('不支持 YAML 锚点/标签，请展开为普通值。');
  return s;
}

function splitKeyValue(content) {
  // 找到顶层 ": " 或行尾 ":"
  let inSingle = false;
  let inDouble = false;
  let depth = 0;
  for (let i = 0; i < content.length; i += 1) {
    const ch = content[i];
    if (ch === "'" && !inDouble) inSingle = !inSingle;
    else if (ch === '"' && !inSingle && content[i - 1] !== '\\') inDouble = !inDouble;
    else if (!inSingle && !inDouble) {
      if (ch === '[' || ch === '{') depth += 1;
      else if (ch === ']' || ch === '}') depth -= 1;
      else if (ch === ':' && depth === 0 && (i === content.length - 1 || content[i + 1] === ' ')) {
        return [content.slice(0, i), content.slice(i + 1).trim()];
      }
    }
  }
  return null;
}

function parseKey(raw) {
  const s = raw.trim();
  if (s.startsWith('"')) { try { return JSON.parse(s); } catch { return s; } }
  if (s.startsWith("'") && s.endsWith("'")) return s.slice(1, -1).replace(/''/g, "'");
  return s;
}

export function parseYaml(text) {
  const rawLines = String(text).split(/\r?\n/);
  const lines = [];
  for (let i = 0; i < rawLines.length; i += 1) {
    const raw = rawLines[i];
    if (raw.includes('\t')) throw new Error(`第 ${i + 1} 行包含制表符，YAML 缩进请使用空格。`);
    const stripped = stripComment(raw);
    if (!stripped.trim()) continue;
    if (stripped.trim() === '---') continue;
    if (stripped.trim() === '...') break;
    const indent = stripped.length - stripped.trimStart().length;
    lines.push({ indent, content: stripped.trim(), raw, lineNo: i + 1 });
  }
  if (!lines.length) return null;

  let pos = 0;
  const peek = () => lines[pos];

  function parseBlock(indent) {
    const first = peek();
    if (!first || first.indent < indent) return null;
    if (first.content.startsWith('- ') || first.content === '-') return parseList(first.indent);
    if (splitKeyValue(first.content)) return parseMap(first.indent);
    // 纯标量（单行）
    pos += 1;
    return parseScalar(first.content);
  }

  function parseList(indent) {
    const items = [];
    while (pos < lines.length) {
      const line = peek();
      if (line.indent !== indent || !(line.content.startsWith('- ') || line.content === '-')) break;
      const rest = line.content === '-' ? '' : line.content.slice(2);
      if (!rest) {
        pos += 1;
        const next = peek();
        items.push(next && next.indent > indent ? parseBlock(next.indent) : null);
      } else if (rest.startsWith('- ') || rest === '-') {
        lines[pos] = { ...line, indent: indent + 2, content: rest };
        items.push(parseList(indent + 2));
      } else if (splitKeyValue(rest)) {
        // "- key: value" 形式的映射：把该行视为 indent+2 的映射首行
        lines[pos] = { ...line, indent: indent + 2, content: rest };
        items.push(parseMap(indent + 2));
      } else if (rest === '|' || rest === '>' || rest === '|-' || rest === '>-') {
        pos += 1;
        items.push(parseBlockScalar(indent, rest.startsWith('>')));
      } else {
        pos += 1;
        items.push(parseScalar(rest));
      }
    }
    return items;
  }

  function parseBlockScalar(parentIndent, folded) {
    const collected = [];
    let blockIndent = null;
    while (pos < lines.length) {
      const line = peek();
      if (blockIndent === null) {
        if (line.indent <= parentIndent) break;
        blockIndent = line.indent;
      }
      if (line.indent < blockIndent) break;
      collected.push(' '.repeat(line.indent - blockIndent) + line.content);
      pos += 1;
    }
    return folded ? collected.join(' ') : collected.join('\n');
  }

  function parseMap(indent) {
    const obj = {};
    while (pos < lines.length) {
      const line = peek();
      if (line.indent !== indent) break;
      const kv = splitKeyValue(line.content);
      if (!kv) throw new Error(`第 ${line.lineNo} 行无法解析：${line.content}`);
      const key = parseKey(kv[0]);
      const rest = kv[1];
      pos += 1;
      if (rest === '|' || rest === '>' || rest === '|-' || rest === '>-') {
        obj[key] = parseBlockScalar(indent, rest.startsWith('>'));
      } else if (rest !== '') {
        obj[key] = parseScalar(rest);
      } else {
        const next = peek();
        if (next && next.indent > indent) obj[key] = parseBlock(next.indent);
        else if (next && next.indent === indent
          && (next.content.startsWith('- ') || next.content === '-')) {
          obj[key] = parseList(indent);
        } else obj[key] = null;
      }
    }
    return obj;
  }

  const result = parseBlock(lines[0].indent);
  if (pos < lines.length) {
    throw new Error(`第 ${lines[pos].lineNo} 行缩进或结构不正确：${lines[pos].content}`);
  }
  return result;
}
