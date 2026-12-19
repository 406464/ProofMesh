# 做实验与自定义研究台（开发者指南）

这份指南面向想用现有 Host 做一次实验、或只改配置新增一台研究台 / 工作种类 / 交付种类 / 能力的开发者。内容依据 `docs/PROJECT_WORKBENCHES.md`、`rust/crates/pm-domain/src/projects.rs`（`BenchManifest` 的清单校验）、`rust/crates/pm-data/src/repo/projects/` 与 Host 黑盒测试；示例清单与校验脚本在 `docs/workbench-examples/` 和 `scripts/validate_workbench_manifest.py`。

先读一句边界：项目/研究台试点（`#886`）**只记录元数据与人工复核结果**。清单里的验证能力、`evidence_level`、`auto_accept_on_verify_pass` 都不会触发执行或验证，Host 不会生成通过结论，也不会触发官方提交。`verification_status` 恒为 `unverified`。

## 1. 概念与边界

| 概念 | 是什么 | 谁可以操作 | 关键约束 |
| --- | --- | --- | --- |
| 项目 `project` | 把一组工作、交付和研究台绑定放在同一作用域 | 具名成员；创建/绑定/建工作/复核需要项目内规划权限（`planner` 或 `admin`，创建项目和工作还要求 `planner_can_create_tasks` 生效） | 创建者自动成为所有者；`members` 创建后固定，最多 128 人；管理员也必须是项目成员；每个项目最多绑定 32 个研究台 |
| 研究台 `bench` | 项目内的一台“研究台”绑定，路径是 `/{project}/benches/{bench_id}` | 具备规划权限的项目所有者 | 每个项目最多 32 个；每次成功的 `PUT` 都让 `revision` 加一 |
| 清单 `manifest`（`bench.json`） | 描述研究台的工作种类、交付种类和声明的能力 | 随绑定一起 `PUT` | `schema_version=1`；`bench_id` 必须与路径一致；同一项目、同一研究台、同一 `version` 的清单内容不可变 |
| `work_kinds` | 允许创建的工作种类 | 清单声明；创建工作时 `kind` 必须命中**当前绑定**的清单 | 1–64 项；值是 JSON 对象（无 NUL），Host 只认可选 `label` |
| `delivery_kinds` | 允许提交的交付种类 | 清单声明；提交时按**工作锁定的**清单校验 | 1–64 项；`auto_accept_on_verify_pass` 只能省略或 `false` |
| capability | `delivery_kinds.<kind>.auto_verify_capability`（主能力）与可选 `capabilities`（附加能力） | 清单元数据；离线配置组件用它匹配请求 | Host 只校验并保存这些字段的形状，**不据此调度验证**；不是权限；不产生验证结论 |
| 交付 `delivery` | 作者针对一个工作版本提交的实验记录 | 有效租约持有者提交；项目成员可读 | 正文最多 64 KiB；同一作者、工作、`request_id` 重放规则见 §3.2 |
| 复核 `review` | 另一名项目内规划者给出 `accepted` 或 `needs_revision` | 规划权限，且不能是交付作者 | `accepted` 只表示认可这条记录；`needs_revision` 让工作版本加一并重新开放 |
| 引用 `source` | 新建工作时引用同项目内**已接受**的某个交付版本 | 项目内规划者 | 必须精确匹配 `{delivery_id, version}`；同一交付版本对同一目标研究台 + 工作种类最多建一项 |

### 哪些只是元数据，不会触发验证

- `work_kinds` / `delivery_kinds` 对象里的已知字段（`label`、`auto_verify_capability`、`capabilities`）都只是元数据；Host 与离线组件会校验它们的存在性与形状，但不会据此执行、调度或授予权限。
- `evidence_level` 是作者在提交里填的声明，Host 不解释它、不校验它与正文是否一致，也不会把它升级成“已验证”。
- `verification_status` 在工作、交付、引用快照里始终是 `unverified`。
- `auto_accept_on_verify_pass` 只能省略或 `false`；设为 `true` 的清单会被 Host 以 400 拒绝。
- 复核 `accepted` 只允许后续引用；它不等于证明通过。
- 项目工作没有 v3 任务身份，与 v3 任务同名也不会取得资格；项目路由也不会把请求转发到兼容服务。

## 2. 自定义一台研究台（纯配置）

新增研究台、工作种类、交付种类或能力只需要改清单并 `PUT` 绑定，不需要改 Rust 代码、注册新处理器、执行新迁移或重启 Host。下面的完整示例是合成研究台 `config-demo`。

