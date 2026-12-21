# 前端契约（React 19 + Semi Design）

所有页面都在 `web/frontend/src/pages/<页面 id>/` 下实现，入口固定为 `index.jsx`，默认导出页面组件。
规范页面清单见 `src/pages/registry.js` 与 `src/lib/nav.js`；一个功能域只允许一个规范工作台，
旧页面路由已删除且不再提供别名；侧栏只暴露规范工作台入口，不得复制第二套实现。

## 唯一允许的公共依赖

```js
import { Button, Card, Table, Form, Modal, Select, Input, Tabs, Tag, Space, Typography,
         Banner, Descriptions, Popconfirm, Toast, Tooltip, Switch, Checkbox, Radio, RadioGroup,
         DatePicker, Progress, Spin, Empty, List, Timeline, Collapse, Pagination, TextArea,
         Avatar, Badge, Divider, SideSheet, Tree, TreeSelect, Upload, Slider, Steps, SplitButton,
         ButtonGroup, Skeleton, Notification } from '@douyinfe/semi-ui';
import { IconPlus, IconRefresh, IconSearch, IconDelete, IconEdit } from '@douyinfe/semi-icons';
```

路由：`react-router-dom` v7（`useNavigate`、`useSearchParams`、`useParams`、`Link`）。
图形：`cytoscape`（仅 deep-assessments / projects 需要）。终端：`@xterm/xterm` + `@xterm/addon-fit`。
Markdown：统一用 `MarkdownView`，不要自己引 marked/dompurify。

不要新增 npm 依赖，不要直接 `fetch`，不要写 `window.xxx` 全局，不要操作 DOM 查询（`document.getElementById`）。

## 公共模块

```js
import { api, downloadFile, postStream, errorMessage } from '../../lib/http';
import { useAuth } from '../../lib/auth';          // { user, roles, hasPermission('x:read'), hasAnyPermission([...]), refresh }
import { useT } from '../../lib/i18n';             // t('key', {n:1}, '中文默认值')
import { useResource, useInterval, useDebounced, useLocalStorage } from '../../components/hooks';
import {
  PageHeader, SectionCard, StatGrid, StatCard, DataTable, ErrorBanner, SeverityTag, StatusTag,
  CopyButton, MarkdownView, JsonViewer, KeyValueList, toastSuccess, toastWarning, toastError,
  Drawer, confirmAction
} from '../../components/ui';
```

`api` 用法：`api.get('/vulnerabilities', { page: 1, page_size: 20 })`、`api.post('/x', body)`、
`api.put`、`api.del`。路径不带 `/api` 前缀（自动补）。返回值已解析 JSON，非 2xx 抛 `ApiError`。
错误展示统一使用 `errorMessage` / `errorProp`；不要在各页面重复解析 `payload.error`。

`useResource(loader, deps)` 返回 `{ data, loading, error, reload, setData }`，列表页统一用它。

`t(key, vars, fallback)` 的 key 取自仓库既有 `web/static/i18n/zh-CN.json`；找不到时用第三个参数的中文兜底。
文案必须走 `t(...)` 或直接写中文，不要硬编码英文。

## 样式

页面私有样式写同目录 `page.css` 并在 `index.jsx` 里 `import './page.css';`。
新建、编辑、导入和详情统一使用公共 `Drawer`，长内容在抽屉正文内滚动，操作按钮放在抽屉底部。删除、终止等简短确认使用 `confirmAction` 或确认弹窗。
仅允许少量布局样式（flex/grid/间距），颜色一律使用 Semi 变量：
`var(--semi-color-bg-1)`、`var(--semi-color-border)`、`var(--semi-color-text-2)`、`var(--semi-color-primary)` 等。
不要复制旧版 css 文件，不要自定义整套配色。

## 数据契约来源

后端是 Rust `csai-server`，接口以源码中的 `Router::route` 为唯一来源：

- `rust/crates/csai-server/src/server.rs`：主应用、认证、配置、资产、漏洞、工作流、深度测评等路由。
- `rust/crates/csai-server/src/c2.rs`：C2 监听器、会话、任务、载荷、事件、流量伪装。
- `rust/crates/csai-server/src/webshell.rs`：WebShell 连接、执行、文件与 AI 会话绑定。
- `rust/crates/csai-server/src/plugin.rs`：能力平台目录、安装、运行、网关与 LLM 绑定。
- `rust/crates/csai-server/src/compat.rs`：兼容接口与计划任务。
- `rust/crates/csai-server/src/openapi.rs`：OpenAPI 文档来源。

不要引用或恢复 Go 路由。字段名、请求体与状态码以 Rust handler / serde 结构为准；新增或修改调用后必须运行：

```sh
npm run audit:api
```

`audit:api` 同时校验路径、HTTP method 和重复路由，必须保持 0 未匹配；新增或改方法时先改 Rust 路由，再更新前端调用。

## 工作台路由

- 规范入口：`#/security?tab=…`、`#/assets?tab=…`、`#/c2?tab=…`、`#/mcp?tab=…`、`#/knowledge?tab=…`、`#/skills?tab=…`、`#/agents?tab=…`。
- 旧页面路由已删除，不再注册兼容入口；访问 `#/c2-sessions`、`#/knowledge-management` 等会返回 404。
- 新功能只能加到规范工作台及其 `?tab=` 视图，不得再写独立页面或隐藏别名。
- 工具启停保存使用 `config:write`，外部 MCP 服务配置使用 `mcp:write`；读取工具清单允许 `config:read` 或 `mcp:read`。

## 页面完成标准

1. 首屏加载真实数据（GET），有 loading / 空态 / 错误态（`ErrorBanner` + `onRetry`）。
2. 主操作可用：列表 + 详情抽屉 + 新建/编辑表单 + 删除确认 + 刷新；写操作按钮用 `hasPermission('x:write')` 控制禁用或隐藏。
3. 深链接：按 id 定位的页面从 `useSearchParams()` 读取（如 `#/vulnerabilities?id=xxx`），操作后写回 URL。
4. 不改 `src/pages/registry.js`、`src/lib/*`、`src/components/*`、`src/layout/*`、`src/styles/app.css`。
5. 页面目录内可以任意拆分文件，单文件建议 < 500 行。
6. 同一功能域只能有一个规范页面；旧路由别名不得引入新的 API 调用或第二套状态机。

## 自检（不要跑整站构建，避免与其他页面互相干扰）

```sh
cd web/frontend
npx esbuild src/pages/<page>/index.jsx --bundle --jsx=automatic --format=esm \
  --external:react --external:react-dom --external:react-router-dom \
  --external:@douyinfe/* --external:cytoscape --external:marked --external:dompurify \
  --outdir=/tmp/csai-check-<page>
```

页面 import 了 `page.css` 时必须用 `--outdir`（`--outfile=/dev/null` 会连带写 `/dev/null.css` 而失败）。
该命令只验证语法与本地相对导入，`--external:@douyinfe/*` 会跳过 Semi 导出名解析——
最终以 `npm run build` 为准，命名导入必须是 Semi 真实导出（`Drawer` 请从 `components/ui` 导入，Semi v2 用 `SideSheet`）。

完成后在最终回复里列出：页面 id、使用的接口、验证过的交互、遗留问题。
