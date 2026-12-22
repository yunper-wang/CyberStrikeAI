import { api, consumeEventStream, errorMessage } from '../../lib/http.js';

/**
 * 能力平台接口封装（按 API 契约盘点 §3 /plugins 16 端点 + §5 新写）。
 * 安装链：inspect（Git 探测）→ install-plans（锁定计划）→ installs（幂等安装）；
 * 实例操作走 operations（kind + idempotency_key），状态轮询 /plugins/operations/{id}。
 */

const enc = encodeURIComponent;

export function newIdempotencyKey(prefix = 'op') {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return `${prefix}-${crypto.randomUUID()}`;
  }
  return `${prefix}-${Date.now()}-${Math.random().toString(36).slice(2, 10)}`;
}

/**
 * 插件域错误码 → 中文（盘点 §2.2：payload.error 为字符串码）。
 * 旧规格共 27 个码（盘点记 26，实查多 1 个 plugin_install_failed），全部映射；
 * 未知码保留原码展示，不吞信息。
 */
export const PLUGIN_ERROR_TEXT = {
  plugin_bearer_required: '需要 Bearer 登录凭据才能访问插件平台',
  plugin_invalid_request: '请求参数不合法，请检查插件 ID（仅限小写字母、数字和连字符）、标题与仓库地址',
  plugin_invalid_source: '仅支持公开的 GitHub HTTPS 仓库地址及合法分支/Tag/Commit',
  plugin_ambiguous_git_ref: '分支与 Tag 同名，请填写完整引用（如 refs/tags/xxx 或 refs/heads/xxx）',
  plugin_source_not_found: '未找到目标仓库或指定版本',
  plugin_invalid_manifest: '插件 Manifest 格式或字段校验未通过',
  plugin_github_rate_limited: 'GitHub API 触发限流，建议配置 plugins.egress.github_token_env 后重试',
  plugin_source_unavailable: '无法连接上游仓库，请检查网络或插件代理配置',
  plugin_manifest_required: '该仓库未自带 csai-plugin.yaml，请先补全 Manifest 草案',
  plugin_manifest_source_mismatch: 'Manifest 中的仓库地址或版本与探测结果不一致',
  plugin_artifact_not_approved: '当前宿主策略未批准该制品摘要，请联系管理员或核对批准策略',
  plugin_operation_conflict: '该插件已有正在执行的变更任务，请等待当前操作完成',
  plugin_plan_stale: '安装计划已过期或已被消费，请重新生成锁定计划',
  plugin_runtime_unavailable: '插件运行调度器尚未就绪，请稍后重试',
  plugin_artifact_unavailable: '未找到适配当前系统架构的可安装制品或镜像',
  plugin_llm_binding_invalid: '所选模型通道无效或与该插件声明的协议不兼容',
  plugin_llm_gateway_unavailable: 'CSAI 插件模型网关未就绪',
  plugin_web_unavailable: '插件 WebUI 代理未就绪或应用尚未健康启动',
  plugin_embed_origin_or_permission_rejected: '无权访问该插件工作区或请求来源校验未通过',
  plugin_record_not_found: '未找到对应的插件记录或计划已过期',
  docker_cli_missing: '宿主未安装 Docker CLI / Engine，容器类插件无法启动',
  docker_daemon_unavailable: '宿主 Docker 服务未启动，或当前运行用户无权访问 docker.sock',
  docker_compose_missing: '宿主缺少 Docker Compose v2 插件',
  docker_engine_unsupported: '宿主 Docker Engine 版本过低或不满足隔离档位要求',
  docker_socket_missing: '容器内未挂载 /var/run/docker.sock',
  git_missing: '宿主未安装 Git 工具',
  plugin_install_failed: '插件安装失败，请查看运行日志或交给 Agent 排错修复'
};

/** 错误对象/错误码 → 中文文案；未知码保留原码。 */
export function pluginErrorText(error, fallback = '操作失败，请稍后重试') {
  const code = typeof error === 'string'
    ? error
    : (typeof error?.payload?.error === 'string' ? error.payload.error
      : error?.payload?.error?.code || '');
  if (code && PLUGIN_ERROR_TEXT[code]) return `${PLUGIN_ERROR_TEXT[code]}（${code}）`;
  if (code && /^[a-z][a-z0-9_]+$/.test(code)) return `${fallback}（${code}）`;
  return errorMessage(error, fallback);
}

export const PLUGIN_STATES = {
  healthy: { label: '运行中', tone: 'success' },
  starting: { label: '启动中', tone: 'info' },
  installing: { label: '安装中', tone: 'info' },
  stopping: { label: '停止中', tone: 'info' },
  stopped: { label: '已停止', tone: 'neutral' },
  degraded: { label: '状态异常', tone: 'warning' },
  failed: { label: '失败', tone: 'danger' },
  cleanup_pending: { label: '待清理', tone: 'warning' },
  removed: { label: '已卸载', tone: 'neutral' }
};
export const pluginStateMeta = state =>
  PLUGIN_STATES[String(state || '').toLowerCase()]
  || { label: state || '—', tone: 'neutral' };

