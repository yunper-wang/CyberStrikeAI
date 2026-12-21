import { api, consumeEventStream } from '../../lib/http';
import { translate } from '../../lib/messages.js';

export function newIdempotencyKey(prefix = 'op') {
    if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
        return `${prefix}-${crypto.randomUUID()}`;
    }
    return `${prefix}-${Date.now()}-${Math.random().toString(36).slice(2, 10)}`;
}

const ERROR_KEYS = {
    plugin_bearer_required: ['pluginHub.errorBearerRequired', '需要 Bearer 登录凭据才能访问插件平台'],
    plugin_invalid_request: ['pluginHub.errorInvalidRequest', '请求参数不合法，请检查插件 ID（仅限小写字母、数字和连字符）、标题与仓库地址'],
    plugin_invalid_source: ['pluginHub.errorInvalidSource', '仅支持公开的 GitHub HTTPS 仓库地址及合法分支/Tag/Commit'],
    plugin_ambiguous_git_ref: ['pluginHub.errorAmbiguousRef', '分支与 Tag 同名，请填写完整引用（如 refs/tags/xxx 或 refs/heads/xxx）'],
    plugin_source_not_found: ['pluginHub.errorSourceNotFound', '未找到目标仓库或指定版本'],
    plugin_invalid_manifest: ['pluginHub.errorInvalidManifest', '插件 Manifest 格式或字段校验未通过'],
    plugin_github_rate_limited: ['pluginHub.errorRateLimited', 'GitHub API 触发限流，建议配置 plugins.egress.github_token_env 后重试'],
    plugin_source_unavailable: ['pluginHub.errorSourceUnavailable', '无法连接上游仓库，请检查网络或插件代理配置'],
    plugin_manifest_required: ['pluginHub.errorManifestRequired', '该仓库未自带 csai-plugin.yaml，请先补全 Manifest 草案'],
    plugin_manifest_source_mismatch: ['pluginHub.errorSourceMismatch', 'Manifest 中的仓库地址或版本与探测结果不一致'],
    plugin_artifact_not_approved: ['pluginHub.errorArtifactNotApproved', '当前宿主策略未批准该制品摘要，请联系管理员或核对批准策略'],
    plugin_operation_conflict: ['pluginHub.errorOperationConflict', '该插件已有正在执行的变更任务，请等待当前操作完成'],
    plugin_plan_stale: ['pluginHub.errorPlanStale', '安装计划已过期或已被消费，请重新生成锁定计划'],
    plugin_runtime_unavailable: ['pluginHub.errorRuntimeUnavailable', '插件运行调度器尚未就绪，请稍后重试'],
    plugin_artifact_unavailable: ['pluginHub.errorArtifactUnavailable', '未找到适配当前系统架构的可安装制品或镜像'],
    plugin_llm_binding_invalid: ['pluginHub.errorLLMBindingInvalid', '所选模型通道无效或与该插件声明的协议不兼容'],
    plugin_llm_gateway_unavailable: ['pluginHub.errorLLMGatewayUnavailable', 'CSAI 插件模型网关未就绪'],
    plugin_web_unavailable: ['pluginHub.errorWebUnavailable', '插件 WebUI 代理未就绪或应用尚未健康启动'],
    plugin_embed_origin_or_permission_rejected: ['pluginHub.errorEmbedRejected', '无权访问该插件工作区或请求来源校验未通过'],
    plugin_record_not_found: ['pluginHub.errorNotFound', '未找到对应的插件记录或计划已过期'],
    docker_cli_missing: ['pluginHub.errorDockerCliMissing', '宿主未安装 Docker CLI / Engine，容器类插件无法启动'],
    docker_daemon_unavailable: ['pluginHub.errorDockerDaemonUnavailable', '宿主 Docker 服务未启动，或当前运行用户无权访问 docker.sock'],
    docker_compose_missing: ['pluginHub.errorDockerComposeMissing', '宿主缺少 Docker Compose v2 插件'],
    docker_engine_unsupported: ['pluginHub.errorDockerEngineUnsupported', '宿主 Docker Engine 版本过低或不满足隔离档位要求'],
    docker_socket_missing: ['pluginHub.errorDockerSocketMissing', '容器内未挂载 /var/run/docker.sock'],
    git_missing: ['pluginHub.errorGitMissing', '宿主未安装 Git 工具'],
    plugin_install_failed: ['pluginHub.errorInstallFailed', '插件安装失败，请查看运行日志或交给 Agent 排错修复']
};

