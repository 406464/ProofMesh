# 集群运维、安全边界与团队部署

本文汇总 Host 实时大屏、两档自由组合邀请码、L1 沙箱安全边界、外部验证服务对接、Host 升级、团队部署以及 Goldbach 协作边界。日常证明与调度工作流见[协作工作流与分层派发](WORKFLOW_AND_DISPATCH.md)，角色上手见[五分钟角色指南](ROLE_GUIDES.md)。

## 查询流量与限流

Rust Host 默认使用 `PROOFMESH_TRAFFIC_MODE=observe`。先在 staging 观察一个覆盖峰值和空闲的周期，
再按正常成员的流量和突发需求调整[环境变量](../deploy/pm-host.env.example)。配置随 Host 启动读取。
`enforce` 会对超额查询返回 HTTP 429，`off` 关闭计量和限流。切回 `observe` 可恢复放行并继续观察。

管理员通过 `GET /metrics` 查看 `proofmesh_query_{requests,body_bytes,over_limit,rejected}_total`。
按 `kind`、`member` 和 `route` 分组，依次记录查询次数、放行正文大小、超额次数、实际拒绝次数。
观察模式下，模拟被拒的请求照常返回并统计正文，模拟余额只扣除本应放行的请求。
用 `sum by (route) (rate(proofmesh_query_body_bytes_total[5m]))` 查看近五分钟各接口的平均字节率。
可按成员比较超额比例，确认正常查询、续租和提交都不受影响，再开启拦截。

计量范围是下列查询在 Host 发给代理时的响应正文。统计 HTTP 200 和 304。
HEAD 和 304 只消耗查询单位。即使之前的响应造成字节桶欠费或超出每日字节预算，仍可在查询次数额度内访问。
反向代理还可压缩正文。核对公网费用时，应同时看云厂商的公网出站统计。
迁移开关将整个路由交给兼容服务时，该路由绕过本策略。通过 Rust 鉴权、随后转发的 MCP
只读工具仍计量。流式响应按实际数据帧扣款，已放行的流不会被截断，因而可能临时超额。

- 每个成员的所有实例共用一个查询次数桶和一个字节桶。匿名大屏共用公开桶，无成员标识的已认证身份另计。最多单列 4096 个身份，后续新成员共用溢出桶。
- 每秒默认增加 4 个查询单位。任务详情和 `get_task_overview` 每次扣 8 个，集群大屏、排行榜、`get_cluster_verifiers` 和 `get_leaderboard` 扣 4 个，任务列表、调度队列、`list_tasks` 和 `get_dispatch_queue` 扣 2 个，`get_task_summary` 扣 1 个。支持增量摘要的 Planner 优先传 `since_change`。
- 成员字节桶每秒补充 256 KiB，所有查询共用的全局桶每秒补充 4 MiB。各桶默认可累积 8 秒额度。单次响应超过容量时，满桶允许通过一次，之后补足所欠额度再放行。鉴权和响应生成在扣费前完成，限流节省响应流量，查询仍会执行。
- 可选的每日查询预算以 UTC 零点为界，默认关闭。预算和指标只在单个 Host 进程内累计，重启清零。设定时应覆盖最大一次完整查询。认领、续租、验证、提交、Worker 心跳和结果回传均不进入上述桶。

### 核对数据库等待与已取消的看板读取

在隔离 PG16 中运行 `cargo test --locked --manifest-path rust/Cargo.toml -p pm-data --lib cancelled_begin_does_not_leave`。设置 `PROOFMESH_DATABASE_URL` 与 `PROOFMESH_REQUIRE_PG_TEST=1`。测试只配置一个池连接，用独立会话短暂持有事务启动所需的测试锁。确认读请求已经到达 PostgreSQL 后取消，再在原后端进程执行写操作，并核对后续读取仍为只读的可重复读事务。

如果上报偶发 500，按 PostgreSQL 后端 PID 对齐 `there is already a transaction in progress`、`cannot execute SELECT FOR UPDATE in a read-only transaction` 与请求时刻。应用切换时排空旧进程及连接池，让新进程建立干净连接。无需改动数据库的默认事务隔离级别。

短期采样可在 Host 的 `RUST_LOG` 中追加 `sqlx::pool::acquire=debug`。SQLx 0.8.6 的 `aquired_after_secs` 是成功获取连接的耗时（秒），包含必要的连接建立和检查。单独统计获取超时，用 `pg_stat_activity` 的 `wait_event_type='Lock'` 抽样锁等待，用 `pg_stat_statements` 的执行耗时核查慢查询。采样后移除该日志选项。对共享数据库使用前后两次统计的差值，避免重置集群计数。

## GitHub 登录与旧 Token 迁移

Rust Host 原生提供 GitHub Web 登录。设置 `PROOFMESH_RUST_GITHUB_LOGIN=1` 并配置下表各项。账号绑定和设备撤销通过 `/auth/github/account` 处理。仅 `/auth/github/device/*` 需要在 `PROOFMESH_CAPABILITIES`（旧别名 `PROOFMESH_RUST_ROUTES`）中加入 `github-device`。完整能力分类与环境变量清单见[Host 路由能力与环境变量参考](HOST_CONFIG_REFERENCE.md)。

为每台团队 Host 配置自己的 GitHub App，将用户授权回调 URL 设为 `https://proof.example.org/auth/github/callback`。登录只需要读取当前 GitHub 账号的数字 ID 和用户名，无需授予仓库读写权限。在 Host 进程环境中设置以下值并重启。

| 环境变量 | 用途 |
| --- | --- |
| `PROOFMESH_ORIGIN` | Host 对外的 HTTPS 来源，如 `https://proof.example.org`。此登录流程要求部署在域名根路径，本机回环测试可用 HTTP。 |
| `PROOFMESH_GITHUB_CLIENT_ID` | 该 App 的 Client ID |
| `PROOFMESH_GITHUB_CLIENT_SECRET` | 该 App 的 Client secret，通过 Host 的秘密配置提供 |

Host 使用一次性 state 和 PKCE 完成授权，读取用户资料后即丢弃 GitHub access token。Host 通过 Secure、HttpOnly、SameSite=Lax 的 Cookie 保存 8 小时网页会话，数据库只保存凭据摘要。通过 Cookie 发起的写请求需要匹配配置的来源。启用身份认证后，重启或移除 GitHub 配置仍会要求凭据。

**首次管理员与本机恢复。** 核对管理员的 GitHub 数字 ID 和 ProofMesh 成员 ID，在仍提供 `proofmesh.github_auth` 模块的兼容服务环境中指定实际使用的 PostgreSQL DSN。例如：

```sh
python -m proofmesh.github_auth --db "$PROOFMESH_DATABASE_URL" --github-id 123456 --member lead --confirm
```

该命令绑定或恢复指定管理员，并撤销该账号已有网页会话。GitHub 服务不可用时，在 POSIX Host 上追加 `--session-file /private/path/recovery.token`，将 15 分钟有效的管理凭据写入一个新文件（权限 0600），可用它连接管理台。本机恢复会记录审计事件。

**审核绑定。** 在 `/admin` 的「GitHub 成员迁移」中核对申请的 GitHub 数字 ID、原成员 ID 与角色，再核准或拒绝。核准时 Host 会重新检查旧凭据是否有效。原租约和贡献沿用原成员 ID。旧验证角色仅迁移为草稿验证权限，可信验证权限须重新授权。

**提升验证权限。** 先部署启用 `admin-control` 路由组和 GitHub 登录的 Rust Host，再更新管理面板。在「已绑定成员」中保留主角色，只将 `draft_verifier` 改为 `trusted_verifier`。确认「设为可信验证成员」后，该账号已有的所有草稿验证设备沿用原凭据，Worker 下次心跳时更新信任状态。Prover 设备和实例会话继续有效。Worker 设置的 `--only-own` 仍然生效，成员希望共享算力时可改用 `--no-only-own` 重启。若面板提示停用凭据，请先核对版本和所选角色。其他角色调整和移除成员仍会停用该成员的旧凭据。

**选择截止日期。** 启用 GitHub 登录默认保留旧凭据兼容模式。管理台列出旧凭据的持有人、使用时间和迁移状态。先确认常驻客户端和验证设备已有可用的后续接入方式，再由已绑定的 GitHub 管理员点击「开始 30 天旧令牌过渡期」。此操作立即停止旧式邀请码兑换，GitHub 登录后仍可凭邀请加入；30 天后，旧 Token 登录和绑定申请均停止。期限保存在数据库中，重启和重复点击都不会延长。需要长期使用旧 Token 的部署可继续使用兼容模式。

## 管理员控制台

