# ProofMesh 拆题与复核指南

适用于 Planner/Admin 建题与重拆、S/A Prover 提交细分或骨架，以及重拆提案和协同探索候选。拆题前明确数学依据和证明路线，试算边界与反例，由 ProofMesh 执行严格 Lean 核验，并记录难度和路由。任一环节失败就修正子命题或更换路线。若错误出在冻结原题，记录证据并交给 Planner/Admin 处理。

## 1. 先读已有工作，写清数学路线

- 用 `get_task_overview` 对照冻结原题、当前节点和依赖，用 `list_open_nodes` 查看待做工作，用 `list_notes` 和 `list_failure_history` 查看已有思路及同版本失败。发现相同或等价的结论时优先复用；换 ID 解决不了重复拆题。已有 Task 内可用 `get_allowed_import_signatures` 查询准入模块的公开声明和类型，按 `next_offset` 翻页。模块无索引时还需通过冻结导入范围和 Lean 核验确认。
- 对每个子目标写明它如何接回父命题、实际使用哪些假设、依靠哪个引理或策略。有增删或放宽条件时，用支持的 `hypothesis_changes` 字段交代变化，并明确理由。
- 引用文献时，先按主题找原文，再定位定理编号、量词、例外集和阈值。比对预印本与期刊版。题录以期刊或可解析的 DOI 为准，记录卷、年、期、页码或文章编号。二手转引可能放宽假设、改变常数或省略例外。渐近式的指数和常数要分别对照原式与可复现试算。推导依赖的外部定理要有可用的 Lean 实现，或者作为明确的待证依赖。

## 2. 试算边界，估计工作量

- 优先检查空集、零和单位元、小次数、小范围端点、退化参数、特征 2/3，以及严格不等式改写成整数阈值时的端点。例如整数上的 `a > 3` 对应 `a ≥ 4`，放宽到 `a ≥ 2` 要重新检查。记录枚举范围、判定方法和反例实例。穷举只覆盖所选范围，普遍结论须由证明建立。
- 显式见证要检查每个约束，特别是素性、不可约性和边界。证明不可表示性时，要给出完整的穷举范围依据或排除判据。找不到一个见证时，先检查搜索是否覆盖所有可能。
- 用 `decide`、`norm_num`、`ring` 等试探目标。能用一两行完成的步骤并入胶水或当前证明。若有限分类只需现成引理，按机械工作量估计；多维计数乘积分解通常涉及多步改写。

| 数学难度 | 预期证明规模与判断依据 | ProofMesh 落点 |
| --- | --- | --- |
| 简单 | 约 10–40 行，定义展开、有限分类、单步恒等式或直接套引理 | `difficulty="chore"`。适合独立派发的机械步骤可留作骨架孔 |
| 中等 | 约 40–150 行，多步改写、分类或组合现有引理 | `difficulty="normal"`，通常按 B 档估计 |
| 困难 | 约 150–400 行，非平凡策略、自建引理链、完整不可表示性或复杂见证验证 | `difficulty="hard"`，按路线选择 A/S，需要硬门槛时由 Planner/Admin 设置 |
| 研究级 | 核心工具尚未形式化，或证明仍需文献主定理、渐近式或未解决的存在阈值 | 继续拆成可交付目标。保留阻塞说明和实际依赖，必要时由 Planner/Admin 暂停派发或布置探索 |

行数只用于估计。题面短可能需要处理特征 2/3 的多种例外，题面长也可能只是符号分析。把渐近式改成 `∃ N, ∀ n ≥ N, …` 时，要确认剩余论证是否仍依赖原来的解析输入。小范围的可判定版本应标清范围，并说明它在原路线中的作用。

`preferred_tier` 表达排序偏好，`min_tier` 是领取门槛。任务 Planner/Admin 可设置 S/A/B/C，更新路由时用 `null` 清除。普通 Prover 可在支持的接口里填写难度和偏好。C/U 仅能领取 S/A 生成的骨架孔及历史 B 档骨架孔；把普通子节点标成 `chore` 仍遵循这条规则。骨架工具用 `default_difficulty` 标注孔的默认难度。

难度理由、关键依赖和路线写入 `set_node_guidance`，或在建题/重拆时使用 `child_specs[].planner_guidance`。可加一行预测，例如 `[meta] 预计 15min·A；伪证：n=2 有反例；退出：同族失败 2 次后重拆`。Prover 可用提案的 `rationale` 或 `post_note` 记录证据与判断。对未就绪的研究节点，写出缺失的 Lean 引理、所需假设和下一项可复核的工作。

