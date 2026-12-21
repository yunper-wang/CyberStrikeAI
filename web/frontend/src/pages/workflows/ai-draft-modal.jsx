/** 自然语言生成可执行渗透工作流草稿弹窗。 */
import { useEffect, useState } from 'react';
import { Banner, Button, Checkbox, Space, Tag, TextArea, Typography } from '@douyinfe/semi-ui';
import { api } from '../../lib/http';
import { useAuth } from '../../lib/auth';
import { useT } from '../../lib/i18n';
import { Drawer, toastError, toastWarning } from '../../components/ui';
import RecordGraph from '../../components/graph/RecordGraph';
import { errText } from './helpers';

const { Text } = Typography;

const PROGRESS_STEPS = ['understand', 'match', 'draft', 'audit'];

let cachedTools = null;

async function fetchAvailableTools(canReadTools) {
    if (!canReadTools) return [];
    if (cachedTools) return cachedTools;
    const collected = [];
    const seen = new Set();
    let page = 1;
    let totalPages = 1;
    try {
        while (page <= totalPages && page <= 20) {
            const data = await api.get('/config/tools', { page, page_size: 100 });
            totalPages = Number(data?.total_pages) || 1;
            for (const tool of data?.tools || []) {
                if (!tool?.name) continue;
                const key = tool.is_external && tool.external_mcp ? `${tool.external_mcp}::${tool.name}` : tool.name;
                if (seen.has(key)) continue;
                seen.add(key);
                collected.push({ key, name: tool.name, enabled: tool.enabled !== false });
            }
            page += 1;
        }
        cachedTools = collected;
    } catch (error) {
        return collected;
    }
    return collected;
}

