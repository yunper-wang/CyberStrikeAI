import { useState } from 'react';
import { Tag } from '@douyinfe/semi-ui';
import { confirmAction, toastError, toastSuccess } from '../ui';
import { formatDateTime } from '../../lib/format';
import { useT } from '../../lib/i18n';
import * as c2 from './c2-api';
import { TASK_STATUS_COLOR, formatDurationMs } from './c2-shared';

export function useC2TaskActions({ reload, onChanged }) {
    const t = useT();
    const [detail, setDetail] = useState(null);

    const cancel = async task => {
        try {
            await c2.cancelTask(task.id);
            toastSuccess(t('c2.tasks.toastCancelled', null, '任务已取消'));
            await reload({ silent: true });
            onChanged?.();
        } catch (error) {
            toastError(error);
        }
    };

    const remove = task => confirmAction({
        title: t('c2.tasks.deleteOne', null, '删除任务'),
        content: t('c2.tasks.confirmDeleteOne', null, '确定从服务器删除该任务记录吗？此操作不可恢复。'),
        onOk: async () => {
            try {
                await c2.deleteTasks([task.id]);
                toastSuccess(t('c2.tasks.toastDeleted', null, '已删除 {{n}} 条').replace('{{n}}', '1'));
                await reload({ silent: true });
                onChanged?.();
            } catch (error) {
                toastError(error);
            }
        }
    });

    return { detail, setDetail, cancel, remove };
}

export function C2TaskDetail({ detail }) {
    const t = useT();
    if (!detail) return null;
    return (
        <div className="c2-task-detail">
            <div className="c2-task-detail-meta">
                <span className="c2-mono">{detail.id}</span>
                <Tag size="small" color={TASK_STATUS_COLOR[detail.status] || 'grey'}>{detail.status}</Tag>
                <span className="c2-muted">{formatDateTime(detail.createdAt)}</span>
                <span className="c2-muted">{formatDurationMs(detail.durationMs)}</span>
            </div>
            <div className="c2-field-label">{t('c2.tasks.labelPayload', null, '参数')}</div>
            <pre className="c2-pre">{JSON.stringify(detail.payload || {}, null, 2)}</pre>
            {detail.resultText && (
                <>
                    <div className="c2-field-label">{t('c2.tasks.labelResult', null, '输出')}</div>
                    <pre className="c2-pre">{detail.resultText}</pre>
                </>
            )}
            {detail.error && (
                <>
                    <div className="c2-field-label">{t('c2.tasks.labelError', null, '错误')}</div>
                    <pre className="c2-pre c2-pre-error">{detail.error}</pre>
                </>
            )}
        </div>
    );
}