export function pluginErrorText(t, error, fallback) {
    const code = typeof error === 'string'
        ? error
        : (error?.payload?.error || (typeof error?.message === 'string' ? error.message : ''));
    const entry = ERROR_KEYS[code];
    if (entry) {
        return t(entry[0], null, entry[1]);
    }
    return (typeof error === 'string' ? error : error?.message) || fallback || t('common.loadFailed', null, '操作失败');
}

export function buildDriverFixPrompt({ driver, probe, hostOS, hostArch, pluginTitle }) {
    const os = hostOS || 'unknown';
    const arch = hostArch || 'unknown';
    const code = probe?.code || 'unavailable';
    const lines = [
        translate('pluginHub.fixPromptIntro', { driver }, `请帮我在当前 CyberStrikeAI 宿主机上安装并配置插件平台缺少的运行驱动「${driver}」。`),
        '',
        translate('pluginHub.fixPromptDiagHeading', null, '### 当前诊断信息'),
        translate('pluginHub.fixPromptHostLine', { os, arch }, `- 宿主机平台：${os}/${arch}`),
        translate('pluginHub.fixPromptDriverLine', { driver }, `- 缺少驱动：${driver}`),
        translate('pluginHub.fixPromptCodeLine', { code }, `- 预检错误码：${code}`),
        probe?.guidance ? translate('pluginHub.fixPromptGuidanceLine', { guidance: probe.guidance }, `- 官方提示：${probe.guidance}`) : '',
        probe?.install_command ? translate('pluginHub.fixPromptInstallCommandLine', { command: probe.install_command }, `- 参考安装命令：\`${probe.install_command}\``) : '',
        pluginTitle ? translate('pluginHub.fixPromptPluginLine', { title: pluginTitle }, `- 待安装插件：${pluginTitle}`) : '',
        '',
        translate('pluginHub.fixPromptStepsHeading', null, '### 请按以下步骤协助完成'),
        translate('pluginHub.fixPromptStep1', null, '1. 先检查当前宿主机系统发行版、当前运行用户、包管理器以及目标依赖（如 Docker / Docker Compose / Git）与服务/权限状态；'),
        translate('pluginHub.fixPromptStep2', null, '2. 使用官方软件源或受信任方式安装并启动缺少的依赖（涉及 sudo 或系统变更时请清晰说明并走审批确认）；'),
        translate('pluginHub.fixPromptStep3', null, '3. 如果安装了 Docker，请同时确认 `dockerd` 已开机自启、Compose v2 可用，并检查当前运行 CyberStrikeAI 的用户是否有权限访问 `/var/run/docker.sock`；'),
        translate('pluginHub.fixPromptStep4', null, '4. 执行验证命令确认驱动已正常可用（例如 `docker version && docker compose version` 或 `git --version`）；'),
        translate('pluginHub.fixPromptStep5', null, '5. 完成后告诉我是否需要重启 CyberStrikeAI 服务（例如新增 `docker` 用户组后），以便我回到「能力平台」继续一键安装插件。')
    ].filter(Boolean);
    return lines.join('\n');
}

