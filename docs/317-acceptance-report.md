# Phase 1 Rust Host vs Python Host 契约对拍与读热面压测报告（#317 DoD 1）

状态：**在途**。工具面 #360（pm-bench）已合 dev，#365（验收指标）已批待合；
Python 侧基线与 Python-vs-Python 对拍已实测；Rust 侧双跑待 #316 / #357 合入后
执行，届时填第 4 节。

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

## 2. 环境与口径

- PostgreSQL 16（容器）；fixture Host 为同库双 Python 实例（throwaway schema）。
- 压测口径：`BENCH_OPS`（每路由 op 数）、4 workers、回环。
- 构建口径：debug / release **数字不可跨口径比**；下表分列。
- ops=10 样本量下 p99 无统计意义，表列 p50 / p95。
- 基线测量点：dev 672758c（#336 合入前）。#336（runtime settings 迁 PG、
  live 读写解耦）合入后读热面行为可能变化，真双跑时基线需重测并记录新测量点。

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

## 4. Rust 侧双跑（待 #316 / #357）

| 项 | Python Host | Rust pm-host | 判定 |
| --- | --- | --- | --- |
| 契约 sanity（#326） | PASS | 待填 | 0 语义差异 |
| 对拍 6 路由 + 3 probe | OK | 待填 | 0 diff |
| ETag/304 往返 | OK | 待填 | 一致 |
| 读热面基线（release） | §3.2 | 待填 | 不低于 §3.2 阈值* |
| pg_write_delta | 0 | 待填 | 0 |

\* 阈值在切流评审时定；未达预期项如实记录（DoD 3）。

## 5. Go / No-Go 准则

- Go：对拍 0 diff + probe 全 OK + 0 写事务 + 基线达阈值 + 灰度切流与 <10s
  回滚演练留痕（DoD 4）。
- No-Go：任一 diff / 契约违反 / 不可达 / 写事务非零且归因读路径 / 回滚超时。

## 6. 已知局限

见 `docs/317-parity-runbook.md`「已知局限」：DYNAMIC_KEYS 豁免清单初版、数组
长度与 live 数据漂移如实报告不豁免、构建口径随数字记录。

另：Rust Host（#357 收敛项）的 401 响应带 `WWW-Authenticate: Bearer` 头；
parity 不比对该头、#326 契约也不断言它，不构成双跑 diff。

分工：#287 的运维模板与切流操作文档（pm-host systemd、双上游灰度切换、
回滚演练条目）已由 zhaojianqing93 认领（范围 deploy/ 与 docs/）；本报告与
runbook 只承载验收判据与实测数据，操作步骤以 #287 的部署文档为准，
避免两份 SOP。