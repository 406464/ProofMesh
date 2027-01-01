# PMEV 新作业开关与回退

`PROOFMESH_PMEV_ADMISSION` 默认关闭。关闭时，Host 拒绝新的显式 `verifier_channel=pmev` 和隐式选择该通道的 `modules` 作业。已有作业仍可查单、重放和结案。普通通道的自动分流由分流器单独控制。多文件仅接受草稿，正式单必须有可独立结案的单文件正文。

## 启用顺序

1. 按发布流程备份，在停止旧进程接单和结案后执行迁移。保持开关关闭，所有 Host 槽位及后台结案进程先换成支持 `26123031` 的相同版本，检查迁移清单。旧进程无法从 `payload_zst` 还原正式证明。
2. 核实路由归属恢复、查单、回执密钥及目标矿池容量。灰测需同时具备 #1492 的持久归属保护。只试小单时设置 `PROOFMESH_PMEV_MAX_MEMBER_LARGE_INFLIGHT=0`，大于 2 MiB 的作业和所有 DAG 均不入队。网关的上限不代表矿机或整题导出支持相同大小。
3. 需要显式 PMEV 时才在全部新版槽位启用 `PROOFMESH_PMEV_ADMISSION=1`。#1505 的小额正式试点还需单独启用正式计算及复核配置。此开关不启动矿机考核。

## 停收和回退

先停止自动分流，再在所有新版槽位关闭新入口并等在处理的提交结束。保留新版查单进程、原中心、归属库及旧回执密钥。用主库只读查询确认在途量，配套分流器还需按其恢复说明核对未决请求。

```sql
SELECT operation, count(*) AS pending_jobs,
       count(*) FILTER (WHERE payload_meta->>'is_multifile' = 'true') AS multifile
FROM external_verification_jobs
WHERE pending AND verifier_channel = 'pmev'
GROUP BY operation;
```

有结果时继续用新版排空。历史正式 DAG 会暂停自动结案，保留原载荷。必须先保存、复核原始模块和回执并处理这些作业，禁止用注释填充正文、清空载荷或直接改成成功。已丢失的模块无法用摘要还原。

排空后可保持新版关闭灰测。若需更换二进制，回退构建必须匹配数据库迁移清单并通过 `--check-migrations`。缺少新增迁移的旧版不能直接切回，不要删除迁移记录。结案清空字段不会立即回收 TOAST、WAL 或磁盘空间。