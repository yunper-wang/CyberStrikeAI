/**
 * C2 会话任务列表：查看结果、取消与删除单条任务。
 */
import { Button, Space, Tag } from '@douyinfe/semi-ui';
import { useT } from '../../lib/i18n';
import { useInterval, useResource } from '../../components/hooks';
import { Drawer, DataTable, ErrorBanner } from '../../components/ui';
import * as c2 from '../../components/c2/c2-api';
import { TASK_STATUS_COLOR, TimeText, formatDurationMs } from '../../components/c2/c2-shared';
import { C2TaskDetail, useC2TaskActions } from '../../components/c2/task-ui';

export default function SessionTasks({ session, canDelete, onChanged }) {
    const t = useT();
    const { data, loading, error, reload } = useResource(
        () => c2.listTasks({ session_id: session.id, limit: 100 }),
        [session.id]
    );
    const tasks = Array.isArray(data?.tasks) ? data.tasks : [];
    const { detail, setDetail, cancel, remove } = useC2TaskActions({ reload, onChanged });

    useInterval(() => reload({ silent: true }), 5000);

    const columns = [
        { title: t('c2.tasks.colType', null, '类型'), dataIndex: 'taskType', width: 120 },
        {
            title: t('c2.tasks.colCommand', null, '命令'),
            dataIndex: 'payload',
            render: value => {
                const command = value?.command || value?.path || '';
                return <span className="c2-mono">{command || '—'}</span>;
            }
        },
        {
            title: t('c2.tasks.colStatus', null, '状态'),
            dataIndex: 'status',
            width: 110,
            render: status => <Tag size="small" color={TASK_STATUS_COLOR[status] || 'grey'}>{t(`c2.tasks.${status || 'queued'}`, null, status || '—')}</Tag>
        },
        {
            title: t('c2.tasks.colDuration', null, '耗时'),
            dataIndex: 'durationMs',
            width: 100,
            render: value => formatDurationMs(value)
        },
        { title: t('c2.tasks.colCreated', null, '创建时间'), dataIndex: 'createdAt', width: 140, render: value => <TimeText value={value} /> },
        {
            title: t('c2.tasks.colActions', null, '操作'),
            dataIndex: 'actions',
            width: 200,
            render: (_, task) => (
                <Space spacing={4} wrap>
                    <Button size="small" theme="borderless" onClick={() => setDetail(task)}>{t('c2.tasks.view', null, '查看')}</Button>
                    {['queued', 'sent', 'running'].includes(task.status) && (
                        <Button size="small" theme="borderless" onClick={() => cancel(task)}>{t('c2.tasks.cancelBtn', null, '取消')}</Button>
                    )}
                    <Button size="small" theme="borderless" type="danger" disabled={!canDelete} onClick={() => remove(task)}>
                        {t('c2.tasks.deleteBtn', null, '删除')}
                    </Button>
                </Space>
            )
        }
    ];

    return (
        <div className="c2-session-tasks">
            <ErrorBanner error={error} onRetry={() => reload()} />
            <DataTable
                columns={columns}
                dataSource={tasks}
                rowKey="id"
                loading={loading}
                onRefresh={() => reload()}
                pagination={{ pageSize: 10 }}
                emptyText={t('c2.tasks.emptySession', null, '该会话暂无任务')}
            />

            <Drawer
                visible={Boolean(detail)}
                title={t('c2.tasks.modalTitle', null, '任务详情')}
                width={720}
                onCancel={() => setDetail(null)}
                footer={<Button onClick={() => setDetail(null)}>{t('c2.tasks.close', null, '关闭')}</Button>}
            >
                <C2TaskDetail detail={detail} />
            </Drawer>
        </div>
    );
}
