# 子树结算的 Host 事件与切换条件

对应 [积分服务 #8](https://github.com/ProofMesh-org/proofmesh-points/issues/8) 和 [Points #9](https://github.com/ProofMesh-org/proofmesh-points/pull/9)。仅供隔离环境验收。

迁移 26123078 的 `points_subtree_policy.enabled` **默认关闭**。关闭时，微服务沿用既有逐叶入队逻辑。Host 的本地 Legacy 计分、排行和分配权重保持原样。两个版本的微服务事件格式不能混投。合入本改动不代表允许上线新规则。

## 首刀与根预算

与 [首刀自证 #1490](https://github.com/ProofMesh-org/ProofMesh/pull/1490) 联用时，须包含该分支的延迟生效修正（`e30bd765`）。首刀暂存期间不得冻结拆题证据、根预算或发送拆题事件。只有首刀通过，才在激活同级节点的事务中冻结，随后生成首个证明事件。若首次暂存拆分被放弃、超时或失败，后续直接证明根题的事件不带 `root_budget_difficulty`，积分服务仍可使用有效的三小时锁价。已经生效过的拆分预算须保留，不能按当前是否存在子题来清除。

组合验收请在两条分支的合并树运行 `cargo test --manifest-path rust/Cargo.toml -p pm-data --test pg_points_microservice first_proof::`，使用隔离 PostgreSQL 16 并设置 `PROOFMESH_REQUIRE_PG_TEST=1`。没有首刀迁移时，同组用例仅覆盖直证与即时拆分的基线行为。

## 开启后发生什么

1. 微服务模式接受拆分时，冻结当前任务、父节点版本、成员和同级命题。首次拆分在 `points_root_budgets` 留存根难度，后续拆分和重规划不重置。规划者直接重规划产生首次拆分时，也冻结根难度，不虚构拆题人。暂不提交拆题分红。
2. 证明通过后，仅对证明叶生成 `PROOF_SOLVED`。证据 `subtree_path` 按归属边从根到叶，携带每层的 `node_id`、`difficulty` 和未剪枝直接子节点数 `child_count`。只沿 `parent_node_id` 统计。`shared_child_ids` 只复用已有引理，不增加归属边。纯共享的拆分父节点自有子节点数为 0，不产生分红事件，也不重复给被引用叶发分。
3. 仅在当前整题单文件或多文件合并成功并写入根节点 `FULL` 回执的同一事务中，为有冻结作者、有归属证明叶的拆分父节点按版本各生成一条 `DECOMP_ACCEPTED`，带 `merged=true`。回执不代表外部主站已接收。报价明确带有子树上限 `score_hint` 时才展示基础报价可能被下调的提示。以积分服务的 `awarded_score` 为准。
4. `replan_node` 重置或替换目标时，在版本改变前为目标和被剪枝的拆分记录 `SPLIT_INVALIDATED`。普通 `REPLAN` 只撤回旧版拆题分红，不累计低质量拆题惩罚。未剪枝的保留分支不受影响。已经纳入新规则的旧版本在停止新登记后仍可撤回。无冻结作者的旧拆分和本地 Legacy 拆分不产生撤回事件。
5. `split_risk_incidents` 只表示待审。迁移不会读取或追溯扣分，单次与双人举报均不直接处罚。预留的 `points_invalidate_split(task_id,node_id,version,reason)` 可接受已裁定的 `TAUTOLOGICAL_SPLIT`。缺少正式人工裁决流程时，不自动调用该入口。同一任务、节点和版本的同一原因只入队一次。先重规划后裁定时，对冻结的同一属主追加一条确认事件。重复确认及确认后的重规划不会重复撤回或降级。
6. 冻结难度 `root_budget_difficulty` 随证明、分红和撤回发送。前两者放在 `evidence`，撤回放在顶层。重规划后直证也受原题预算限制。未拆过的直证保留原报价。
7. 同题新协议事件先等较早的记录送达，其他题可以继续。重试会阻塞该题，需监控最早未确认事件。手动乱序重放仍可能改变个人份额。HTTP 调用在事务外处理。私有视图 `points_split_risk` 取本地已裁定的 `TAUTOLOGICAL_SPLIT` 次数与新协议确认回包累计值的较大值。`REPLAN`、待审举报与混合了重规划的旧累计值均不参与。

迁移 26123079 保留旧队列的 v2 键与旧累计值（`unclassified_count_v2`）供对账。新写入的 `DECOMP_ACCEPTED` 整题闭合事件使用 v3 键，和同节点同版本的 v2 受理事件分开。新 `SPLIT_INVALIDATED` 使用 v3 键并追加原因后缀。已有同阶段事件沿用原始键重试。数据库更新会重建出队唯一约束，应在停写后执行。

当前只支持整题合并。多分支将 `reduction_bps` 暂记为 10000，单分支记为 0。该值未按真实归约工作量计量。Points #9 的 20% 预留、归约定价及人工裁决规则均需维护者确认，不能用于生产计分。

## 隔离试验及回退

- 只在全新隔离库、独立积分账本执行，核对 Host 迁移 26123078、26123079 和支持按版本结算及区分撤回原因的积分服务迁移，先停所有写入和消费者。两边开关默认关闭。在各自测试库分别执行 `UPDATE points_subtree_policy SET enabled=true WHERE singleton` 和 `UPDATE pm_points.policy_settings SET subtree_enabled=true WHERE singleton`，确认各修改一行。核对两端开关后只启动同版生产者与兼容的积分服务。
- 同一拆分版本只发一次分红。旧版本冲销后，较新版本仅能在剩余预算内重新结算，冲销不重置毛消耗。停用积分端后新事件会收到 503，务必等撤回等事件全部核对完毕再关。
- 禁止热切换。启用后无完整路径的旧证明会被拒绝。旧服务也不识别新版失效事件。不能靠单端升级或更改开关处理存量任务。
- 若准备升级已有实例，必须先明确历史版本和在途树的结算方案，排空旧队列，等待旧锁价到期，逐账核对并保留双端快照。不可自动补发旧成员拆分。
- 回退前暂停接单和写入，待已纳入的树完成合并与撤回、全部回包完成对账后再停止消费者。直接关闭开关会中断未闭合树的分红。保留待发事件和两端数据库，恢复同一时间点的配套版本，勿将旧消费者接入新版队列。

在隔离 PostgreSQL 16 中设置 `PROOFMESH_DATABASE_URL` 和 `PROOFMESH_REQUIRE_PG_TEST=1`，从仓库根目录执行以下命令。

```sh
cargo test --manifest-path rust/Cargo.toml -p pm-data --test pg_points_microservice
cargo test --manifest-path rust/Cargo.toml -p pm-data --test pg_replan_budget
cargo test --manifest-path rust/Cargo.toml -p pm-service --lib reward_quotes
```

核对默认关闭、迁移不撤待审事件、部分闭合、整题核验、重复提交、错误根节点、事务回滚、停止登记后撤回及风险值。同时在积分服务中核对同根重规划后的剩余预算、双进程并发、账本和资金池。