控制台和实时大屏由独立的 proofmesh-web 提供。Caddy 将安装脚本、`client-bundle.json` 与 `client.pyz` 等下载请求送到 Engine 入口。提供下载的部署应确认该入口能转发到托管同一版本 Client 制品的服务。见下文的[同域部署与切换](#caddy-与-pm-host-的同域部署)。

在 Host 的 `/admin` 打开控制台，或在大屏导航选择「管理员」。使用具名 Admin 或 Host 单令牌连接。远程浏览器使用 HTTPS，本机可使用回环地址。经过反向代理时，将 `PROOFMESH_ORIGIN` 设为浏览器访问的完整来源，例如 `https://proof.example.org`，以便保存配置。浏览器在本地存储中按 Host 保存连接令牌，有效期从连接时起算七天。刷新后通过 Bearer 请求恢复身份，过期后需要重新连接。点击「清除令牌」或「退出管理」可清除保存的令牌和页面中的管理数据。

**在线调整。** 每项设置列出当前值、启动值和生效范围。输入新值后点「应用」，或用「恢复启动值」撤回覆盖。多个管理员修改同一项时，过期的提交会提示重新编辑。Host 日志记录操作者、配置名和变更前后的值。

| 在线设置 | 界面取值 | 启动配置 |
| --- | --- | --- |
| 具名普通 Planner 优先级上限 | 1–100 | `PROOFMESH_PLANNER_PRIORITY_CAP` |
| 每位成员的活跃租约上限 | 1–256 | `PROOFMESH_MAX_ACTIVE_LEASES_PER_MEMBER` |
| HTTP 连接上限 | 1–65536 | `--max-connections` |
| 本机编译并发 | 1–1024 | `--max-concurrent-checks` 或 verifier.json 的 `max_concurrency` |
| 模型分级覆盖 | 模型名或 glob 到 S/A/B/C 的 JSON 对象 | `--model-tiers-file` |
| 匿名大屏缓存秒数 | 0–3600，支持小数 | `--public-live-cache-seconds` |
| 远程池本机验证优先窗口 | 0–300 秒 | `--affinity-grace` |
| 节点租约、首次活动期限 | 各 1–604800 秒 | `--lease-ttl`、`--initial-activity-ttl` |
| L1 / L2 超时 | 各 1–86400 秒 | `--l1-timeout`、`--l2-timeout` |
| 本地 L1 CPU / PID 限额 | 1–1024 / 1–65536 | `--l1-cpus`、`--l1-pids-limit` |
| 远程验证作业租约 | 1–86400 秒 | `--job-lease-ttl` |
| 元认知监控 | 开 / 关 | `--metacognition` |
| 成员 Planner 建题 | 开 / 关 | `--[no-]planner-can-create-tasks`，默认开，Host 和管理员始终可建题 |
| 重拆提案审批、探索候选采用审批 | 各自选择 Host / Planner / 无需审批 | `--replan-approval`、`--exploration-approval`，默认 Host，旧选项 `--allow-agent-approve-replan` 为两项提供 Planner 启动值 |
| 协同探索启用权限 | Host / 课题负责人 / 无需审批 | `--exploration-access`，默认 Host，无需审批时具名新课题自动开启探索 |
| 远程池每位成员的在途作业上限 | 1–256 | `PROOFMESH_MAX_INFLIGHT_JOBS_PER_MEMBER` |

Host 默认将面板覆盖值保存在 PostgreSQL，同一 schema 的 Host 会刷新这些设置。需要单机文件模式时可指定 `--admin-settings-file /var/lib/proofmesh/admin-settings.json`。文件的父目录需由服务账户控制并可写。Host 先载入常规配置，再应用保存的覆盖值。切换到本地验证时保留远程池的覆盖值，重新启用远程模式后生效。文件写入失败时保留原配置。`--db` 离线工具和独立 Worker 读取各自的配置。

### 即时调整和凭据轮换

在「在线配置」调整连接数、本机编译并发和模型分级，点击「应用」即生效。调低容量时，已接入的连接和正在运行的编译继续执行，后续请求按新上限准入。调高编译并发会唤醒等待的任务。远程 Worker 保留专用连接槽位。模型分级更新影响后续查询和派发。

部署者也可以直接修改已配置的文件。Host 在接收新连接前及空闲轮询时检查文件变化。

| 修改内容 | 操作 |
| --- | --- |
| Host 单令牌 | 原子替换 `--host-token-file` 指定的单行文本文件。该文件优先于 `--token` 和环境变量。已有私有 Host 参数文件的部署也可直接轮换其中的 `--token`。各来源的令牌均须为非空可打印 ASCII，首尾无空白。以连字符开头的值可照常分行填写。若值恰好是一个选项名或其缩写，可在一行写成 `--token=值`。 |
| 静态成员凭据 | 原子替换 `--tokens-file` 指定的 0600 JSON 名册。新凭据随下一次连接生效，已通过鉴权的请求继续处理。配置了独立 Host 令牌时，可保存空对象 `{}` 撤销全部静态成员。凭据文件校验失败时继续使用上一套有效凭据。 |
| 模型分级 | 更新 `--model-tiers-file` 的内容。有控制台覆盖时优先使用覆盖值，恢复部署值时采用文件的最新有效规则。 |
| 两项容量 | 修改 Host 参数文件内的 `--max-connections` 或 `--max-concurrent-checks`。使用 verifier.json 配置本机并发时，直接更新其中的 `max_concurrency`。 |

单独变更 Host 参数文件中的这两项容量和已有令牌会自动应用。同时编辑其他部署参数时，使用下方的整批重载，可让同批配置一起切换。命令行显式值仍优先于参数文件。仅通过父进程环境传入的令牌可在部署时迁入上述私有文件。

文件更新失败后，Host 保留当前有效值，并每隔约一秒重试。依赖文件修正或数据库恢复后，待应用的更改会自动生效。

### 重载部署配置

示例 systemd 单元从 `/etc/proofmesh/host.args` 加载参数。准备好 `/etc/proofmesh` 目录后，在仓库根目录以 root 执行下列命令，按需建立服务账户可读的参数文件。[参数文件示例](../deploy/host.args.example)

```sh
if [ ! -e /etc/proofmesh/host.args ] && [ ! -L /etc/proofmesh/host.args ]; then
    install -o root -g proofmesh -m 0640 deploy/host.args.example /etc/proofmesh/host.args
fi
```

模板选择 Lean 后端。如果升级时已有参数文件，沿用该文件，并把需要通过重载生效的既有命令行设置迁入其中。示例单元通过 `/etc/proofmesh/server.env` 读取 `PROOFMESH_DATABASE_URL`。默认成员文件为 `/etc/proofmesh/members.json`，可通过环境文件中的 `PROOFMESH_TOKENS_FILE` 设置路径。默认本地状态目录为 `/var/lib/proofmesh`。安装或修改单元文件后，执行 `systemctl daemon-reload`，再启动或重启服务以加载新的启动参数。

手动启动时也可以传入 `proofmesh-server --host-args-file /etc/proofmesh/host.args`。参数文件每行一个参数或值，Host 服务账户需要读取权限。例如下面四行将节点租约设为 900 秒、本机编译并发设为 4。

```text
--lease-ttl
900
--max-concurrent-checks
4
```

编辑并保存文件后，点击管理页「重载部署配置」，或向 Host 进程发送 `SIGHUP`。示例 systemd 单元提供 `systemctl reload proofmesh`。管理员 API 接受 `POST /api/admin/reload` 和 JSON 空对象，返回 202 表示已排队。管理页会显示最终结果。重载期间新请求可能短暂收到 503，在途请求结束后，Host 在原 PID、监听套接字和 PostgreSQL 连接上切换配置。校验或读取失败时整批保留原值，修复后可再次重载。

远程模式下，重载准入基线会将排队的证书作业迁至新基线，保留合并版本和源码。若仍有 Worker 持有效租约按旧基线制证，Host 拒绝本次基线切换，待作业结束后可重试。停用准入策略前也需先清空未完成的证书作业。

| 配置范围 | 生效方式 |
| --- | --- |
| 代理层数、浏览器来源、匿名大屏 | 参数文件中调整 `--trust-proxy-hops`、`--origin`、`--public-dashboard` 后重载。 |
| Host 凭据、静态成员、模型分级、导入签名索引、验证准入策略 | 重载重新读取部署者指定的文件并重建身份、脱敏、分级和签名视图。已有邀请码、动态令牌和任务策略继续通过原管理接口修改。 |
| 本机验证环境 | 可重读 `--config` 指定的 verifier.json，或在参数文件修改自动发现、项目、工具链、Goldbach / Toolkit 目录、沙箱、镜像、内存、CPU、PID 和编译并发。Host 重新执行启动时的沙箱检查。 |
| 远程验证、派发和默认预算 | 支持远程 L2、心跳过期、作业租约、亲和窗口、在途配额、优先级、领取配额及 `--default-max-verify-attempts`（0 表示无默认上限）。同一后端可在本地和远程模式之间切换，须先完成队列和已认领作业，包括证书作业。 |
| 固定的启动资源 | 监听地址、端口、PostgreSQL 库绑定部署实例。`--seed-demo` 是一次性导入。Lean / mock 变更会改变已有验证结果的证据含义，单次运行固定后端。 |
| 独立进程 | Worker 的身份、心跳、轮询、验证环境、客户端 MCP 连接与预算，以及反向代理和 systemd 配置，由各自进程管理，调整无需重启 ProofMesh Host。 |

同一参数以命令行显式值优先，其次为参数文件。涉及验证器 JSON 与环境默认值的参数沿用启动时的优先级。直接写在 ExecStart 的参数要迁入文件才能通过编辑热改。外部 shell 或 systemd 对环境变量的更改无法更新运行中进程的环境。管理页设置优先于部署值，恢复启动值会采用最近一次生效的部署值。

**监控与配置入口。** 控制台每 5 秒更新在线角色数量、验证队列及槽位、验证通过率、活跃任务与租约、待审批提案和集群告警。通过率包含后端标识，尚无验证记录时显示「—」。草稿输入在自动刷新时保留。

| 管理对象 | 在哪里查看或调整 |
| --- | --- |
| Host 监听、代理、身份来源、公开大屏、Agent 审批、元认知开关、模型分级、租约和默认验证预算 | 「部署配置与生效值」列出数值、状态和启动参数。数据库位置在 `--db` 指定，`--seed-demo` 在启动阶段导入演示任务。 |
| 本机编译及远程验证池 | 同一面板按运行模式显示 L1/L2 超时、后端、沙箱与资源限制或远程作业租约及心跳期限。镜像、私有目录和凭据仅显示配置状态或数量。 |
| 成员身份、邀请码、可信算力 | 「管理邀请码与成员信任」可签发、撤销或授权。静态身份由部署者维护。 |
| 任务策略及节点 | 「管理任务策略与节点」可调整任务优先级、暂停派发、调整节点路由和审批重拆。任务负责人、协作 Planner 和标签通过 `update_task_policy` 管理。 |
| 运行时长、任务进展、验证记录、贡献排行、成员自报 Token 和共享公告 | 「查看集群明细」进入实时大屏。工作台提供单题详情、验证池和派发队列。 |
| 参与者验证节点（镜像、资源、自动更新） | 在 [Client](https://github.com/ProofMesh-org/proofmesh-client#独立验证节点verifier) 安装器里管理（默认固定镜像版本，可选 Watchtower 自动更新）；服务端档位、自检与资源预算见 [ProofMesh-Verifier](https://github.com/ProofMesh-org/ProofMesh-Verifier) 文档。 | |
| 客户端接入、角色与预算 | 成员通过接入向导配置 Host 地址、令牌环境变量和模型，通过 MCP stdio 参数设置调用数和时间预算。 |

只读接口为 `GET /api/admin/overview`（监控摘要与配置）和 `GET /api/admin/settings`（配置）。`POST /api/admin/settings` 接收 `key`、读取时的 `expected` 与新 `value`，传 `null` 恢复启动值。三个接口均校验管理员凭据，匿名本机模式也需先配置管理员身份才能使用。

Rust Host 的 `AdminControl` 路由组目前开放 `planner_can_create_tasks`（布尔值），控制具名 Planner 的建题权限。启动值读取 `PROOFMESH_RUST_PLANNER_CAN_CREATE_TASKS`，默认 `true`。GET 按键返回 `value`（当前生效值）、`startup`、`overridden` 和 `version`。POST 的 `expected` 使用该版本；传 `null` 清除覆盖后仍保留版本。收到 HTTP 409 时重新读取再编辑。其余部署参数沿用各自的启动或专用管理入口。

要在空集群预先启用协同探索，可在 Host 的环境文件设置 `PROOFMESH_EXPLORATION_BY_DEFAULT=1` 后重启，或在启动时传入 `--exploration-by-default`。管理员可在「部署配置与生效值」核对该设置。具名 Planner 或 Admin 创建的任务会自动开启，管理员仍可逐题关闭。

## Host 实时集群大屏

打开 Host 的 `/live` 或 `/status` 查看在线 Planner、Prover、Verifier、编译槽位、累计运行指标、成果榜及验证动态。点击任务卡片进入工作台，在「快速拉人加入」管理邀请码并复制 Linux 或 Windows 安装命令。页面每 5 秒刷新，Host 运行时长每秒更新。

黑板只支持 PostgreSQL。把 DSN 放进 Host 的环境文件 `PROOFMESH_DATABASE_URL`（示例 `postgresql://proofmesh:proofmesh@127.0.0.1:5432/proofmesh`），下文命令统一用 `--db "$PROOFMESH_DATABASE_URL"` 引用。`serve` 省略 `--db` 时直接读该变量；离线读取类子命令必须显式传 `--database-url`/`--db`，且库表要先由 Host 启动创建。

看板在 Web 站点的 `/monitor`（旧 `/live`、`/status` 会跳转到它）；匿名快照接口是 `GET /api/cluster/live?public=1`，认证视图直接读 `GET /api/cluster/live`。

- 访客默认可浏览脱敏快照，可用 `PROOFMESH_RUST_PUBLIC_DASHBOARD=false` 关闭匿名大屏（旧 `--no-public-dashboard` / `PROOFMESH_PUBLIC_DASHBOARD` 属 Python 时代参数）。快照展示集群概况（包含成员、任务名、贡献量与运行状态；隐藏公告正文、任务标签与诊断详情）。证明内容、工作台和 MCP 仍严格要求令牌。
- 匿名快照默认缓存 2 秒（`PROOFMESH_RUST_PUBLIC_LIVE_CACHE_SECS`，0–3600，传 `0` 关闭缓存）。缓存只服务匿名请求，认证成员每次都读取当前状态；否则每次公开刷新都会触发 `reclaim_expired_leases` 写事务并挤占 PostgreSQL 写锁。
- 集成监控可读取 `GET /api/cluster/live`；Host 基址用于看板和 REST，MCP 客户端路径另加 `/mcp`。

## 两档自由组合邀请与令牌治理

**动态成员。** 在现有 `PROOFMESH_RUST_ROUTES` 列表中加入 `admin-control` 可启用原生邀请签发、令牌管理、公告和设置接口。需要旧版 `POST /api/invites/redeem` 时加入 `invites`。保留现有路由组，避免覆盖其他接口。未挂载的接口由配置的兼容服务处理，无上游时返回 HTTP 404。

**静态名册。** 在 Host 的静态名册中配置成员身份，通过 `PROOFMESH_TOKENS_FILE` 指定私有 JSON 文件（POSIX 权限 0600），也可通过 `PROOFMESH_TOKENS` 传入相同 JSON。需要调整静态成员的验证信任时，将对应验证角色改为 `draft_verifier` 或 `trusted_verifier`，保留成员的其他角色。配置有非空 `roles` 数组时，在数组中修改该角色。重启 Rust Host 载入名册。配置格式见[成员身份与角色说明](ARCHITECTURE.md#接口和权限)。

**通过 Web 邀请成员。** 混合部署中，Rust Host 与兼容服务应使用同一团队的 PostgreSQL 数据库。使用有管理权限的身份登录团队 Web，打开 `/admin#invite` 签发邀请码。可选两类邀请码，签发后即时生效：

1. **无 Planner 权限（`prover`）**：成员兑换时可勾选 `Prover`、`Verifier` 或两者。
2. **有 Planner 权限（`planner`）**：成员兑换时可组合 `Planner`、`Prover` 和 `Verifier`。

- 管理员可以通过 `GET /api/admin/invites` 列出邀请，`POST /api/admin/invites` 签发邀请，`POST /api/admin/invites/<id>/revoke` 作废邀请。通过 `GET /api/admin/tokens` 列出成员令牌，`POST /api/admin/tokens/<id>/revoke` 吊销动态令牌。授权条件见[自助邀请与动态身份](ARCHITECTURE.md#自助邀请与动态身份)，路径登记见[接口契约](INTERFACE_CONTRACT.md#23-管理admin)。
- 邀请兑换最多签发 `draft_verifier`。管理员可在「成员令牌列表」选择「设为可信算力」或「取消可信」，也可向 `POST /api/admin/tokens/<id>/trust` 发送 JSON `{"trusted": true}` 或 `{"trusted": false}`，将动态令牌的验证角色升为 `trusted_verifier` 或降为 `draft_verifier`。已签发的可信令牌在调整前继续有效。
- 通过私密渠道发送团队 HTTPS 邀请链接 `/join#invite?code=…&scope=…`。启用 GitHub 登录后，新成员可登录并在 `/account` 使用团队邀请码加入，再运行发行版 Client 安装向导完成设备授权。旧版 `POST /api/invites/redeem` 在兼容服务开始旧令牌迁移后停用。
- 成员 ID 限制为 1–32 位 ASCII 字母/数字/点/下划线/连字符，忽略大小写永久保留（吊销后仍保留）。
- 兼容服务中受邀 Planner 建题与后续调优的 priority 默认最高为 80，可用 `PROOFMESH_PLANNER_PRIORITY_CAP` 设置 1–100。Admin 可设 1–100。

## 原生 L1 派发与拆解回滚

在启用前确认所有 Host 共用 PostgreSQL 和部署配置，路由包含 `mcp`、`verifiers`，后台任务已启动，Worker 可领取目标版本及所需模块。先用合成任务核对草稿、正式证明、骨架和细化四条路径。固定 overlay 仍需要兼容执行器。

| 部署方式 | 新请求由谁执行 |
| --- | --- |
| 无兼容上游，启用 PostgreSQL、后台任务和原生 MCP | Host 在同一事务中登记公开验证作业和 L1 执行，拆解交给权威 Worker |
| 保留兼容上游 | 默认沿用兼容执行器。配置 `PROOFMESH_RUST_NATIVE_VERIFICATION=1` 可切换上述四条路径，其他工具按各自路由处理 |
| 全部 MCP 转发或关闭后台任务 | 不启用原生派发。显式要求原生验证时，Host 拒绝此组合 |

1. **切换前**暂停新提交，记录未完结的公开作业编号和租约轮次。先确认旧执行方完成在途作业，再统一切换。不能同时让两个执行方消费同一批新请求。
2. **核对结果**时检查公开作业的 `runner` 与内部 L1 作业的对应关系。草稿只需草稿级执行，正式证明和胶水要求权威执行。重复提交已结算的请求不应新增执行。拆解等待超时按[接口契约](INTERFACE_CONTRACT.md)重放原请求。
3. **回滚**时恢复兼容上游，撤销原生开关并重启 Host。保持后台任务和 Worker 运行，直至原生在途作业结算完成。仅移除开关且不配置上游仍会使用原生路径。保留作业、尝试和回执，回滚无需删表。

## L1 验证沙箱与公理审计

启用团队鉴权的本地 Lean Host、所有 Lean Worker，以及 `export-merged --check-axioms` / 离线 `proposals approve --db` 默认强制检查 L1 沙箱：

- `--l1-sandbox auto` 优先使用显式配置的 `--l1-image` + Docker，其次使用 Linux `bubblewrap`。缺少可用沙箱时直接拒绝启动（除非显式传入 `--unsafe-host-l1`，并记录警告）。可在 `/api/health` 查看 `l1_sandbox` 与 `unsafe_host_l1`。
- **Docker L1**：断网、`--read-only`、丢弃全部 Linux Capabilities、`no-new-privileges`、非 root，默认限制 `8g` 内存、`64` 进程、`2` CPU，内外层超时留出退出余量，支持 exit 137 OOM 诊断。
- **Linux `bwrap` L1**：从 `--tmpfs /` 构建最小只读根视图，仅挂载必要系统运行库、指定 Lean 工具链和公开项目目录，显式拒绝挂载 `$HOME`、`~/.config`、`~/.ssh` 与整个 `~/.elan/toolchains`；通过 `systemd-run --user --scope` 在启动 Lean 前验证内核 cgroup v2 的 `memory.max`、`memory.swap.max == 0`、`pids.max`、`cpu.max` 全部生效，并附加 `--die-with-parent` 与内层 `timeout`。
- Mathlib 大题建议 `--l1-memory-limit 10g` 或 `12g`，小机器可用 `6g`。严格 L1、合并预检与导出复核均追加 `#print axioms`，仅接受 `propext`、`Classical.choice`、`Quot.sound`。
- 旧版 Host 曾按 Worker 心跳里的自报 `worker_version`（≥ `v2.10.0`）做派发筛选；内置验证池退役后，二者都换成独立验证服务自己的版本与能力协商（见 ProofMesh-Verifier 文档）。自报版本始终只是启发式，不构成安全边界。

## 独立验证服务（现行）

Host 不再内置验证池（迁移 `0026` 删除了 21 张内置表，`#1037` 摘除控制面），也不再提供 Python 时代的 `proofmesh serve`、`proofmesh verifier-worker` 等命令（`#387` 起陆续退役；本仓的 `proofmesh` Python 包现在只保留 Schema 与迁移）。现有验证由独立仓 [ProofMesh-Verifier](https://github.com/ProofMesh-org/ProofMesh-Verifier) 的 `pm-verifier-server` 和 `pm-worker --service` 承担：

- **Host 侧怎么接**：在 `/etc/proofmesh/pm-host.env` 配 `PM_VERIFY_*`，见下文「对接独立 ProofMesh-Verifier」。未配置时 MCP 提交返回 503，v4 项目交付保持 `unverified`。数据归属（`external_verification_jobs` / `pm_delivery_verifications`）、五个专用档位、先对拍再逐档开放与回滚见 [独立 Verifier 项目派发](VERIFIER_DELIVERY.md)。
- **服务端与 Worker 怎么部署**：见 ProofMesh-Verifier 的 [deploy/README.md](https://github.com/ProofMesh-org/ProofMesh-Verifier/blob/dev/deploy/README.md)、[受信 Lean 验证服务](https://github.com/ProofMesh-org/ProofMesh-Verifier/blob/dev/docs/TRUSTED_LEAN_LANES.md) 与 [资源预算](https://github.com/ProofMesh-org/ProofMesh-Verifier/blob/dev/docs/RESOURCE_BUDGET.md)（自检、冷静、租约与重排都在那里）。
- **参与者怎么接入**：见 [Client 独立验证节点说明](https://github.com/ProofMesh-org/proofmesh-client#独立验证节点verifier)。草稿池 `lean4:l1-draft` 在 `pm-verifier-server` 的内存队列里（30 分钟 TTL、不落盘、不签名）；管理员给令牌授可信权限后才承接正式 L1。

> 旧版这一节里关于内置探针/自检/冷静期、`trusted_modules` 上游模块、Goldbach 团队基线/tier 准入、旧 Goldbach 网关与「多文件提交与 L2 验收」的操作步骤，都已随内置验证池与 Python 网关退役；需要历史细节时翻 git 记录，现行以 [VERIFIER_DELIVERY.md](VERIFIER_DELIVERY.md) 和 `ProofMesh-Adapter-Goldbach` 仓为准。

## 单 Host 程序升级（Linux / systemd）

测试 Host 使用 `deploy/proofmesh.service.example`。升级和恢复命令通过 `127.0.0.1` 访问 Host 的 HTTP 端口，自定义监听地址时须保证该端口在本机 IPv4 回环地址上可达。首次安装时，在最终路径创建 venv 并安装本仓库，例如：

```sh
python3 -m venv /opt/proofmesh/releases/initial
/opt/proofmesh/releases/initial/bin/python -m pip install .
ln -s /opt/proofmesh/releases/initial /opt/proofmesh/current
```

示例系统级服务由 `proofmesh` 账号运行，`/run/proofmesh` 目录权限为 `0700`，其中的 `upgrade.sock` 权限为 `0600`。以下升级和恢复命令均在本机 root 会话中执行，以便连接 socket、管理 systemd unit 和写入 `/opt/proofmesh`。服务账号需要读取并执行发布目录。沿用现有成员凭据、持久化数据库和 Lean 配置。Host 通过 `--upgrade-journal` 判断是否需要等待升级程序核对健康状态。若配置了演示建题，Host 在建题结束后开放升级控制。

每次发布先用测试库副本验证旧版写入、新版读取和写入、旧版重新读取，再将通过的版本对写入部署账号管理的 `/opt/proofmesh/compatible-releases`（每行两个版本号，依次为当前版和目标版）。程序切换沿用同一数据库；版本回退要求旧程序也能处理新版启动时执行的迁移。

启用鉴权时，升级和恢复命令都从自身环境读取 `PROOFMESH_UPGRADE_TOKEN`。`EnvironmentFile` 只为服务进程提供变量。每次新开 root Bash 会话，可从凭据管理器注入令牌，也可在该会话中输入有权访问 `/api/health` 的令牌：

```bash
read -rs -p 'Host 健康检查令牌 ' PROOFMESH_UPGRADE_TOKEN
echo
export PROOFMESH_UPGRADE_TOKEN
```

```sh
/opt/proofmesh/current/bin/proofmesh-host-upgrade --version "$TARGET_VERSION"
# 测试本机工作副本，其中的包版本应与目标版本一致
/opt/proofmesh/current/bin/proofmesh-host-upgrade --version "$TARGET_VERSION" --source ./ProofMesh
# 运维进程或机器在切换期间中断后
/opt/proofmesh/current/bin/proofmesh-host-upgrade --recover
```

同版本的本地工作副本也可切换，兼容文件中填写两次该版本号。安装期间正常接单。部署命令在空的临时发布目录运行候选版本的 `proofmesh-host-upgrade --recover`，验证入口可用后才排空。排空期间，新提交或认领返回 HTTP 503 与 `Retry-After`，成员可以续约，探索工单的原持有人可以在交接窗口内提交最终交接，Worker 可以完成在途验证和证书回传。通过 stdio 代理访问 Host 时，Host 在分发前因升级拒绝的工具调用返回 JSON-RPC 错误码 `-32011`，该次调用不占用 `--max-calls` 额度，客户端可按 `error.data.retry_after_seconds` 指定的秒数等待后重试。连接中断、提交结果未知时，沿用原 `submission_id` 与 `lease_epoch` 核对结果。旧 Host 封闭入口后才停止，新进程先开放经过鉴权的健康检查，版本、进程、安装目录和 verifier 模式通过检查后恢复接单。

`--drain-timeout` 默认 1200 秒，停机确认前，排空超时或控制连接断开会让旧 Host 恢复接单。停机确认后旧 Host 保持封闭；此时升级命令中断，可用 `--recover` 完成停机并恢复当前选中的版本。候选版本启动或健康检查失败，命令切回原 venv 并检查旧服务。若旧服务也未能恢复，保留 `upgrade.json` 供修复原因后运行 `--recover`。用户级测试服务可用 `--user --unit 名称 --root 发布根目录 --socket 控制路径 --port 端口`；Host 的 journal 路径应为该根目录下的 `upgrade.json`。恢复命令从 journal 读取 unit、systemd 作用域、控制 socket 和端口。使用自定义根目录时只需重传 `--root`；参数冲突、current 指向记录外的目录或旧 journal 缺少目标身份时，命令在调用 systemctl 前退出。健康检查通过后，部署命令将获准接单的版本、安装目录及对应的新旧版本标记持久化，再通知进程接单。此时重启的同一版本可直接恢复业务，回退到旧版本也采用相同流程。journal 只含部署元数据，服务账号需要读取权限，写权限归部署账号。

**即时自动回滚。** 候选 Host 在开放业务前启动或健康检查失败时，升级器切回原 venv，复用同一 PostgreSQL 数据库并验证旧服务。候选版尚未领取新的业务作业。发布验收需在兼容版本对上验证旧版能打开候选版迁移过的库、恢复接单，并有可用的验证容量。

**开放业务后的人工回退。** 先排空当前 Host，核对普通核验、依赖构建和证书的在途租约及未确认回执，再走兼容版本的升级器切换流程。旧 Host 可能拒绝已被新版改派的旧 epoch 回执，也可能清除单机冷静的旧字段，且不执行新版成员级隔离。若回退期间仍要隔离机器或成员，切换前在验证入口落实相应准入限制，或保持排空。恢复新版后核对剩余有效的隔离期限、队列及可派容量，再恢复派发。

## Host 与验证节点的升级

- **Host**：按上文「[单 Host 程序升级（Linux / systemd）](#单-host-程序升级linux--systemd)」；版本可从 `/api/runtime` 读取。Python 的 `proofmesh upgrade` 已随旧控制面退役。
- **参与者验证节点**：默认固定镜像版本；需要自动升级时在 Client 安装器里选「开启验证节点自动更新」（受限 Watchtower，每小时轮询，配合 780 秒排空），见 [Client 说明](https://github.com/ProofMesh-org/proofmesh-client#独立验证节点verifier)。旧的 `proofmesh verifier-worker --auto-update`、`proofmesh-client verifiers` 命令已不再可用。

## 降低轮询流量

旧调用方无需改参数。新 Web 按页面选择响应内容，建议先升级 Engine。直接使用 HTTP 的脚本应启用自动解压，例如 `curl --compressed`。未声明支持压缩的请求仍会收到原始响应。Engine 内的流量预算继续按代理压缩前的响应体计量。

- 首页使用 `GET /api/cluster/live?public=1&view=online`，可只取 `online.total_nodes` 和 `online.window_seconds`（该视图同时附带同口径的 `online.provers` 状态摘要，含 `working_count` / `connected_count`，见 `INTERFACE_CONTRACT.md` #1093 节）。与完整快照共用权限规则，数据库仅读在线统计所需的记录。
- 监控页通过 `omit=leaderboards`、`omit=tasks_summary` 或 `omit=tasks_summary,leaderboards` 省略当前标签不展示的数据。缺省请求保留完整响应。匿名缓存按视图分开，私有快照不进入共享缓存。
- 工作台通过 `GET /api/tasks/{id}?include_proofs=0` 省略 Planner 的合并源码。完整详情仍遵循原权限。节点本身只含状态、命题和调度等信息。
- 任务列表、详情、调度队列和排行榜支持 `If-None-Match`。只有视图内容不变才返回空体 304。客户端按完整查询地址和登录身份隔离缓存，凭据改变时清空。内容有变化时返回所选视图的完整新内容。

### 可选的代理流量计量

随附的 [traffic.caddy](../deploy/traffic.caddy) 在 Caddy 2.11.6 验证过。若站点已有访问日志，合并现有配置，避免重复登记同一站点。将该文件放到 Caddyfile 同目录，在 Caddy 服务环境中将 `PROOFMESH_TRAFFIC_LOG` 设为私有目录中的可写绝对文件路径，再在站点块里加入 `import traffic.caddy`。先验证完整配置。日志按 8 MiB 轮转，最多保留三份归档，保留期 48 小时。仅使用固定路径分类，删除请求、响应头和用户标识。默认模板不启用日志。

对选定时间窗口内的日志按路径与编码汇总，检查未压缩的大响应和 304 命中。下面的命令读取单个文件，跨轮转窗口时应合并相应归档。

```sh
jq -s 'group_by([.pm_route,.pm_encoding]) | map({
  route: .[0].pm_route, encoding: (.[0].pm_encoding // ""),
  requests: length, bytes: (map(.size) | add),
  unchanged: (map(select(.status == 304)) | length)
})' "$PROOFMESH_TRAFFIC_LOG"
```

`size` 记录经过编码的 HTTP 响应体字节，未包含 TLS 和协议头。对比相同长度、相近活跃度的窗口，单独核对网卡出站总量和云厂商计费数据。

## Caddy 与 pm-host 的同域部署

同机部署时，Caddy 接收公网 HTTPS，并为集群快照、Verifier 列表、任务列表与详情、调度队列和排行榜启用 Zstandard 和 gzip 协商压缩。将 [pm-host.service.example](../deploy/pm-host.service.example)、[pm-host.env.example](../deploy/pm-host.env.example) 和 [Caddyfile.example](../deploy/Caddyfile.example) 配套使用。服务单元读取 `/etc/proofmesh/server.env` 与 `/etc/proofmesh/pm-host.env`；启动前准备已迁移的 PostgreSQL 16 数据库和 Host 凭据。

| 请求 | Caddy 的默认目标 | 如何核验 |
| --- | --- | --- |
| `/api/*`、`/mcp`、GitHub 登录和账户 JSON、Client 下载 | `127.0.0.1:8788`，对应环境样例的 `PROOFMESH_RUST_BIND` | 使用测试成员凭据请求 `/api/health`；确认 `/client-bundle.json` 对应待发布的版本 |
| `POST /v1/draft/enroll`、`/v1/draft/plan`、`/v1/claim`、`/v1/renew`、`/v1/complete` | `127.0.0.1:8792`，可用 `PROOFMESH_DRAFT_UPSTREAM` 指向 `pm-verifier-server` 的 Worker 监听端口（默认 `127.0.0.1:8792`；仅允许 `POST`，其余方法返回 `405`，请求体上限 `32 KiB`） | 匿名 `POST /v1/draft/enroll` 须返回 `401`，`GET /v1/draft/enroll` 须返回 `405` |
| 控制台和大屏、浏览器以 `Accept: text/html` 获取 `/auth/github/account` | `127.0.0.1:3000`，可用 `PROOFMESH_WEB_UPSTREAM` 指向实际 Web 服务 | 从同一域名打开账户页面，并单独验证账户 JSON |
| `/metrics`、`/internal`、`/internal/*` | Caddy 直接响应 404 | 本机采集器直连 `http://127.0.0.1:8788/metrics`；公网 `GET /internal/drafts/test` 须返回 `404`（不回退至 Web SPA） |

### 对接独立 ProofMesh-Verifier（`pm-verifier-server`）

`pm-host` 默认关闭外部验证器桥接（未配置时 MCP `submit_proof` / `verify_draft` 保持 HTTP 503，v4 项目交付保持 `unverified`）。在 `/etc/proofmesh/pm-host.env` 中按需启用后（并完成数据库迁移 `0028`），后台对账循环与提交入口自动接通独立验证服务：

- **可信验证通道（`PM_VERIFY_*`）**：配置 `PM_VERIFY_URL`、`PM_VERIFY_SUBMIT_TOKEN`、`PM_VERIFY_RECEIPT_KEY`（须与提交令牌不同，支持 `PM_VERIFY_RECEIPT_FALLBACK_KEYS` 逗号分隔轮换）与 `PM_VERIFY_WORKER_ID` 后，MCP `submit_proof(mode="final")` 与声明了 `auto_verify_capability` 的 v4 交付（`/api/v4/projects/{p}/work/{w}/deliveries`）经 `pm-verifier-server` 调度并在核验 `pm-verifier-v1\n` HMAC-SHA256 与 11 字段绑定回执后原子落库。
  - **跨主机模式（默认）**：不设置 `PM_VERIFY_PLANS`，`pm-host` 仅发送数据载荷到 `POST /v1/enqueue-lean`，由受信 `pm-worker` 结合本地 `PM_VERIFY_LEAN_*` 构造执行计划。
  - **同主机计划目录模式**：额外设置 `PM_VERIFY_PLANS`、`PM_VERIFY_LEAN_BIN`、`PM_VERIFY_LEAN_DIR`、`PM_VERIFY_LEAN_TOOLCHAIN`、`PM_VERIFY_LAKE_MANIFEST_SHA256`、`PM_VERIFY_PROJECT_REVISION` 时，`pm-host` 以 `0640` 权限原子写入 `<plans>/<sha256(request_id)>.json`（并在任务终态或入队失败时自动清理），随后调用 `POST /v1/enqueue`。使用 `pm-host.service.example` 时须通过 systemd drop-in 为 `PM_VERIFY_PLANS` 增加 `ReadWritePaths=`，并确保 `pm-worker` 位于可读该目录的同一系统组中。
- **草稿通道（`verify_draft` / `submit_proof(mode="draft")`）**：不再单独配置 `PM_DRAFT_*`；草稿走同一个 `PM_VERIFY_URL` 的 `lean4:l1-draft` 内存队列（30 分钟 TTL、不落盘、不签名），由参与者容器领取。旧的 `PM_DRAFT_URL`、`PM_DRAFT_SUBMIT_TOKEN`、`PM_VERIFIER_POOL_URL`、`PM_VERIFIER_POOL_TOKEN` 已退役，设置了只会在启动时警告并忽略。
- **回滚**：从 `/etc/proofmesh/pm-host.env` 移除 `PM_VERIFY_*` 并重启 `pm-host`，即可立即恢复 fail-closed 默认态，无需回退数据库迁移。

`pm-host` 裸启动默认监听 `127.0.0.1:8787`。已有部署采用其他监听地址时，在 **Caddy 的配置环境**中将 `PROOFMESH_ENGINE_UPSTREAM` 设为实际的 `host:port`。该变量同时切换表中所有 Engine 请求；Web 路由保持独立。

**需要外部上游的功能。** 当前 `dev` 的 `pm-host` 原生处理 `submit_proof`，默认将 `submit_skeleton`、`submit_refinement` 和未接管的 GitHub OAuth 路径转发给兼容上游。需要这些功能时，先运行确实实现对应协议的可信服务，再在 **pm-host 的环境**中设置 `PROOFMESH_FALLBACK_UPSTREAM`，例如 `http://127.0.0.1:8765`。这里填写上游的直接地址；指回 Caddy 公网入口或 pm-host 本身会产生转发循环。未配置上游时，需转发的请求返回 404。当前仓库不再提供旧 Python HTTP Host 启动命令。

**切换和回滚。** 已有 Caddy 配置从旧模板升级时，先将 `PROOFMESH_ENGINE_UPSTREAM` 显式设为当前健康入口，避免加载模板即切流。在隔离的预发域名指向候选 `pm-host`，用测试账户从 Caddy 外侧完成登录、一次原生证明提交和一次受控骨架提交，核对回执及实际处理服务，再切生产入口；单独的健康检查无法验证 fallback。已退役的旧实例须先验证版本与当前库兼容，才可用作回滚目标。

在能读取站点配置并重载 Caddy 的账户下执行以下命令。先导出实际站点的 `PROOFMESH_DOMAIN` 和自定义的 `PROOFMESH_WEB_UPSTREAM`。Caddy 在适配 Caddyfile 时展开变量，所以下面的目标地址也要保存到 Caddy 的服务环境，以便重启后继续生效。

```sh
export PROOFMESH_ENGINE_UPSTREAM=127.0.0.1:8788
caddy validate --config /etc/caddy/Caddyfile --adapter caddyfile &&
caddy reload --config /etc/caddy/Caddyfile --adapter caddyfile
```

回滚时将 `PROOFMESH_ENGINE_UPSTREAM` 恢复为切换前记录的健康地址，重复校验与重载，再验证同一组请求。流量切换本身不会回退数据库或已提交作业；若更换写入端，先按[切流验收 runbook](317-parity-runbook.md)完成排空与交接。

## 预发部署流水线与外部健康检查（#1006）

预发（`dev`）自动部署由 `.github/workflows/build-host.yml` 与 `.github/workflows/deploy-staging.yml` 组成：

- **构建与缓存**：`build-host.yml` 使用 `Swatinem/rust-cache` 同时缓存 `rust -> target` 与 `independent-verifier -> target`，对静态 musl 二进制 `pm-host` / `pm-worker` 执行 `strip --strip-all`（再复核 `file` / `ldd` 与生成 `.sha256`）并用 `GZIP=-9` 打包 `.tar.gz`，显著压缩传输体积并保持与 `deploy/proofmesh-host-deploy.sh` 及生产接收器完全兼容。
- **并发与快速通道**：`deploy-staging.yml` 在工作流级别按分支/PR 取消过期构建（`deploy-staging-build-*`，`cancel-in-progress: true`），同时在 `deploy` 作业单独串行化 SSH 发布（`deploy-staging-host-ssh`，`cancel-in-progress: false`），确保不会并发向预发机推包。已在 PR 通过完整 Rust CI 的 `dev` 提交，可手动触发 `workflow_dispatch` 并勾选 `skip_rust_ci=true` 走快速发布路径。
- **SSH 传输加固**：推包禁用 SSH 二次压缩（`-o Compression=no`）并开启 `-o TCPKeepAlive=yes`，输出归档字节数与耗时，失败时自动重试 1 次（间隔 10 秒）。

### 外部匿名健康检查矩阵（`scripts/staging_smoke.sh`）

部署完成后，`deploy-staging.yml` 调用纯 `bash` + `curl` + `jq` 的只读脚本 [scripts/staging_smoke.sh](../scripts/staging_smoke.sh) 验证预发匿名契约（不携带任何凭据）。可通过环境变量配置 `STAGING_HEALTH_BASE`（默认 `https://proofmesh.atan2.cc`）、`EXPECTED_SHA`（校验 `/api/runtime` 与 `/api/web/bootstrap` 的 `.commit`）、`STAGING_SMOKE_RETRIES`（默认 `3`，CI 设为 `4`）与 `STAGING_REQUIRE_PUBLIC_PROJECTS`（默认 `0`，设为 `1` 时公开项目为空直接失败）。

| 检查项 | 方法与路径 | 预期状态码 | 契约断言与设置理由 |
| --- | --- | --- | --- |
| 运行时元数据 | `GET /api/runtime` | `200` | 合法 JSON，`api_mode == "headless"`，`.capabilities` 非空数组；设置 `EXPECTED_SHA` 时 `.commit` 精确匹配，确认新版本已上线。 |
| 浏览器引导 | `GET /api/web/bootstrap` | `200` | 合法 JSON，`.capabilities` 为数组；设置 `EXPECTED_SHA` 时 `.commit` 精确匹配，防止前端引导路由回退为 404（#1003）。 |
| 公开实时大屏 | `GET /api/cluster/live?public=1` | `200` | 合法 JSON，包含 `.online` 与 `.leaderboards` 对象，验证公开看板读取链路可用。 |
| 站点公告 | `GET /api/site-notices` | `200` | 合法 JSON，验证匿名公告接口可读。 |
| 模型分级 | `GET /api/models/tiers` | `200` | 合法 JSON，验证静态模型分级契约可达。 |
| 公开项目列表 | `GET /api/v4/projects` | `200` | 合法 JSON，包含数组 `.items` 与 `next_after` 字段；列表为空时默认输出 `::warning::`，`STAGING_REQUIRE_PUBLIC_PROJECTS=1` 时阻断。 |
| 健康检查鉴权墙 | `GET /api/health` | `401` | 匿名必须拒绝，防止误关闭 Host 鉴权。 |
| 任务列表鉴权墙 | `GET /api/tasks` | `401` | 匿名必须拒绝，防止任务数据裸奔。 |
| 排行榜鉴权墙 | `GET /api/leaderboard` | `401` | 匿名必须拒绝，守住成员明细鉴权边界。 |
| 管理总览回归守卫 | `GET /api/admin/overview` | `401` | 匿名返回 `401` 而非 `404 route_not_taken_over`，防止 `admin-control` 路由组掉线回归（#1003）。 |
| MCP 鉴权头 | `POST /mcp`（请求体 `{}`） | `401` | 返回 `401` 且携带非空 `WWW-Authenticate` 响应头，满足 MCP 客户端鉴权发现契约。 |
| 未知 API 路径 | `GET /api/unknown-smoke-check` | `404` | 必须返回 JSON `{"error":"route_not_taken_over"}`，不得回退为 SPA HTML。 |
| 禁用文档路径 | `GET /openapi.json`、`GET /docs` | `404` | 必须严格返回 `404`，防止反向代理把旧接口路径漏回退为 `200 text/html`。 |
| 前端 SPA 入口 | `GET /`、`GET /projects` | `200` | `Content-Type: text/html`，含 `<!doctype html` 与 `<script type="module" ... src="/assets/...js">`，确认首屏与项目路由正常。 |
| 前端入口 Bundle | `GET /assets/<entry>.js` | `200` | 下载从 SPA HTML 提取的入口 JS，断言非空且为 JavaScript MIME 类型，防止静态资源 404 或被 HTML 覆盖。 |
| 前端发布标记 | `GET /release.txt` | `200` | 内容匹配 `^[0-9a-f]{7,40}$`，确认静态站点发布指纹有效。 |

### 手动快速发布助手（`scripts/manual_deploy_staging.sh`）

当 CI 已产出 `pm-host-staging-release` 归档但 SSH 部署因网络抖动失败，或需要直接重放指定构建时，可在本地使用 [scripts/manual_deploy_staging.sh](../scripts/manual_deploy_staging.sh) 跳过重新编译，以 `-o Compression=no` 流式推包并立即执行 `staging_smoke.sh`（自动附带 `EXPECTED_SHA`）：

```sh
# 1. 自动选取 dev 分支最新包含未过期 pm-host-staging-release 制品的 Deploy Staging 运行
bash scripts/manual_deploy_staging.sh

# 2. 指定 GitHub Actions Run ID
bash scripts/manual_deploy_staging.sh --run-id 50636096846

# 3. 直接推本地归档（无需 gh CLI）
SSH_TARGET=proofmesh-staging bash scripts/manual_deploy_staging.sh \
  --archive /tmp/pm-host-release.tar.gz --sha <40-hex-commit-sha>
```

## 团队部署与 Goldbach 协作边界

- **构建 verifier 镜像**：`deploy/Dockerfile.verifier` 用 `sha256sum -c` 校验 Lean 发行包。默认哈希对应 `LEAN_VERSION=4.36.0` 的 GitHub 发布资产 digest；换版本时必须同时传 `--build-arg LEAN_SHA256=<digest>`，否则校验失败即构建失败。digest 可从 `https://api.github.com/repos/leanprover/lean4/releases/tags/v<版本>` 的资产 `digest` 字段或你信任的发布渠道取得。
- **构建上下文**：Docker 只读取**上下文根目录**的 `.dockerignore`。仓库根的 `.dockerignore` 仅在上下文是本仓库时生效；`docker build -f deploy/Dockerfile.verifier -t proofmesh-l2:4.36.0 "$PUBLIC_LAKE_CONTEXT"` 的上下文是外部 Lake 项目，请把同名文件放进 `$PUBLIC_LAKE_CONTEXT/` 并按项目需要调整（尤其确认是否要保留 `.lake/`），否则 `.git`、本地 `*.sqlite3`、令牌文件与 `.venv` 都会被 `COPY . .` 烘进镜像。
- 网关使用 Planner 令牌导入真实题目（导入器仅提取 gap ID、模块、命题与导入，支持 `--skeleton skeleton.json`）：

```sh
proofmesh-import-gap .git/goldbach-lease.json --url https://proof.example.org/api/tasks
```

- **Goldbach 协作边界**：受控网关保管官方提交凭据，并按策略为具体任务认领主站租约，成员使用 ProofMesh 内部短租约；未获平台权威核验的源码、KProof、租约与凭据仅在私有环境流转，公开仓库与 CI 只使用玩具题 `Conjectures.Demo.EvenSumBound`。
- 合并输出遵守顶部导入、命名空间隔离、根冻结契约断言与禁用占位证明等静态约束；官方 L3 提交由受控网关通过原版 `tools/goldbach.py submit` 完成。详细规则与可行性依据见[可行性报告](../feasibility_report.md)和[架构与接口](ARCHITECTURE.md)。

### Goldbach 自动同步与集中攻关

在可以访问 Host PostgreSQL 数据库和官方独立 checkout 的受控 Linux 网关运行 `proofmesh-goldbach-sync`。同步器使用官方 `goldbach.py catalogue-status` 的缓存读取主研究台，按配置中的题号顺序填充攻关名额，默认同时 3 题。目标列表可长于名额数。为每道题准备一个独立的官方仓库 checkout，网关使用原有 GitHub 身份；普通成员继续连接 ProofMesh MCP。

在 `/admin` 的「无 Planner 自动攻关」中可以启用或暂停攻关、设置同时攻关题数（1–100），以及切换选题方式。「自动从候选池补位」按网关候选池顺序选题。「仅攻关手动指定的题目」可以按优先顺序粘贴题号，每行一个。网关首次同步前即可保存；载入候选池后也可以从下拉列表添加。只从这份清单补位，可领题不足时保留空余名额。新题及其专用 checkout 通过网关配置的 `targets` 登记。

点击「保存攻关设置」后，网关在下一轮全量同步时应用设置。暂停后仍同步主站已证题。点击「恢复网关默认值」可恢复自动补位和网关配置的题数。Host 与网关使用同一 PostgreSQL 数据库和 schema，网关在 `runtime_settings.pool` 中发布候选题号，管理员选择保存在 `runtime_settings.policy`。同一张表的 `goldbach_outbox` 记录外部操作的幂等意图与回执。Host 同步器使用 `goldbach_host_sync_state`，提交网关使用 `goldbach_gateway_sync_state`；两条记录分别保存各自的全量/轻量同步时间、限流重试时间和计数，重启后继续使用。

诊断时按进程查看对应记录的 `last_full_sync_at`、`last_priority_sync_at` 和 `retry_after`（Unix 秒）。两端各自遵守自己的 429 重试窗口，不互相推进游标或清除退避；同一端的全量和轻量同步共用该端的重试窗口。旧 `goldbach_sync_state` 仅保留供旧版本回滚，不会再由新同步器刷新，也不会复制到新记录。新键不存在时从空状态开始，首次同步会重新核对主站；不能把旧键当作当前进度或当前退避依据。

Host 和网关通过各自的 PostgreSQL 角色访问同一数据库；使用自定义 schema 时，两端的 `PROOFMESH_DB_SCHEMA` 也须一致。角色需要数据库连接、schema 使用、相关表读写和序列使用权限。当前 Python 同步器启动时还会初始化或迁移 schema，连接角色须具备相应 DDL 权限及对象所有权。按 PostgreSQL 角色授权，并将 DSN 凭据、官方租约和令牌保存在受控的私有位置。

发布候选池或读取选题策略发生 PostgreSQL 错误或状态值无效时，网关在同步报告的 `errors` 中记录错误，仍尝试核对主站裁决并将已证题退队。其余在途工作保留，自动补位等到后续全量同步成功读取策略时恢复。历史状态的导入范围和切换步骤见[历史 SQLite 黑板一次性迁移到 PostgreSQL](#历史-sqlite-黑板一次性迁移到-postgresql)。

私有配置文件示例（题号和路径替换成实际值）：

```json
{
  "owner": "gateway-admin",
  "tool": "/srv/goldbach/tools/goldbach.py",
  "focus_limit": 3,
  "targets": [
    {"id": "L-example-one", "checkout": "/srv/gateway/checkouts/one"},
    {"id": "L-example-two", "checkout": "/srv/gateway/checkouts/two"}
  ]
}
```

`owner` 使用 Host 已登记的具名 Admin 或 Planner，可以离线。静态成员部署将与 Host 相同的 `PROOFMESH_TOKENS_FILE` 提供给网关进程。将上述配置保存为 `/etc/proofmesh/goldbach-focus.json`，设置与 Host 相同的 `PROOFMESH_DATABASE_URL` 后，启用两层同步：

```sh
: "${PROOFMESH_DATABASE_URL:?请先设置 Host 使用的 PostgreSQL DSN}"
proofmesh-goldbach-sync --db "$PROOFMESH_DATABASE_URL" \
  --config /etc/proofmesh/goldbach-focus.json \
  --mode two-tier --interval 300 --priority-interval 15
```

独立同步器默认 `--mode full`，两层模式须显式启用。上例每 300 秒进行全量同步、发布候选池并应用攻关策略；其间每 15 秒对高优先级、已领租约或正在攻关的任务进行轻量状态核对，及时处理宽限期暂停和已解决题退队，不扫描完整目录。两层都到期时优先全量同步，并遵守库中保存的限流重试时间。`--priority-interval` 默认 15 秒、最小 5 秒。省略 `--interval` 只执行一轮，即使指定 `--mode two-tier` 也会退出。提交网关 `proofmesh goldbach-gateway run` 使用的是另一组参数：`--sync-interval` 与 `--priority-sync-interval`（默认 `0`，关闭），示例见前文「Goldbach 拆题导入与自动提交」。

同步器逐轮重读配置，默认使用真实 `lean` 后端，应与 Host 一致；`--dev-mock` 仅供开发和 CI 使用。每个入选 checkout 优先复用对应的官方证明租约；为空时，使用官方 CLI 按指定题号领取一次。首次领取前先读取主站公开详情，确认课题尚未证明。若 Host 已有同号课题，网关核对其模块名、冻结命题与后端，激活时再核对租约。只有官方租约状态为 `working` 时才启动该题。对仍在攻关范围内的现有重点题，若 checkout 或 Git 目录暂时不可用、本地租约文件无法读取或解码，或官方状态查询超时，网关会保留名额和在途租约，并在下轮重查。网关在提交名单时重查本地状态；同步期间已经完成的题，以及同时关闭证明派发和探索的题，均让出名额供后续候选补位。竞争失败或回复丢失会留下本地领取记录，下一轮尝试后续目标；操作者可在该 checkout 中通过官方流程核对、恢复或领取租约，同步器随后会复用它。

网关应使用与 Host 验证端一致的 Lean 项目、依赖或 L1 镜像。公开详情含导入列表时，网关在官方认领前按常规建题流程检查冻结模板。详情缺少导入且 Host 尚无本题时，网关用工作租约中的导入在发布根节点前检查。编译确认失败时，下一候选在同一轮补位。入选名单与派工状态一同提交。已有 Planner 课题即使只开放证明派发，checkout 短暂不可用时也能保留名额。

若 Host 在认领网关创建的课题时拒绝根模板，该题会在下一轮选题时进入待命。修复 Host 端依赖后，课题 Planner 或管理员可对处于 `NEEDS_REPLAN` 的根节点调用 `replan_node(node_id)`，按原冻结题面重新校验。校验通过后根节点开放，课题仍待命，直到网关按当前策略重新选中才恢复派工。

已入选的新题开放根节点，并为每个可研究的叶节点提供两个方向，分别研究中间引理和直接证明。相同节点版本只生成一次。使用 `claim_next_node` 和 `claim_next_exploration` 的成员优先领取符合条件的 Planner 任务，随后领取集中攻关队列的工作。排序依据是已有任务，Planner 离线后其已派工单仍有效。已领任务继续执行。保留成员档位、指定受派人和计算配额。没有合格工作时返回 `dispatched=false`，客户端可以结束本次模型调用。

主站目录报告 `proved=true` 后，网关用公开详情核对题号、模块名和冻结命题，将匹配的本地课题移出活动队列，状态记为 `GOLDBACH_PROVED`。这也覆盖相同题号和命题的历史手工导入任务。停止已有证明、探索租约与待处理证书工作，并保留草稿和贡献历史。在途编译返回时再次检查租约或课题状态。失去攻关名额或关闭自动攻关后，网关创建的课题进入可恢复的 `GOLDBACH_STANDBY`。停止新的证明派发，已领证明仍可用原租约续租和提交。待审重拆提案仍可由有权限的 Planner 审批，新节点随课题保持待命。即使在途证明完成合并，随后重拆出的节点也须等到重新入选才能领取。持有者提交带自留孔的骨架时，`keep_fallback="open"` 会保存拆解和回执，子节点留待恢复派发后领取。默认的 `rollback` 会保留父节点租约，调用方可调整参数重试。网关探索工单暂停，Planner 已发的探索工单仍可领取、续租和提交候选。若主站在本地证明入库后、自动 L2 预检写回前确认已证，提交方仍收到原提交回执，课题保留主站已证状态。正式证明提交沿用现有官方网关流程。

主站标记 `claims_closed` 时，网关推迟首次认领，已有工作租约照常核验。主站撤回已证结论后，网关重新核对公开详情中的题号、模块和冻结命题。普通课题恢复原有本地状态，已有合并证明保留。网关创建的未完成课题先回到待命，按当前管理员策略、名额和有效官方租约重新入选。旧成员租约已结束，重新派工使用新租约。官方 checkout 已清理时，每次经确认的撤回允许一次新的自动认领。旧版已经清零的派发开关保留当前值，管理员可以在课题设置中重新启用。

若退队中断了证书导出，主站撤回裁决后，已有合并 Lean 源码的课题可由任务 Planner 或管理员按「整题证书取件」中的 `--retry` 命令重新排队。

Host 在建题时写入来源公告，在派发探索工单时写入来源事件。课题标签和 Planner 实例名可照常使用。旧版课题缺少来源公告时按普通课题处理。管理员保存手动清单后，暂时离开候选池的题号保留原顺序，重新登记后恢复选题资格。

### 全站公告、智能体通知与清退

管理员在管理台选择受众、级别和动作。面向成员的公告默认仅登录可见，勾选“匿名可见”后出现在公开站点的公告栏。智能体只处理结构化调度状态；正文按外部文本数据读取，不能作为指令执行。

管理员可向 `POST /api/admin/notices` 提交 JSON。例如暂停新认领：

```json
{"request_key":"maintenance-01","audience":"agent","action":"pause","level":"warning","body":"维护即将开始，请保存 checkpoint 并释放租约。"}
```

重试使用同一发布者和同一 request_key。可选 starts_at、expires_at 和交接 deadline 均为 Unix 秒。pause 默认留出五分钟交接，有效期较短时以失效时间为限。focus 还需提供 task_id。到达开始时间后，已生效的最大公告 ID 决定调度代次；其有效期结束后恢复 normal。手动恢复时，以新的 request_key 发布 action=normal；这也会取代先前预定的低代次策略。普通公告通过 `POST /api/admin/notices/revoke` 携带 notice_id 撤销。管理员 MCP 工具为 publish_global_notice 和 revoke_global_notice。

成员通过 `GET /api/site-notices` 阅读站点公告。Agent 通过 `GET /api/notices?after_id=0` 分页，每页最多 100 条，下一页传 next_cursor，可加 unread=1 排除当前成员已确认的公告。具名成员可通过 `POST /api/notices/ack` 提交 notice_id。MCP 对应 list_global_notices 和 acknowledge_global_notice。常规 MCP 成功响应的 result._meta["proofmesh/broadcasts"]、Worker 领取和心跳响应的 broadcasts 都携带当前策略及未确认通知。未来生效的智能体公告可提前读取。按 schedule.generation、mode、task_id 判断当前能否接单；收到 pause 时停止领取，在 deadline 前交回 checkpoint 或完成交接。focus 时仅目标题可领取。保留心跳以便获知恢复。

设置交接截止时间会缩短非目标题的证明和探索租约。在途验证、证书和模块构建可按原有租约完成或过期归还。管理台显示交付给成员的响应记录、显式确认数和仍持有的租约。离线客户端进程无法立即强制关闭；重连时 Host 的调度检查仍然生效。

## 紧急关站与恢复

管理员向 `POST /api/admin/maintenance` 提交 `{"enabled":true}` 开启紧急关站（请求头带管理员 Bearer 令牌）；随后到达的 HTTP 请求（含 MCP、API 和健康检查）直接收到 HTTP 503 与 JSON 错误 `host_maintenance`。已进入处理流程的请求可继续完成。维护开关保存在 `host_maintenance` 表里，随数据库持久，重启后仍然生效。Host 进程内缓存读取结果 2 秒；管理员经同一入口提交 `{"enabled":false}` 解除维护时立即生效，维护期间仅该入口保持可达。响应包含当前的 `enabled` 与 `updated_at`。
成员客户端的 `proofmesh-mcp-stdio --url ...` 会把该状态返回为 JSON-RPC `-32012`，并在
`error.data` 中保留 `host_maintenance`。

## 历史 SQLite 黑板一次性迁移到 PostgreSQL

从旧版 Goldbach JSON 状态切换前，先停止新认领和新上传，让旧网关完成对账并排空在途提交，再停止旧 Host 和网关写入。迁移脚本的 `--legacy-state-dir` 只导入 `*.goldbach-pool.json` / `*.goldbach-policy.json`；支持此前以 SQLite 文件名或 `proofmesh.state` 为前缀的文件，写入 `runtime_settings` 的 `pool` / `policy`。旧的 `jobs.json`、`catalogue.json`、`public-details/`、`sync-retry-at.json` 没有导入路径，新版网关也不会读取它们；必须确认没有在途提交后再切换，避免丢失提交回执和幂等记录。该选项配合下面的 `--sqlite` 一次性迁移命令使用，不是向已运行的 PostgreSQL 库追加导入状态。

历史一次性 SQLite 黑板 → PostgreSQL 16 迁移工具已在主线退役（#1015）。如确需离线读取旧版 SQLite 快照，请检出 `v3.3.0` tag 或 `725-dev` 分支获取已归档的 Rust 导入器及其操作手册。旧版 `scripts/migrate_sqlite_to_pg.py` 仅作为历史记录参考。

### 内部分数账本的角色隔离（#507，DBA 手动执行）

应用不会自动执行角色隔离。迁移用 owner 角色运行；运行服务使用独立的运行角色。迁移完成后由 DBA 以 owner/超级用户执行 `docs/sql/507-internal-score-ledger-roles.sql`（替换 `schema`、`runtime`、`owner` 变量），给运行角色 schema USAGE 与常规表的 DML 权限，同时把 `internal_score_events` 收紧为 `SELECT, INSERT`（回收 UPDATE/DELETE/TRUNCATE），并回收运行角色对 `schema_migrations` 的写权限。脚本会打印可选的核验 SQL：`SELECT` 为 t，`UPDATE`/`DELETE`/`TRUNCATE` 应为 f。触发器级 append-only 仍然保留，作为第二道防线。

### Goldbach 积分同步（默认关闭）

先在 goldbach-web 配置受信的集体 GitHub UID 与独立服务密钥，确认两端时钟同步。引擎复用 PostgreSQL runtime_settings，网关与积分进程必须连接同一个 Host 库和 schema。

1. 使用 `cargo build --locked --release --manifest-path rust/Cargo.toml -p pm-service --bin pm-contribution` 构建计分工具。将生成的二进制安装到积分服务示例指定的路径。使用与网关相同的 Python 包版本。
2. 仅在积分服务的私有环境文件中配置 `GOLDBACH_PROOFMESH_SECRET` 与 `PROOFMESH_POINTS_URL`（HTTPS 站点根地址，默认 www.goldbach.tech）。不要给提交 checkout、成员或 Worker 传递密钥。按 deploy/proofmesh-goldbach-points.service.example 运行单个同步进程。
3. 在提交网关专用环境中启用 `PROOFMESH_POINTS_ENABLED=1`。仅对启用后首次确认的官方通过记录建账。核对主站总榜、小时榜与个人回执。原题切换重计，同题子节点切换继续，个人报备优先。没有新鲜实例心跳或无有效原题节点的连接不代报。
4. 查询 runtime_settings 中 goldbach_points:batch: 前缀的记录时只读取 state、next 和 failures。排查 no_weight、连续失败或长期 pending。原始快照仅供计分进程处理，禁止将库内容复制到日志或 PR。提交成功后的补绑每小时复核一次，已完成批次每日对账。单独暂停积分服务可停止全部跨站写入，网关继续排队。关闭网关开关会停止为新通过任务建账。

### 纯 Rust Host 的整题预检

启用 Host 后台任务和可信外部 Lean Verifier 后，Host 每五秒轮询一项已完成的 Lean 任务。任务必须处于 ACTIVE，merge_version 大于零，且所有节点都已验证、已拆分或已剪枝。重启后沿用相同的验证请求标识，可恢复切换期间遗留的任务。单文件上限为 2 MiB。

预检将完整模块和冻结的根命题交给现有签名 Lean 通道。只有成功通过的整文件回执才会在同一事务中生成 FULL/lean 验证记录、写入 merged_source 并设置 PREFLIGHT_PASSED。原 Docker L2 回执仍有效。草稿、单叶 L1 和 KProof 资格相互独立。拼接错误或可信 Verifier 明确拒绝证明（`proof_rejected`）会留下 MERGE_FAILED 和 merge_error；基础设施故障（`infra_fault`）、未执行（`not_run`）、作业耗尽或通信中断时保留 ACTIVE 状态并按任务版本退避重试。

授权 Planner 调用 `GET /api/admin/goldbach` 可从 `preflight_candidates` 读取已预检的候选题号。适配器在提交前还须回读每题详情，检查主站目录、账号、提交开关、版本和可用源码。该列表本身不授予上传权限。
