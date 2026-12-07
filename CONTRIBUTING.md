# 贡献指南

请围绕一个可复现的协作场景提交修改。调整 MCP 参数、节点状态或证明格式时，同步更新相关测试和 [接口契约](docs/ARCHITECTURE.md)。工具 JSON Schema 必须落在 OpenAI / Moonshot 兼容子集内：每个 property 显式声明**单一** `type`，不使用类型数组，`enum` 与 `type` 一致；新增或修改 schema 时同步更新 `tests/test_tool_schemas.py`。合并前在仓库根目录执行：

```sh
pytest -q
python3 examples/run_demo.py
```

工单、截图、日志和测试夹具只使用公开玩具题。真实未核验源码、编译日志、SQLite 黑板、KProof、官方租约与凭据留在团队私有环境。涉及平台权限、租约或提交方式的变化，应先与唯一网关管理员核对。

## PR 关联 Issue

- PR 完整覆盖某个 Issue 的全部需求时，必须在 PR 正文写 `Closes #XX`（也可写 `close #XX`），合并到默认分支后 GitHub 会自动关闭该 Issue。涉及多个 Issue 时，逐个填写编号和对应关键词。
- PR 只覆盖部分需求或只完成子项时，写 `Refs #XX`（也可写“关联 #XX”），并注明该 Issue 中仍待完成的需求。
