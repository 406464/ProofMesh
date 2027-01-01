# ProofMesh Rust Host 路由能力与环境变量参考

本文记录 `pm-host` 与 `pm-router` 的全部路由能力分类、默认暴露面、权限/维护模式边界，以及按**真实代码读取消费点**盘点的完整环境变量清单（关联清理单 `#880`）。

> [!IMPORTANT]
> - 敏感值（`PROOFMESH_DATABASE_URL`、`PROOFMESH_RUST_HOST_TOKEN`、`PROOFMESH_RUST_MEMBER_TOKENS`、`PROOFMESH_GITHUB_CLIENT_SECRET`、`PM_VERIFY_*SUBMIT_TOKEN`、`PM_VERIFY_*RECEIPT_*KEY*`、`PM_VERIFY_QUARANTINE_TOKEN` 等）已在 `HostConfig` 与 `StaticMemberToken` 的 `Debug` 实现中统一脱敏为 `[REDACTED]`，不得写入启动日志或错误回显。
> - Goldbach 外联适配与课题路由已随 Cutover-2B（`#1017`）完全从 `pm-host` 移出至独立适配器 `ProofMesh-Adapter-Goldbach`。Host 不再运行抓题、导入、状态轮询、上报、回流拥堵或任务熔断循环；已退役的 `/api/goldbach/*`、`/api/admin/goldbach*` 与 `/api/tasks/{task_id}/certificate` 统一返回 `404 route_retired` 并指引使用独立适配器（通用贡献署名路由 `GET /api/tasks/{task_id}/credits` 保留于 `planner` 组）。请从 `/etc/proofmesh/pm-host.env` 清理已退役的 `*GOLDBACH*` / `PROOFMESH_REPORT_SECRET` 环境变量与 `goldbach-ops` / `sync-health` / `reflux-congestion` / `task-breaker` 能力名。

---

## 一、12 组路由能力分类与安全边界

`pm-router` 将全部 12 个 `RouteGroup`（`pm-router/src/lib.rs` `RouteGroup::ALL`）划分为 4 个架构类别（`RouteCategory`），以 `PROOFMESH_CAPABILITIES` 统一配置。**未设置任何能力变量时，Host 默认仅开放 6 组只读核心路由（`core-read`），不会意外暴露写入口或管理台。**

| 能力类别 (`RouteCategory`) | 包含的 `RouteGroup`（共 12 组） | 预设包 / 开启方式 | 默认与访问控制说明 |
| --- | --- | --- | --- |
| **CoreRead（核心只读，6 组）** | `health`, `runtime`, `live`, `tiers`, `notices`, `tasks` | `core-read`（未配置时默认） | 公开大屏开启时 `runtime`/`live?public=1`/`tiers`/`notices` 支持匿名只读；`runtime` 同时挂载匿名只读的 `GET /api/web/bootstrap`（`no-store`）以及 `307` 重定向至 `/client/v3/*` 的 `/install.sh` 与 `/install.ps1`；`health` 与 `tasks` 始终要求已认证身份；Verifier 角色受限。 |
| **CoreControl（核心控制面，3 组）** | `metrics`, `mcp`, `planner` | 随 `core` 预设包一起启用（`core` = 6 CoreRead + 3 CoreControl = 9 组） | `metrics` 仅限 Admin；`mcp` 拒绝匿名和纯 Verifier；`planner` 写接口要求 Planner/Admin，并挂载通用的 `GET /api/tasks/{task_id}/credits`（任意已认证身份可读）。已退役的 `verifiers`、`goldbach-ops`、`sync-health`、`goldbach-sync`、`reflux-congestion`、`goldbach-reflux`、`task-breaker`、`goldbach-breaker` 在配置中将被告警忽略。 |
| **AccountAdminOptIn（账号与管理，2 组）** | `agents`, `admin-control` | **必须显式逐项 opt-in**，永不随 `core` 开启 | `admin-control` 挂载 `/api/admin/{tokens*,github,nodes/*,notices*,maintenance,settings,overview,model-tiers,model-tiers/*}`，仅限 Admin 或 Host 令牌（具名普通 Planner 403）；`agents` 要求登录成员（启用 GitHub 网页登录 `state.web` 时 `/api/me/tokens*` 也自动开放给已登录成员）。已退役的 `invites`、`github-device`、`auth-device`、`device` 在配置中将被告警忽略。 |
| **OptionalBusiness（可选业务模块，1 组）** | `projects` | **必须显式 opt-in** | `projects` 关闭时本地返回 `404 project_route_not_found`，开启后写接口需认证。已退役的 `patrol` 在配置中将被告警忽略。 |

### 不受 `PROOFMESH_CAPABILITIES` 控制的条件与常驻路由

按 `rust/crates/pm-router/src/registration.rs` 真实挂载逻辑，以下入口不单独受 `PROOFMESH_CAPABILITIES` 开关控制：