### 2.1 从 manifest JSON 开始

示例文件：[docs/workbench-examples/config-demo.json](workbench-examples/config-demo.json)。

```json
{
  "schema_version": 1,
  "bench_id": "config-demo",
  "display_name": "配置研究台示例",
  "version": "0.1.0",
  "work_kinds": {
    "config_probe": { "label": "config_probe" },
    "config_audit": { "label": "配置审计" }
  },
  "delivery_kinds": {
    "probe_report": {
      "auto_verify_capability": "config-demo:probe-check",
      "auto_accept_on_verify_pass": false
    },
    "audit_note": {
      "auto_verify_capability": "config-demo:audit-check",
      "capabilities": ["config-demo:audit-recheck"],
      "auto_accept_on_verify_pass": false
    }
  }
}
```

这台研究台声明了：

- 工作种类：`config_probe`、`config_audit`；
- 交付种类：`probe_report`（主能力 `config-demo:probe-check`）、`audit_note`（主能力 `config-demo:audit-check`，附加能力 `config-demo:audit-recheck`）；
- 能力匹配规则：某个交付种类允许的能力集合 = `auto_verify_capability` ∪ `capabilities`。该规则由独立离线组件 `ProofMesh-Bench-Config` 使用；Host 提交交付时只看 `kind` 是否在锁定的 `delivery_kinds` 里，提交请求里**没有** capability 字段。

### 2.2 字段约束表

“Host 硬约束”是 `pm-domain` 的 `BenchManifest` 校验与 `Binding` 校验真正会强制的规则（违反时 `PUT` 返回 400 `invalid_project_request`，顶层未知字段在 JSON 解析阶段返回 400 `invalid_project_json`）；“strict 校验”是 `scripts/validate_workbench_manifest.py` 默认档位在 Host 约束之上再套用的 `workbench-v1` / Bench-Config 离线契约约束，用来避免“Host 收下了，但离线组件不认”的配置。只需要 Host 侧校验时用 `--host-only`。

| 字段 | Host 硬约束 | strict 校验（默认） |
| --- | --- | --- |
| 顶层字段 | 只能是 `schema_version, bench_id, version, display_name, work_kinds, delivery_kinds`；未知顶层字段被 `deny_unknown_fields` 拒绝；请求体上限 128 KiB | 同左；整份清单文件 ≤ 64 KiB |
| `schema_version` | 整数 `1` | 同左 |
| `bench_id` | 标识符；且必须等于 `PUT /{p}/benches/{b}` 的 `{b}` | 同左 |
| `version` | 标识符，且不能是 `0` / `0.0` / `0.0.0` 这类纯零版本 | 同左 |
| `display_name` | 1–128 个字符、非空白、不含控制字符 | 同左 |
| `work_kinds` | 1–64 项；键是标识符；值是 JSON 对象（无 NUL）；对象内只允许可选的 `label` | 同左；`label` 必填 |
| `work_kinds.<kind>.label` | 若出现：1–128 个字符、非空白、不含控制字符；省略时旧清单 `{}` 仍可绑定 | 必填，取值规则同左 |
| `delivery_kinds` | 1–64 项；键是标识符；值是 JSON 对象（无 NUL）；对象内只允许 `auto_verify_capability`、`capabilities`、`auto_accept_on_verify_pass` | 同左 |
| `delivery_kinds.<kind>.auto_verify_capability` | 可选；若出现必须是标识符 | 必填，且为标识符 |
| `delivery_kinds.<kind>.capabilities` | 可选数组，最多 64 项；每项是标识符；不得重复，也不得等于主能力 | 同左 |
| `delivery_kinds.<kind>.auto_accept_on_verify_pass` | 只能省略或为字面量 `false` | 同左 |

补充：

- 标识符规则：1–128 个 ASCII 字母、数字或 `-_:.`，且不能是 `.` 或 `..`。
- 整个清单对象不得包含 NUL 码点（PostgreSQL `jsonb` 不能保存零码点）；含 NUL 的字符串会被 Host 拒绝。
- 种类条目内的其他字段会被 Host 与离线组件拒绝，不要往 Host 清单里塞自定义字段；先跑校验脚本再绑定。
- 旧的最小清单形状（`work_kinds` 值为 `{}`、`delivery_kinds` 值为 `{"auto_accept_on_verify_pass": false}`）仍可被 Host 绑定（`third_manifest.rs` 的合成台就是这样），但离线组件要求 `label` 与 `auto_verify_capability`，所以默认 strict 档会拒绝它们；需要只核对 Host 时用 `--host-only`。

