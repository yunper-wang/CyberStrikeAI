import { formatDateTime } from '../../lib/format';
import { api } from '../../lib/http';
import { saveMarkdownFile } from '../../lib/save-markdown';
import { normalizeLegacyEventType, normalizeLegacyEventValue } from './stream';

const ROLE_LABELS = { user: 'User', assistant: 'Assistant', system: 'System' };

function formatMarkdown(conversation, includeToolDetails, locale) {
    // Older histories contain an internal continuation prompt, already represented in the timeline.
    const messages = (conversation.messages || []).filter(message =>
        !(message.role === 'user' && message.content?.trimStart().startsWith('【用户补充 / 中断后继续】'))
    );
    const lines = [
        `# ${conversation.title?.trim() || 'Untitled Conversation'}`, '',
        `- Conversation ID: \`${conversation.id}\``
    ];
    if (conversation.createdAt) lines.push(`- Created At: ${formatDateTime(conversation.createdAt, locale)}`);
    if (conversation.updatedAt) lines.push(`- Updated At: ${formatDateTime(conversation.updatedAt, locale)}`);
    lines.push(`- Message Count: ${messages.length}`, '', '---', '');
    if (!messages.length) lines.push('_No messages in this conversation._', '');

    for (const [index, message] of messages.entries()) {
        const role = ROLE_LABELS[message.role] || message.role || 'Unknown';
        const time = message.createdAt ? ` (${formatDateTime(message.createdAt, locale)})` : '';
        lines.push(`## ${index + 1}. ${role}${time}`, '', message.content || '_[Empty message]_', '');

        if (message.processDetails?.length) {
            lines.push('### Process Details', '');
            for (const detail of message.processDetails) {
                const type = normalizeLegacyEventType(detail.eventType || 'event');
                const date = detail.createdAt || detail.timestamp;
                const when = date ? ` ${formatDateTime(date, locale)}` : '';
                const description = detail.message ? `: ${detail.message}` : '';
                lines.push(`- \`${type}\`${when}${description}`);
                if (includeToolDetails && detail.data && (type === 'tool_call' || type === 'tool_result')) {
                    lines.push('', '```json', JSON.stringify(normalizeLegacyEventValue(detail.data), null, 2), '```', '');
                }
            }
            lines.push('');
        }
        if (message.mcpExecutionIds?.length) lines.push(`- MCP Execution IDs: ${message.mcpExecutionIds.join(', ')}`, '');
        lines.push('---', '');
    }
    return lines.join('\n');
}

export async function downloadConversationMarkdown(id, includeToolDetails, locale) {
    // Both legacy formats include event messages. The on-screen summary can omit or truncate them.
    const conversation = await api.get(`/conversations/${encodeURIComponent(id)}`, { include_process_details: 1 }, { timeout: 120000 });
    if (conversation?.id !== id) throw new Error();
    const title = conversation.title?.trim().replace(/[\\/:*?"<>|\s]/g, '_').slice(0, 60) || 'conversation';
    const filename = `${title}_${id.slice(0, 8)}_${includeToolDetails ? 'full' : 'summary'}.md`;
    saveMarkdownFile(filename, formatMarkdown(conversation, includeToolDetails, locale));
}
