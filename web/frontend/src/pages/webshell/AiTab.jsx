/**
 * WebShell AI 会话：只展示绑定关系，消息统一在 Chat 工作台查看，避免重复实现聊天渲染。
 */
import { useCallback, useEffect, useState } from 'react';
import { useNavigate } from 'react-router-dom';
import { Button, Empty, Spin, Typography } from '@douyinfe/semi-ui';
import { IconRefresh } from '@douyinfe/semi-icons';
import { useT } from '../../lib/i18n';
import { ErrorBanner } from '../../components/ui';
import { formatDateTime } from '../../lib/format';
import { listAiConversations } from './api';

const { Text } = Typography;

export default function AiTab({ connection }) {
    const t = useT();
    const navigate = useNavigate();
    const [conversations, setConversations] = useState([]);
    const [activeId, setActiveId] = useState('');
    const [loading, setLoading] = useState(false);
    const [error, setError] = useState(null);

    const load = useCallback(async () => {
        if (!connection?.id) return;
        setLoading(true);
        setError(null);
        try {
            const list = await listAiConversations(connection.id);
            const items = Array.isArray(list) ? list : [];
            setConversations(items);
            setActiveId(current => (items.some(item => item.id === current) ? current : (items[0]?.id || '')));
        } catch (err) {
            setError(err);
        } finally {
            setLoading(false);
        }
    }, [connection?.id]);

    useEffect(() => { load(); }, [load]);

    const active = conversations.find(item => item.id === activeId) || null;

    return (
        <div className="webshell-ai">
            <div className="webshell-ai-sidebar">
                <div className="webshell-ai-sidebar-head">
                    <Text strong>{t('webshell.aiPreviousConversation', null, '之前的对话')}</Text>
                    <Button size="small" theme="borderless" icon={<IconRefresh />} onClick={load} loading={loading} />
                </div>
                {conversations.length === 0 ? (
                    <Empty title={t('webshell.aiNoConversation', null, '暂无 AI 会话')} description={null} style={{ padding: 24 }} />
                ) : (
                    <ul className="webshell-ai-list">
                        {conversations.map(item => (
                            <li key={item.id}>
                                <button
                                    type="button"
                                    className={`webshell-ai-item ${item.id === activeId ? 'is-active' : ''}`}
                                    onClick={() => setActiveId(item.id)}
                                >
                                    <span className="webshell-ai-title">{item.title || item.id}</span>
                                    <span className="webshell-ai-time">{formatDateTime(item.updatedAt)}</span>
                                </button>
                            </li>
                        ))}
                    </ul>
                )}
            </div>
            <div className="webshell-ai-main">
                <ErrorBanner error={error} onRetry={load} />
                {loading && <div className="webshell-ai-loading"><Spin /></div>}
                {!loading && !active && (
                    <Empty title={t('webshell.aiNoMessage', null, '暂无对话消息')} description={null} style={{ padding: 48 }} />
                )}
                {!loading && active && (
                    <div className="webshell-ai-message">
                        <Text strong>{active.title || active.id}</Text>
                        <Text type="tertiary">{formatDateTime(active.updatedAt)}</Text>
                        <Text type="secondary">
                            {t('webshell.aiUnifiedHint', null, '消息记录统一在 Chat 工作台查看，这里只保留会话绑定关系。')}
                        </Text>
                        <Button
                            theme="solid"
                            type="primary"
                            onClick={() => navigate(`/chat?conversation=${encodeURIComponent(active.id)}`)}
                        >
                            {t('webshell.aiOpenInChat', null, '在 Chat 中打开')}
                        </Button>
                    </div>
                )}
            </div>
        </div>
    );
}