### 2.3 本地静态校验

校验脚本只用 Python 标准库，不连 Host，也不替代 Host：

```bash
python -X utf8 scripts/validate_workbench_manifest.py \
  rust/crates/pm-host/tests/fixtures/bench-725.json \
  rust/crates/pm-host/tests/fixtures/bench-lean4.json \
  docs/workbench-examples/config-demo.json
# OK rust/crates/pm-host/tests/fixtures/bench-725.json
# OK rust/crates/pm-host/tests/fixtures/bench-lean4.json
# OK docs/workbench-examples/config-demo.json

# 绑定前顺手核对 bench_id 与 PUT 路径一致
python -X utf8 scripts/validate_workbench_manifest.py \
  --bench-id config-demo docs/workbench-examples/config-demo.json

# 非法样例：非 0 退出并逐条说明
python -X utf8 scripts/validate_workbench_manifest.py \
  docs/workbench-examples/invalid-unknown-field.json
```

- 成功时每个文件输出一行 `OK <path>`，退出码 0。
- 失败时向 stderr 输出 `FAIL <path>` 和每条原因，退出码 1。
- `--profile host` 或 `--host-only`：只跑 Host 硬约束（例如 `work_kinds` 的值允许是 `{}`，`delivery_kinds` 值允许只有 `{"auto_accept_on_verify_pass": false}`，与 `third_manifest.rs` 的合成台一致）。
- 默认 `--profile strict`：同时满足 Host 与离线契约（额外要求每个工作种类有 `label`、每个交付种类有 `auto_verify_capability`，文件 ≤ 64 KiB），推荐用于准备提交给 Host 的正式清单。
- 脚本只做静态检查；真正是否接受仍以 Host 的 HTTP 响应为准（请求体解析失败为 400 `invalid_project_json`，字段取值非法为 400 `invalid_project_request`，绑定/清单冲突为 409）。若所用分支包含 `pm-tools` 的 `check-bench-manifest`（直接复用 `pm-domain` 的 `BenchManifest` 校验），也可以用它做 Host 同源的离线检查；本脚本是不依赖 cargo/PostgreSQL 的标准库替代，并额外提供离线契约的 strict 档。

### 2.4 启用路由并绑定研究台

先决条件（见 [PROJECT_WORKBENCHES.md](PROJECT_WORKBENCHES.md)）：数据库已迁移到含 `0016` 的版本；启动 Host 时在 `PROOFMESH_RUST_ROUTES` 里加入 `projects`；调用方是具名成员；准备一个项目内规划者令牌（`$PLANNER_TOKEN`，复核/规划用）和一个作者令牌（`$TOKEN`，认领/交付用，不能与复核者是同一成员）。`planner` 创建项目和工作还需要 `planner_can_create_tasks` 生效（管理员或运行时设置为真）。

```bash
BASE=http://127.0.0.1:8787/api/v4/projects
TOKEN=...           # 作者（项目成员）的成员令牌
PLANNER_TOKEN=...   # 项目所有者 / 规划者的成员令牌，与作者不同人
PROJECT=config-demo-proj
BENCH=config-demo
```

创建项目（`project_id`、工作 ID、交付 ID 等都遵循同一标识符规则）：

```bash
curl -sS -X POST "$BASE" \
  -H "Authorization: Bearer $PLANNER_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"project_id":"config-demo-proj","title":"配置研究台实验","members":["author-a","reviewer-b"]}'
# => {"project_id":"config-demo-proj","owner_id":"<planner 成员 ID>"}
```

首次绑定（`expected_revision=0` 必须带 `manifest`；`bench_id` 要与 URL 里的 `$BENCH` 一致）：

```bash
jq -n --slurpfile m docs/workbench-examples/config-demo.json \
  '{expected_revision:0, enabled:true, manifest:$m[0]}' > bind-body.json
curl -sS -X PUT "$BASE/$PROJECT/benches/$BENCH" \
  -H "Authorization: Bearer $PLANNER_TOKEN" \
  -H 'Content-Type: application/json' \
  --data-binary @bind-body.json
# => {"project_id":"config-demo-proj","bench_id":"config-demo","revision":1,"enabled":true,"manifest_version":"0.1.0"}
```

没有 `jq` 时可用 Python 生成同一个请求体：

```bash
python -X utf8 -c 'import json,sys; m=json.load(open("docs/workbench-examples/config-demo.json",encoding="utf-8")); print(json.dumps({"expected_revision":0,"enabled":True,"manifest":m}))' > bind-body.json
```