- **GitHub Web 登录与账号入口（`/auth/github/*`）**：`/auth/github/start`、`/auth/github/callback`、`/auth/github/session`、`/auth/github/logout`、`/auth/github/account` 常驻挂载（未配置 `PROOFMESH_RUST_GITHUB_LOGIN` + OAuth 凭据即 `state.web` 为空时，登录流程接口返回 404）；当 `state.web` 启用时，额外挂载 `/auth/github/device/start`、`/auth/github/device/poll` 及 `/api/me/tokens`、`/api/me/tokens/{token_id}/revoke`。
- **内部 Verifier 隔离回调（`POST /internal/verifiers/quarantine`）**：当配置 `PM_VERIFY_QUARANTINE_TOKEN` 时自动挂载，供统一 `pm-verifier-server` 上报负向金丝雀异常时即时隔离对应 PAT。反向代理不得公网暴露 `/internal/*`。
- **根路径安装器跳转（`/install.sh`、`/install.ps1`）**：随 `runtime` 路由组（属 `core-read` 默认组）挂载，返回 HTTP `307` 重定向至 `/client/v3/install.sh` 与 `/client/v3/install.ps1`。

### Lean 缓存快照

执行数据库迁移后，`tasks` 路由组挂载 `GET /api/olean-cache/snapshots`。可按 `task_id`、`project_id` 筛选。响应仅列出当前具名成员可访问的快照元数据，不含资产 URL。纯草稿验证器、受限实例、匿名调用和无成员身份的 Host 令牌均不能读取或换签。

启用 `tasks` 并同时启用 `mcp` 或 `admin-control` 后可向 `POST /api/olean-cache/snapshots/{snapshot_id}/grant` 提交 JSON 空对象。默认的 `core-read` 不提供写入额度记录的换签接口。每次申请一份快照消耗一份成员额度，向 GitHub 请求前即预留。拒绝访问和缺少配置不消耗额度。上游失败仍计一次，以免重复触发换签。额度耗尽时返回 429 和 `Retry-After`。公开基座使用固定的 GitHub Release 链接，私有快照只接受指向 `objects.githubusercontent.com` 或 `release-assets.githubusercontent.com` 的 HTTPS 302 预签链接，其他响应一律返回 502。客户端下载时不得向 GitHub 转发成员凭据。

仅 `admin-control` 提供管理员登记接口 `POST /api/admin/olean-cache/snapshots`，接收 [Registration](../rust/crates/pm-domain/src/olean.rs) 对应的 JSON。登记前由管理员核对已发布的仓库、标签、资产编号以及实测长度和摘要。登记只验证元数据结构，不主动下载或验证二进制。快照编号不可复用。登记不修改任务策略。`admin-control` 另提供两项管理员操作。

- `POST /api/admin/olean-cache/tasks/{task_id}/access` 接收 `{"olean_access":"active_claimers"}`。任务默认 `planners_only`。需要向证明者开放时，管理员显式选择 `active_claimers` 或 `project_members`。前者只额外允许持有效租约的成员，后者只额外允许对应项目成员。两种条件互不代替，快照也必须声明相同策略。登记更严格的 `planners_only` 切片不影响同题其他切片，放宽任务策略也不会把这种切片开放给普通证明者。
- `POST /api/admin/olean-cache/snapshots/{snapshot_id}/revoke` 接收 `{}`。吊销适用于任务、独立项目和基座快照。可重复调用。对应任务或项目存续期间，吊销记录和原编号保留，后续登记或重新开放任务均不能恢复该编号。重规划前先逐一吊销作废快照并核对列表，再登记新版本。仅收紧任务策略会暂停对应成员的访问，恢复原策略后未吊销的快照仍可访问。公开基座的 GitHub 公共链接不会因此失效。

访问规则如下。

- 任务没有负责人时，只有管理员或未绑定成员的 Host 令牌可指派首任负责人或修改共同规划者。具名规划者仍可调整这类任务的优先级等非成员字段。任务已有负责人时，负责人也可调整成员。
- 私有任务允许管理员、受信验证器、该题负责人及共同规划者。任务缺少负责人时，规划者仍须有明确的共同规划关系，或另有符合该切片策略的证明者资格。独立项目快照默认只向项目内的规划者、管理员及受信验证器开放。若该快照声明 `project_members`，同时允许项目内具备证明者资格的成员。收紧独立项目快照时，先吊销原编号，再使用新编号登记更严格的切片。
- 若管理员为具名证明者开放 `active_claimers` 或 `project_members`，换签时检查对应题目的活跃租约或登记项目的成员关系。规划者也可凭相同的证明者资格获取其不负责的任务快照。签发前再次检查。回收资格可阻止新换签，已发放的 GitHub 链接在过期前仍可能有效。
- 发回短链前重新核对成员凭据和角色。快照数据库仅保存元数据与编号。应用日志记录换签成员、快照编号与链接解析结果，不记录短链、凭据或上游响应体。
- v1 登记需要一个 `olean-manifest.v1.json` 及 1 至 63 个从 `part-0001.olean.tar.gz` 起连续编号的分片。每件上限 180 MiB，含清单合计上限 8 GiB。客户端安装还要检查清单内的单文件布局声明。
- 同一 Host 最多并发请求 16 个私有链接。每份快照通常并发 4 个，超过 32 件且首个请求占位后仍有至少 8 个空位时可并发 8 个。每完成一个请求就补一个，返回顺序与登记一致。
- 私有快照先等待本机首个请求空位，3 秒内没有空位则返回 502，不扣额度。获得空位后预留一份额度，上游失败仍计一次。排队、预留和解析链接共用 25 秒预算，每个上游请求最多 8 秒。单片链接失效后重新申请整份快照也遵守此规则。
- 若等待数据库额度行锁时请求超时，解锁后预留会回滚。若数据库已经收到提交指令，超时或断线仍可能扣除一次额度，具体以数据库记录为准。
- 大快照可能耗时超过首个活动截止时间。持租约者应先用 `save_checkpoint` 保存真实工作进展并确认租约仍有效，再开始下载。单独续租不能替代首次活动。试点时需用授权测试仓验证真实 302、完整清单和超过 10 分钟的慢网续签，记录分片数与实际额度消耗。

