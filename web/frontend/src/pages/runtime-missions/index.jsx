import { useMemo, useState } from 'react';
import { Button, Input, InputNumber, Space, Spin, Tag, TextArea, Typography } from '@douyinfe/semi-ui';
import { IconPlus, IconRefresh } from '@douyinfe/semi-icons';
import { api } from '../../lib/http';
import { formatDateTime } from '../../lib/format';
import { useAuth } from '../../lib/auth';
import { useT } from '../../lib/i18n';
import { useResource } from '../../components/hooks';
import {
    DataTable, Drawer, ErrorBanner, KeyValueList, MarkdownView, PageHeader, SectionCard,
    StatusTag, toastError, toastSuccess
} from '../../components/ui';
import './page.css';

const { Text } = Typography;

const EMPTY_FORM = {
    missionId: '',
    objective: '',
    criteria: '',
    maxTurns: 12,
    maxRepairRounds: 2,
    maxReviewAttempts: 2
};

function missionStatusColor(status) {
    return status === 'verified' ? 'green' : status === 'needs_attention' ? 'red' : 'blue';
}

function verdictColor(status) {
    return status === 'met' ? 'green' : status === 'unmet' ? 'red' : 'amber';
}

function checkpointVerdicts(checkpoint) {
    return checkpoint?.finalReview?.verdicts
        || checkpoint?.iterations?.at(-1)?.review?.verdicts
        || [];
}

function checkpointResponse(checkpoint) {
    return checkpoint?.finalReview?.response
        || checkpoint?.pendingWorker?.response
        || checkpoint?.iterations?.at(-1)?.worker?.response
        || '';
}

