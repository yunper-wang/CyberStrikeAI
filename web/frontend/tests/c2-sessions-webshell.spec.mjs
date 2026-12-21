import { test, expect, visit, label, UI_PERMISSIONS } from './fixtures.mjs';

test.use({
    appPermissions: [...UI_PERMISSIONS, 'c2:write', 'c2:delete', 'webshell:write', 'webshell:delete']
});

test('c2 session detail renders shell console tabs, runs commands, and lazy-loads files', async ({ page, mockApi }) => {
    const activeSession = {
        id: 's_centos_01',
        listenerId: 'l_http_01',
        implantUuid: 'imp-centos-uuid',
        hostname: 'prod-centos',
        username: 'root',
        os: 'linux',
        arch: 'amd64',
        pid: 4120,
        processName: '/tmp/beacon',
        isAdmin: true,
        internalIp: '10.0.2.11',
        externalIp: '198.51.100.11',
        sleepSeconds: 5,
        jitterPercent: 0,
        status: 'active',
        firstSeenAt: '2026-12-16T10:00:00Z',
        lastCheckIn: '2026-12-16T10:05:00Z',
        note: '内网跳板机'
    };
    const curlSession = {
        ...activeSession,
        id: 's_curl_02',
        implantUuid: 'curl_10.0.2.22_deadbeef',
        hostname: 'curl_10.0.2.22',
        isAdmin: false,
        note: ''
    };

    const tasks = new Map();
    let taskSeq = 0;

    mockApi.respond('GET', '/api/c2/sessions', { json: { sessions: [activeSession, curlSession] } });
    mockApi.respond('GET', `/api/c2/sessions/${activeSession.id}`, { json: { session: activeSession, tasks: [] } });
    mockApi.respond('GET', `/api/c2/sessions/${curlSession.id}`, { json: { session: curlSession, tasks: [] } });
    mockApi.respond('GET', '/api/c2/tasks', () => ({ json: { tasks: [...tasks.values()] } }));

    const enqueueTask = (sessionId, body) => {
        taskSeq += 1;
        const id = `t_${taskSeq}`;
        let resultText = '';
        if (body.task_type === 'shell') {
            resultText = body.payload?.command === 'whoami' ? 'root\n' : `out:${body.payload?.command}`;
        } else if (body.task_type === 'ls') {
            resultText = 'drwxr-xr-x 2 root root 4096 Dec 16 10:00 etc\n-rw-r--r-- 1 root root 128 Dec 16 10:00 flag.txt\n';
        }
        const task = {
            id,
            sessionId,
            taskType: body.task_type,
            payload: body.payload || {},
            status: 'success',
            resultText,
            durationMs: 42,
            createdAt: '2026-12-16T10:06:00Z'
        };
        tasks.set(id, task);
        mockApi.respond('GET', `/api/c2/tasks/${id}`, { json: { task } });
        return { json: { task } };
    };

    mockApi.respond('POST', `/api/c2/sessions/${activeSession.id}/tasks`, req => enqueueTask(activeSession.id, req.body));
    mockApi.respond('POST', '/api/c2/tasks', req => enqueueTask(req.body.session_id, req.body));
    mockApi.respond('POST', '/api/c2/files/upload', () => ({
        json: { file_id: 'f_upload_01', size: 12, filename: 'drop.bin', remote_path: 'drop.bin' }
    }));

    const main = await visit(page, 'c2?tab=sessions');
    await main.locator('.c2-session-item').filter({ hasText: 'prod-centos' }).click();

    // All 4 tabs and the shell console must be visible immediately after selecting a session.
    const sessionTabs = main.locator('.c2-session-tabs');
    await expect(sessionTabs.getByRole('tab', { name: label('c2.sessions.terminal', '终端') })).toBeVisible();
    await expect(sessionTabs.getByRole('tab', { name: label('c2.sessions.files', '文件') })).toBeVisible();
    await expect(sessionTabs.getByRole('tab', { name: label('c2.sessions.tasks', '任务') })).toBeVisible();
    await expect(sessionTabs.getByRole('tab', { name: label('c2.sessions.info', '信息') })).toBeVisible();

    const terminalLog = main.locator('.c2-terminal-log');
    await expect(terminalLog).toBeVisible();
    // Selecting a session must not silently queue an ls implant task before the Files tab is opened.
    expect(mockApi.writes()).toEqual([]);

    const cmdInput = main.locator('.c2-terminal-input input');
    await cmdInput.fill('whoami');
    await cmdInput.press('Enter');

    await expect(terminalLog).toContainText('$ whoami');
    await expect(terminalLog).toContainText('root');
    expect(mockApi.calls('POST', `/api/c2/sessions/${activeSession.id}/tasks`)[0]?.body).toEqual({
        task_type: 'shell',
        payload: { command: 'whoami', timeout_seconds: 60 }
    });

    // Keyboard shortcuts: ArrowUp recalls command history, Ctrl+C clears draft input.
    await cmdInput.fill('draft');
    await cmdInput.press('ArrowUp');
    await expect(cmdInput).toHaveValue('whoami');
    await cmdInput.press('ArrowDown');
    await expect(cmdInput).toHaveValue('draft');
    await cmdInput.press('Control+c');
    await expect(cmdInput).toHaveValue('');

    // Opening the Files tab dispatches ls once and renders directory rows.
    await main.getByRole('tab', { name: label('c2.sessions.files', '文件') }).click();
    await expect(main.locator('.c2-files').getByText('flag.txt')).toBeVisible();
    expect(mockApi.calls('POST', '/api/c2/tasks').length).toBe(1);

    await main.locator('.c2-files input[type=file]').setInputFiles({
        name: 'drop.bin',
        mimeType: 'application/octet-stream',
        buffer: Buffer.from('upload-bytes')
    });
    await expect.poll(() => mockApi.calls('POST', '/api/c2/files/upload').length).toBe(1);
    await expect.poll(() => mockApi.calls('POST', '/api/c2/tasks').some(call =>
        call.body?.task_type === 'upload'
        && call.body?.payload?.file_id === 'f_upload_01'
        && call.body?.payload?.remote_path === 'drop.bin'
    )).toBe(true);

    // Switching to Info and back to Terminal preserves existing terminal output (keepDOM).
    await main.getByRole('tab', { name: label('c2.sessions.info', '信息') }).click();
    await expect(main.locator('.c2-session-info')).toContainText('imp-centos-uuid');
    await expect(main.locator('.c2-session-info')).toContainText('内网跳板机');

    await main.getByRole('tab', { name: label('c2.sessions.terminal', '终端') }).click();
    await expect(terminalLog).toContainText('$ whoami');
    await cmdInput.press('Control+l');
    await expect(terminalLog).not.toContainText('$ whoami');

    // Kill session button dispatches an exit task after confirmation.
    await main.getByRole('button', { name: label('c2.sessions.kill', '终止会话') }).click();
    await page.locator('.semi-modal-content:visible').getByRole('button', { name: /确定|确认|Confirm|OK/ }).click();
    await expect.poll(() => mockApi.calls('POST', `/api/c2/sessions/${activeSession.id}/tasks`).at(-1)?.body).toEqual({
        task_type: 'exit',
        payload: {}
    });

    // Lightweight curl beacon sessions display an explicit capability banner.
    await main.locator('.c2-session-item').filter({ hasText: 'curl_10.0.2.22' }).click();
    await expect(main.locator('.c2-terminal')).toContainText(label('c2.sessions.curlBeaconTitle', '轻量级 Curl 信标'));

    expect(mockApi.pageErrors).toEqual([]);
    expect(mockApi.unexpected).toEqual([]);
});

