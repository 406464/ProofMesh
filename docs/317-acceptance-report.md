# Phase 1 Rust Host vs Python Host 契约对拍与读热面压测报告（#317 DoD 1）

状态：**本地已实测**。工具面 #360（pm-bench）、#365（验收指标）已合；前置 #357
（router HTTP 层）、#336（runtime settings 迁 PG）已合，#316 CLOSED。2026-12-11
在 dev c98a810 完成 Rust 侧真双跑（release 口径），结果见第 4 节，Go/No-Go
结论见第 5 节。剩余：pm-router 的 Content-Type 对齐（§4.2）与预发 DoD 项
（web 联调 / client e2e / 灰度切流 + 回滚演练）。

## 1. 复现命令

```bash
# 全链验收（双 fixture Host + 契约 sanity×2 + 基线 + 对拍 + 指标）
PROOFMESH_DATABASE_URL=postgresql://…/… python scripts/run_parity_acceptance.py
# release 口径基线
BENCH_RELEASE=1 PROOFMESH_DATABASE_URL=… python scripts/run_parity_acceptance.py
# 单项
BENCH_BASE_URL=http://127.0.0.1:<port> cargo run -p pm-bench --bin read_load
BENCH_PYTHON_BASE=… BENCH_RUST_BASE=… cargo run -p pm-bench --bin parity_run
```

throwaway schema 用后即 drop；token 为随机本地 fixture（与
`tests/test_host_http_contract.py` 同约定）。

Rust 侧双跑的编排（本次实测；驱动为本地一次性脚本，不入仓）：throwaway schema
经 `proofmesh.db` bootstrap 并 seed_demo → Python fixture Host A 进程内起
（public_dashboard=True、live cache 30s）→ pm-host B 子进程起（release；
`PROOFMESH_RUST_PG_SCHEMA` 同 schema、`PROOFMESH_FALLBACK_UPSTREAM` 指 A、
`PROOFMESH_TOKENS` 同一 roster、live cache 对齐 30s）→ 契约 sanity×2 →
parity_run → read_load×4（匿名/member × A/B）→ PG 指标。

## 2. 环境与口径

- PostgreSQL 16（容器）；fixture Host 为同库双 Python 实例（throwaway schema）。
- 压测口径：`BENCH_OPS`（每路由 op 数）、4 workers、回环。
- 构建口径：debug / release **数字不可跨口径比**；下表分列。
- ops=10 样本量下 p99 无统计意义，表列 p50 / p95。
- 基线测量点：dev 672758c（#336 合入前）。#336（runtime settings 迁 PG、
  live 读写解耦）合入后读热面行为可能变化，真双跑时基线需重测并记录新测量点。
  重测已在 dev c98a810（2026-12-11）完成，两侧数字见 §4.3 / §4.4。

## 3. Python 侧基线（已实测）

### 3.1 读热面压测（debug，ops=10，4 workers，回环）

匿名轮（聚合 qps 43.12）：

| route | p50 | p95 |
| --- | --- | --- |
| /api/health | 9.4 | 14.6 |
| /api/runtime | 11.5 | 17.2 |
| /api/cluster/live?public=1 | 14.6 | 41.7 |
| /api/models/tiers | 14.4 | 22.6 |
| /api/site-notices | 26.8 | 64.4 |
| /api/tasks | 10.8 | 47.4 |

member token 轮（聚合 qps 12.96）：

| route | p50 | p95 |
| --- | --- | --- |
| /api/health | 23.1 | 35.5 |
| /api/runtime | 8.2 | 16.8 |
| /api/cluster/live?public=1 | 158.1 | 185.9 |
| /api/models/tiers | 11.3 | 18.1 |
| /api/site-notices | 24.5 | 69.1 |
| /api/tasks | 93.9 | 120.0 |

鉴权路径（cluster/live、tasks）明显慢于公开路径：DB 查询与 live cache 在鉴权
分支内。切流观察重点。

### 3.2 release 口径（ops=10，4 workers，回环）

匿名轮（聚合 qps 44.81）：health 9.6/17.5、runtime 9.0/20.5、live 10.0/72.5、
tiers 8.9/101.3、notices 22.0/28.2、tasks 8.6/59.1（p50/p95）。

member token 轮（聚合 qps 12.26）：health 28.7/40.0、runtime 11.3/20.3、
live 152.5/200.2、tiers 9.7/18.9、notices 30.4/61.8、tasks 86.4/95.6。

### 3.3 资源指标（#317 DoD 3）

- `pg_write_delta=0`：读热面窗口内 throwaway schema 零写事务（如实记录口径，
  背景 reconciler 若写照报）。
- `pg_active`：压测窗口连接数上升（2→5），回环 4 workers 正常。
- RSS / CPU delta：Linux 取 /proc/self（fixture Host 线程活在验收进程）；
  预发真 Host 演练时补 Linux 实测值。

### 3.4 契约对拍（Python vs Python fixture）

6 路由 PARITY OK + 3 probe（400 匿名 / 400 member / 403 verifier）OK +
ETag/304 往返双侧 OK + 凭据不泄漏。checker 对两 Host 各跑一遍均 PASS。

## 4. Rust 侧双跑（2026-12-11 实测，dev c98a810，release 口径）

双跑拓扑：throwaway schema 单库（`proofmesh.db` bootstrap + seed_demo）；Python
fixture Host A 进程内（public_dashboard=True、live cache 30s）；Rust pm-host B
子进程（release，`PROOFMESH_RUST_ROUTES` 缺省全六——启动日志确认
routes=[health,runtime,live,tiers,notices,tasks]、db_wired=true，
`PROOFMESH_FALLBACK_UPSTREAM` 指 A，同一 token roster，live cache 对齐 30s）。
压测口径 ops=10、4 workers、回环；驱动为 release 口径。

