## 变更摘要

<!-- 简述本 PR 完成了哪些变更。 -->

## 关联 Issue

<!--
完整覆盖某个 Issue 的全部需求时，在此写 Closes #XX（也可写 close #XX）。
只覆盖部分需求或只完成子项时，写 Refs #XX（也可写“关联 #XX”），并注明仍待完成的需求。
涉及多个 Issue 时，逐个填写编号和对应关键词。
-->

## 验证结果

<!-- 记录以下命令的执行结果。 -->

- `pytest -q`
- `python3 examples/run_demo.py`
- `python3 -m proofmesh.cli smoke-test --backend mock`

## 提交检查

<!-- 逐项检查。若某项不适用，请注明。 -->

- [ ] PR 聚焦一个独立问题或 Issue。未完工或仅供讨论时设为 **Draft**，就绪后转 **Ready for review**。
- [ ] 若来自 Fork，已勾选 **Allow edits by maintainers**。
- [ ] 运行时仅依赖 Python 3.11+ 标准库，`pytest` / `pytest-xdist` 仅用于开发测试。
- [ ] 角色工具目录测试基于 `proofmesh.rpc` 契约集合校验。
- [ ] 已检查 Windows 兼容性，包括 POSIX 调用保护、只读文件清理及无 BOM UTF-8 JSON 输出。
