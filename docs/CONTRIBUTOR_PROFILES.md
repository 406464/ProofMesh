# 贡献者主页 API（web #347）

启用 `ClusterLive` 且接入 PostgreSQL 后，`/api/web/bootstrap` 的 `capabilities` 包含 `profiles`。
赛季榜与历史榜的成员行提供 `profile_public`。此标志仅决定主页链接，榜单本身的可见范围不变。

- `GET /api/me/profile` 返回本人 `member_id`、`display_name`、`bio`、`public`、`show_rank`、`show_trend`、`featured_nodes`、`updated_at`。首次读取默认私有，两个展示开关默认开启，未编辑时文本及时间为 `null`。
- `PUT /api/me/profile` 接受 JSON。必须显式提供布尔值 `public`，其余可编辑字段省略时保留。显示名与签名分别最多 40、160 个 UTF-16 单元，`null` 或空白清空。代表成果为最多 6 个不重复的 `{"task_id":"toy","node_id":"leaf"}`，必须属于本人且当前已验证或采纳拆解。提交 `[]` 清空。非法输入返回 400。成功返回完整设置，原样重放不改变最后编辑时间。
- `GET /api/profiles/{member_id}` 每次核对公开授权。未登录返回 401，非本人访问未公开主页与不存在的主页均返回 404。响应仅投影可见资料、`metrics`、`daily`、`featured` 与最多 30 条 `recent_achievements`。`updated_at` 为快照 Unix 秒，未知指标不补零。关闭排名会省略名次、占比和榜单名。关闭趋势同时隐藏每日积分、活跃天数及成果时间，避免客户端从明细重建趋势。无任务读取权时不返回任务引用。主页与设置均采用 `Cache-Control: no-store`。
- 个人账户 `work.solved.nodes` 在存在匹配成员、节点版本和租约代次的已完成会话时附带 `solved_at`（Unix 秒），供无积分明细的本人页面按证明数绘图。