读回项目，确认绑定已经生效，并记下当前 `revision`：

```bash
curl -sS "$BASE/$PROJECT" -H "Authorization: Bearer $TOKEN"
# => {"project_id":...,"title":...,"owner_id":...,"benches":[{"bench_id":"config-demo","enabled":true,"revision":1,"manifest_version":"0.1.0","manifest":{...}}]}
```

### 2.5 建工作 → 认领 → 交付 → 复核 → 引用

**建工作**（规划者；`kind` 必须是 `config-demo` 当前清单的 `work_kinds` 之一；`spec` 必须是 JSON 对象；`manifest_version` 必须等于当前绑定的版本）：

```bash
curl -sS -X POST "$BASE/$PROJECT/work" \
  -H "Authorization: Bearer $PLANNER_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"work_id":"probe-1","bench_id":"config-demo","manifest_version":"0.1.0","kind":"config_probe","title":"统计三行中的不同取值","spec":{"rows":[1,1,2]}}'
# => {"project_id":"config-demo-proj","work_id":"probe-1","bench_id":"config-demo","manifest_version":"0.1.0","source":null}
```

**读工作**（作者；拿到 `work_version` 与 `lease_epoch`，不要猜）：

```bash
curl -sS "$BASE/$PROJECT/work/probe-1" -H "Authorization: Bearer $TOKEN"
# 新工作：status=OPEN, work_version=1, lease_epoch=0, verification_status=unverified, enabled=true
```

**认领**（用读到的 `work_version` 与当前 `lease_epoch` 作 `expected_epoch`）：

```bash
curl -sS -X POST "$BASE/$PROJECT/work/probe-1/claim" \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"work_version":1,"expected_epoch":0}'
# => {"project_id":...,"work_id":"probe-1","work_version":1,"manifest_version":"0.1.0","bench_id":"config-demo","holder_id":"author-a","lease_epoch":1,"expires_at":...}
```

租期取 `PROOFMESH_RUST_MCP_LEASE_TTL_SECS`（默认 1800 秒）。到期后工作读作 `OPEN`，`lease_epoch` 保留并继续递增，旧租约失效。

**交付**（租约持有者；`kind` 必须是工作锁定的清单里的 `delivery_kinds` 之一）：

```bash
curl -sS -X POST "$BASE/$PROJECT/work/probe-1/deliveries" \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{
    "work_version": 1,
    "lease_epoch": 1,
    "request_id": "probe-1-r1",
    "kind": "probe_report",
    "input_fingerprint": "sha256:fce1376805e7bafec4fe6a6baf15d06f88b68dae5603724626c05159102b32d6",
    "config_sha256": "fce1376805e7bafec4fe6a6baf15d06f88b68dae5603724626c05159102b32d6",
    "evidence_level": "observation",
    "content": "2 distinct values in 3 rows.\n"
  }'
# => {"project_id":...,"work_id":"probe-1","work_version":1,"delivery_id":"...","version":1,"bench_id":"config-demo","manifest_version":"0.1.0","author_id":"author-a","request_id":"probe-1-r1","lease_epoch":1,"content_sha256":"5c15e80076b346617ecfc67964ad917f056cde2fe9ab9262b57bf79d4c83d8d4"}
```

字段规则：

- `config_sha256`：64 个小写十六进制字符（大写或长度不对 → 400）。
- `input_fingerprint`：非空白、≤ 256 字节的字符串；示例取 `sha256:<config_sha256>`，只是约定，Host 不解释。
- `evidence_level`：标识符（1–128 个 ASCII 标识符字符），例如 `observation`、`numerical`；Host 原样记录，不校验含义。
- `content`：非空白、≤ 64 KiB（64×1024 字节，按 UTF-8 计），Host 计算并返回 `content_sha256`；示例正文的摘要已与返回值对齐。
- `kind` 必须在该工作锁定的 `manifest_version` 对应的 `delivery_kinds` 里，否则 409 `unsupported_delivery_kind`。
- 提交成功后工作变为 `SUBMITTED`，租约释放，交付版本号等于提交时的工作版本号（这里是 `1`），复核状态为 `pending`。
- 回执故意是不变快照：状态和复核信息要 `GET` 工作和交付查看。

**复核**（项目内另一名有规划权限的成员，不能是作者）：

```bash
curl -sS -X POST "$BASE/$PROJECT/deliveries/$DELIVERY_ID/review" \
  -H "Authorization: Bearer $PLANNER_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"version":1,"decision":"accepted","note":"已核对输入与记录"}'
# => {"delivery_id":"...","version":1,"review_status":"accepted","reviewer_id":"<planner 成员 ID>"}
```

