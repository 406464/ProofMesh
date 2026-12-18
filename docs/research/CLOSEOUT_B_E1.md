# Closeout B · E1 服务端 closeout 交付账本（第一批）

对应 `#725` / `#826` E1「服务端任务、权限和审查」的第一批交付：把 A 批本地共享 ledger
（`pm-tools::closeout_ledger`）的交付去重与评审记录接入 Host 服务端持久化。收件箱、辅助
任务、订阅与事件通知在后续批次接入，沿用本批的 schema 与权限矩阵。

## 数据库（迁移 0013 `research-closeout-ledger`）

- `research_closeout_deliveries`：每次交付一行。`UNIQUE (work_id, epoch, member_id)`
  保证重复投递和写后断线重放只产生一份回执；`(project_id, task_id, target_version,
  direction, input_fingerprint)` 索引支撑去重阻断查询。`event_ids` 是提交时携带的事件 ID
  列表（JSONB）。
- `research_closeout_delivery_events`：只追加的审计表。提交、复核、退修、争议、撤回各
  写一条事件，外键随 delivery 级联删除；`delivery_id, event_id` 索引支持按时间顺序回放。

**回退说明**：迁移只新增表，不修改既有表。回退 = 在停止新写入后删除
`research_closeout_delivery_events` 与 `research_closeout_deliveries` 两张表并移除
manifest 中的 0013 条目；已写入的数据如需保留，先导出为 JSON 再删除。

## 服务端校验（#827 评审后）

`record_delivery` 首次写入前按权威状态校验（同事务之外先读权威表，唯一约束兜底幂等）：

- **项目/任务绑定**：`project_id` 必须在服务端加载的研究项目目录中且 `status=active`；
  `task_bindings` 含该 `task_id`、`enabled=true`、`allowed_work_types` 含 `exploration`；
  非空 `node_scope` 必须包含工单的 `node_id`。
- **工单 / 租约 / 代次**：按 `work_id` 读 `explorations`：`task_id` 与请求一致；
  `version == target_version`（旧版本 409）；`direction` 一致；`operator == 认证成员`；
  `agent == instance_id`（租约持有者）；`epoch == 请求 epoch`（旧代次 409）。
- **引用事件**：`event_ids` 中每个事件都必须存在于 `exploration_events` 且
  `work_id == 请求 work_id`，否则 400（`event_ids are not from work order ...`）。
- **幂等重放**：同一 `(work_id, epoch, member_id)` 且内容一致时直接返回已存回执
  (`duplicate: true`)，不重新核对当前租约/代次，因此正常交接或租约过期后的回执重放仍然幂等；
  内容不一致返回 409。
- **同指纹并发去重（强约束）**：写入路径在同一事务里按 `(schema, 指纹)` 取
  `pg_advisory_xact_lock`，再执行「同 attempt 回放检查 → 同指纹 pending/accepted 阻断 →
  插入」，因此不同 `work_id` 的普通 `new` 并发只能一个成功（另一个 409
  `duplicate_delivery_pending_review: ...`）；显式 purpose 与同 work 的 `handover_recovery`
  仍然放行（PG 并发回归覆盖）。
- **attempt_purpose**：只接受文档契约集合：`new`、`repair`、`new_evidence`、`new_version`、
  `independent_reproduce`、`handover_recovery`、`recovered_handoff`（A 批 worker 对账用途）；
  其他值返回 400（提交与 blocker 查询同规则）。
- **实例归属**：`instance_id` 必须属于认证成员自己的命名空间（等于 member，或以
  `<member>:` 开头且后缀非空，和 MCP `agent_id` 约定一致）；借用其他成员的实例名返回 403。
- **作用域核对**：列表、阻断查询与复核同样要求 `(project_id, task_id)` 是已批准的绑定
  （否则 403）；普通成员列表仅本人回执，Planner/管理员为任务范围。
- **阻断查询是只读预览**：`GET .../delivery-blocker` 返回 `advisory: true`，方便客户端
  预先判断；真正的阻断由写入事务中的同指纹锁 + 检查强制（见上），并与
  `UNIQUE (work_id, epoch, member_id)` 的回执幂等约束共同生效。

## 权限矩阵

| 调用方 | 记录交付 | 列出交付 | 去重阻断查询 | 复核/退修/争议 | 撤回 |
|---|---|---|---|---|---|
| 未认证 | 401 | 401 | 401 | 401 | 401 |
| verifier-only 实例/角色 | 403 | 403 | 403 | 403 | 403 |
| Prover 实例凭据 | 403（限 Prover 会话路由） | 403 | 403 | 403 | 403 |
| 普通成员 `M` | 只能以 `M` 身份写入（身份取自 token） | 仅本人回执 | 可查（公开去重语义） | 可复核他人交付；`M` 不能审自己的交付 | 仅 `M` 自己的交付 |
| Planner / Admin | 同成员（需带 member 身份） | 整个 `(project_id, task_id)` 范围 | 可查 | 可复核 | 仅作者 |

- 自审拒绝：`action in {accepted, repair, disputed}` 且 `actor == delivery.member_id` 返回 403。
- 旧代次写入拒绝：请求必须携带 `epoch`，与交付记录不一致返回 409。
- 状态机：`delivered_pending_review` → `accepted` / `repair` / `disputed` / `retracted`；
  `repair` → `disputed` / `retracted`；`disputed` → `retracted`；`accepted` / `retracted`
  为终态（重复决策返回 409）。

## HTTP 契约（路由组 `research-closeout`，`PROOFMESH_RUST_ROUTES` 中启用）

所有接口需要 `Authorization: Bearer <member token>`，且请求由既有鉴权服务解析为
`AuthContext`。

- `POST /api/research/closeout/deliveries` — 记录交付回执。
  请求体：`{project_id, task_id, target_version, direction, input_fingerprint,
  attempt_purpose, work_id, instance_id, epoch, event_ids?}`。
  响应：`{delivery: {...}, duplicate: bool}`；相同 `(work_id, epoch, member_id)` 的重放
  返回同一回执且 `duplicate=true`，内容不一致返回 409。
- `GET /api/research/closeout/deliveries?project_id=..&task_id=..` — 列出交付。
  Planner/Admin 看到任务内全部；其他成员只看到自己的回执（`scoped_to_member: true`）。
- `GET /api/research/closeout/delivery-blocker?project_id=..&task_id=..&target_version=..&direction=..&input_fingerprint=..&attempt_purpose=..[&work_id=..]`
  — 去重阻断检查（提示性），响应 `{blocked, reason, advisory}`。与 A 批规则一致：同指纹的
  `delivered_pending_review` / `accepted` 会阻断普通 `new`；`repair`、`new_evidence`、
  `new_version`、`independent_reproduce` 与同 `work_id` 的 `handover_recovery` 放行。
- `POST /api/research/closeout/deliveries/decision` — 复核。
  请求体：`{delivery_id, epoch, action, note?}`，`action ∈ {accepted, repair, disputed, retracted}`。
  响应：`{delivery, events}`（含按序回放的审计事件）。

## 后续批次（未在本批）

- 收件箱与事件通知（服务端 ingest / ack / escalate、项目订阅与通知）。
- 辅助任务（`aux-*`）持久化与多实例抢单唯一持有者（lease epoch CAS）。
- 异人审查的抢领/分配、退修再交的显式关联与贡献回执导出。
