// Inventory source locations without reading user data or executing application code.
// "candidate" includes constants, protocol values and fallback text, not just visible UI.
import { readFileSync, readdirSync } from 'node:fs';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { Parser } from 'acorn';
import jsx from 'acorn-jsx';

const parser = Parser.extend(jsx());
const src = new URL('../src/', import.meta.url);
const languages = ['zh-CN', 'en-US', 'ru-RU', 'ar-SA'];
const catalogs = languages.map(language =>
    JSON.parse(readFileSync(new URL(`../../static/i18n/${language}.json`, import.meta.url), 'utf8')));
const attributeNames = new Set(['title', 'placeholder', 'aria-label', 'alt', 'description', 'label', 'okText', 'cancelText', 'header']);
const isString = node => node?.type === 'Literal' && typeof node.value === 'string';

function missingLanguages(key) {
    return languages.filter((_, index) => {
        const value = key.split('.').reduce((object, part) => object?.[part], catalogs[index]);
        return typeof value !== 'string' || !value.trim();
    });
}

export function scanSource(source, file) {
    const tree = parser.parse(source, { sourceType: 'module', ecmaVersion: 'latest', locations: true });
    const references = [];
    const chinese = [];
    function visit(node, parent, fallback = false, grandparent) {
        if (!node?.type) return;
        const isLookup = node.type === 'CallExpression' && ['t', 'translate'].includes(node.callee?.name);
        const site = { file, line: node.loc.start.line, column: node.loc.start.column + 1 };
        if (isLookup || (node.type === 'NewExpression' && node.callee?.name === 'YamlError')) {
            const first = node.arguments[0];
            const key = isString(first) ? first.value : null;
            references.push({ ...site, key, lookup: node.callee.name });
        }
        const text = node.type === 'TemplateLiteral'
            ? node.quasis.map(part => part.value.cooked).join('…')
            : (isString(node) || node.type === 'JSXText') ? node.value : '';
        if (/\p{Script=Han}/u.test(text)) {
            const container = parent?.type === 'JSXExpressionContainer' ? grandparent : parent;
            const visible = node.type === 'JSXText' ||
                (container?.type === 'JSXAttribute' && attributeNames.has(container.name.name)) ||
                (parent?.type === 'JSXExpressionContainer' && ['JSXElement', 'JSXFragment'].includes(container?.type));
            const kind = fallback ? 'fallback' : visible ? 'jsx' : 'candidate';
            chinese.push({ ...site, kind, text: text.trim() });
        }
        for (const [field, child] of Object.entries(node)) {
            if (Array.isArray(child)) {
                child.forEach((part, index) => visit(part, node,
                    fallback || (isLookup && field === 'arguments' && index === 2), parent));
            } else if (child?.type) {
                const namedFallback = node.type === 'Property' && node.key.name === 'fallback' && field === 'value';
                visit(child, node, fallback || namedFallback, parent);
            }
        }
    }
    visit(tree);
    return { references, chinese };
}

function* catalogKeys(resource, prefix = '') {
    for (const [name, value] of Object.entries(resource)) {
        if (typeof value === 'string') yield prefix + name;
        else if (value && typeof value === 'object') yield* catalogKeys(value, prefix + name + '.');
    }
}

export function audit() {
    const files = readdirSync(src, { recursive: true }).filter(file => /\.jsx?$/.test(file)).sort();
    const references = [];
    const chinese = [];
    let sourceCorpus = '';
    for (const name of files) {
        const file = name.replaceAll('\\', '/');
        const source = readFileSync(new URL(file, src), 'utf8');
        sourceCorpus += `\n${source}`;
        const scan = scanSource(source, file);
        references.push(...scan.references);
        chinese.push(...scan.chinese);
    }
    const checked = new Map();
    for (const { key } of references) if (key && !checked.has(key)) checked.set(key, missingLanguages(key));
    const missing = Object.fromEntries([...checked].filter(([, absent]) => absent.length));
    // Catalog parity is separate from literal calls. Some keys are used only
    // through a runtime prefix, and some translations belong to older views.
    const catalogUnion = new Set(catalogs.flatMap(catalog => [...catalogKeys(catalog)]));
    const catalogGaps = Object.fromEntries([...catalogUnion].sort()
        .map(key => [key, missingLanguages(key)]).filter(([, absent]) => absent.length));
    const namespaces = [...new Set(catalogs.flatMap(catalog => Object.keys(catalog)))].sort();
    const referencedNamespaces = new Set(
        references
            .filter(reference => reference.key)
            .map(reference => reference.key.split('.')[0])
    );
    const unusedNamespaces = Object.fromEntries(
        namespaces
            .filter(namespace => !referencedNamespaces.has(namespace) && !sourceCorpus.includes(`${namespace}.`))
            .map(namespace => [namespace, Object.keys(catalogs[0][namespace] || {}).length])
    );
    const summary = {
        files: files.length,
        directTranslationKeys: new Set(references.filter(r => r.lookup === 't' && r.key).map(r => r.key)).size,
        allLiteralKeys: checked.size,
        missingKeys: Object.keys(missing).length,
        catalogGaps: Object.keys(catalogGaps).length,
        unusedNamespaces: Object.keys(unusedNamespaces).length,
        dynamicCalls: references.filter(r => !r.key).length,
        directChineseJSX: chinese.filter(r => r.kind === 'jsx').length,
        candidates: chinese.filter(r => r.kind === 'candidate').length,
        chineseFallbacks: chinese.filter(r => r.kind === 'fallback').length
    };
    return { summary, missing, catalogGaps, unusedNamespaces, chinese, references };
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    const result = audit();
    if (process.argv.includes('--json')) {
        console.log(JSON.stringify(result, null, 2));
    } else {
        console.table(result.summary);
        for (const [key, languages] of Object.entries(result.missing)) {
            const ref = result.references.find(item => item.key === key);
            console.log(`src/${ref.file}:${ref.line} missing ${key} (${languages.join(', ')})`);
        }
        for (const [key, languages] of Object.entries(result.catalogGaps)) {
            if (!Object.hasOwn(result.missing, key)) console.log(`catalog only: ${key} (${languages.join(', ')})`);
        }
        for (const [namespace, count] of Object.entries(result.unusedNamespaces)) {
            console.log(`unused namespace: ${namespace} (${count} keys)`);
        }
        for (const row of result.chinese.filter(row => row.kind !== 'fallback')) {
            console.log(`src/${row.file}:${row.line} [${row.kind}] ${row.text.slice(0, 64)}`);
        }
    }
    if (process.argv.includes('--strict') && (result.summary.missingKeys || result.summary.catalogGaps || result.summary.unusedNamespaces || result.summary.directChineseJSX)) {
        process.exitCode = 1;
    }
}
