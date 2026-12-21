import { test, expect, UI_PERMISSIONS, visit, label } from './fixtures.mjs';

test.use({ appPermissions: [...UI_PERMISSIONS, 'agents:write'] });

const path = '/api/multi-agent/markdown-agents';
const editButton = main => main.getByRole('button', { name: label('common.edit'), exact: true });
const saveButton = drawer => drawer.getByRole('button', { name: label('common.save'), exact: true });

for (const kind of ['sub', 'orchestrator']) {
    test(`edits Markdown and preserves ${kind} metadata using the original filename`, async ({ page, mockApi }) => {
        const filename = kind === 'sub' ? 'my.notes.md' : 'orchestrator.md';
        const row = { filename, kind, name: 'Notes', description: 'Summary', is_orchestrator: kind === 'orchestrator' };
        const metadata = { id: 'Custom_ID', bind_role: 'reader', max_iterations: 12 };
        const tools = kind === 'sub' ? ['alpha', 'beta'] : null;
        const instruction = '# First draft\n\nOriginal text';
        const detail = { ...row, ...metadata, tools, instruction, raw: '---\nname: Notes\n---\n' + instruction };
        const file = path + '/' + filename;
        mockApi.respond('GET', path, { json: { agents: [row] } });
        mockApi.respond('GET', file, { json: detail });
        mockApi.respond('PUT', file, { json: {} });
        const main = await visit(page, 'agents?tab=catalog');
        const reads = mockApi.calls('GET', path).length;
        await editButton(main).click();
        const drawer = page.getByRole('dialog');
        const name = drawer.getByPlaceholder(label('agentsPage.catalog.example'));
        await expect(name).toHaveValue(filename);
        await expect(name).toBeDisabled();
        await expect(drawer.locator('textarea:visible')).toHaveValue(instruction);
        await expect(drawer.getByPlaceholder('toolName, mcp::tool')).toHaveValue((tools || []).join(', '));
        expect(mockApi.calls('GET', file)).toHaveLength(1);
        const revised = '# Second draft\n\n**Edited**';
        await drawer.locator('textarea:visible').fill(revised);
        await saveButton(drawer).click();
        await expect(drawer).toBeHidden();
        await expect.poll(() => mockApi.calls('GET', path).length).toBeGreaterThan(reads);
        expect(mockApi.writes()).toHaveLength(1);
        expect(mockApi.writes()[0]).toMatchObject({ method: 'PUT', path: file });
        expect(mockApi.writes()[0].body).toEqual({
            ...metadata, name: row.name, description: row.description, kind, tools: tools || [], instruction: revised
        });
    });
}

test('failed reads never open a blank editor and failed saves keep the draft', async ({ page, mockApi }) => {
    const row = { filename: 'notes.md', name: 'Notes' };
    const file = path + '/' + row.filename;
    mockApi.respond('GET', path, { json: { agents: [row] } });
    mockApi.fail('GET', file, 'Read failed');
    const main = await visit(page, 'agents?tab=catalog');
    const drawer = page.getByRole('dialog');
    await editButton(main).click();
    await expect(page.getByText('Read failed')).toBeVisible();
    await expect(drawer).toBeHidden();
    mockApi.respond('GET', file, { json: { ...row, instruction: 'Original' } });
    mockApi.fail('PUT', file, 'Write failed');
    await editButton(main).click();
    await drawer.locator('textarea:visible').fill('Keep this draft');
    await saveButton(drawer).click();
    await expect(page.getByText('Write failed')).toBeVisible();
    await expect(drawer.locator('textarea:visible')).toHaveValue('Keep this draft');
    expect(mockApi.writes()).toHaveLength(1);
    expect(mockApi.writes()[0].method).toBe('PUT');
});

test('new agents still use POST and can be reopened for editing', async ({ page, mockApi }) => {
    const row = { filename: 'draft.md', name: 'Draft', kind: 'sub' };
    mockApi.respond('POST', path, ({ body }) => {
        mockApi.respond('GET', path, { json: { agents: [row] } });
        mockApi.respond('GET', path + '/' + row.filename, { json: { ...body, id: 'draft' } });
        return { json: { filename: row.filename } };
    });
    const main = await visit(page, 'agents?tab=catalog');
    await main.getByRole('button', { name: label('agentsPage.catalog.add') }).click();
    const drawer = page.getByRole('dialog');
    await drawer.getByPlaceholder(label('agentsPage.catalog.example')).fill(row.filename);
    await drawer.locator('input#name').fill(row.name);
    await saveButton(drawer).click();
    await expect(drawer.getByText(label('agentsPage.instructionRequired'))).toBeVisible();
    expect(mockApi.writes()).toEqual([]);
    await drawer.locator('textarea:visible').fill('New text');
    await saveButton(drawer).click();
    await expect(drawer).toBeHidden();
    expect(mockApi.writes()).toHaveLength(1);
    expect(mockApi.writes()[0]).toMatchObject({ method: 'POST', path, body: { ...row, instruction: 'New text' } });
    await editButton(main).click();
    await expect(drawer.locator('textarea:visible')).toHaveValue('New text');
});
