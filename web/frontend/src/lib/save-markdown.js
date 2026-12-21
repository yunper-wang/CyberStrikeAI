import { downloadTextFile } from './table-files.js';

export function saveMarkdownFile(filename, content) {
    downloadTextFile(filename, content, 'text/markdown;charset=utf-8');
    return filename;
}