export function buildPluginTroubleshootPrompt({ install, logs, hostOS, hostArch }) {
    const tail = (Array.isArray(logs) ? logs : [])
        .slice(-40)
        .map(item => `[${item.created_at || ''}] ${item.line}`)
        .join('\n');
    const title = install?.title || install?.plugin_id || translate('pluginHub.troubleshootUnknownPlugin', null, '未知插件');
    const hostArchSuffix = hostArch || '';
    const lines = [
        translate('pluginHub.troubleshootPromptIntro', { title }, `我在 CyberStrikeAI 插件化能力平台中安装/运行插件「${title}」失败，请帮我排查根因并直接在宿主机上修复缺少的运行环境或依赖。`),
        '',
        translate('pluginHub.troubleshootDiagHeading', null, '### 插件状态与诊断信息'),
        translate('pluginHub.troubleshootNameLine', { name: install?.title || '—', id: install?.plugin_id || '—' }, `- 插件名称：${install?.title || '—'} (${install?.plugin_id || '—'})`),
        translate('pluginHub.troubleshootInstanceLine', { id: install?.id || '—' }, `- 实例 ID：${install?.id || '—'}`),
        translate('pluginHub.troubleshootDriverLine', { driver: install?.driver || '—' }, `- 运行驱动：${install?.driver || '—'}`),
        translate('pluginHub.troubleshootStateLine', { state: install?.observed_state || 'failed' }, `- 当前状态：${install?.observed_state || 'failed'}`),
        translate('pluginHub.troubleshootErrorCodeLine', { code: install?.last_error_code || 'plugin_install_failed' }, `- 最近错误码：${install?.last_error_code || 'plugin_install_failed'}`),
        install?.repository ? translate('pluginHub.troubleshootRepoLine', { repo: install.repository }, `- 源码仓库：${install.repository}`) : '',
        hostOS ? translate('pluginHub.troubleshootHostLine', { os: hostOS, arch: hostArchSuffix }, `- 宿主机平台：${hostOS}/${hostArchSuffix}`) : '',
        '',
        translate('pluginHub.troubleshootLogsHeading', null, '### 最近插件脱敏日志'),
        '```text',
        tail || translate('pluginHub.troubleshootLogsEmpty', null, '(暂无日志输出，请直接检查对应驱动的宿主机运行环境)'),
        '```',
        '',
        translate('pluginHub.troubleshootStepsHeading', null, '### 请协助完成'),
        translate('pluginHub.troubleshootStep1', null, '1. 根据错误码和日志定位失败根因（例如缺少 Docker / Compose / Git / Go / Node.js、dockerd 未启动、docker.sock 权限不足、端口或网络问题等）；'),
        translate('pluginHub.troubleshootStep2', null, '2. 如果缺少运行环境或依赖，请直接帮我在宿主机上安装并配置就绪（涉及提权或系统改动时按审批确认）；'),
        translate('pluginHub.troubleshootStep3', null, '3. 验证宿主机依赖已恢复正常，并告诉我接下来回到「能力平台」直接点击重试/启动即可。')
    ].filter(Boolean);
    return lines.join('\n');
}

export function stateColor(state) {
    switch (String(state || '').toLowerCase()) {
        case 'healthy': return 'green';
        case 'starting':
        case 'installing':
        case 'stopping': return 'blue';
        case 'degraded':
        case 'cleanup_pending': return 'amber';
        case 'failed': return 'red';
        case 'stopped':
        case 'removed':
        default: return 'grey';
    }
}

export function stateLabel(t, state) {
    const map = {
        healthy: ['pluginHub.stateHealthy', '运行中'],
        starting: ['pluginHub.stateStarting', '启动中'],
        installing: ['pluginHub.stateInstalling', '安装中'],
        stopping: ['pluginHub.stateStopping', '停止中'],
        stopped: ['pluginHub.stateStopped', '已停止'],
        degraded: ['pluginHub.stateDegraded', '状态异常'],
        failed: ['pluginHub.stateFailed', '失败'],
        cleanup_pending: ['pluginHub.stateCleanupPending', '待清理'],
        removed: ['pluginHub.stateRemoved', '已卸载']
    };
    const item = map[String(state || '').toLowerCase()];
    return item ? t(item[0], null, item[1]) : (state || '—');
}

export function driverLabel(t, driver) {
    const map = {
        auto: ['pluginHub.driverAuto', '自动择优（Release → Git → 容器）'],
        release: ['pluginHub.driverRelease', 'Release 预编译包'],
        git: ['pluginHub.driverGit', 'Git 源码构建'],
        container: ['pluginHub.driverContainer', 'Docker / Compose 容器'],
        compose: ['pluginHub.driverCompose', 'Docker Compose']
    };
    const item = map[String(driver || '').toLowerCase()];
    return item ? t(item[0], null, item[1]) : (driver || '—');
}