- `decision` 只能是 `accepted` 或 `needs_revision`。
- 作者自审返回 403 `self_review_forbidden`；`version` 不是交付当前版本返回 409 `delivery_version_changed`；已复核后想改成不同决定返回 409 `delivery_already_reviewed`（同一复核者、版本、决定、说明的重放返回原回执）。
- `needs_revision` 会把工作版本加一（`work_version` 变为 2）并重新开放，旧交付保留；下一次提交必须换新的 `request_id`。
- `accepted` 让工作进入 `ACCEPTED`，**只表示认可这条记录**。

**读回交付**（项目成员）：

```bash
curl -sS "$BASE/$PROJECT/deliveries/$DELIVERY_ID" -H "Authorization: Bearer $TOKEN"
# 含 content、content_sha256、config_sha256、input_fingerprint、evidence_level、
# review_status、reviewer_id、review_note、verification_status("unverified") 等
```

**引用回查**（用已接受的交付版本创建另一项工作，可以是另一台研究台）：

```bash
curl -sS -X POST "$BASE/$PROJECT/work" \
  -H "Authorization: Bearer $PLANNER_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"work_id":"audit-1","bench_id":"config-demo","manifest_version":"0.1.0","kind":"config_audit","title":"复核这份探针记录","spec":{},"source":{"delivery_id":"'$DELIVERY_ID'","version":1}}'
```

- `source` 只能引用**同项目**、`review_status=accepted` 且 `version` 精确匹配的交付；否则 409 `accepted_source_version_required`，跨项目则 404。
- 同一创建者以同一 `work_id` 和完全相同的字段重放只建一次；同一交付版本对同一目标研究台 + 工作种类最多建一项，再来一项返回 409 `source_already_linked`。
- 读新工作（`GET /$PROJECT/work/audit-1`）可从 `source` 取得 `project_id, work_id, delivery_id, version, evidence_level, content_sha256, verification_status("unverified"), review_status("accepted"), reviewer_id`；新工作仍是 `OPEN`、`unverified`，不会自动通过验证。需要原文时用 `source.delivery_id` 回查交付详情。

### 2.6 暂停、恢复、升级与回滚

先读项目拿当前 `revision`（每次成功的 `PUT`，包括单纯开关，都会让它加一）：

```bash
curl -sS "$BASE/$PROJECT" -H "Authorization: Bearer $PLANNER_TOKEN"
```

**暂停单个研究台**（`expected_revision` 是上面读到的最新 revision；`enabled=true` 时切换可以省略 `manifest`）：

```bash
REV=$(curl -sS "$BASE/$PROJECT" -H "Authorization: Bearer $PLANNER_TOKEN" | jq -r '.benches[] | select(.bench_id=="config-demo") | .revision')
curl -sS -X PUT "$BASE/$PROJECT/benches/config-demo" \
  -H "Authorization: Bearer $PLANNER_TOKEN" \
  -H 'Content-Type: application/json' \
  -d "{\"expected_revision\":$REV,\"enabled\":false}"
# => {...,"revision":2,"enabled":false,"manifest_version":"0.1.0"}
```

暂停后：新建工作和新认领返回 409 `bench_paused`；已有有效租约仍可提交；原请求（相同字段）仍能重放同一回执；历史引用仍可读；同项目其他研究台照常工作。

**恢复**（不传 `manifest` 表示沿用当前版本；`expected_revision>0` 时才允许省略清单）：

```bash
curl -sS -X PUT "$BASE/$PROJECT/benches/config-demo" \
  -H "Authorization: Bearer $PLANNER_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"expected_revision":2,"enabled":true}'
# => {...,"revision":3,"enabled":true,"manifest_version":"0.1.0"}
```

**升级清单**：修改内容的同时必须换一个新的 `version`（例如 `0.2.0`），把完整清单一起 `PUT`：

```bash
jq -n --slurpfile m docs/workbench-examples/config-demo.json \
  '{expected_revision:3, enabled:true, manifest:($m[0] | .version="0.2.0" | .work_kinds.extra_probe={"label":"extra_probe"})}' > upgrade-body.json
curl -sS -X PUT "$BASE/$PROJECT/benches/config-demo" \
  -H "Authorization: Bearer $PLANNER_TOKEN" \
  -H 'Content-Type: application/json' \
  --data-binary @upgrade-body.json
# => {...,"revision":4,"enabled":true,"manifest_version":"0.2.0"}
```

