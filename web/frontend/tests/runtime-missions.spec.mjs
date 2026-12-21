import { test, expect, ready } from './fixtures.mjs';

const MISSION_ID = 'fixture-mission';
const CHECKPOINT = {
    version: 1,
    updatedAtMs: 1_798_000_000_000,
    status: 'verified',
    contract: {
        missionId: MISSION_ID,
        objective: '验证 localhost 示例目标的可达性',
        criteria: [
            { id: 'criterion-1', description: '工具证据证明示例目标可访问' }
        ],
        maxTurns: 4,
        maxRepairRounds: 1,
        maxReviewAttempts: 1
    },
    iterations: [
        {
            attempt: 1,
            worker: {
                runId: 'fixture-mission:worker:1',
                response: '已完成示例检查并记录证据。',
                turns: 1
            },
            review: {
                runId: 'fixture-mission:review:1',
                response: '验收通过',
                verdicts: [
                    {
                        criterionId: 'criterion-1',
                        status: 'met',
                        reason: '真实工具回执满足标准',
                        evidenceIds: ['fixture-mission:worker:1:call-1']
                    }
                ],
                attempts: 1,
                turns: 1
            }
        }
    ],
    pendingWorker: null,
    finalReview: {
        runId: 'fixture-mission:review:1',
        response: '验收通过',
        verdicts: [
            {
                criterionId: 'criterion-1',
                status: 'met',
                reason: '真实工具回执满足标准',
                evidenceIds: ['fixture-mission:worker:1:call-1']
            }
        ],
        attempts: 1,
        turns: 1
    }
};

const EVIDENCE = [
    {
        id: 'fixture-mission:worker:1:call-1',
        run_id: 'fixture-mission:worker:1',
        conversation_id: 'fixture-mission:worker',
        execution_id: 'fixture-mission:worker:1:call-1',
        tool_name: 'read_file',
        source: 'tool_observation',
        content: '示例文件内容',
        is_error: false,
        truncated: false,
        created_at_ms: 1_798_000_000_000
    }
];

test('lists missions, opens evidence detail, and submits an acceptance mission', async ({ page, mockApi }) => {
    let missions = [CHECKPOINT];

    mockApi.respond('GET', '/api/runtime/missions', () => ({
        json: { count: missions.length, missions }
    }));
    mockApi.respond('GET', `/api/runtime/missions/${MISSION_ID}`, () => ({
        json: { mission: CHECKPOINT }
    }));
    mockApi.respond('GET', '/api/runtime/evidence', () => ({
        json: { missionId: MISSION_ID, count: EVIDENCE.length, evidence: EVIDENCE }
    }));
    mockApi.respond('POST', '/api/runtime/missions', ({ body }) => {
        const missionId = body.missionId || 'generated-fixture-mission';
        const created = {
            ...CHECKPOINT,
            status: 'verified',
            contract: {
                ...CHECKPOINT.contract,
                missionId,
                objective: body.objective,
                criteria: body.criteria.map((description, index) => ({
                    id: `criterion-${index + 1}`,
                    description
                }))
            }
        };
        missions = [created, ...missions];
        mockApi.respond('GET', `/api/runtime/missions/${missionId}`, () => ({ json: { mission: created } }));
        return {
            json: {
                mission: {
                    missionId,
                    status: 'verified',
                    response: '已完成示例检查并记录证据。',
                    verdicts: created.finalReview.verdicts,
                    iterations: created.iterations,
                    evidenceIds: [EVIDENCE[0].id]
                }
            }
        };
    });

    await page.goto('/static/app/#/agents?tab=missions');
    const main = await ready(page);

    const missionRow = main.locator('tbody tr', { hasText: MISSION_ID });
    await expect(missionRow).toContainText('验证 localhost 示例目标的可达性');
    await expect(missionRow).toContainText('已验收');

    await missionRow.getByRole('button', { name: '查看详情' }).click();
    const detailDrawer = page.getByRole('dialog', { name: 'Mission 详情' });
    await expect(detailDrawer).toContainText('验收通过');
    await expect(detailDrawer).toContainText('真实工具回执满足标准');
    await expect(detailDrawer).toContainText('read_file');
    await expect(detailDrawer).toContainText('示例文件内容');
    await page.keyboard.press('Escape');
    await expect(detailDrawer).toBeHidden();

    await main.getByRole('button', { name: '新建任务' }).click();
    const createDrawer = page.getByRole('dialog', { name: '新建验收任务' });
    await expect(createDrawer).toBeVisible();
    await createDrawer.locator('input').first().fill('new-ui-mission');
    const textareas = createDrawer.locator('textarea');
    await textareas.nth(0).fill('验证新建任务链路');
    await textareas.nth(1).fill('第一条验收标准\n第二条验收标准');
    await createDrawer.getByRole('button', { name: '提交任务' }).click();

    await expect(createDrawer).toBeHidden();
    const createCall = mockApi.calls('POST', '/api/runtime/missions').at(-1);
    expect(createCall.body).toMatchObject({
        missionId: 'new-ui-mission',
        objective: '验证新建任务链路',
        criteria: ['第一条验收标准', '第二条验收标准'],
        maxTurns: 12,
        maxRepairRounds: 2,
        maxReviewAttempts: 2
    });
    await expect(main).toContainText('new-ui-mission');
});
