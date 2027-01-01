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

两种模式都要求入选闭包内**每个**模块有来自受信核验记录的 `olean_sha256`，包括所有依赖。缺少产物摘要时先在独立的受信环境完成核验并更新审批。禁止拿本次导出目录里的值自我批准。

- 缓存模式按原版 v2 键查找，校验 CacheMeta、长度、内容、环境指纹及外部批准摘要。缺项时停止，不进行自动修复。
- 独立构建时把 `--cache-dir "$CACHE"` 替换为 `--lean-bin "$LEAN" --lean-path "$LEAN_PATH"`，仅编译选中闭包。此模式允许省略环境指纹，给出时会校验。指纹包含路径和文件元数据，跨机器可能不同。Linux 默认用 bwrap。每个模块单独输出，验过摘要再加入依赖目录。手动工作流在无网络、无凭据的容器内使用 direct-unsafe，容器内没有逐进程的文件系统隔离。容器退出后由外部脚本对照固定审批逐个复核包内产物。

v1 仅支持传统单文件 `.olean` 模块。Lean 4.36 的新式 `module` 还需要配套文件，例如 `.olean.server` 与 `.olean.private`。选中这类模块或其下游时导出会停止。请缩小选择范围，或让使用方在完整工程中自行构建。不要手动删去模块声明或只复制主文件。

导出器在 `olean-manifest.v1.json` 顶层写入 `"artifact_layout": "single-olean-v1"`。发布脚本拒绝缺少该标识或声明其他布局的清单。登记时请把清单与所有分片一起登记，让客户端在安装前核对其内容。旧切片须从原工程重新审核和导出，不能只补写标识。客户端遇到同模块旧的配套文件时，请改用干净的 Lake 工作区。

输出按路径排序的 GNU tar + gzip 分片与 `olean-manifest.v1.json`。每片默认最多 180 MiB，可用 `--shard-bytes` 调低，最多 63 片外加清单。相同输入字节、指纹和工具版本下可比较两次打包结果。清单记录源码、产物、直接依赖状态列表的摘要和可传递追溯的 v2 键。

## 在 Lake 工程里直接检查下游文件

在工具链和依赖基线匹配的工程根目录安装已核验切片。假设 `Use.lean` 导入的全部上游模块已装好，使用以下命令检查下游证明。省略 `-o Use.olean` 可只检查文件。

```sh
lake env lean -o Use.olean Use.lean
```

该命令使用工程的搜索路径直接运行 Lean。v1 只提供导入所需的传统模块文件，不包含 Lake 的构建跟踪记录。需要完整构建时请保留源码，让 Lake 管理构建状态。不要手工伪造跟踪记录。

本机使用 Lean 4.36、Lake 5.0 和三个上游模块做了对照。每组从独立目录开始，关闭外部缓存。以下为该样例首次运行的结果。

| 命令 | 有源码、没有切片 | 有源码和切片 | 只有切片、无上游源码 |
| --- | --- | --- | --- |
| `lake env lean Use.lean` | 缺少上游产物 | 通过，未重编上游 | 通过，未重编上游 |
| `lake lean Use.lean` | 重编 3 个 | 重编 3 个 | 缺少上游源码 |
| `lake build +Use:olean` | 重编 3 个 | 重编 3 个 | 缺少上游源码 |

两组有源码的工程再次执行同一条 `lake build` 时均未重编上游。可用文末的真实 Lean 用例复核直接导入路径，测试会比较导入前后的上游文件名、修改时间和摘要。

## 双通道发布

