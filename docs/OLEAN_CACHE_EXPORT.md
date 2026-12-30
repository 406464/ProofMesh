# 已核验 Lean 模块的离线切片

对应 [Host #1461](https://github.com/ProofMesh-org/ProofMesh/issues/1461)。切片供本地开发复用。正式核验仍须重新执行 Audit，导出工具不签名、不结算，也不操作在线 Host。

## 输入和信任边界

使用固定版本的 `pm-lake-merge export` 工程，或提供同格式 `dag.json`、`manifest.json` 和 Lean 源文件的独立工程。补齐该次核验所用的原始 `lean-toolchain` 与基线 `lake-manifest.json`。后者按原始字节散列，换行变更也会失配。不要在候选课题上运行未经审核的构建脚本。

由维护者对照正式核验记录、当前未剪枝拓扑及可发布范围，在独立受信渠道固定 `approval.json` 的 SHA-256。以下只列字段，尖括号是占位符。

```json
{
  "task_id": "<任务编号>",
  "merge_version": 4,
  "manifest_sha256": "<manifest.json 内的规范摘要>",
  "dag_sha256": "<dag.json 原始文件摘要>",
  "lean_toolchain": "leanprover/lean4:v4.36.0",
  "lake_manifest_sha256": "<原始 Lake 清单摘要>",
  "env_fingerprint_sha256": "<原核验环境的 v2 指纹>",
  "modules": {
    "ProofMeshTask.Contract": {
      "status": "VERIFIED",
      "kind": "BASE",
      "source_sha256": "<源文件摘要>",
      "olean_sha256": "<核验产物摘要>"
    }
  }
}
```

每个入选模块及其任务内依赖都需要独立条目。共享层可用 BASE，正式核验节点用 L1 或 GLUE。模块名称支持点分 ASCII 标识符。源文件含独立的 sorry、admit、sorryAx 或 bySorry 词时保守拒绝，包括注释。该筛查仅作补充，工具信任外部审核方提供的状态及版本，不访问数据库，也不能发现审核后发生的剪枝。重新规划后须重新审核，撤销旧清单。不得同时从未经审核的工作区读取批准清单和信任摘要。

## 导出

从本仓根目录构建。输出目录须不存在，其父目录应为独立、可信且可写的目录。工程、缓存与输出目录分开。

```sh
cargo build --locked --manifest-path rust/Cargo.toml -p pm-tools --bin pm-lake-merge
rust/target/debug/pm-lake-merge export-cache-slice \
  --project-dir "$PROJECT" --approval "$APPROVAL" --approval-sha256 "$APPROVED_SHA" \
  --cache-dir "$CACHE" --slice frozen-ancestors --min-fanout 2 --out-dir "$OUT"
```

- `base` 仅导出 Shared、Contract 和 Vendor 前缀的共享模块，整个依赖闭包都须明确获批为 `BASE`。发布脚本逐项复查清单中的 `approval_kind`，缺少该字段的旧基座切片须重新导出。任务编号上限按 UTF-8 计算为 512 字节。
- `frozen-ancestors` 按任务内直接下游数筛选，默认至少 2 个。指定 `--max-depth N` 时按从无依赖模块算起的最长路径筛选有下游的祖先，若另设扇出则两者均须满足。Root 和 Audit 不算下游。
- `allowlist` 用 `--modules A.B,A.C` 精确选择，或用 `--module-prefix A.B` 选该模块及其子命名空间。三种策略均补全任务内依赖闭包，基线由 Lake 提供。Root、Audit 和标为 is_audit 的条目不出包。

缓存模式严格按原版 v2 键查找，校验 CacheMeta、长度、内容及外部批准摘要。缺项时停止，不进行自动修复。独立构建时把 `--cache-dir "$CACHE"` 替换为 `--lean-bin "$LEAN" --lean-path "$LEAN_PATH"`，仅编译选中闭包。此模式可以省略批准清单中的环境及产物摘要，给出时会校验。Linux 默认用 bwrap。工作流仅在无网络、无凭据的隔离容器内使用 direct-unsafe。环境指纹包含路径和文件元数据，跨机器不保证相同。

输出按路径排序的 GNU tar + gzip 分片与 `olean-manifest.v1.json`。每片默认最多 180 MiB，可用 `--shard-bytes` 调低，最多 63 片外加清单。相同输入字节、指纹和工具版本下可比较两次打包结果。清单记录源码、产物、直接依赖状态列表的摘要和可传递追溯的 v2 键。

## 双通道发布

缓存仓由组织维护者初始化。私有仓固定为 `ProofMesh-org/proofmesh-olean-cache`，先建立默认分支、保护规则并启用 [不可变 Release](https://docs.github.com/en/rest/repos/repos#check-if-immutable-releases-are-enabled-for-a-repository)。Git 分支只保存脚本、工作流和文本索引，排除所有 `*.olean*`、`*.ir*` 和分片。单独配置仅有必要的仓库内容写入与设置只读权限的发布凭据。用不同的只读凭据读取课题。

**通道 A** 使用 [发布脚本](../scripts/publish_github_oleans.py)。默认离线复核，无需凭据。由发布方从可信导出步骤取得清单摘要。

```sh
python3 -I scripts/publish_github_oleans.py "$OUT" --manifest-sha256 "$MANIFEST_SHA"
```

实际发布须明确授权。通过环境变量 `PM_CACHE_PUBLISH_TOKEN` 提供目标仓凭据，在上面命令末尾加 `--publish --tag "$NEW_TAG"`。默认私有任务、仅 Planner。可选 `--policy active_claimers`。仅当基座模块、任务编号、摘要和依赖信息都已批准公开时，才可另加 `--public-base` 发布到 `ProofMesh-org/pmev-packs-pilot`。公开仓的文件对任何人可见。

**通道 B** 将[手动工作流](../.github/workflows/publish-oleans.yml)及发布脚本按原相对路径装入上述**私有**缓存仓默认分支。Host 仓内仅提供模板，条件会跳过其他仓。为 `olean-publish` 环境配置审批人，限定受保护的默认分支。设置 `PM_PROJECT_REPO`、`PM_APPROVAL_SHA256`、`PM_LAKE_MERGE_DIGEST`（含 sha256 前缀，镜像须已包含新命令并可拉取），以及密钥 `PM_PROJECT_READ_TOKEN`、`PM_CACHE_PUBLISH_TOKEN`。课题根目录须有审核清单和全部输入。选择完整提交 SHA、策略、模块前缀、可见角色和新标签。编译容器不注入仓库凭据，输出仅保存在临时运行器本地。

两路均先拒绝重复标签、已存在索引、可见性不符或未启用不可变发布的目标。草稿阶段逐个上传并按 [GitHub 资产记录](https://docs.github.com/en/rest/releases/assets#get-a-release-asset) 回读字节数与 digest，发布后确认 immutable 及资产集合，再写入并回读 `manifests/<toolchain>/<scope>/<tag>.json`。工具链路径把斜杠与冒号转为短横线。私有 scope 为 task- 加任务 ID 摘要。该 JSON 可供后续管理端登记，脚本不会自动向 Host 写入。

若中途失败，检查远端的草稿、不可变发布及文本索引。三步不能跨 GitHub API 事务回滚。已封存时按原资产重新核对后补索引，不覆盖、删除或复用已有标签。GitHub 实际发布、回读与受限下载须在授权测试仓单独验收。

## 本地复测

```sh
cargo test --locked --manifest-path rust/Cargo.toml -p pm-tools --bin pm-lake-merge
PM_TEST_LEAN=/opt/lean/bin/lean python3 -m pytest -q tests/test_olean_export.py tests/test_publish_oleans.py
```

先构建上面的 CLI。真实 Lean 用例在独立临时目录编译固定测试样本，须使用实际 Lean 4.36.0 可执行文件。其余测试采用合成元数据或内存模拟服务，没有网络请求。
