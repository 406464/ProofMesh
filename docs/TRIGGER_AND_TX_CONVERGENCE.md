# ProofMesh 显式事务与 PostgreSQL 触发器收口台账

本文记录三族业务副作用触发器向显式 Rust 事务迁移的审计证据、锁序与回滚方案（#876），并跟踪后续退役的事件采集触发器。

> [!IMPORTANT]
> - 严禁修改已发布的历史迁移，所有结构变更均通过追加新迁移生效。
> - 严禁为追求「零触发器」而删除数据库层的防篡改完整性保护（`0012` 的 `internal_score_events` 仅追加与禁止 `TRUNCATE` 约束永久保留）。
> - 三族业务副作用触发器分三次独立迁移（`0019`、`0020`、`0021`）逐族切换唯一写入方，杜绝任何双写或双重扣减。

---

## 一、迁移 0029 后的触发器清单

迁移 0026 删除内置验证作业表及相关采集函数。迁移 0029 在旧网关停写后移除回执采集触发器及其函数。已有 `gateway.receipt` 事件仍可解码和回放。升级不会重置验证结果采集开关，也不会修改积分账本。

`rust/crates/pm-data/tests/pg_migration_integration.rs` 检查新库和已启用采集的旧库，验证回执停采、历史行保留和验证结果触发器的状态。

| 分类 | 表名 | 触发器名 | 状态 (`tgenabled`) | 来源 | 处置策略 |
| --- | --- | --- | --- | --- | --- |
| **业务副作用 · 族 1（已迁出）** | `nodes` | ~~`clear_participant_budget`~~ | 已移除 | 迁移 `0019` | **已迁至 13 处显式 Rust 事务 SQL，触发器与函数已移除** |
| **业务副作用 · 族 2（已迁出）** | `nodes` | ~~`summary_on_insert`~~ | 已移除 | 迁移 `0020` | **已迁至 `pm-data::summary_changes` 显式事务写入，触发器与函数已移除** |
| **业务副作用 · 族 2（已迁出）** | `nodes` | ~~`summary_on_update`~~ | 已移除 | 迁移 `0020` | 同上 |
| **业务副作用 · 族 2（已迁出）** | `negative_cache` | ~~`summary_on_failure`~~ | 已移除 | 迁移 `0020` | 同上 |
| **业务副作用 · 族 2（已迁出）** | `negative_cache` | ~~`summary_on_failure_update`~~ | 已移除 | 迁移 `0020` | 同上 |
| **业务副作用 · 族 3（已迁出）** | `certificate_jobs` | ~~`release_certificate_slot`~~ | 已移除 | 迁移 `0021` | **已迁至 `pm-data::worker_slots` 显式事务扣减，触发器与函数已移除** |
| **业务副作用 · 族 3（已迁出）** | `certificate_jobs` | ~~`remove_certificate_slot`~~ | 已移除 | 迁移 `0021` | 同上（生产无 `DELETE FROM certificate_jobs` 路径） |
| **业务副作用 · 族 3（已迁出）** | `verification_jobs` | ~~`release_verifier_slot`~~ | 已移除 | 迁移 `0021` | 同上 |
| **业务副作用 · 族 3（已迁出）** | `module_build_jobs` | ~~`release_build_slot`~~ | 已移除 | 迁移 `0021` | 同上 |
| **可选事件外发（默认关闭）** | `verifications` | `capture_verification_result` | 新库为 `D`（禁用） | 迁移 `0009` | 按需采集验证结果，升级保留原开关 |
| **历史事件采集** | `verification_jobs` | `capture_verification_event` | 已移除 | 迁移 `0026`（原定义 `0008`） | 保留旧归档解码和回放 |
| **历史事件采集** | `verification_jobs` | `capture_terminal_job` | 已移除 | 迁移 `0026`（原定义 `0009`） | 保留旧归档解码和回放 |
| **历史事件采集** | `runtime_settings` | `capture_gateway_receipt` | 已移除 | 迁移 `0029`（原定义 `0009`） | 旧网关停采，保留历史回执和账本 |
| **防篡改完整性保护（永久保留）** | `internal_score_events` | `internal_score_events_append_only_trigger` | `O`（启用） | 迁移 `0012` | **永久保留**：禁止 `UPDATE`/`DELETE` 并校验 `reversal` 精确冲正原事件 |
| **防篡改完整性保护（永久保留）** | `internal_score_events` | `internal_score_events_no_truncate_trigger` | `O`（启用） | 迁移 `0012` | **永久保留**：禁止 `TRUNCATE` 抹除计分审计账本 |

---

## 二、族 1（参与者预算清理，迁移 `0019`）写入口与不变式

原 `clear_participant_budget` 触发器在 `nodes.status` 离开 `'LEASED'` 时清空 5 个参与者预算字段：
`initial_activity_deadline_at = NULL`, `session_deadline_at = NULL`, `max_verify_attempts = NULL`, `token_budget = NULL`, `verify_attempts_used = 0`。

全部 13 处显式写入口（均在显式事务内与状态变更同一条 `UPDATE nodes` 原子完成）：
1. `pm-data/src/reclaim.rs` (`REOPEN_EXPIRED_NODES`)
2. `pm-data/src/goldbach_sync/priority.rs` (`retire`)
3. `pm-data/src/repo/account.rs`
4. `pm-data/src/repo/account/auth.rs`
5. `pm-data/src/repo/account/members.rs`
6. `pm-data/src/repo/nodes/decomposition.rs` (`DECOMPOSE_PARENT_NODE`)
7. `pm-data/src/repo/nodes/claim/sql.rs` (`SAVE_CHECKPOINT_AND_RELEASE`)
8. `pm-data/src/repo/nodes/claim/sql.rs` (`RELEASE_NODE_TO_OPEN`)
9. `pm-data/src/repo/nodes/verification/sql.rs` (`COMMIT_VERIFIED_LEAF_NODE`)
10. `pm-data/src/repo/planner/helpers.rs` (`force_release_node_session_tx`)
11. `pm-data/src/repo/planner/replanning.rs`（剪枝后代 `-> PRUNED`）
12. `pm-data/src/repo/planner/replanning.rs`（重置目标 `-> OPEN`）
13. `pm-data/src/repo/planner/replanning.rs`（确认反例 `-> NEEDS_REPLAN`）

