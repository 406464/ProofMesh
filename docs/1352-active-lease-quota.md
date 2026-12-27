# 活跃租约配额实验（#1352）

仅供隔离环境评审。普通 `pm-host` 构建忽略已有配额行，管理接口省略此键，尝试写入返回 400。只有显式启用 `experimental-lease-quota` 的构建才接入这套策略。Web 只在管理员读到合法版本记录后显示「公告与设置 → 活跃租约配额」。不改线上开关、租期、续租、回收规则或实例数量。

## 待确认的提议

- 采用贡献榜成员的 `total_score`，使用同一套已验证叶子、祖先分成、同模板去重、成员身份归并和两位小数舍入。按请求时数据库中的有效归属重算，不采信客户端提交的积分。看板已有缓存可能短暂显示上一个快照。
- 令 `S` 为上述分数的百分之一分整数，`C` 为系数的百万分之一整数。Host 用 `u128`，Web 用 `BigInt` 计算 `min(base + floor(S × C / 100000000), cap)`。系数为零时仍应用封顶。系数为 0 到 1000000 的普通十进制数，至多六位小数。基础名额与封顶名额各为 1 到 1000000 的整数，可独立调整。
- 启动时系数为 0，基础名额沿用 `PROOFMESH_RUST_MAX_ACTIVE_LEASES_PER_MEMBER`，未设置时为 4。启动封顶取 20 与启动基础名额中的大值，保留既有高限额。实验构建拒绝超过 1000000 的启动值。管理员整组覆盖优先，恢复时回到当前进程的启动值。多实例实验须使用相同构建与启动值。
- 普通成员和实例会话共用该成员的额度。非实例 Planner/Admin 保持所在分支原有规则。当前 `dev` 对此类认领没有成员上限，[#1348](https://github.com/ProofMesh-org/ProofMesh/pull/1348) 另提固定上限 16。角色和实例来自认证上下文，不能通过相同数字推断策略。`/api/me/agents` 是成员实例视图，`lease_limit` 显示成员额度，不表示非实例 Planner/Admin 的独立上限。
- 降额保留活跃租约，活跃数降到上限以下才允许新领。旧拆分请求缺少服务端策略标记，仍按请求携带的原固定上限结算。启用实验后新请求只携带是否应用公式的标记，结算时重读配额与积分。

## 管理接口

使用现有 `admin-control`、管理员鉴权、同源写入检查和 `runtime_settings` 的 CAS。无新迁移。第一次 `GET /api/admin/settings` 在未设置启动覆盖时包含下列记录，同一响应还保留 `planner_can_create_tasks` 的原有布尔结构。

```json
{
  "active_lease_quota": {
    "startup": {"coefficient": 0, "base": 4, "cap": 20},
    "value": {"coefficient": 0, "base": 4, "cap": 20},
    "overridden": false,
    "version": 0
  }
}
```

`POST /api/admin/settings` 提交整个对象。示例积分只参与网页预览。

```json
{"key":"active_lease_quota","expected":0,"value":{"coefficient":0.02,"base":4,"cap":20}}
```

成功返回该键的版本记录。Web 再 GET 回读并核对版本、实际值及覆盖状态。参数非法返回 400，普通成员或 Planner 无权限返回 403，版本过期返回 409。冲突时保留草稿，须主动重新加载或重新应用后保存。`value: null` 恢复启动值，保留版本历史。对已恢复的同一版本再次恢复不写入。

## 事务与接口边界

指定、自动和保留子节点沿用成员锁。适用公式时在成员锁后、实例和节点行锁前，对当前 schema 的配置键取事务级共享锁。管理员 CAS 取同键排它锁，首次插入也遵守该顺序。实例停用或忙碌仍会拒绝认领。保留子节点在父租约转出后重新检查，失败时沿用原回滚语义。到达上限仍返回 `LEASE_LIMIT_REACHED`。

只在非零系数且基础名额未达封顶时读取计分所需节点元数据，包含判断同模板所需的未完成兄弟节点。没有加载证明正文或会话。大规模树上递归查询及锁内计分的成本仍需独立评估。成员视图在同一只读快照里读活跃数和上限。

- [#1348](https://github.com/ProofMesh-org/ProofMesh/pull/1348) 和 [#1153](https://github.com/ProofMesh-org/ProofMesh/pull/1153) 分别提议了不同的 `0047`。二者集成时须协调迁移顺序及内嵌 schema，#1352 不增加编号。
- [#1353](https://github.com/ProofMesh-org/ProofMesh/issues/1353) 的名额占用、实例占用与验证锁是独立接口边界。本实验只计算上限，继续按现行有效租约计数，未加入提前归还、受理或结算变更。

## 复测

从仓库根目录运行，`PROOFMESH_DATABASE_URL` 指向可创建测试 schema 的独立 PostgreSQL 16 空库。下列测试使用合成数据，拆分测试用替身提供验证通过结果，真实执行 MCP、事务与并发锁。

```sh
export PROOFMESH_REQUIRE_PG_TEST=1
cargo test --locked --manifest-path rust/Cargo.toml -p pm-domain lease_quota
cargo test --locked --manifest-path rust/Cargo.toml -p pm-host active_lease_quota
cargo test --locked --manifest-path rust/Cargo.toml -p pm-host --features experimental-lease-quota active_lease_quota
cargo test --locked --manifest-path rust/Cargo.toml -p pm-service --test pg_refinement_keep_child active_lease_quota
cargo build --locked --manifest-path rust/Cargo.toml -p pm-host --features experimental-lease-quota
```

浏览器联调时用实验二进制在独立空库执行迁移并启动，启用 `core,admin-control,agents`，使用本地合成账号。Web 用 `VITE_API_TARGET` 指向该 Host，打开 `/admin?tab=config`。构造两名成员分别拥有 50、500 个已验证的 `chore` 叶子，先核对贡献榜为 100 和 1000 分。每次保存后核对回读和 `GET /api/me/agents`，用不同 Agent 分别指定节点及自动认领。

| 操作 | 100 分 | 1000 分 |
| --- | --- | --- |
| 初始系数 0、基础 4、封顶 20 | 第 5 个被拒 | 第 5 个被拒 |
| 系数调至 0.02，保存并刷新 | 第 7 个被拒 | 第 21 个被拒 |
| 只把封顶改为 30 | 仍为 6 | 第 25 个被拒 |
| 系数改回 0 | 保留 6 个，上限 4 | 保留 24 个，上限 4 |

用第二位管理员编辑旧版本，确认返回 409 后草稿还在，重新加载显示最新版本。普通成员看不到编辑器。再将基础改为 7、封顶改为 3，确认零系数下新成员第 4 个被拒；恢复启动值后上限回到 4。
