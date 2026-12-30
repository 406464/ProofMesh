# 题库治理与历史依赖核对

`pm-catalogue` 是单次维护工具，使用已完成 `26123194` 迁移的 PostgreSQL。运行前确认 `PROOFMESH_DATABASE_URL` 指向待核对的数据库。首次演练使用隔离副本。JSON 保留题号、模块、标签、派发和目录状态等元数据，不复制源码、题面和笔记正文。报表按内部资料保管。

## 先核对再执行

```sh
cargo build --manifest-path rust/Cargo.toml -p pm-tools --bin pm-catalogue
tool=rust/target/debug/pm-catalogue
"$tool" --dry-run > review.json
"$tool" --dry-run --backfill --mirrors > plan.json
"$tool" --dry-run --backfill --mirrors --csv > plan.csv
```

无参数时只读。按 `plan.tasks` 中每题的 `before`、`category`、`action`、`parent`、`evidence` 和 `backfill` 复查分类与修改范围。CSV 与 JSON 给出相同计划摘要时才是同一批次。任务分类如下。

| 分类 | 执行效果 |
| --- | --- |
| retired | 已停派且因 catalogue_paused 暂停的活动 L- 题改为 ARCHIVED 并隐藏 |
| low_value、smoke | 对照 PmWave 模块、low-value-archived 标签及两个历史冒烟编号。活动题归档，已预检或已合入的题只隐藏、停派，保留原结论 |
| external_merge | 指定的三个历史 MERGE_FAILED 个案只停派并标记 catalogue_paused，执行前确认主站对应结论 |
| statement_review、parent_review | 题面样例命中或依赖存疑，交由人工核对实际上下文、缺失前提和编译记录 |
| shell | 已停派的单根节点。若子链全部满足复核条件，加入 Planner 清单 |

有未结贡献会话、待处理重规划、重试、验证、租约、暂存节点或草稿的任务不写入。已有子级尚未归档时，不退役其上级。死链需先由 Planner 确认，再在预演和执行命令中为每一项分别加入 `--archive-hole task_…`。仅归档带内部标签、已停派、无活动、单个未证根节点的题，拒绝漏列的活动后代或环。已预检的单叶子题也可用此选项申请隐藏，但必须已有结构化父链，且父题已预检或合入。子题原核验状态保持不变。工具不会凭某段命题文本裁定数学真假。

## 可选操作

- `--backfill` 仅为内部标签题补空缺的 `parent_task_id`。保留已有结构化父链及节点。按题主、管理员或权威广播中的 `parent PM task`、模块名尾缀（如 H02、Z01_2）、`parent gold` 推断候选。人工核对父子所属关系，歧义、缺失、循环或冲突项先留待处理。不从文本推断 `parent_node_id`。
- `plan.planner_queue` 自底向上列出候选父壳。先核对所有叶子、检查是否漏了有歧义的子题，再复用已预检的子证明，按正式流程提交并经编译器检查胶水。父题得到回执后再复查下一层。工具不从笔记生成证明或修改证明状态。
- `--mirrors` 核对指定研究项目内的目录镜像与私有联调项目。镜像按适配器原始标题、题号与 spec 字段联合识别。核对 `plan.research` 的 `copies`（同号工单数）、`protected` 和 `archive`。只隐藏没有领取、交付、依赖或发送保留记录的初始工单。整个项目只有在没有其他在用工单时才隐藏。先停用镜像灌入，避免重新产生副本。

## 维护窗口与复核

保留数据库备份及核对通过的 JSON。暂停相关写入。在同一数据库、同一版本和相同选项下，用确认过的 `sha256` 执行，不要在脚本中自动从预演输出提取并直接执行。

```sh
"$tool" --apply "$REVIEWED_PLAN_SHA256" --backfill --mirrors > applied.json
"$tool" --dry-run --backfill --mirrors > after.json
```

执行时在同一事务内对涉及的表取写排他锁、重算计划并比对摘要。锁冲突、摘要变化或行数不符时不提交。检查 `after.json` 中剩余操作与待人工复核项。核对已验节点数及历史贡献数据与备份一致。工具不删除记录、不补签回执、不更改积分。重复预演应无新增写入，旧摘要过期后应重新核对。若有误，在恢复写流量前由数据库维护者按备份核对并回退受影响行。