### 维护模式（`host_maintenance`）边界

- 开启维护模式后，**仅 `POST /api/admin/maintenance` 保持豁免**（且仍校验 Admin 权限，非 Admin 返回 `403`）。
- 其余所有路由——包括 `GET /api/health`、`GET /api/runtime`、`GET /api/cluster/live`、`POST /mcp`、`/api/v4/projects`、`/api/tasks/{task_id}/credits`、`/api/admin/*`（含非 `POST` 访问 `/api/admin/maintenance`）——全部返回 `503 host_maintenance`。

---

## 二、从历史路由灰度配置迁移与回滚

### 优先级规则

```text
PROOFMESH_CAPABILITIES  >  PROOFMESH_RUST_ROUTES  >  PROOFMESH_RUST_TAKEOVER  >  默认 core-read
```

- **推荐写法**：
  - 最小只读验证：不设置 `PROOFMESH_CAPABILITIES`（仅 6 组只读）或显式设置 `PROOFMESH_CAPABILITIES=core-read`。
  - 标准生产控制面（对齐 `deploy/pm-host.env.example`）：`PROOFMESH_CAPABILITIES=core`。
  - 按需叠加可选能力：`PROOFMESH_CAPABILITIES=core,projects,admin-control,agents`。
  - 禁用全部可选路由组：`PROOFMESH_CAPABILITIES=none`。
- **兼容与告警**：仍设置 `PROOFMESH_RUST_ROUTES` 或 `PROOFMESH_RUST_TAKEOVER` 时，Host 会继续按旧语义解析并在启动日志输出 `WARN` 迁移提示；若同时设置了 `PROOFMESH_CAPABILITIES`，旧变量将被忽略并输出告警。已退役的 `research-closeout` / `closeout` / `verifiers` / `patrol` / `invites` / `github-device` / `auth-device` / `device` / `goldbach-ops` / `sync-health` / `goldbach-sync` / `reflux-congestion` / `goldbach-reflux` / `task-breaker` / `goldbach-breaker` 仍以告警方式忽略，不会放开其他默认路由。
- **回滚方式**：如部署脚本暂未切换，可将 `PROOFMESH_CAPABILITIES` 删去并恢复原 `PROOFMESH_RUST_ROUTES=...` 重启 `pm-host`，行为与旧版完全等价。

---

## 三、环境变量清单（按 `pm-host/src` 真实消费点盘点）

### 3.1 通用启动项