缓存仓由组织维护者初始化。私有仓固定为 `ProofMesh-org/proofmesh-olean-cache`，先建立默认分支、保护规则并启用 [不可变 Release](https://docs.github.com/en/rest/repos/repos#check-if-immutable-releases-are-enabled-for-a-repository)。Git 分支只保存脚本、工作流和文本索引，排除所有 `*.olean*`、`*.ir*` 和分片。单独配置仅有必要的仓库内容写入与设置只读权限的发布凭据。用不同的只读凭据读取课题。

**通道 A** 使用 [发布脚本](../scripts/publish_github_oleans.py)。默认离线复核，无需凭据。由发布方从可信导出步骤取得清单摘要。

```sh
python3 -I scripts/publish_github_oleans.py "$OUT" --manifest-sha256 "$MANIFEST_SHA" \
  --approval "$APPROVAL" --approval-sha256 "$APPROVED_SHA" --slice frozen-ancestors
```

仅传清单摘要可以离线检查包内一致性。实际发布必须同时传入原始审批文件、独立固定的审批摘要和本次选定的切片类型。发布脚本在网络请求前检查任务、版本、基线、模块状态、类别、源文件和产物摘要，逐文件复核压缩包。清单摘要绑定本次导出，审批摘要绑定此前核验，二者不能相互替代。

实际发布须明确授权。通过环境变量 `PM_CACHE_PUBLISH_TOKEN` 提供目标仓凭据，在上面命令末尾加 `--publish --tag "$NEW_TAG"`。默认私有任务、仅 Planner。可选 `--policy active_claimers`。仅当基座模块、任务编号、摘要和依赖信息都已批准公开时，才可另加 `--public-base` 发布到 `ProofMesh-org/pmev-packs-pilot`。公开仓的文件对任何人可见。

**通道 B** 将[手动工作流](../.github/workflows/publish-oleans.yml)及发布脚本按原相对路径装入上述**私有**缓存仓默认分支。Host 仓内仅提供模板，条件会跳过其他仓。为 `olean-publish` 环境配置审批人，限定受保护的默认分支。设置 `PM_PROJECT_REPO`、`PM_APPROVAL_SHA256`、`PM_LAKE_MERGE_DIGEST`（含 sha256 前缀，镜像须已包含新命令并可拉取），以及密钥 `PM_PROJECT_READ_TOKEN`、`PM_CACHE_PUBLISH_TOKEN`。课题根目录须有审核清单和全部输入。选择完整提交 SHA、策略、模块前缀、可见角色和新标签。编译容器不注入仓库凭据，输出仅保存在临时运行器本地。

两路均先拒绝重复标签、已存在索引、可见性不符或未启用不可变发布的目标。草稿阶段逐个上传并按 [GitHub 资产记录](https://docs.github.com/en/rest/releases/assets#get-a-release-asset) 回读字节数与 digest，发布后确认 immutable 及资产集合，再写入并回读 `manifests/<toolchain>/<scope>/<tag>.json`。工具链路径把斜杠与冒号转为短横线。私有 scope 为 task- 加任务 ID 摘要。该 JSON 可供后续管理端登记，脚本不会自动向 Host 写入。

Host 以 `snapshot_id` 为全局主键。新索引使用 `gh-` 加 `仓库全名@标签` 的 SHA-256 小写十六进制摘要，避免公开仓和私有仓使用相同标签时登记冲突。`release_tag` 和索引路径保留原标签。登记和下载均以索引或列表返回的实际编号为准，已有登记不改号。

若中途失败，检查远端的草稿、不可变发布及文本索引。三步不能跨 GitHub API 事务回滚。已封存时按原资产重新核对后补索引，不覆盖、删除或复用已有标签。GitHub 实际发布、回读与受限下载须在授权测试仓单独验收。

## 本地复测

```sh
cargo test --locked --manifest-path rust/Cargo.toml -p pm-tools --bin pm-lake-merge
PM_TEST_LEAN=/opt/lean/bin/lean python3 -m pytest -q tests/test_olean_export.py tests/test_olean_module_mode.py tests/test_publish_oleans.py
```

先构建上面的 CLI。真实 Lean 用例在独立临时目录编译固定测试样本，须使用实际 Lean 4.36.0 可执行文件。其余测试采用合成元数据或内存模拟服务，没有网络请求。