- 已经存在的工作继续按它创建时锁定的 `manifest_version` 校验交付（旧版本里删掉某交付种类后，带旧租约的提交仍按旧清单走）；新工作必须用当前 `manifest_version`，否则 409 `manifest_changed`。
- 同一 `version` 塞入不同内容 → 409 `manifest_version_immutable`。
- `expected_revision` 不是当前 revision → 409 `binding_revision_changed`。冲突时先 GET 读回最新 revision，不要盲目重试。
- `work_kinds` 中不存在的 `kind` → 409 `unsupported_work_kind`；已暂停的研究台建工作/认领 → 409 `bench_paused`。

**回滚**：

- 回滚到旧版清单 = 把旧版那份**内容完全相同**的清单再次 `PUT` 回去（`version` 可以仍是旧版本号，因为同一版本内容一致校验会通过），`revision` 继续递增；如果要改内容又要回退，必须用一个新的版本号，不能覆盖旧版本内容。
- 回滚/升级只影响之后的准入；在途工作、历史交付、事件与列表都按原样保留，不会被删除。
- 关闭整个试点：从 `PROOFMESH_RUST_ROUTES` 移除 `projects` 后重启，项目路径返回 404 `project_route_not_found` 且不转发到兼容服务；保留迁移 `0016` 与数据，恢复时把 `projects` 加回并重启。

## 3. 如何做实验

### 3.1 一份实验的 checklist

1. **假设**：一句话写清要检验什么、什么结果算反例。
2. **输入与指纹**：固定输入（例如 `{"rows":[1,1,2]}`），计算 `config_sha256`（规范化的配置/输入字节的 SHA-256，小写十六进制）；`input_fingerprint` 建议用 `sha256:<config_sha256>`，Host 只存不解释。
3. **期望输出**：写清输出格式与长度上限（正文 ≤ 64 KiB UTF-8）；负面结果同样可以作为记录提交。
4. **证据等级**：写进 `evidence_level`（例如 725 报告里的 `numerical`、合成计数用例里的 `observation`）。它只是作者声明，不要假设 Host 会据此验证。
5. **清单声明**：工作种类在 `work_kinds` 里，交付种类在 `delivery_kinds` 里；如需离线组件匹配能力，给交付种类写 `auto_verify_capability`（以及可选 `capabilities`）；`bench_id`、`version` 与要用的 PUT 路径和 `manifest_version` 对齐；先跑 §2.3 的校验脚本。
6. **一次实验一次交付**：每次提交用新的 `request_id`；只有“同一次提交的网络重试”才复用相同 `request_id` 与完全相同字段。
7. **独立复核**：找项目内另一名有规划权限的成员复核；不能自审。
8. **引用与记录**：只有 `accepted` 的交付版本可以被引用；记录 `bench_id`、`manifest_version`、`work_id`、`delivery_id`、`version`、`request_id`、`content_sha256`，方便回查。

### 3.2 生命周期、重放与复核语义

```text
建工作: OPEN, work_version=1, lease_epoch=0
  └─ 认领: LEASED, lease_epoch+1, 得到 expires_at
       └─ 提交: SUBMITTED, 交付 version=work_version, review_status=pending
            ├─ 复核 accepted: 工作 ACCEPTED（可被引用）
            └─ 复核 needs_revision: 工作版本+1 并重新 OPEN（旧交付保留，下次换 request_id）
```

- **同 `request_id` 同内容重放**：同一项目 + 工作 + 作者 + `request_id` 下，八个提交字段（`work_version, lease_epoch, request_id, kind, input_fingerprint, config_sha256, evidence_level, content`）与已有交付完全相同，Host 直接返回原回执，即使复核已经结束或研究台已暂停。回执内容不变（不反映后续状态）。
- **同 `request_id` 改字段**：任意字段不同 → 409 `request_id_conflict`。
- **陈旧版本/租约**：`work_version` 或 `lease_epoch` 不是当前值（例如租约过期、工作被退回后版本加了）→ 409 `stale_work_or_lease`；先 GET 工作读回当前 `work_version` 和 `lease_epoch`，不要自动换键重提。
- **查询最新状态**：用 `GET /{p}/work/{w}` 或 `GET /{p}/deliveries/{d}`；`GET /{p}/deliveries?pending=true` 只列当前版本为 `SUBMITTED` 且复核 `pending` 的交付（不列 `OPEN` / 已退回 / 历史版本）。
- **接受只表示认可记录**：不会把 `verification_status` 改成通过，也不会触发验证器或官方提交。

### 3.3 接进自定义研究台或独立离线组件