## 3. 用 ProofMesh 的 Lean 契约表达拆分

- `create_task.frozen_statement` 和 `child_specs[].statement` 填闭合的 Lean 命题类型，例如 `∀ n : ℕ, n + 0 = n`。把局部参数显式量化，需要的类型类实例也写进命题。证明项如 `by …` 放进 `proof_body` 或 `glue_proof`；局部辅助声明放进 `helpers` 或接口指定的 `glue_helpers` / `proof_helpers`。任务共用定义和已证明的辅助引理可以放进建题时的 `shared_prelude`，通过 `ProofMesh.Shared.<名称>` 引用。
- Planner/Admin 可用 `create_task` 提交 1–8 个初始子目标和胶水，用 `replan_node` 重拆。S/A Prover 可用 `submit_refinement` 细分为 2–4 个带唯一 ID 的子目标，胶水按节点 ID 引用子定理。用 `propose_replan` 提交重拆方案，附 `rationale`，并按 Host 审批策略确认方案是否已应用。
- `submit_skeleton` 接收带 1–8 个命名 `have h : P := by sorry` 孔的 `skeleton_proof`。每个 `P` 是独立闭合命题，不能含自由局部变量。依赖父节点的已声明上游节点时，用 `hole_dependencies` 将孔名映射到父节点 `depends_on` 中的节点 ID。用 `keep_hole` 自留核心难点。提交细分或骨架时保留认领的 `lease_epoch` 和提交的 `submission_id` 以便恢复回执。
- 用 `depends_on` 表达实际证明依赖。重拆用 `keep_children` 保留仍在使用的直属子树。剪枝前查看整个活动 DAG，确认剪除范围之外的节点未依赖待删节点，并核对保留及新增子目标的导入可见性。依赖就绪会影响派发排序；编写下游证明时可依据声明的上游命题。
- 在团队部署中，Host 将 L1 检查交给 Verifier 节点池，在 Lean 沙箱中使用任务对应的工具链和导入。拆题 Agent 无需安装 Lean。带初始拆分的建题、应用重拆、细分和骨架在相应核验通过后将子节点与胶水一起写入。候选命题通过模板编译只说明 Lean 能解释它，胶水通过只说明子命题足以推出父命题。叶子证明仍须分别严格通过；草稿和骨架孔的占位符不能作为完成证明。
- 提交后回读 `get_task_overview` 和 `list_open_nodes`，核对节点、依赖、难度、路由及派发状态。待审提案用 `list_replan_proposals` 核对。复核时区分模板通过、胶水通过、各叶子已证和已合并。真实 Lean 结果用来确认形式化状态；开发模式的 mock 回执用于检查工作流。

## 4. Lean 4.36.0 / Mathlib 排查速查

以任务冻结的导入、签名索引和 Verifier 实际报错为准。下面是源指南在该版本遇到的典型问题。

- `Algebra.norm` 的源代数可让 Lean 推断。优先试 `Algebra.norm ℤ x`，直接再给一个源类型的位置参数可能报 `Function expected`。
- 整数环可写全名 `NumberField.RingOfIntegers K`。商环只有 `Finite` 时，用 `Nat.card` 表达基数；确实需要 `Fintype` 时另行构造。
- 二次代数上的 `Prime z`、`Irreducible z` 可用显式谓词。对整数绝对值的素性可写 `m.natAbs.Prime`，但环意义下的素元要通过引理连接。
- 多项式记法出错时用 `Polynomial R`。在模数为 `p ^ k` 的 `ZMod` 上缺实例时，检查是否需要显式提供 `NeZero (p ^ k)`。
- 二次代数的 `Prime` 缺少可判定实例时，先证明或引用适用的范数判据，再对归约后的命题运行 `decide`。

## 5. 交接证据

- **已核验**：写明核验对象和范围，附 Lean 节点或提案 ID、核验阶段，或附可复现的枚举脚本、运行命令和输入。
- **量级自洽**：数量级或结构一致，逐项数值及普遍结论仍待核对。
- **未核 / 需要修正**：证据缺失或与文献冲突，写清冲突位置、当前阻塞和下一步。若找到有限计数命题的具体反例，Prover 可在 `report_failure` 中用 `STATEMENT_FALSE`、`lease_epoch` 和 `count_counterexample` 提交结构化证据，供 Planner/Admin 独立复现和复核。