export const DRIVER_LABELS = {
  auto: '自动择优（Release → Git → 容器）',
  release: 'Release 预编译包',
  git: 'Git 源码构建',
  container: 'Docker / Compose 容器',
  compose: 'Docker Compose'
};
export const driverLabel = driver =>
  DRIVER_LABELS[String(driver || '').toLowerCase()] || driver || '—';

export const OPERATION_KIND_LABELS = {
  install: '安装', start: '启动', stop: '停止', restart: '重启', uninstall: '卸载'
};
export const operationKindLabel = kind => OPERATION_KIND_LABELS[kind] || kind || '操作';

export const pluginApi = {
  listCatalog: () => api.get('/plugins/catalog'),
  saveCatalog: body => api.post('/plugins/catalog', body),
  deleteCatalog: id => api.del(`/plugins/catalog/${enc(id)}`),
  restoreCatalog: () => api.post('/plugins/catalog/restore', {}),
  listInstalls: () => api.get('/plugins/installs'),
  getInstall: id => api.get(`/plugins/installs/${enc(id)}`),
  listLLMChannels: () => api.get('/plugins/llm/channels'),
  probes: (isolation = 'standard') => api.get('/plugins/runtime/probes', { isolation }),
  inspectGit: (repository, revision) => api.post('/plugins/imports/inspect', {
    repository: String(repository || '').trim(),
    revision: String(revision || '').trim()
  }),
  createPlan: (payload, options) => api.post('/plugins/install-plans', payload, options),
  createCatalogPlan: (id, options) => pluginApi.createPlan(
    { catalog_id: id, driver: 'auto', isolation: 'standard' }, options),
  install: ({ planId, planDigest, autoBindLLM }) => api.post('/plugins/installs', {
    kind: 'install',
    plan_id: planId,
    plan_digest: planDigest,
    idempotency_key: newIdempotencyKey('install'),
    auto_bind_llm: autoBindLLM
  }),
  operate: (id, kind, extra = {}) => api.post(`/plugins/installs/${enc(id)}/operations`, {
    kind,
    idempotency_key: newIdempotencyKey(kind),
    ...extra
  }),
  getOperation: id => api.get(`/plugins/operations/${enc(id)}`),
  readLogs: (id, after = 0, limit = 100) =>
    api.get(`/plugins/installs/${enc(id)}/logs`, { after, limit }),
  issueEmbedSession: id => api.post(`/plugins/installs/${enc(id)}/embed-sessions`, {}),
  patchLLM: (id, body) => api.patch(`/plugins/installs/${enc(id)}/llm`, body)
};

/**
 * 订阅插件脱敏日志 SSE：GET 同一 logs 路径，Accept 头区分流式（盘点 §2.3），
 * after 为续传游标。返回 abort 函数；断开不自动重连，由调用方决定。
 */
export function streamPluginLogs(installId, { after = 0, onEntry, onError, onClose } = {}) {
  const controller = new AbortController();
  (async () => {
    try {
      const response = await api.raw(`/plugins/installs/${enc(installId)}/logs`, {
        query: { after },
        headers: { Accept: 'text/event-stream' },
        signal: controller.signal,
        timeout: 0
      });
      if (!response.body) throw new Error('日志流响应无内容');
      await consumeEventStream(response, entry => onEntry?.(entry));
      onClose?.();
    } catch (err) {
      if (controller.signal.aborted || err?.message === '请求已取消') {
        onClose?.();
        return;
      }
      onError?.(err);
    }
  })();
  return () => controller.abort();
}

/** 无 Manifest 仓库的草案模板（JSON 形态，字段照盘点规格自写）。 */
export function starterManifest(inspection) {
  const repo = inspection?.repository || 'https://github.com/owner/repo';
  const rawName = repo.split('/').pop() || 'my-plugin';
  const id = rawName.toLowerCase().replace(/[^a-z0-9-]+/g, '-').replace(/^-+|-+$/g, '') || 'my-plugin';
  const hasContainer = (inspection?.candidates || []).includes('container');
  const base = {
    apiVersion: 'plugins.csai.io/v1',
    kind: 'WebPlugin',
    metadata: {
      id, title: rawName, summary: 'Imported WebUI plugin',
      version: '1.0.0', repository: repo
    },
    web: { route: 'root', entryPath: '/', healthPath: '/', allowHealthRedirect: true },
    permissions: { persistentData: false, modelGateway: false, egress: [] }
  };
  if (hasContainer) {
    base.distribution = [{
      type: 'container',
      mode: 'docker',
      services: [{
        name: 'web', role: 'web',
        image: `ghcr.io/${repo.replace('https://github.com/', '').toLowerCase()}:latest`,
        containerPort: 8080,
        resources: { memoryMiB: 512, pids: 128 }
      }]
    }];
    base.access = { mode: 'plugin_login' };
  } else {
    base.distribution = [{
      type: 'git',
      url: repo,
      revision: inspection?.resolved_ref || inspection?.commit || 'main',
      dependencies: [
        { name: 'git', minVersion: '2.30' },
        { name: 'go', minVersion: '1.22' }
      ],
      build: [{ program: 'go', args: ['build', '-o', 'dist/app', '.'] }],
      outputRoot: 'dist'
    }];
    base.launch = { entrypoint: 'app', env: { PORT: 'listen_port', HOST: 'listen_host' } };
    base.access = { mode: 'platform' };
  }
  return JSON.stringify(base, null, 2);
}