export const pluginApi = {
    listCatalog: () => api.get('/plugins/catalog'),
    saveCatalog: body => api.post('/plugins/catalog', body),
    deleteCatalog: id => api.del(`/plugins/catalog/${encodeURIComponent(id)}`),
    restoreCatalog: () => api.post('/plugins/catalog/restore', {}),
    listInstalls: () => api.get('/plugins/installs'),
    getInstall: id => api.get(`/plugins/installs/${encodeURIComponent(id)}`),
    listLLMChannels: () => api.get('/plugins/llm/channels'),
    probes: (isolation = 'standard') => api.get('/plugins/runtime/probes', { isolation }),
    inspectGit: (repository, revision) => api.post('/plugins/imports/inspect', {
        repository: repository.trim(),
        revision: (revision || '').trim()
    }),
    createPlan: (payload, options) => api.post('/plugins/install-plans', payload, options),
    createCatalogPlan: (id, options) => pluginApi.createPlan({
        catalog_id: id, driver: 'auto', isolation: 'standard'
    }, options),
    install: ({ planId, planDigest, autoBindLLM }) => api.post('/plugins/installs', {
        kind: 'install',
        plan_id: planId,
        plan_digest: planDigest,
        idempotency_key: newIdempotencyKey('install'),
        auto_bind_llm: autoBindLLM
    }),
    operate: (id, kind, extra = {}) => api.post(`/plugins/installs/${encodeURIComponent(id)}/operations`, {
        kind,
        idempotency_key: newIdempotencyKey(kind),
        ...extra
    }),
    getOperation: id => api.get(`/plugins/operations/${encodeURIComponent(id)}`),
    readLogs: (id, after = 0, limit = 100) => api.get(`/plugins/installs/${encodeURIComponent(id)}/logs`, { after, limit }),
    issueEmbedSession: id => api.post(`/plugins/installs/${encodeURIComponent(id)}/embed-sessions`, {}),
    patchLLM: (id, body) => api.patch(`/plugins/installs/${encodeURIComponent(id)}/llm`, body)
};

/**
 * 订阅插件脱敏日志 SSE 流（使用 fetch + Bearer Token，避免 EventSource 无法带 Authorization 头）。
 */
export function streamPluginLogs(installId, { after = 0, onEntry, onError, onClose } = {}) {
    const controller = new AbortController();
    const headers = { Accept: 'text/event-stream' };

    (async () => {
        try {
            const response = await api.raw(`/plugins/installs/${encodeURIComponent(installId)}/logs`, {
                query: { after },
                headers,
                signal: controller.signal,
                timeout: 0
            });
            if (!response.body) throw new Error('response body unavailable');
            await consumeEventStream(response, onEntry);
            onClose?.();
        } catch (err) {
            if (controller.signal.aborted || err?.name === 'AbortError') {
                onClose?.();
                return;
            }
            onError?.(err);
        }
    })();

    return () => controller.abort();
}

export function starterManifestTemplate(inspection) {
    const repo = inspection?.repository || 'https://github.com/owner/repo';
    const rawName = repo.split('/').pop() || 'my-plugin';
    const id = rawName.toLowerCase().replace(/[^a-z0-9-]+/g, '-').replace(/^-+|-+$/g, '') || 'my-plugin';
    const hasContainer = (inspection?.candidates || []).includes('container');
    if (hasContainer) {
        return JSON.stringify({
            apiVersion: 'plugins.csai.io/v1',
            kind: 'WebPlugin',
            metadata: {
                id,
                title: rawName,
                summary: 'Imported container WebUI plugin',
                version: '1.0.0',
                repository: repo
            },
            distribution: [
                {
                    type: 'container',
                    mode: 'docker',
                    services: [
                        {
                            name: 'web',
                            role: 'web',
                            image: `ghcr.io/${repo.replace('https://github.com/', '').toLowerCase()}:latest`,
                            containerPort: 8080,
                            resources: { memoryMiB: 512, pids: 128 }
                        }
                    ]
                }
            ],
            web: { route: 'root', entryPath: '/', healthPath: '/', allowHealthRedirect: true },
            access: { mode: 'plugin_login' },
            permissions: { persistentData: false, modelGateway: false, egress: [] }
        }, null, 2);
    }
    return JSON.stringify({
        apiVersion: 'plugins.csai.io/v1',
        kind: 'WebPlugin',
        metadata: {
            id,
            title: rawName,
            summary: 'Imported Git WebUI plugin',
            version: '1.0.0',
            repository: repo
        },
        distribution: [
            {
                type: 'git',
                url: repo,
                revision: inspection?.resolved_ref || inspection?.commit || 'main',
                dependencies: [{ name: 'git', minVersion: '2.30' }, { name: 'go', minVersion: '1.22' }],
                build: [{ program: 'go', args: ['build', '-o', 'dist/app', '.'] }],
                outputRoot: 'dist'
            }
        ],
        launch: {
            entrypoint: 'app',
            env: { PORT: 'listen_port', HOST: 'listen_host' }
        },
        web: { route: 'root', entryPath: '/', healthPath: '/', allowHealthRedirect: true },
        access: { mode: 'platform' },
        permissions: { persistentData: false, modelGateway: false, egress: [] }
    }, null, 2);
}