export default function WorkflowAiModal({ visible, onCancel, onApply }) {
    const t = useT();
    const { hasPermission } = useAuth();
    const canReadTools = hasPermission('mcp:read') || hasPermission('config:read');

    const [prompt, setPrompt] = useState('');
    const [includeObjective, setIncludeObjective] = useState(true);
    const [allowSchedule, setAllowSchedule] = useState(false);
    const [allowHighRisk, setAllowHighRisk] = useState(false);
    const [allowFallback, setAllowFallback] = useState(true);
    const [generating, setGenerating] = useState(false);
    const [activeStep, setActiveStep] = useState('');
    const [result, setResult] = useState(null);

    useEffect(() => {
        if (!visible) {
            setGenerating(false);
            setActiveStep('');
        }
    }, [visible]);

    const examples = [
        {
            key: 'domainMonitor',
            label: t('workflows.ai.exampleDomain', null, '域名监控'),
            text: t('workflows.ai.examples.domainMonitor', null, '持续监控一个域名的子域名、证书和暴露页面，发现新增资产后生成报告')
        },
        {
            key: 'pentestChain',
            label: t('workflows.ai.examplePentest', null, '渗透工作流'),
            text: t('workflows.ai.examples.pentestChain', null, '对目标资产执行子域名发现、端口扫描、目录探测与漏洞扫描，发现高危漏洞时提交人工审批并输出渗透测试报告')
        },
        {
            key: 'reportReview',
            label: t('workflows.ai.exampleReport', null, '报告审批'),
            text: t('workflows.ai.examples.reportReview', null, '每天收集威胁情报，生成报告后交给安全负责人审批')
        },
        {
            key: 'assetTriage',
            label: t('workflows.ai.exampleTriage', null, '资产研判'),
            text: t('workflows.ai.examples.assetTriage', null, '从扫描结果中提取高风险资产，去重后输出处置建议')
        }
    ];

    const generate = async () => {
        const text = prompt.trim();
        if (!text) {
            toastWarning(t('workflows.ai.promptRequired', null, '请先描述工作流需求。'));
            return;
        }
        setGenerating(true);
        setResult(null);
        setActiveStep('understand');
        try {
            setActiveStep('match');
            const availableTools = await fetchAvailableTools(canReadTools);
            setActiveStep('draft');
            const response = await api.post('/workflows/generate-draft', {
                prompt: text,
                options: {
                    include_objective: Boolean(includeObjective),
                    allow_schedule: Boolean(allowSchedule),
                    allow_high_risk: Boolean(allowHighRisk),
                    allow_fallback: Boolean(allowFallback)
                },
                available_tools: availableTools
            }, { timeout: 100000 });
            setActiveStep('audit');
            const draft = response?.result || response;
            if (!draft?.graph) {
                throw new Error(t('workflows.ai.generateFailed', null, '生成失败'));
            }
            setResult(draft);
            setActiveStep('done');
            if (Array.isArray(draft.audit?.validation) && draft.audit.validation.length > 0) {
                toastWarning(t('workflows.ai.generatedWithIssues', null, '草稿仍有校验问题，请调整需求后重试。'));
            }
        } catch (error) {
            setActiveStep('');
            toastError(errText(error, t('workflows.ai.generateFailed', null, '生成失败')));
        } finally {
            setGenerating(false);
        }
    };

    const validationErrors = result?.audit?.validation || [];
    const savable = Boolean(result?.graph) && result?.audit?.savable !== false && validationErrors.length === 0;
    const nodes = result?.graph?.nodes || [];
    const edges = result?.graph?.edges || [];
    const capabilities = (result?.capabilities || []).map(cap => {
        if (!cap) return '';
        if (cap.tool_name) return `${cap.label} → ${cap.tool_name}`;
        if (Array.isArray(cap.tool_candidates) && cap.tool_candidates.length) {
            const label = cap.label || '';
            const candidates = cap.tool_candidates.join(', ');
            return t('workflows.ai.toolCandidates', { label, candidates }, `${cap.label}（候选：${candidates}）`);
        }
        return cap.label || '';
    }).filter(Boolean);
    const missingFields = result?.audit?.missing_fields || [];
    const assumptions = result?.audit?.assumptions || [];
    const riskWarnings = result?.audit?.risk_warnings || [];
    const highRisk = Boolean(result?.audit?.high_risk || riskWarnings.length);
    const generatorLabel = result?.generator === 'llm'
        ? t('workflows.ai.generatorLLM', null, '大模型生成')
        : (result?.fallback_reason
            ? t('workflows.ai.generatorFallback', null, '确定性兜底')
            : t('workflows.ai.generatorServer', null, '服务端草稿生成器'));

    return (
        <Drawer
            visible={visible}
            title={t('workflows.ai.title', null, '用自然语言创建工作流')}
            onCancel={onCancel}
            width={780}
            footer={(
                <Space>
                    <Button onClick={onCancel}>{t('common.cancel', null, '取消')}</Button>
                    <Button
                        disabled={!savable || generating}
                        onClick={() => result && onApply?.(result)}
                    >
                        {t('workflows.ai.apply', null, '渲染到画布')}
                    </Button>
                    <Button type="primary" loading={generating} onClick={generate}>
                        {generating ? t('workflows.ai.generating', null, '正在生成…') : t('workflows.ai.generate', null, '生成草稿')}
                    </Button>
                </Space>
            )}
        >
            <div className="workflow-ai-stack">
                <Text type="tertiary" size="small">
                    {t('workflows.ai.subtitle', null, 'AI 会生成可编辑草稿，不会自动保存或运行。')}
                </Text>

                <div className="workflow-form-field">
                    <Text strong size="small">{t('workflows.ai.promptLabel', null, '工作流需求')}</Text>
                    <TextArea
                        aria-label={t('workflows.ai.promptLabel', null, '工作流需求')}
                        rows={4}
                        value={prompt}
                        disabled={generating}
                        placeholder={t('workflows.ai.promptPlaceholder', null, '例如：持续监控一个域名的子域名、证书和暴露页面，发现新增资产后生成报告')}
                        onChange={setPrompt}
                    />
                </div>

                <Space wrap>
                    <Text type="tertiary" size="small">{t('workflows.ai.examplesLabel', null, '示例需求')}：</Text>
                    {examples.map(item => (
                        <Button key={item.key} size="small" disabled={generating} onClick={() => setPrompt(item.text)}>
                            {item.label}
                        </Button>
                    ))}
                </Space>

                <div className="workflow-ai-options">
                    <Checkbox checked={includeObjective} disabled={generating} onChange={e => setIncludeObjective(e.target.checked)}>
                        {t('workflows.ai.includeObjective', null, '同时生成 objective 配置')}
                    </Checkbox>
                    <Checkbox checked={allowSchedule} disabled={generating} onChange={e => setAllowSchedule(e.target.checked)}>
                        {t('workflows.ai.allowSchedule', null, '允许生成定时触发建议')}
                    </Checkbox>
                    <Checkbox checked={allowHighRisk} disabled={generating} onChange={e => setAllowHighRisk(e.target.checked)}>
                        {t('workflows.ai.allowHighRisk', null, '允许包含高风险节点草稿')}
                    </Checkbox>
                    <Checkbox checked={allowFallback} disabled={generating} onChange={e => setAllowFallback(e.target.checked)}>
                        {t('workflows.ai.allowFallback', null, 'AI 失败时允许确定性兜底')}
                    </Checkbox>
                </div>

                {activeStep ? (
                    <Space wrap>
                        {PROGRESS_STEPS.map((step, index) => {
                            const activeIdx = PROGRESS_STEPS.indexOf(activeStep);
                            const done = activeStep === 'done' || (activeIdx >= 0 && index < activeIdx);
                            const current = activeStep === step;
                            return (
                                <Tag key={step} size="small" color={done ? 'green' : (current ? 'blue' : 'grey')}>
                                    {done ? '✓ ' : `${index + 1}. `}
                                    {t(`workflows.ai.steps.${step}`, null, step)}
                                </Tag>
                            );
                        })}
                    </Space>
                ) : null}

                {result ? (
                    <div className="workflow-ai-result-box">
                        {result.fallback_reason ? (
                            <Banner
                                type="warning"
                                bordered
                                closeIcon={null}
                                description={t('workflows.ai.serverFallbackNotice', { reason: result.fallback_reason }, `大模型生成不可用：${result.fallback_reason}`)}
                            />
                        ) : null}

                        <Space wrap>
                            <Tag size="small" color="blue">{generatorLabel}</Tag>
                            <Tag size="small" color="cyan">
                                {t('workflows.ai.resultNodes', null, '节点')}：{result.stats?.nodes ?? nodes.length}
                            </Tag>
                            <Tag size="small" color="cyan">
                                {t('workflows.ai.resultEdges', null, '连线')}：{result.stats?.edges ?? edges.length}
                            </Tag>
                            <Tag size="small" color={highRisk ? 'orange' : 'green'}>
                                {t('workflows.ai.resultRisk', null, '风险')}：{highRisk ? t('workflows.ai.riskHigh', null, '高') : t('workflows.ai.riskLow', null, '低')}
                            </Tag>
                            <Tag size="small" color={savable ? 'green' : 'red'}>
                                {t('workflows.ai.resultSaveState', null, '可保存')}：{savable ? t('workflows.ai.yes', null, '是') : t('workflows.ai.no', null, '否')}
                            </Tag>
                        </Space>

                        {nodes.length > 0 ? <RecordGraph nodes={nodes} edges={edges} /> : null}

                        {capabilities.length > 0 ? (
                            <div className="workflow-ai-section">
                                <Text strong size="small">{t('workflows.ai.capabilityTrace', null, '能力工具链')}</Text>
                                <ul className="workflow-link-list">
                                    {capabilities.map((item, idx) => <li key={idx}>{item}</li>)}
                                </ul>
                            </div>
                        ) : null}

                        {missingFields.length > 0 ? (
                            <div className="workflow-ai-section">
                                <Text strong size="small" type="warning">{t('workflows.ai.missingFields', null, '缺失配置')}</Text>
                                <ul className="workflow-link-list">
                                    {missingFields.map((item, idx) => <li key={idx}>{item}</li>)}
                                </ul>
                            </div>
                        ) : null}

                        {assumptions.length > 0 ? (
                            <div className="workflow-ai-section">
                                <Text strong size="small">{t('workflows.ai.assumptions', null, '生成假设')}</Text>
                                <ul className="workflow-link-list">
                                    {assumptions.map((item, idx) => <li key={idx}>{item}</li>)}
                                </ul>
                            </div>
                        ) : null}

                        {riskWarnings.length > 0 ? (
                            <Banner
                                type="warning"
                                bordered
                                closeIcon={null}
                                description={riskWarnings.join('；')}
                            />
                        ) : null}

                        {validationErrors.length > 0 ? (
                            <Banner
                                type="danger"
                                bordered
                                closeIcon={null}
                                description={validationErrors.join('；')}
                            />
                        ) : null}
                    </div>
                ) : null}
            </div>
        </Drawer>
    );
}