### 4.1 判定汇总

| 项 | Python Host | Rust pm-host | 判定 |
| --- | --- | --- | --- |
| 契约 sanity（#326） | PASS | PASS | 0 语义差异 |
| 对拍 6 路由 + 3 probe | OK | 9 diff | 全部为 Content-Type charset 参数（§4.2） |
| ETag/304 往返 | OK | OK | 一致 |
| 读热面基线（release） | §4.3 | §4.4 | 见 §4.5 |
| pg_write_delta | 0 | 0 | 读窗口零写事务 |

### 4.2 对拍 diff 明细（排查清单）

9 处 diff，单一根因：Python Host 的 JSON 响应带
`Content-Type: application/json; charset=utf-8`（proofmesh/server.py 的默认类型），
Rust pm-host 发 `Content-Type: application/json`（无 charset）。6 条路由 + 3 条
probe（2×400、1×403）全部命中该项；状态码、JSON 键集、字段类型、值与 ETag
往返均一致。修复点（pm-router / pm-host，不在本报告领地）：
`rust/crates/pm-router/src/routes/mod.rs:71,97`（json_response /
conditional_response）、`rust/crates/pm-router/src/lib.rs:561`、
`rust/crates/pm-host/src/main.rs:250,685`。按 runbook「任一 diff → No-Go」
如实记录；parity 侧不放宽校验掩盖。

### 4.3 读热面基线重测 — Python Host（release，新测量点 c98a810）

匿名轮（聚合 qps 39.64）：health 9.8/20.7、runtime 13.1/22.9、
live 9.7/23.3、tiers 11.8/50.5、notices 26.9/70.4、tasks 12.2/48.3（p50/p95）。

member token 轮（聚合 qps 18.95）：health 29.2/39.2、runtime 8.8/19.2、
live 93.8/165.4、tiers 11.5/26.6、notices 25.1/36.6、tasks 33.0/56.2。

与 §3.2 旧测量点（672758c）对比：量级一致，差异在本机噪声范围内；#336 合入后
未观察到显著行为漂移（ops=10 样本量，只作定性）。

### 4.4 读热面基线 — Rust pm-host（release，同窗口）

匿名轮（聚合 qps 126.58）：health 0.1/0.7、runtime 0.5/0.6、
live 0.7/3.4、tiers 0.8/3.6、notices 9.4/39.3、tasks 0.1/3.3。

member token 轮（聚合 qps 21.24）：health 12.9/20.9、runtime 4.8/29.8、
live 71.7/162.3、tiers 6.7/20.8、notices 21.3/62.3、tasks 31.4/55.2。

四轮 mismatch=0、transport=0。

### 4.5 基线判定与资源指标

- 匿名读：Rust 聚合 qps 126.58 ≈ Python 39.64 的 3.2 倍；p50 0.1–9.4ms 对
  9.7–26.9ms。
- member token 轮：Rust 21.24 对 Python 18.95 qps；live p50 71.7 对 93.8ms——
  鉴权路径以 DB 查询为主，两侧差距收窄，与 §3.1 的观察一致。
- pg_active 4→12（4 workers × 双 Host）；pg_write_delta=0（读窗口零写事务）。
- RSS / CPU delta：非 Linux 平台跳过（如实记录，预发真 Host 演练时补）。
- 阈值在切流评审时定（骨架约定）；本节给数字，不单方面判 Go；ops=10 的 p99
  无统计意义，只列 p50 / p95。

## 5. Go / No-Go 结论（Phase 2 #347 门禁）

准则：Go = 对拍 0 diff + probe 全 OK + 0 写事务 + 基线达阈值 + 灰度切流与
<10s 回滚演练留痕（DoD 4）；No-Go = 任一 diff / 契约违反 / 不可达 / 写事务
非零且归因读路径 / 回滚超时。

**本轮结论：No-Go（条件性）。**

- 阻塞项：对拍 9 diff，全部为同一 Content-Type charset 参数根因（§4.2）。按
  准则「任一 diff → No-Go」；修复点对齐后重跑 parity 确认 0 diff 再复评。
- 未完成（依赖预发）：DoD 2 的 proofmesh-web 预发联调与 proofmesh-client 端到
  端回归、DoD 3 的灰度切流 + <10s 回滚演练——本地运行不覆盖，如实记录。
- 绿项：#326 契约 sanity 双侧全绿、ETag/304 一致、pg_write_delta=0、四轮
  mismatch/transport=0、Rust 侧匿名读基线显著优于 Python（§4.4）。

## 6. 已知局限

见 `docs/317-parity-runbook.md`「已知局限」：DYNAMIC_KEYS 豁免清单初版、数组
长度与 live 数据漂移如实报告不豁免、构建口径随数字记录。

另：Rust Host（#357 收敛项）的 401 响应带 `WWW-Authenticate: Bearer` 头；
parity 不比对该头、#326 契约也不断言它，不构成双跑 diff。

本次实测新增：parity 的 Content-Type 比对为字符串全等，无 charset 参数豁免。
Rust pm-host 的 JSON 响应缺 Python Host 所带的 `; charset=utf-8`（§4.2）；在
Rust 侧对齐还是调整 checker 豁免清单，属 #326 契约维护者与 pm-router owner 的
决定，本报告不放宽校验掩盖。

分工：#287 的运维模板与切流操作文档（pm-host systemd、双上游灰度切换、
回滚演练条目）已由 zhaojianqing93 认领（范围 deploy/ 与 docs/）；本报告与
runbook 只承载验收判据与实测数据，操作步骤以 #287 的部署文档为准，
避免两份 SOP。