- 在 Host 侧接入新研究台不需要改代码：按 §2.4 绑定清单即可。运行时第三台合成研究台的测试（`third_manifest.rs`）用动态 `bench_id`、`work_kind`、`delivery_kind` 验证了这一点：不重启、不加路由处理器、不迁移。它的最小交付种类只写了 `{"auto_accept_on_verify_pass": false}`，这是 Host 允许的形状（校验脚本用 `--host-only` 时会通过，默认 strict 会因为缺少 `auto_verify_capability`/`label` 报错，因为离线契约要求这些字段）。
- 离线预览：独立组件 `ProofMesh-Bench-Config` 读取同一份 `bench.json` 并匹配请求里的 `capability`，只读、不执行、不写 PM 状态。典型命令（在该仓根目录）：

  ```bash
  ./pm-bench-config describe --manifest bench.json
  ./pm-bench-config preview --manifest bench.json < examples/request.json
  ```

  成功输出包含 `mode:"offline"`、`execution:"not_run"`、`verdict:null`、`matched_delivery_kinds` 与 `allowed_capabilities`。请求字段包括 `schema_version`（1）、`request_id / project_id / bench_id / manifest_version / work_id / delivery_id / capability / environment_id`（标识符）、`work_version`（正整数）、`content_sha256`（64 位小写十六进制）；`request.bench_id` 必须等于清单 `bench_id`，`request.manifest_version` 必须等于清单 `version`，`capability` 必须落在某个交付种类的允许集合里才会出现在 `matched_delivery_kinds`。
- 离线组件的 `allowed_*` 只表示清单声明，不构成授权；`execution=not_run`、`verdict=null` 不是验证通过。正式接入仍以 Host 的鉴权、租约和复核为准。
- Host 的提交请求没有 `capability` 字段：能力声明目前只用于离线匹配与后续验证器对接；在 Host 里选择交付种类靠 `kind`。

## 4. 常见坑

| 现象 / 错误 | 原因与处理 |
| --- | --- |
| 400 `invalid_project_json` | 请求体不是合法 JSON，或含有 `deny_unknown_fields` 拒绝的字段（例如提交里多写 `verification_status`、`author_id`，或清单顶层塞自定义字段）。按契约字段名逐字核对。 |
| 400 `invalid_project_request` | 字段取值非法：`schema_version` 不是整数 1、`bench_id` 与路由路径不一致、`config_sha256` 不是 64 位小写十六进制、`evidence_level` 含非法字符、`content` 超 64 KiB、`title` 超 512 字节、`note` 超 4096 字节、`spec` 不是对象、`source.version` 不大于 0、`auto_accept_on_verify_pass=true` 等。 |
| 400 `invalid_project_query` | 列表参数非法：`limit` 不在 1–50、游标非法、重复参数、未知参数、在别的集合用了专属筛选。详情与写请求不接受查询参数（`unexpected_query`）。 |
| 409 `binding_revision_changed` | `PUT` 的 `expected_revision` 不是当前 revision（每次成功 PUT 都会加一，包括开关）。先 GET 项目读回最新 revision。 |
| 409 `manifest_version_immutable` | 同一 `version` 提交了不同内容。改内容必须升 `version`；回滚只能复用内容完全相同的旧版本。 |
| 409 `manifest_changed` | 建工作时 `manifest_version` 不是当前绑定版本。先 GET 项目看当前 `manifest_version`。 |
| 409 `bench_paused` | 研究台已 `enabled=false`：新建工作、新认领被拒；已有有效租约仍可提交，重放仍返回原回执。恢复用 `PUT enabled=true`。 |
| 409 `unsupported_work_kind` / `unsupported_delivery_kind` | `kind` 不在该工作所依据的清单（当前绑定 / 锁定版本）的 `work_kinds` / `delivery_kinds` 里。 |
| 409 `stale_work_or_lease` / `work_not_claimable` | `work_version` 或 `lease_epoch` 已过期，或工作不在可认领状态。用 GET 工作读回当前值再试；不要沿用旧租约值。 |
| 409 `request_id_conflict` | 同一 `request_id` 改了字段。同一次提交重试必须原样重发；新的提交换新的 `request_id`。 |
| 403 `self_review_forbidden` | 作者自审被拒（所有者也不例外）。换另一名项目内有规划权限的成员。 |
| 409 `delivery_version_changed` / `delivery_already_reviewed` | 复核的 `version` 不是交付当前版本，或该交付已经以不同决定/说明复核过。先 GET 交付读回 `version` 与 `review_status`。 |
| 409 `accepted_source_version_required` / `source_already_linked` | `source` 指向未接受或版本不精确的交付；或同一交付版本已对同一目标研究台+工作种类建过工作。 |
| `pending=true` 列表是空的 / 看不到正文 | `pending=true` 只列当前版本 `SUBMITTED` 且复核 `pending` 的交付；列表投影不含正文、请求 ID、复核说明，需要按 ID 读详情。 |
| 403 / 404 身份问题 | 所有项目调用要求具名成员；管理员不是项目成员也返回 404；无成员身份的 Host 凭据被拒；创建项目和工作还需要 `planner_can_create_tasks`。 |
| 409 `dispatch_restricted` / 503 `host_maintenance` | 全局调度处于 `pause`/`focus` 时新认领被拒；维护期间项目读写返回 503。 |
| 404 `project_route_not_found` | `PROOFMESH_RUST_ROUTES` 没包含 `projects` 或路由被关闭；不会回退到 v3。 |