export default function RuntimeMissionsPage() {
    const t = useT();
    const { hasPermission } = useAuth();
    const canCreate = hasPermission('agent:execute');
    const [createOpen, setCreateOpen] = useState(false);
    const [form, setForm] = useState(EMPTY_FORM);
    const [formError, setFormError] = useState(null);
    const [submitting, setSubmitting] = useState(false);
    const [selectedId, setSelectedId] = useState('');
    const [detail, setDetail] = useState(null);
    const [evidence, setEvidence] = useState([]);
    const [detailLoading, setDetailLoading] = useState(false);
    const [detailError, setDetailError] = useState(null);

    const missionsResource = useResource(() => api.get('/runtime/missions', { limit: 100 }), []);
    const missions = useMemo(() => {
        const data = missionsResource.data;
        return Array.isArray(data?.missions) ? data.missions : [];
    }, [missionsResource.data]);

    const statusLabel = status => ({
        running: t('runtimeMissions.statusRunning', null, '执行中'),
        verified: t('runtimeMissions.statusVerified', null, '已验收'),
        needs_attention: t('runtimeMissions.statusNeedsAttention', null, '需处理')
    }[status] || status || '—');

    const verdictLabel = status => ({
        met: t('runtimeMissions.verdictMet', null, '已满足'),
        unmet: t('runtimeMissions.verdictUnmet', null, '未满足'),
        unresolved: t('runtimeMissions.verdictUnresolved', null, '待确认')
    }[status] || status || '—');

    const openDetail = async missionId => {
        setSelectedId(missionId);
        setDetail(null);
        setEvidence([]);
        setDetailError(null);
        setDetailLoading(true);
        try {
            const [missionPayload, evidencePayload] = await Promise.all([
                api.get(`/runtime/missions/${encodeURIComponent(missionId)}`),
                api.get('/runtime/evidence', { missionId, limit: 500 })
            ]);
            setDetail(missionPayload?.mission || null);
            setEvidence(Array.isArray(evidencePayload?.evidence) ? evidencePayload.evidence : []);
        } catch (error) {
            setDetailError(error);
        } finally {
            setDetailLoading(false);
        }
    };

    const closeCreate = () => {
        if (submitting) return;
        setCreateOpen(false);
        setFormError(null);
    };

    const submitCreate = async () => {
        const objective = form.objective.trim();
        const criteria = form.criteria.split(/\r?\n/).map(item => item.trim()).filter(Boolean);
        if (!objective || !criteria.length) {
            setFormError(t('runtimeMissions.required', null, '请填写任务目标和至少一条验收标准'));
            return;
        }
        setSubmitting(true);
        setFormError(null);
        try {
            const payload = {
                objective,
                criteria,
                maxTurns: Number(form.maxTurns) || 12,
                maxRepairRounds: Number(form.maxRepairRounds) || 0,
                maxReviewAttempts: Number(form.maxReviewAttempts) || 2
            };
            if (form.missionId.trim()) payload.missionId = form.missionId.trim();
            const result = await api.post('/runtime/missions', payload);
            const missionId = result?.mission?.missionId;
            toastSuccess(t('runtimeMissions.submitSuccess', null, '任务已提交并完成验收'));
            setCreateOpen(false);
            setForm(EMPTY_FORM);
            await missionsResource.reload();
            if (missionId) await openDetail(missionId);
        } catch (error) {
            toastError(error, t('runtimeMissions.submitFailed', null, '任务提交失败'));
        } finally {
            setSubmitting(false);
        }
    };

    const columns = [
        {
            title: t('runtimeMissions.colMission', null, 'Mission ID'),
            dataIndex: 'missionId',
            width: 210,
            render: (_, checkpoint) => (
                <Button theme="borderless" onClick={() => openDetail(checkpoint.contract?.missionId)}>
                    {checkpoint.contract?.missionId || '—'}
                </Button>
            )
        },
        {
            title: t('runtimeMissions.colObjective', null, '任务目标'),
            dataIndex: 'objective',
            render: (_, checkpoint) => (
                <Text ellipsis={{ showTooltip: true }} style={{ maxWidth: 460 }}>
                    {checkpoint.contract?.objective || '—'}
                </Text>
            )
        },
        {
            title: t('runtimeMissions.colStatus', null, '验收状态'),
            dataIndex: 'status',
            width: 120,
            render: value => (
                <StatusTag status={value} label={statusLabel(value)} />
            )
        },
        {
            title: t('runtimeMissions.colCriteria', null, '验收标准'),
            width: 110,
            render: (_, checkpoint) => checkpoint.contract?.criteria?.length || 0
        },
        {
            title: t('runtimeMissions.colUpdated', null, '更新时间'),
            dataIndex: 'updatedAtMs',
            width: 180,
            render: value => value ? formatDateTime(new Date(value)) : '—'
        },
        {
            title: t('common.actions', null, '操作'),
            width: 110,
            render: (_, checkpoint) => (
                <Button size="small" onClick={() => openDetail(checkpoint.contract?.missionId)}>
                    {t('runtimeMissions.viewDetails', null, '查看详情')}
                </Button>
            )
        }
    ];

    const evidenceColumns = [
        {
            title: t('runtimeMissions.evidenceTool', null, '工具'),
            dataIndex: 'tool_name',
            width: 130
        },
        {
            title: t('runtimeMissions.evidenceResult', null, '结果'),
            dataIndex: 'content',
            render: (value, record) => (
                <Space vertical spacing={4} align="start">
                    <Space spacing={6}>
                        <Tag size="small" color={record.is_error ? 'red' : 'green'}>
                            {record.is_error
                                ? t('runtimeMissions.evidenceError', null, '失败')
                                : t('runtimeMissions.evidenceOk', null, '成功')}
                        </Tag>
                        {record.truncated && (
                            <Tag size="small" color="amber">
                                {t('runtimeMissions.evidenceTruncated', null, '已截断')}
                            </Tag>
                        )}
                    </Space>
                    <Text ellipsis={{ showTooltip: true }} style={{ maxWidth: 420 }}>
                        {value || '—'}
                    </Text>
                </Space>
            )
        },
        {
            title: t('runtimeMissions.evidenceExecution', null, '执行 ID'),
            dataIndex: 'execution_id',
            width: 190,
            render: value => <Text copyable={Boolean(value)}>{value || '—'}</Text>
        },
        {
            title: t('runtimeMissions.evidenceTime', null, '时间'),
            dataIndex: 'created_at_ms',
            width: 180,
            render: value => value ? formatDateTime(new Date(value)) : '—'
        }
    ];

    const verdicts = checkpointVerdicts(detail);
    const workerResponse = checkpointResponse(detail);

    return (
        <div>
            <PageHeader
                title={t('runtimeMissions.title', null, '任务验收')}
                description={t('runtimeMissions.description', null, '查看验收 Mission 的持久化 checkpoint、独立复核结论与真实工具证据。')}
                extra={(
                    <Space>
                        <Button icon={<IconRefresh />} loading={missionsResource.loading} onClick={() => missionsResource.reload()}>
                            {t('common.refresh', null, '刷新')}
                        </Button>
                        {canCreate && (
                            <Button
                                theme="solid"
                                type="primary"
                                icon={<IconPlus />}
                                onClick={() => {
                                    setForm(EMPTY_FORM);
                                    setFormError(null);
                                    setCreateOpen(true);
                                }}
                            >
                                {t('runtimeMissions.create', null, '新建任务')}
                            </Button>
                        )}
                    </Space>
                )}
            />

            <SectionCard title={t('runtimeMissions.listTitle', null, 'Mission 列表')}>
                <ErrorBanner error={missionsResource.error} onRetry={() => missionsResource.reload()} />
                <DataTable
                    columns={columns}
                    dataSource={missions}
                    rowKey={checkpoint => checkpoint.contract?.missionId || `${checkpoint.updatedAtMs}`}
                    loading={missionsResource.loading}
                    pagination={{ pageSize: 20 }}
                    emptyText={t('runtimeMissions.empty', null, '暂无 Mission')}
                />
            </SectionCard>

            <Drawer
                title={t('runtimeMissions.createTitle', null, '新建验收任务')}
                visible={createOpen}
                onCancel={closeCreate}
                width={620}
                maskClosable={false}
                footer={(
                    <Space>
                        <Button onClick={closeCreate} disabled={submitting}>{t('common.cancel', null, '取消')}</Button>
                        <Button theme="solid" type="primary" loading={submitting} onClick={submitCreate}>
                            {t('runtimeMissions.submit', null, '提交任务')}
                        </Button>
                    </Space>
                )}
            >
                <div className="runtime-mission-form">
                    <ErrorBanner error={formError} />
                    <label>
                        <span>{t('runtimeMissions.missionId', null, 'Mission ID（可选）')}</span>
                        <Input
                            value={form.missionId}
                            onChange={value => setForm(current => ({ ...current, missionId: value }))}
                            placeholder={t('runtimeMissions.missionIdPlaceholder', null, '留空将自动生成')}
                        />
                    </label>
                    <label>
                        <span>{t('runtimeMissions.objective', null, '任务目标')}</span>
                        <TextArea
                            value={form.objective}
                            onChange={value => setForm(current => ({ ...current, objective: value }))}
                            placeholder={t('runtimeMissions.objectivePlaceholder', null, '描述需要完成并验证的任务')}
                            autosize={{ minRows: 3, maxRows: 8 }}
                        />
                    </label>
                    <label>
                        <span>{t('runtimeMissions.criteria', null, '验收标准（每行一条）')}</span>
                        <TextArea
                            value={form.criteria}
                            onChange={value => setForm(current => ({ ...current, criteria: value }))}
                            placeholder={t('runtimeMissions.criteriaPlaceholder', null, '每条标准必须由真实工具证据证明')}
                            autosize={{ minRows: 4, maxRows: 10 }}
                        />
                    </label>
                    <div className="runtime-mission-number-grid">
                        <label>
                            <span>{t('runtimeMissions.maxTurns', null, '最大轮次')}</span>
                            <InputNumber
                                value={form.maxTurns}
                                min={1}
                                max={100}
                                onChange={value => setForm(current => ({ ...current, maxTurns: value || 1 }))}
                            />
                        </label>
                        <label>
                            <span>{t('runtimeMissions.maxRepairRounds', null, '返工轮次')}</span>
                            <InputNumber
                                value={form.maxRepairRounds}
                                min={0}
                                max={10}
                                onChange={value => setForm(current => ({ ...current, maxRepairRounds: value || 0 }))}
                            />
                        </label>
                        <label>
                            <span>{t('runtimeMissions.maxReviewAttempts', null, '复核次数')}</span>
                            <InputNumber
                                value={form.maxReviewAttempts}
                                min={1}
                                max={10}
                                onChange={value => setForm(current => ({ ...current, maxReviewAttempts: value || 1 }))}
                            />
                        </label>
                    </div>
                </div>
            </Drawer>

            <Drawer
                title={t('runtimeMissions.detailTitle', null, 'Mission 详情')}
                visible={Boolean(selectedId)}
                onCancel={() => setSelectedId('')}
                width={860}
            >
                <Spin spinning={detailLoading}>
                    <div className="runtime-mission-detail">
                        <ErrorBanner error={detailError} onRetry={() => openDetail(selectedId)} />
                        {detail && (
                            <>
                                <SectionCard title={t('runtimeMissions.checkpoint', null, 'Checkpoint')}>
                                    <KeyValueList
                                        items={[
                                            { label: 'Mission ID', value: detail.contract?.missionId || selectedId },
                                            {
                                                label: t('runtimeMissions.colStatus', null, '验收状态'),
                                                value: (
                                                    <Tag color={missionStatusColor(detail.status)}>
                                                        {statusLabel(detail.status)}
                                                    </Tag>
                                                )
                                            },
                                            { label: t('runtimeMissions.colObjective', null, '任务目标'), value: detail.contract?.objective || '—' },
                                            {
                                                label: t('runtimeMissions.colUpdated', null, '更新时间'),
                                                value: detail.updatedAtMs ? formatDateTime(new Date(detail.updatedAtMs)) : '—'
                                            }
                                        ]}
                                    />
                                </SectionCard>

                                {workerResponse && (
                                    <SectionCard title={t('runtimeMissions.workerResponse', null, '执行结果')}>
                                        <MarkdownView content={workerResponse} />
                                    </SectionCard>
                                )}

                                <SectionCard title={t('runtimeMissions.verdicts', null, '验收结论')}>
                                    {verdicts.length ? (
                                        <div className="runtime-mission-verdicts">
                                            {verdicts.map(verdict => (
                                                <div className="runtime-mission-verdict" key={verdict.criterionId}>
                                                    <Space>
                                                        <Tag color={verdictColor(verdict.status)}>
                                                            {verdictLabel(verdict.status)}
                                                        </Tag>
                                                        <Text strong>{verdict.criterionId}</Text>
                                                    </Space>
                                                    <Text>{verdict.reason || '—'}</Text>
                                                    {Array.isArray(verdict.evidenceIds) && verdict.evidenceIds.length > 0 && (
                                                        <Space wrap spacing={4}>
                                                            {verdict.evidenceIds.map(id => (
                                                                <Tag key={id} size="small" color="grey">{id}</Tag>
                                                            ))}
                                                        </Space>
                                                    )}
                                                </div>
                                            ))}
                                        </div>
                                    ) : (
                                        <Text type="tertiary">{t('runtimeMissions.noVerdicts', null, '暂无验收结论')}</Text>
                                    )}
                                </SectionCard>

                                <SectionCard title={t('runtimeMissions.evidence', null, '真实工具证据')}>
                                    <DataTable
                                        columns={evidenceColumns}
                                        dataSource={evidence}
                                        rowKey={record => record.id}
                                        pagination={{ pageSize: 10 }}
                                        emptyText={t('runtimeMissions.noEvidence', null, '暂无工具证据')}
                                    />
                                </SectionCard>
                            </>
                        )}
                    </div>
                </Spin>
            </Drawer>
        </div>
    );
}
