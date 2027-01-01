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

## 异常隔离与恢复

迁移 26123080 和 26123081 随 Host 一起生效。旧版消费者须全部停止。新增索引会扫描历史表，需预留停写窗口。

- 每次领取计一次，进程在发包前退出也占一次。第 8、16、32 次等领取时告警，次数本身永不触发隔离。连接失败、超时、5xx 和未确认的请求保留原键，自动退避重试，间隔上限 300 秒。原有 v2 事件同样适用。
- 本地证据不是 JSON 对象，或当前租约收到积分服务明确的 HTTP 422 校验拒绝时，设置 `parked_at`。查日志中的 `points claim parked`，按事件号定位，监控下列查询返回的未清记录。保留领取次数，避免过期拒绝覆盖新租约。
- 隔离保留原始内容、键、顺序和未签收状态。涉及子树、分红或撤回时，同题后续不得越过前序。其他任务和互相独立的旧版事件仍可出队。已到期请求的有效迟到回包可以正常签收并清除隔离。

```sql
SELECT event_id, task_id, claim_type, attempts, parked_at
FROM points_claim_outbox WHERE parked_at IS NOT NULL
ORDER BY parked_at, event_id;
```

核账时暂停相关消费者，先看同题最早的未签收事件。对照两端原始载荷、幂等键、最终决定和冲销流水。远端已有对应决定时，用完全相同的原请求取回该决定。确认未入账时，修复故障后再用原请求投递。**状态不明、内容不一致或证据损坏时保留隔离，先核账或走人工补偿。** 不删除事件、不改键、不直接填签收时间。

仅在上述核对完成并获准后，对已确认可原样重放的单条记录执行以下参数化操作。`$1` 和 `$2` 分别为核对过的事件号和隔离时间。更新行数须为 1，否则重新核对。恢复消费者后，确认首笔签收、后续按序处理，逐人核对金额和撤回次数。

```sql
UPDATE points_claim_outbox AS q
SET parked_at=NULL, retry_at=now()
WHERE event_id=$1 AND parked_at=$2 AND delivered_at IS NULL
  AND NOT EXISTS (
      SELECT FROM points_claim_outbox p
      WHERE p.task_id=q.task_id AND p.event_id<q.event_id AND p.delivered_at IS NULL
  )
RETURNING event_id;
```

拆分冻结要求唯一未剪枝根。缺根、多根、已登记属主冲突或缺失历史预算会中止相应事务。新登记与已有预算都保留独立登记标记，覆盖首笔投递前没有属主的 Planner 首拆。迁移前若预算、属主与历史事件均已丢失，则无法从现库识别该次冻结。遇到 `PM001` 或预算冲突，依据原始快照及两端账本恢复原难度和归属，确认后重试。禁止按当前节点难度重新定价。

## 迁移 26123079 的退版门禁

**即使子树结算从未开启、队列已排空且没有任何 v3 事件，迁移后也不能直接换回旧 Host。** [迁移 26123079](../proofmesh/schema/sql/migrations/26123079-points-confirmed-risk.sql) 会无条件把 `points_claim_outbox` 的五列唯一约束替换为包含 `event_phase` 的六列约束。开关只控制事件生成。旧版 `86e1540a` 的五列 `ON CONFLICT` 在新结构上找不到匹配约束，PostgreSQL 报 `42P10`。

退版前保持停写、停止消费者，使用**拟退回版本**的 `pm-host --check-migrations` 检查目标库与目标 schema。该命令先核对完整迁移账本。旧版遇到升级库会以 `schema ledger does not match this release` 退出，状态码为 2。任何非零结果都要中止切换。裸启动只核对该版本认识的迁移，旧版即使返回 `/api/health` 200 也可能无法写队列。

按 [停服与恢复操作单](host-rollback.md) 先保留升级后的现场，核对升级后写入与外部签收，再把迁移前同一时间点的配套快照恢复到**独立空库**。对恢复库重新执行旧版预检并核对清单。仅在预检返回 0、旧版可以启动、隔离重放无重复且新请求能入队并签收后，才可申请恢复服务。不得删除迁移记录、改约束、单端切换开关或用升级后才生成的发布备份替代旧快照。

### 重现实验

使用独立的旧版和候选版源码及 Cargo 构建目录，各执行 `cargo build --locked --manifest-path rust/Cargo.toml -p pm-host --bin pm-host`。旧版使用 `86e1540a`。准备 Python 3.11+、psycopg 3 和包含 `initdb`、`pg_ctl`、`postgres` 的 PostgreSQL 16 工具目录。以可创建临时目录的普通用户运行以下命令。

```sh
python scripts/check_points_rollback.py --pg-bin "$PG16_BIN" --old-host "$OLD_HOST" --candidate-host "$NEW_HOST"
```

脚本只在本机回环地址新建临时集群，不接收已有数据库地址。通过真实 Host 的 MCP 接口建题、认领、拆分及重放，使用模拟验证后端和本机积分应答桩。停掉旧进程后用 PostgreSQL 数据库模板保存本轮快照，另用升级副本验证裸启动健康检查的局限，再用迁移前快照新建恢复库。升级库上的旧预检必须拒绝且所有业务表与序列内容不变。恢复库重放旧拆分和提交新拆分后，应保留原事件编号及签收时间、共 2 笔已签收的 v2 事件、0 笔待投递。该实验不覆盖真实积分账本、Lean 核验或生产备份恢复。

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
cargo test --manifest-path rust/Cargo.toml -p pm-service --test pg_points_delivery
cargo test --manifest-path rust/Cargo.toml -p pm-service --lib reward_quotes
```

核对默认关闭、迁移不撤待审事件、部分闭合、整题核验、重复提交、错误根节点、事务回滚、停止登记后撤回及风险值。同时在积分服务中核对同根重规划后的剩余预算、双进程并发、账本和资金池。