test('webshell workspace renders terminal tabs and reruns commands from history', async ({ page, mockApi }) => {
    const conn = {
        id: 'ws_php_01',
        url: 'http://10.0.3.15/shell.php',
        type: 'php',
        method: 'post',
        encoding: 'utf-8',
        os: 'linux',
        remark: '测试站点 Shell'
    };

    mockApi.respond('GET', '/api/webshell/connections', { json: [conn] });
    mockApi.respond('GET', `/api/webshell/connections/${conn.id}/state`, { json: { state: { memo: '记录项', commands: [] } } });
    mockApi.respond('PUT', `/api/webshell/connections/${conn.id}/state`, { json: { ok: true } });
    mockApi.respond('POST', '/api/webshell/exec', req => ({
        json: { ok: true, output: `uid=33(www-data) [${req.body.command}]\n` }
    }));

    const main = await visit(page, 'webshell');
    await main.locator('.webshell-conn-item').filter({ hasText: '测试站点 Shell' }).click();

    await expect(main.getByRole('tab', { name: label('webshell.tabTerminal', '虚拟终端') })).toBeVisible();
    await expect(main.getByRole('tab', { name: label('webshell.tabFileManager', '文件管理') })).toBeVisible();
    await expect(main.getByRole('tab', { name: label('webshell.tabHistory', '命令历史') })).toBeVisible();
    await expect(main.getByRole('tab', { name: label('webshell.tabAiSessions', 'AI 会话') })).toBeVisible();
    await expect(main.getByRole('tab', { name: label('webshell.tabMemo', '备忘录') })).toBeVisible();

    // Selecting a connection must not invoke /api/webshell/file until File Manager tab is opened.
    expect(mockApi.calls('POST', '/api/webshell/file')).toHaveLength(0);

    const input = main.locator('.webshell-terminal-input input');
    await input.fill('id');
    await input.press('Enter');
    await expect(main.locator('.webshell-terminal-log')).toContainText('uid=33(www-data) [id]');
    expect(mockApi.calls('POST', '/api/webshell/exec')).toHaveLength(1);

    // Rerunning from Command History switches back to Terminal and executes the command.
    await main.getByRole('tab', { name: label('webshell.tabHistory', '命令历史') }).click();
    await main.locator('.webshell-history').getByRole('button', { name: label('webshell.rerun', '再执行') }).click();
    await expect.poll(() => mockApi.calls('POST', '/api/webshell/exec').length).toBe(2);
    await expect(main.locator('.webshell-terminal-log')).toBeVisible();

    expect(mockApi.pageErrors).toEqual([]);
    expect(mockApi.unexpected).toEqual([]);
});
