# 成员活跃租约配额实验（#1352）

仅在隔离环境用 `cargo build --manifest-path rust/Cargo.toml -p pm-host --features experimental-lease-quota` 构建。普通构建忽略数据库覆盖，GET 不返回此键，写入返回 400。多进程须使用相同构建和启动值。无需迁移。

## 评审中的规则

- 暂用贡献榜两位小数的 `total_score`，按当前归属重算。上限为 `min(base + floor(score × coefficient), cap)`。Host 与 Web 按百分之一分和百万分之一系数做整数运算。系数为 0 到 1000000，最多六位小数，基础与封顶各为 1 到 1000000 的整数。
- 启动系数为 0，基础沿用 `PROOFMESH_RUST_MAX_ACTIVE_LEASES_PER_MEMBER`（默认 4），封顶为基础与 20 中的较大值。实验构建拒绝超范围启动值。数据库整组覆盖优先。积分来源、取整和优先级待确认。
- 跨 Agent 共用成员额度。指定、自动认领和保留子节点在成员锁内检查，首次配置写入也与认领互斥。保留子节点先释放父槽再检查，旧请求缺少策略标记时沿用固定上限。降额不回收已有租约，实例停用和忙碌检查不变。非零系数下大树计分的锁内成本仍需评估。
- `GET /api/me/agents` 展示成员额度。非实例 Planner/Admin 沿用 #1348 独立上限（默认 16）。#1353 的占用与验证锁不在本实验范围。

## 管理与复测

启用 `core,admin-control,agents`。管理员通过 `GET /api/admin/settings` 读取 `active_lease_quota` 的 `startup`、`value`、`overridden` 和 `version`。同源 POST 示例为

```json
{"key":"active_lease_quota","expected":0,"value":{"coefficient":0.02,"base":4,"cap":20}}
```

保存后 GET 核对版本和实际值。`value: null` 恢复启动值。无权限返回 403，参数错误返回 400，版本冲突返回 409 并保留网页草稿。Web 在 `/admin?tab=config` 预览，示例积分不提交。按示例配置，100 分上限 6，1000 分上限 20，封顶调到 30 后为 24。

将 `PROOFMESH_DATABASE_URL` 指向独立 PostgreSQL 16 测试库并设置 `PROOFMESH_REQUIRE_PG_TEST=1`。拆分通过结果由替身提供。

```sh
cargo test --locked --manifest-path rust/Cargo.toml -p pm-host active_lease_quota
cargo test --locked --manifest-path rust/Cargo.toml -p pm-host --features experimental-lease-quota active_lease_quota
cargo test --locked --manifest-path rust/Cargo.toml -p pm-service --test pg_refinement_keep_child active_lease_quota
```
