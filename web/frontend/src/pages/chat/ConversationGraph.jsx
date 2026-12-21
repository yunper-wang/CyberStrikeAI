import { useState } from 'react';
import { Button, SideSheet, Space, Spin } from '@douyinfe/semi-ui';
import { useResource } from '../../components/hooks';
import { ErrorBanner, toastError, toastSuccess } from '../../components/ui';
import { useAuth } from '../../lib/auth';
import { useT } from '../../lib/i18n';
import { api } from '../../lib/http';
import RecordGraph from '../../components/graph/RecordGraph';

export default function ConversationGraph({ item, onClose }) {
    const t = useT();
    const { hasPermission } = useAuth();
    const canRegenerate = hasPermission('attackchain:write');
    const [regenerating, setRegenerating] = useState(false);
    const { data, setData, error, loading, reload } = useResource(
        () => api.get('/attack-chain/' + encodeURIComponent(item.id), undefined, { timeout: 310000 }), [item.id]);

    const regenerate = async () => {
        setRegenerating(true);
        try {
            const fresh = await api.post('/attack-chain/' + encodeURIComponent(item.id) + '/regenerate', undefined, { timeout: 310000 });
            setData(fresh);
            toastSuccess(t('attackChain.regenerated', null, '攻击链已重新生成'));
        } catch (err) {
            toastError(err);
        } finally {
            setRegenerating(false);
        }
    };

    return (
        <SideSheet visible width="min(900px, 95vw)" onCancel={onClose} title={t('contextMenu.viewAttackChain') + ' · ' + item.title}>
            <ErrorBanner error={error} onRetry={reload} />
            {canRegenerate && (
                <Space style={{ marginBottom: 10 }}>
                    <Button size="small" loading={regenerating} disabled={loading} onClick={regenerate}>
                        {t('attackChain.regenerate', null, '重新生成攻击链')}
                    </Button>
                </Space>
            )}
            {loading && <Spin />}
            {data && <RecordGraph nodes={data.nodes || []} edges={data.edges || []} filename={'conversation-' + item.id} />}
        </SideSheet>
    );
}