字段名速查：清单是 `schema_version, bench_id, version, display_name, work_kinds, delivery_kinds`；交付种类里是 `auto_verify_capability, capabilities, auto_accept_on_verify_pass`；创建项目用 `project_id, title, members`；绑定用 `expected_revision, enabled, manifest`；建工作用 `work_id, bench_id, manifest_version, kind, title, spec, source`；认领用 `work_version, expected_epoch`；提交用 `work_version, lease_epoch, request_id, kind, input_fingerprint, config_sha256, evidence_level, content`；复核用 `version, decision, note`。

## 5. 参考文件与自测

- [docs/PROJECT_WORKBENCHES.md](PROJECT_WORKBENCHES.md)：项目/研究台试点的 HTTP 契约、版本与重放、复现命令。
- [rust/crates/pm-domain/src/projects.rs](../rust/crates/pm-domain/src/projects.rs)：`BenchManifest` 清单校验（`validate_for` / `valid_for`）、请求字段与 `deny_unknown_fields` 的权威定义。
- [rust/crates/pm-host/tests/project_workbenches.rs](../rust/crates/pm-host/tests/project_workbenches.rs) 与 [third_manifest.rs](../rust/crates/pm-host/tests/project_workbenches/third_manifest.rs)：HTTP 黑盒与运行时第三台。
- [rust/crates/pm-host/tests/fixtures/bench-725.json](../rust/crates/pm-host/tests/fixtures/bench-725.json)、[bench-lean4.json](../rust/crates/pm-host/tests/fixtures/bench-lean4.json)：固定契约样例。
- [docs/workbench-examples/config-demo.json](workbench-examples/config-demo.json)：合成台示例；[invalid-unknown-field.json](workbench-examples/invalid-unknown-field.json)、[invalid-auto-accept.json](workbench-examples/invalid-auto-accept.json)：非法样例。
- [scripts/validate_workbench_manifest.py](../scripts/validate_workbench_manifest.py)：本指南配套的静态校验脚本。
- 独立配置组件 `ProofMesh-Bench-Config`：`bench.json`、`examples/`、`docs/DEMO_ROADMAP.md`（离线预览与回滚演示）。

不启动 Host 也能跑的自测（在仓库根目录）：

```bash
python -X utf8 -m py_compile scripts/validate_workbench_manifest.py
python -X utf8 scripts/validate_workbench_manifest.py \
  rust/crates/pm-host/tests/fixtures/bench-725.json \
  rust/crates/pm-host/tests/fixtures/bench-lean4.json \
  docs/workbench-examples/config-demo.json
# OK rust/crates/pm-host/tests/fixtures/bench-725.json
# OK rust/crates/pm-host/tests/fixtures/bench-lean4.json
# OK docs/workbench-examples/config-demo.json
python -X utf8 scripts/validate_workbench_manifest.py docs/workbench-examples/invalid-unknown-field.json; echo "exit=$?"
# FAIL docs/workbench-examples/invalid-unknown-field.json
#   - unknown top-level field 'custom_note' (Host rejects it via deny_unknown_fields)
# exit=1
```

本指南里的 curl 示例与 Host 黑盒测试保持同一套字段和取值（哈希与正文、非作者复核、暂停后重放、引用回查），但没有在本机拉起 Host/PostgreSQL 复跑；真正接入前建议按 [PROJECT_WORKBENCHES.md](PROJECT_WORKBENCHES.md) 的「在临时 PostgreSQL 16 上复现」跑一遍 `pg_projects` 与 `project_workbenches`，或在本地 Host 上按 §2.4–§2.6 走一遍。
