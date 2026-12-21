/**
 * 前端 API 契约审计：以 Rust 路由为唯一来源，校验路径、HTTP method 与重复路由。
 */
import { readFileSync, readdirSync } from 'node:fs';
import { join, relative } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('../../..', import.meta.url));
const frontendSrc = fileURLToPath(new URL('../src/', import.meta.url));
const rustSrc = join(root, 'rust/crates/csai-server/src');
const HTTP_METHODS = new Set(['GET', 'POST', 'PUT', 'DELETE', 'PATCH', 'HEAD', 'OPTIONS']);

function walk(directory, extensions) {
    return readdirSync(directory, { withFileTypes: true }).flatMap(entry => {
        const path = join(directory, entry.name);
        if (entry.isDirectory()) return walk(path, extensions);
        return extensions.some(extension => entry.name.endsWith(extension)) ? [path] : [];
    });
}

function normalizePath(path) {
    let value = String(path || '').trim();
    value = value.replace(/^https?:\/\/[^/]+/i, '');
    value = value.split('#')[0].split('?')[0];
    value = value.replace(/\$\{[^}]+\}/g, '{param}');
    value = value.replace(/\{[^}/]+\}/g, '{param}');
    value = value.replace(/:[A-Za-z_][\w-]*/g, '{param}');
    value = value.replace(/\/+$/, '') || '/';
    return value;
}

function normalizeCall(path) {
    let value = normalizePath(path);
    if (!value.startsWith('/api/') && value !== '/api') value = `/api${value.startsWith('/') ? '' : '/'}${value}`;
    return value;
}

function matchesPath(route, call) {
    const routeParts = route.split('/');
    const callParts = call.split('/');
    if (routeParts.length !== callParts.length) return false;
    return routeParts.every((part, index) => part === '{param}' || callParts[index] === '{param}' || part === callParts[index]);
}

function findClosingDelimiter(source, openIndex, openChar, closeChar) {
    let depth = 0;
    let quote = null;
    let lineComment = false;
    let blockComment = false;
    for (let index = openIndex; index < source.length; index += 1) {
        const char = source[index];
        const next = source[index + 1];
        if (lineComment) {
            if (char === '\n') lineComment = false;
            continue;
        }
        if (blockComment) {
            if (char === '*' && next === '/') {
                blockComment = false;
                index += 1;
            }
            continue;
        }
        if (quote) {
            if (char === '\\') index += 1;
            else if (char === quote) quote = null;
            continue;
        }
        if (char === '/' && next === '/') {
            lineComment = true;
            index += 1;
            continue;
        }
        if (char === '/' && next === '*') {
            blockComment = true;
            index += 1;
            continue;
        }
        if (char === '"' || char === '\'' || char === '`') {
            quote = char;
            continue;
        }
        if (char === openChar) depth += 1;
        if (char === closeChar) {
            depth -= 1;
            if (depth === 0) return index;
        }
    }
    return -1;
}

function findClosingParen(source, openIndex) {
    return findClosingDelimiter(source, openIndex, '(', ')');
}