---

## 三、族 2（摘要变更源 `node_summary_changes`，迁移 `0020`）写入口与不变式

原 4 个触发器（`summary_on_insert`、`summary_on_update`、`summary_on_failure`、`summary_on_failure_update`）已统一收口至 `pm-data/src/summary_changes.rs`（`touch_node_summary_change`、`touch_node_summary_change_by_id`、`touch_node_summary_changes`），覆盖全部 21 处 `nodes` 插入/监听列更新与 `negative_cache` 写入路径，遵循 `nodes -> node_summary_changes (ORDER BY node_id ASC)` 单向锁序与事务原子提交/回滚，彻底杜绝并发 `23505`。

---

## 四、族 3（Worker 槽位计数 `verifier_workers.active_jobs`，迁移 `0021`）写入口、锁序与不变式

原 4 个触发器（`release_certificate_slot`、`remove_certificate_slot`、`release_verifier_slot`、`release_build_slot`）在作业离开 `'CLAIMED'` 时隐式执行 `UPDATE verifier_workers SET active_jobs = GREATEST(0, active_jobs - 1)`。现已统一收口至 `pm-data/src/worker_slots.rs`（`release_worker_slot`、`release_worker_slots_from_iter`）。

### 全部 4 个模块 / 9 处显式写入口（覆盖全部离开 `CLAIMED` 状态的作业变更）

1. `pm-data/src/repo/verifier_jobs/completion.rs` (`commit_attempt`)：验证作业完成/失败/重排/法定人数终结/法定人数过期（5 条更新分支，统一扣减 1 槽位）
2. `pm-data/src/repo/verifier_jobs.rs` (`complete_certificate_job`)：证书作业 `CLAIMED -> READY | FAILED`（扣减 1 槽位）
3. `pm-data/src/repo/verifier_jobs.rs` (`complete_module_build_job`)：模块构建作业 `CLAIMED -> DONE | QUEUED | FAILED`（扣减 1 槽位）
4. `pm-data/src/reclaim.rs` (`reclaim_if_leader`)：
   - `REQUEUE_EXPIRED_VERIFICATION_JOBS`（CTE 捕获 `CLAIMED` 原 `worker_id`）
   - `EXPIRE_EXHAUSTED_VERIFICATION_JOBS`（CTE 仅对 `target.status = 'CLAIMED'` 返回原 `worker_id`，`QUEUED -> EXPIRED` 不误扣槽位）
   - `EXPIRE_CERTIFICATE_JOBS`（CTE `ORDER BY task_id FOR UPDATE` 捕获原 `worker_id`）
   - `REQUEUE_EXPIRED_BUILD_JOBS` / `FAIL_EXPIRED_BUILD_JOBS`（CTE `ORDER BY build_key FOR UPDATE` 捕获原 `worker_id`）
   - 汇总全部待释放槽位后通过 `BTreeMap` 按 `worker_id ASC` 顺序批量扣减
5. `pm-data/src/goldbach_sync/priority.rs` (`retire`)：任务上游完结终止 `certificate_jobs`（CTE 仅对 `target.status = 'CLAIMED'` 返回原 `worker_id` 并扣减）

> 注：全仓库生产代码中不存在 `DELETE FROM certificate_jobs` 路径；Worker 心跳仍通过 `pm-data/src/repo/capacity.rs::reconcile_slots` 对历史漂移提供只读重算自愈。

### 锁序与失败回滚不变式

- **无环锁序**：认领路径持 `verifier_workers` 锁后仅以 `FOR UPDATE SKIP LOCKED` 扫描 `QUEUED` 行，永不阻塞于已 `CLAIMED` 行；完成/回收/完结路径均先更新已锁定的 `CLAIMED` 作业行，再按 `worker_id ASC` 扣减 `verifier_workers.active_jobs`，严格维持 `job -> verifier_workers (ASC)` 无环锁序。
- **唯一写入方**：迁移 `0021` 移除 4 个触发器与函数后，仅应用层显式事务写入扣减，不会发生双重扣减；事务 `ROLLBACK` 时作业状态与 `active_jobs` 原子回滚。

---

## 五、回滚方案（迁移 `0019`–`0021`）

1. **应用层回退**：迁移 `0019`–`0021` 仅移除触发器与触发器函数，不改表结构也不删任何行。
   - 族 1 与族 2 的新版 SQL 在有/无触发器下均安全幂等；
   - **族 3 严格禁止双写**：回退旧版 `pm-host` 二进制时，须在停写窗口内先停新版 `pm-host`、再从迁移前版本（`2ba383d`）的 `proofmesh/schema/sql/base/triggers.sql` 恢复 `pm_trg_release_worker_slot()` 以及 `release_certificate_slot`、`remove_certificate_slot`、`release_verifier_slot`、`release_build_slot` 四个触发器、再启动旧版 `pm-host`；首次升级应先停旧写入方，再执行 `pm-host --migrate`（应用 `0021`）再启动新版 `pm-host`，防止旧触发器与新版显式扣减同时生效导致双重扣减。若曾手工恢复触发器且迁移账本已记录 0021，再升级时必须在停写窗口内显式重放 0021 的幂等 SQL，核实上述四个触发器均已移除再恢复写入。