| 环境变量 | 默认值 | 敏感值 | 真实消费点 (`pm-host/src`) | 说明 |
| --- | --- | --- | --- | --- |
| `PROOFMESH_DATABASE_URL` | 无（必填，除非 `ALLOW_UNWIRED=1`） | 是（已脱敏） | `config/pg.rs` | PostgreSQL 16 连接串（统一支持 `DATABASE_URL` 兜底，冲突报错） |
| `PROOFMESH_RUST_PG_SCHEMA` | 无（使用库默认） | 否 | `config/pg.rs` | 独立 PG schema 隔离 |
| `PROOFMESH_RUST_BIND` | `127.0.0.1:8787`（模板 `8788`） | 否 | `config.rs` | Host 监听地址 |
| `PROOFMESH_RUST_ALLOW_PUBLIC_BIND` | `false` | 否 | `config.rs` | 允许监听非回环网卡的安全确认开关 |
| `PROOFMESH_CAPABILITIES` | 未设=`core-read`（模板=`core`） | 否 | `config/parsing.rs` | 统一路由能力配置（支持 `core`/`core-read`/`none` 及单项；已退役的 `goldbach-ops` 等令牌告警忽略） |
| `PROOFMESH_RUST_HOST_TOKEN` | 无 | 是（已脱敏） | `config.rs` | Host 级静态管理/Planner 令牌 |
| `PROOFMESH_RUST_MEMBER_TOKENS` | 无 | 是（已脱敏） | `config.rs`, `config/parsing.rs` | 静态成员令牌 `member_id:token:role[,role];...` |
| `PROOFMESH_ORIGIN` | 无 | 否 | `config.rs` | 浏览器访问来源（OAuth 回调与 Cookie CSRF 校验） |
| `PROOFMESH_RUST_GITHUB_LOGIN` | `false` | 否 | `config.rs` | 启用 GitHub 登录与会话读取 |
| `PROOFMESH_GITHUB_CLIENT_ID` | 无 | 否 | `config.rs` | GitHub App Client ID（须与 Secret 成对配置） |
| `PROOFMESH_GITHUB_CLIENT_SECRET` | 无 | 是（已脱敏） | `config.rs` | GitHub App Client Secret（成对配置） |
| `PROOFMESH_OLEAN_CACHE_TOKEN` | 无 | 是（仅记录是否配置） | `config.rs` | 私有缓存仓专用令牌，仅授予单仓 Contents 只读。未配置时私有快照换签返回 503，公开基座不依赖令牌。 |
| `PROOFMESH_OLEAN_GRANTS_PER_HOUR` | `30` | 否 | `config.rs` | 单个具名成员每个 UTC 整点小时的换签额度，取值 1 至 10000。各实例共享 PostgreSQL 计数。 |
| `PROOFMESH_OPEN_REGISTRATION` | 始终默认 `false`（无域名例外） | 否 | `config.rs` | 是否开放 GitHub 自助注册；必须显式设置 `1`/`true` 才开放，staging/prod 升级前须先行写入 env |
| `PROOFMESH_TRUST_PROXY_HOPS` | `0`（模板 `1`） | 否 | `config.rs` | 反向代理可信跳数（限流与来源 IP 解析） |
| `PROOFMESH_RUST_BACKEND` | `lean` | 否 | `config.rs` | 验证后端标识（`lean` 或 `mock`） |
| `PROOFMESH_RUST_BACKGROUND_TASKS` | 见右侧公式 | 否 | `config.rs` | 默认值为 `database_url.is_some() && (routes.contains(Mcp) \|\| (routes.contains(Projects) && (external_verifier.is_some() \|\| !delivery_verifiers.is_empty())))`；启停后台租约回收与外部 Verifier 对账（MCP、整题预检与 v4 交付） |
| `PROOFMESH_RUST_BACKGROUND_LOCK_FILE` | 无 | 否 | `config.rs`, `background/writers.rs` | 同机 Linux 双槽共享的持久空文件，须预建并指定规范绝对路径。要求 PostgreSQL 和后台任务均启用。仅协调后台写任务，详见[交接与分槽归档](../deploy/production/README.md#同机双槽交接后台任务) |
| `PROOFMESH_RUST_PUBLIC_DASHBOARD` | `true` | 否 | `config.rs` | 是否允许匿名访问公开大屏只读接口 |
| `PROOFMESH_RUST_PLANNER_CAN_CREATE_TASKS` | `true` | 否 | `config.rs` | 具名 Planner 建题启动默认值（支持在线覆盖） |
| `PROOFMESH_RUST_TASK_WELL_FORMEDNESS` | `off` | 否 | `config.rs` | 具名 Planner 新建 Lean 根题的类型检查。可填 `off`、`observe`、`enforce`。非空共享前奏始终强制检查 |
| `PROOFMESH_RUST_TASK_AUTO_PROOF` | `off` | 否 | `config.rs` | 独立的自动证明检查。可填 `off`、`observe`、`enforce`。建议先在隔离环境观察，详见[建题准入](WORKFLOW_AND_DISPATCH.md) |

### 3.2 运维、流量、归档、诊断与调优项

| 环境变量 | 默认值 | 真实消费点 (`pm-host/src`) | 用途 |
| --- | --- | --- | --- |
| `PROOFMESH_RUST_PG_MAX_CONNECTIONS` | `8`（模板 `16`） | `config/pg.rs` | PG 连接池上限（serve / `--migrate` 统一解析） |
| `PROOFMESH_RUST_PG_READ_MAX_CONNECTIONS` | 无（或 `0`） | `config/pg.rs`, `wiring/runtime.rs` | 可选只读 PG 连接池上限，`1..=64` 启用独立读池，未设、空串或 `0` 与主池共享 |
| `PROOFMESH_RUST_PG_STATEMENT_TIMEOUT_MS` | 无（库默认） | `config/pg.rs` | PG 语句超时毫秒数（`0` 或空串保持库默认不覆盖，有效范围 `1..=2147483647` ms，超限报错） |
| `PROOFMESH_MIGRATION_LOCK_TIMEOUT_MS` | `5000` | `migrate_cli.rs` | 仅迁移和只读清单检查，每次等待锁的上限为 1–2147483647 毫秒，见[停服窗口](host-rollback.md) |
| `PROOFMESH_RUST_TIMEOUT_SECS` | `30` | `config.rs` | HTTP 请求硬超时秒数 |
| `PROOFMESH_RUST_PUBLIC_LIVE_CACHE_SECS` | `2` | `config.rs` | 匿名大屏与 `/api/leaderboard` 快照缓存秒数（`0..=3600`，`> 0` 时启用有界 SWR；线上推荐 `5`–`10`） |
| `PROOFMESH_RUST_PRIVATE_LIVE_CACHE_SECS` | `min(public_live_cache, 2)` | `config.rs` | 登录态 `/api/cluster/live` 分区缓存秒数（`0..=3600`，`0` 退化为零延迟 singleflight；`> 0` 时启用有界 SWR；线上推荐 `5`–`10`） |
| `PROOFMESH_RUST_ALLOW_UNWIRED` | `false` | `config.rs` | 无数据库演示/只读启动开关（须配合静态凭据或 GitHub 登录） |
| `PROOFMESH_RUST_L1_SANDBOX` | `remote` | `config.rs` | `/api/health` 上报的 L1 沙箱模式（`auto`/`docker`/`bwrap`/`none`/`remote`） |
| `PROOFMESH_RUST_UNSAFE_HOST_L1` | `false` | `config.rs` | `/api/health` 上报的非安全本机 L1 标志 |
| `PROOFMESH_RUST_METACOGNITION` | `false` | `config.rs` | `/api/runtime`、`/api/web/bootstrap` 与 `/api/health` 暴露的元认知标志 |
| `PROOFMESH_RUST_CLIENT_ARTIFACTS` | `false` | `config.rs` | `/api/runtime` 暴露的客户端制品托管标志 |
| `PROOFMESH_INSTALLER_ORIGIN` | 无（托管制品时回退 `PROOFMESH_ORIGIN`） | `config.rs` | `/api/web/bootstrap` 暴露的客户端安装源 `http(s)://host[:port]`（严格白名单校验，丢弃含凭据/路径/超长值） |
| `PROOFMESH_BUILD_COMMIT` | 无（回退编译期内嵌 commit / 发布标记） | `config.rs`, `config/release.rs` | `/api/runtime` 与 `/api/web/bootstrap` 暴露的 7–40 位十六进制提交 SHA（严格白名单校验） |
| `PROOFMESH_DEPLOYED_AT` | 无（回退发布标记或版本化文件名） | `config.rs`, `config/release.rs` | `/api/runtime` 与 `/api/web/bootstrap` 暴露的 UTC 部署时间（接受 RFC 3339 或 `YYYYMMDDTHHMMSSZ`） |
| `PROOFMESH_RELEASE_FILE` | 无（自动探测同目录 `pm-host.release` / 上级 `release.json`） | `config.rs`, `config/release.rs` | 显式发布元数据文件绝对路径（上限 16 KiB，仅在显式环境变量未设时补齐 `commit`/`deployed_at`） |
| `PROOFMESH_RUST_TIER_OVERRIDES` | 无 | `config.rs`, `config/parsing.rs` | 首次导入全局模型分级覆盖规则 |
| `PROOFMESH_RUST_MEMBER_TIER_OVERRIDES` | 无 | `config.rs`, `config/parsing.rs` | 首次导入成员精确规则 |
| `PROOFMESH_RUST_MODEL_TIER_OVERRIDES_FILE` | 无 | `config/tier_file.rs` | [模型分级 JSON 文件](MODEL_TIERS.md#运行时更新模型分级)，主变量为空时兼容 `PROOFMESH_MODEL_TIERS_FILE`。启动读取，配置无效会阻止服务启动。启用 admin-control 后通过 `POST /api/admin/model-tiers/reload` 重读。更改路径须重启。环境基线仅首次导入，后续文件变更必须显式重载，重启不覆盖数据库，Rust Host 不支持 SIGHUP 或通用配置 reload。 |
| `PROOFMESH_RUST_RECLAIM_INTERVAL_SECS` | `5` | `config.rs` | 过期租约回收周期（`1..=300` 秒） |
| `PROOFMESH_RUST_LEASE_RECLAIM_COOLDOWN_SECS` | `300` | `config.rs` | 原持有成员重新领取同一节点的冷却秒数（整数 `0..=4294967295`，`0` 关闭）。所有 Host 使用同一配置，重启生效 |
| `PROOFMESH_RUST_LEASE_PREEMPTION_ENABLED` | `0` | `config.rs` | 长期占用租约抢占安全开关。必须显式设为 `1` / `true` 才开放 Prover 的两阶段抢占 |
| `PROOFMESH_RUST_LEASE_PREEMPTION_HOLD_THRESHOLD_SECS` | `3600` | `config.rs` | 连续持有触发抢占申请的阈值（`1..=86400` 秒） |
| `PROOFMESH_RUST_LEASE_PREEMPTION_GRACE_SECS` | `1800` | `config.rs` | 抢占申请后的原持有人宽限期（`1..=86400` 秒） |
| `PROOFMESH_RUST_LEASE_PREEMPTION_CLAIM_WINDOW_SECS` | `1800` | `config.rs` | 宽限期结束后的正式抢占确认窗口（`1..=86400` 秒） |
| `PROOFMESH_RUST_MCP_LEASE_TTL_SECS` | `1800` | `config.rs` | MCP 节点认领租约 TTL（`60..=86400` 秒） |
| `PROOFMESH_RUST_DISPATCH_GUARD_TTL_SECS` | `1800` | `config.rs` | v4 项目派发守卫租约 TTL（`60..=86400` 秒；`0` 禁用自动过期） |
| `PROOFMESH_RUST_RELEASE_AFTER_SUBMIT` | `0` | `config.rs` | 设为 1 允许原提交者自愿提前归还已受理正式证明占用的名额和实例槽位。关闭仅禁用入口，不影响锁题与后台结算 |
| `PROOFMESH_RUST_MAX_ACTIVE_LEASES_PER_MEMBER` | `4` | `config.rs` | 普通成员及实例认领时的成员活跃租约上限（正整数），每个实例仍限一份 |
| `PROOFMESH_RUST_MAX_ACTIVE_LEASES_PER_PLANNER` | `16` | `config.rs` | 非实例 Planner/Admin 的活跃租约上限（正整数），含强制接管和保留子节点。具名 Planner 指定领取他人管理的课题时按普通成员上限执行 |
| `PROOFMESH_TRAFFIC_MODE` | `observe` | `config/parsing.rs` | 查询限流模式（`off` / `observe` / `enforce`）。默认只观察。所有模式只作用于查询，与[提交上限](INTERFACE_CONTRACT.md#lean-提交上限)独立 |
| `PROOFMESH_TRAFFIC_MEMBER_BPS` | `262144` | `config/parsing.rs` | 单成员查询响应出流量配额（字节/秒），与骨架字节上限独立 |
| `PROOFMESH_TRAFFIC_GLOBAL_BPS` | `4194304` | `config/parsing.rs` | 进程全局查询响应出流量配额（字节/秒） |
| `PROOFMESH_TRAFFIC_REQUEST_UNITS_PER_SEC` | `4` | `config/parsing.rs` | 查询单位每秒补充速率 |
| `PROOFMESH_TRAFFIC_BURST_SECONDS` | `8` | `config/parsing.rs` | 令牌桶突发容忍秒数 |
| `PROOFMESH_TRAFFIC_DAILY_BYTES` | `0`（关闭） | `config/parsing.rs` | 可选 UTC 每日查询字节上限 |
| `PROOFMESH_ARCHIVE_DIR` | 无 | `config/observability.rs`, `checkpoint_sink.rs` | 本地持久化检查点归档目录（Unix，须 `0700`）。双槽实例各用独立目录，见[可选 systemd 配置](../deploy/production/pm-host-archive.conf.example) |
| `PROOFMESH_ARCHIVE_BUDGET_BYTES` | `4 GiB`（`4294967296`） | `config/observability.rs`, `checkpoint_sink.rs` | 归档磁盘预算字节上限（非法非整数启动报错） |
| `PROOFMESH_CHECKPOINT_LOG` | `false` | `config/observability.rs`（经 `pm_domain` 常量） | 启用 JSONL 检查点诊断日志 |
| `PROOFMESH_CHECKPOINT_LOG_PATH` | stderr | `config/observability.rs`（经 `pm_domain` 常量） | 检查点日志输出文件路径 |
| `PROOFMESH_CHECKPOINT_SLOW_MS` | `250` | `config/observability.rs`（经 `pm_domain` 常量） | 慢阶段标记阈值（毫秒） |

### 3.3 外部 Verifier 与多档派发

以下环境变量由 `rust/crates/pm-host/src/config/verifier.rs` 解析消费。

#### 主外部 Verifier 通道（`PM_VERIFY_*`）

任意设置以下变量之一时，`PM_VERIFY_URL`、`PM_VERIFY_SUBMIT_TOKEN`、`PM_VERIFY_RECEIPT_KEY`、`PM_VERIFY_WORKER_ID` 均必填（fail-closed 校验）。

| 环境变量 | 默认值 | 敏感值 | 用途与约束 |
| --- | --- | --- | --- |
| `PM_VERIFY_URL` | 无 | 否 | 统一 `pm-verifier-server` 内部队列地址（HTTPS 或回环 HTTP origin） |
| `PM_VERIFY_SUBMIT_TOKEN` | 无 | 是 | 提交鉴权令牌（`>= 32` 个 ASCII 可打印非空白字符） |
| `PM_VERIFY_RECEIPT_KEY` | 无 | 是 | 回执 HMAC-SHA256 验签主密钥（`>= 32` 字符，且须与 `PM_VERIFY_SUBMIT_TOKEN` 不同） |
| `PM_VERIFY_RECEIPT_FALLBACK_KEYS` | 无 | 是 | 逗号分隔的轮换回执备用密钥（每项 `>= 32` 字符且与提交令牌不同） |
| `PM_VERIFY_WORKER_ID` | 无 | 否 | 目标 Worker ID；仅 `lean4:l1` 或 `lean4:l1-glue` 池模式下可设为 `*` |
| `PM_VERIFY_CAPABILITY` | `lean4:l1` | 否 | 主通道能力标识（项目专用能力须改用 `PM_VERIFY_DELIVERY_LANES`） |
| `PM_VERIFY_ENVIRONMENT` | `lean436` | 否 | 绑定的验证环境 ID |
| `PM_VERIFY_REQUIRED_MODULES` | 无 | 否 | 逗号分隔的必检 Lean 模块名（最多 128 项、8192 字节）；仅支持纯数据 `lean4:l1` 且与 `PM_VERIFY_PLANS` 互斥 |
| `PM_VERIFY_RECONCILE_INTERVAL_MS` | `2000` | 否 | 后台对账轮询周期（`100..=60000` 毫秒；未配置 `PM_VERIFY_*` 时禁止单独设置） |

#### 同主机计划目录模式（`PM_VERIFY_PLANS` 等）

仅当 `PM_VERIFY_CAPABILITY` 为 `lean4:l1` 或 `lean4:l1-glue` 时可用；任设其中一项即进入同主机计划模式，路径均须为不含 `..` 的绝对路径。

| 环境变量 | 默认值 | 用途与约束 |
| --- | --- | --- |
| `PM_VERIFY_PLANS` | 无 | 启用同主机模式必填；Host 以 `0640` 原子写入执行计划 JSON 的共享目录 |
| `PM_VERIFY_LEAN_BIN` | 无 | 启用时必填；`lean` 可执行文件绝对路径 |
| `PM_VERIFY_LAKE_BIN` | 无 | 可选；`lake` 可执行文件绝对路径 |
| `PM_VERIFY_LEAN_DIR` | 无 | 启用时必填；受控 Lean 项目目录绝对路径 |
| `PM_VERIFY_LEAN_TOOLCHAIN` | 无 | 启用时必填；须匹配 `leanprover/lean4:v<major>.<minor>.<patch>[-rc<n>]` |
| `PM_VERIFY_LAKE_MANIFEST_SHA256` | 无 | 启用时必填；64 位小写十六进制 `lake-manifest.json` 摘要 |
| `PM_VERIFY_PROJECT_REVISION` | 无 | 启用时必填；40 位小写十六进制项目提交 SHA |
| `PM_VERIFY_LEAN_TIMEOUT_SECS` | `60` | Lean 编译超时秒数（`1..=600`） |
| `PM_VERIFY_LEAN_MEMORY_MB` | `1024` | Lean 编译内存上限 MiB（`256..=32768`） |

#### 负向金丝雀隔离回调

| 环境变量 | 默认值 | 敏感值 | 用途与约束 |
| --- | --- | --- | --- |
| `PM_VERIFY_QUARANTINE_TOKEN` | 无（`PM_VERIFY_WORKER_ID=*` 时必填，fail-closed） | 是 | 配置后自动挂载 `POST /internal/verifiers/quarantine`；须 `>= 32` 字符、不得以 `pmt_` 开头，且不得与 `PM_VERIFY_*` 秘钥重复（废弃别名 `PM_VERIFY_HOST_CALLBACK_TOKEN`，两键冲突报错） |

#### v4 项目多档派发（`PM_VERIFY_DELIVERY_LANES` 及 `PM_VERIFY_<LANE>_*`）

`PM_VERIFY_DELIVERY_LANES` 接受逗号分隔的档位名：`L1`（`lean4:l1`）、`L1_GLUE`（`lean4:l1-glue`）、`AXIOMS`（`lean4:axioms`）、`L2`（`lean4:l2`）、`BUILD_L1`（`lean4:module-build`）、`BUILD_L2`（`lean4:module-build`）、`CERTIFICATE`（`lean4:certificate`）。各档能力由档位名固定，不得与主通道 `PM_VERIFY_CAPABILITY` 冲突；仅支持纯数据载荷（全档禁止 `PLANS` 与 `*` Worker；5 个专用档位另禁止 `REQUIRED_MODULES`）。通用学科 Runner 档位另可通过 `PM_VERIFY_RUNNER_LANES` 配置。

| 环境变量（`<LANE>` 为已启用档位名） | 默认值 | 敏感值 | 用途与约束 |
| --- | --- | --- | --- |
| `PM_VERIFY_DELIVERY_LANES` | 无 | 否 | 逗号分隔的启用档位列表 |
| `PM_VERIFY_<LANE>_PROJECT_ID` | 无（必填） | 否 | 该档位绑定的单一目标项目 ID（禁止通配） |
| `PM_VERIFY_<LANE>_ENVIRONMENT` | 无（必填） | 否 | 该档位环境 ID（`BUILD_L1`/`BUILD_L2` 须分别以 `:build-l1` / `:build-l2` 结尾） |
| `PM_VERIFY_<LANE>_URL` | 无（必填） | 否 | 独立队列地址（HTTPS 或回环 HTTP origin，不得与其他档位或主通道复用） |
| `PM_VERIFY_<LANE>_WORKER_ID` | 无（必填） | 否 | 固定 Worker ID（禁止 `*`，且不得与其他档位或主通道复用） |
| `PM_VERIFY_<LANE>_SUBMIT_TOKEN` | 无（必填） | 是 | 独立提交令牌（`>= 32` 字符、非 `pmt_` 前缀且不得复用） |
| `PM_VERIFY_<LANE>_RECEIPT_KEY` | 无（必填） | 是 | 独立回执验签主密钥（`>= 32` 字符、非 `pmt_` 前缀且不得复用） |
| `PM_VERIFY_<LANE>_RECEIPT_FALLBACK_KEYS` | 无 | 是 | 可选；逗号分隔的轮换备用回执密钥（非 `pmt_` 前缀且不得复用） |
| `PM_VERIFY_<LANE>_RECONCILE_INTERVAL_MS` | `2000` | 否 | 该档位后台对账轮询周期（`100..=60000` 毫秒） |

### 3.4 历史兼容与迁移过渡项

以下旧键在未配置对应新键时仍可作为兜底读取（通常伴随 `WARN` 提示），待线上环境清理完成后移除：

| 环境变量 | 替代配置 | 兼容行为与告警 |
| --- | --- | --- |
| `PROOFMESH_RUST_ROUTES` | `PROOFMESH_CAPABILITIES` | 继续支持，启动输出 `WARN` 提示迁移；同时设置 `PROOFMESH_CAPABILITIES` 时被忽略 |
| `PROOFMESH_RUST_TAKEOVER` | `PROOFMESH_CAPABILITIES` | 继续支持（允许空串），启动输出 `WARN` 提示迁移 |
| `PROOFMESH_DB_SCHEMA` | `PROOFMESH_RUST_PG_SCHEMA` | 未设新键时兜底并输出 `WARN`；两键冲突直接拒绝启动 |
| `PROOFMESH_TOKEN` | `PROOFMESH_RUST_HOST_TOKEN` | 未设新键时作为 Host 令牌兜底 |
| `PROOFMESH_TOKENS` | `PROOFMESH_RUST_MEMBER_TOKENS` | JSON 名册兜底（当 `PROOFMESH_RUST_MEMBER_TOKENS` 未设） |
| `PROOFMESH_TOKENS_FILE` | `PROOFMESH_RUST_MEMBER_TOKENS` 或数据库成员表 | 0600 JSON 名册文件兜底 |
| `DATABASE_URL` | `PROOFMESH_DATABASE_URL` | `pm-host` 全入口（serve / `--migrate` / `--check-migrations`）统一兜底；与 `PROOFMESH_DATABASE_URL` 冲突时拒绝启动 |

### 3.5 已退役 / 启动告警忽略变量

以下变量已随内置验证队列、巡检、签名索引、独立草稿/池服务与旧事件外发表（迁移 `0038`）退役（见 `pm-host/src/config.rs`）。若非空存在于环境中，Host 会在启动日志输出 `WARN` 并直接忽略，以保证滚动升级兼容；运维应在确认新配置生效后从 `/etc/proofmesh/pm-host.env` 清理：

| 已退役环境变量 | 退役说明与替代方式 |
| --- | --- |
| `PROOFMESH_RUST_PATROL_INTERVAL_SECS` | 巡检已退役（`#1019`，迁移 `0027` 删除巡检表） |
| `PROOFMESH_IMPORT_SIGNATURE_INDEX` | 已退役（`#1019`），改用 `/api/v4/projects/{project}/knowledge` |
| `PROOFMESH_TOOLKIT_CATALOG` | 已退役（`#1019`），改用 `/api/v4/projects/{project}/knowledge` |
| `PROOFMESH_VERIFIER_BASELINE_POLICY` | 已退役（`#1018` / `#1051`，内置 Verifier 迁出） |
| `PROOFMESH_RUST_QUEUE_POLL_MS` | 已退役（`#1018` / `#1051`，内置队列 LISTEN 摘除） |
| `PROOFMESH_RUST_WORKER_STALE_SECS` | 已退役（`#1018` / `#1051`，内置 Worker 池摘除） |
| `PROOFMESH_RUST_JOB_LEASE_TTL_SECS` | 已退役（`#1018` / `#1051`，内置验证作业队列摘除） |
| `PROOFMESH_RUST_NATIVE_VERIFICATION` | 已退役（`#1018` / `#1051`，避免与已退役 `verifiers` 路由冲突） |
| `PROOFMESH_EVENT_CONSUMER` | 已退役（迁移 `0038` 删除 `node_event_outbox` 表） |
| `PM_DRAFT_URL` | 已退役；草稿与正式 L1 统一经 `PM_VERIFY_URL` 对接 `pm-verifier-server` |
| `PM_DRAFT_SUBMIT_TOKEN` | 已退役；统一使用 `PM_VERIFY_SUBMIT_TOKEN` |
| `PM_VERIFIER_POOL_URL` | 已退役；统一从 `PM_VERIFY_URL/v1/stats` 获取池遥测 |
| `PM_VERIFIER_POOL_TOKEN` | 已退役；不再单独配置池查询令牌 |