function stripTestModules(source) {
    let result = source;
    let cursor = 0;
    while ((cursor = result.indexOf('#[cfg(test)]', cursor)) !== -1) {
        const rest = result.slice(cursor);
        const header = rest.match(/^#\[cfg\(test\)\][\s\S]{0,300}?\bmod\s+[A-Za-z_]\w*\s*\{/);
        if (!header) {
            cursor += '#[cfg(test)]'.length;
            continue;
        }
        const open = cursor + header[0].length - 1;
        const close = findClosingDelimiter(result, open, '{', '}');
        if (close === -1) break;
        const masked = result.slice(cursor, close + 1).replace(/[^\n]/g, ' ');
        result = `${result.slice(0, cursor)}${masked}${result.slice(close + 1)}`;
        cursor = close + 1;
    }
    return result;
}

function topLevelMethodCalls(expression) {
    const depths = new Array(expression.length).fill(0);
    let depth = 0;
    let quote = null;
    for (let index = 0; index < expression.length; index += 1) {
        depths[index] = depth;
        const char = expression[index];
        if (quote) {
            if (char === '\\') index += 1;
            else if (char === quote) quote = null;
            continue;
        }
        if (char === '"' || char === '\'' || char === '`') {
            quote = char;
            continue;
        }
        if (char === '(') depth += 1;
        if (char === ')') depth = Math.max(0, depth - 1);
    }
    const methods = new Set();
    const pattern = /\b(get|post|put|delete|patch|head|options|any)\s*\(/g;
    for (const match of expression.matchAll(pattern)) {
        if (depths[match.index] !== 0) continue;
        methods.add(match[1] === 'any' ? '*' : match[1].toUpperCase());
    }
    return methods;
}

function extractRoutes(source, file) {
    const routes = [];
    const marker = '.route(';
    let cursor = 0;
    while ((cursor = source.indexOf(marker, cursor)) !== -1) {
        const open = cursor + marker.length - 1;
        const close = findClosingParen(source, open);
        if (close === -1) break;
        const body = source.slice(open + 1, close);
        const parsed = body.match(/^\s*"([^"]+)"\s*,\s*([\s\S]+)$/);
        if (parsed && !parsed[1].includes('*')) {
            const methods = topLevelMethodCalls(parsed[2]);
            if (methods.size) {
                routes.push({
                    path: normalizePath(parsed[1]),
                    methods,
                    file: relative(root, file),
                    line: source.slice(0, cursor).split('\n').length
                });
            }
        }
        cursor = close + 1;
    }
    return routes;
}

function defaultMethodForCall(callee, args) {
    if (callee === 'api.get' || callee === 'downloadFile' || callee === 'api.raw' || callee === 'request') {
        const literal = args.match(/\bmethod\s*:\s*['"]([A-Za-z]+)['"]/);
        if (literal) return literal[1].toUpperCase();
        if (/\bmethod\s*:/.test(args)) return null;
        return 'GET';
    }
    if (callee === 'api.post' || callee === 'postStream') return 'POST';
    if (callee === 'api.put') return 'PUT';
    if (callee === 'api.patch') return 'PATCH';
    if (callee === 'api.del') return 'DELETE';
    return null;
}

function extractFrontendCalls(source, file) {
    const calls = [];
    const constants = new Map();
    for (const match of source.matchAll(/(?:const|let|var)\s+(\w+)\s*=\s*(['"`])([^'"`]+)\2/g)) {
        constants.set(match[1], match[3]);
    }
    const pattern = /(?:(api)\.(get|post|put|del|patch|raw)|(postStream|downloadFile|request))\(\s*(?:(['"`])([^'"`]+)\4|([A-Za-z_$][\w$]*))/g;
    for (const match of source.matchAll(pattern)) {
        const callee = match[1] ? `api.${match[2]}` : match[3];
        let literal = match[5] || constants.get(match[6]);
        const trailing = source.slice(match.index + match[0].length);
        const concatenated = Boolean(match[5]) && /^\s*\+/.test(trailing);
        if (!literal || concatenated) {
            calls.push({
                file: relative(root, file),
                path: null,
                method: null,
                callee,
                expression: literal || match[6] || 'dynamic'
            });
            continue;
        }
        literal = literal.replace(/\$\{([A-Za-z_]\w*)\}/g, (whole, name) => constants.get(name) || whole);
        const open = source.indexOf('(', match.index);
        const close = open === -1 ? -1 : findClosingParen(source, open);
        const args = close === -1 ? '' : source.slice(open + 1, close);
        calls.push({
            file: relative(root, file),
            path: normalizeCall(literal),
            method: defaultMethodForCall(callee, args),
            callee,
            expression: literal
        });
    }
    return calls;
}

const backend = new Map();
const duplicateRoutes = [];
for (const file of walk(rustSrc, ['.rs'])) {
    const source = stripTestModules(readFileSync(file, 'utf8'));
    for (const route of extractRoutes(source, file)) {
        if (!backend.has(route.path)) backend.set(route.path, new Map());
        const methods = backend.get(route.path);
        for (const method of route.methods) {
            if (methods.has(method)) {
                duplicateRoutes.push({ ...route, method });
            }
            methods.set(method, route);
        }
    }
}

const frontend = [];
for (const file of walk(frontendSrc, ['.js', '.jsx'])) {
    frontend.push(...extractFrontendCalls(readFileSync(file, 'utf8'), file));
}

const dynamic = frontend.filter(call => !call.path);
const staticCalls = frontend.filter(call => call.path);
const unmatchedPaths = [];
const unmatchedMethods = [];
for (const call of staticCalls) {
    const matchedPaths = [...backend.keys()].filter(route => matchesPath(route, call.path));
    if (!matchedPaths.length) {
        unmatchedPaths.push(call);
        continue;
    }
    if (!call.method) continue;
    const allowed = matchedPaths.some(route => {
        const methods = backend.get(route);
        return methods.has('*') || methods.has(call.method);
    });
    if (!allowed) unmatchedMethods.push(call);
}

const usedRoutes = new Set(
    staticCalls.flatMap(call => [...backend.keys()].filter(route => matchesPath(route, call.path)))
);
const unusedRoutes = [...backend.keys()].filter(route => !usedRoutes.has(route));
const routeCount = [...backend.values()].reduce((total, methods) => total + methods.size, 0);
const summary = {
    rustRoutes: backend.size,
    routeMethods: routeCount,
    duplicateRoutes: duplicateRoutes.length,
    frontendCalls: frontend.length,
    staticCalls: staticCalls.length,
    dynamicCalls: dynamic.length,
    unmatchedPaths: unmatchedPaths.length,
    unmatchedMethods: unmatchedMethods.length,
    unmatched: unmatchedPaths.length + unmatchedMethods.length,
    unusedBackendRoutes: unusedRoutes.length
};

console.table(summary);
for (const call of unmatchedPaths) {
    console.error(`unmatched path ${call.file}: ${call.expression} -> ${call.path}`);
}
for (const call of unmatchedMethods) {
    const methods = [...backend.entries()]
        .filter(([route]) => matchesPath(route, call.path))
        .map(([route, available]) => `${route} [${[...available.keys()].join(', ')}]`)
        .join('; ');
    console.error(`unmatched method ${call.file}: ${call.method} ${call.path} (${methods})`);
}
for (const route of duplicateRoutes) {
    console.error(`duplicate route ${route.file}:${route.line} ${route.method} ${route.path}`);
}
for (const call of dynamic) {
    console.log(`dynamic ${call.file}: ${call.callee}(${call.expression})`);
}
if (process.argv.includes('--unused')) {
    for (const route of unusedRoutes) {
        const methods = [...backend.get(route).keys()].join(', ');
        const source = [...backend.get(route).values()][0];
        console.log(`unused ${methods} ${route} (${source.file}:${source.line})`);
    }
}

if (process.argv.includes('--strict') && (summary.unmatched || summary.duplicateRoutes)) {
    process.exitCode = 1;
}
