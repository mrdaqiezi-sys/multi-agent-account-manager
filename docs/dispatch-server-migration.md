# 调度台 + 服务器迁移（P1–P4）说明

基线：v0.9.21 已有调度台核心（本机 localStorage 任务）与服务器真实连接基础。
本轮增量补齐，不重写、不覆盖现有功能；版本号与发版由主通道合并 0.9.22 后统一处理。

## P1 骨架
- `src-tauri/src/dispatch.rs`：workers/tasks CRUD、派发状态机
  （查席位 kind/权限/状态；agent 真派发、external 生成可复制派单单；
  已完成/已停止/进行中/未指派/停用/离线/人工席位报错）、状态流转校验、
  结果回填（待验收）、审计 events。
- SQLite `dispatch.db`（app data 目录，WAL，unix 0600），表
  `dispatch_workers/tasks/approvals/daily_reports/notifications/events`
  + `server_ops`，`PRAGMA user_version` 迁移。注：调度数据不含凭据，
  未并入 storage.rs 的 master-key 加密库（避免与账号库耦合/并发写风险），
  靠文件权限保护；如需加密另行立项。
- 前端 `src/dispatch_panel.ts` 挂在现有调度台弹窗内（席位条/后端任务/
  派发/回填），原看板列表/模板/批量/简报保留。

## P2 审批日报通知
- approvals：pending_summary →（汇总）pending_decision →（仅姚总 boss
  席位拍板）allowed/disallowed/revise；withdrawn（申请人/姚总撤回）；
  cc/comments。
- daily_reports：按席位+日期 upsert。
- notifications：notice/urge/cc/comment，撤回/催办/已读/抄送/评论；
  附件仅元数据占位（类型白名单 + ≤10MB），不存内容、不执行。

## P3 服务器页
- `src-tauri/src/server_console.rs`：Altare 契约
  `GET /api/status|logs|files`、`POST /api/control {action:start|stop|restart}`。
- 401/403 锁门：不展示数据、不回退模拟；mode 标注
  live=真实数据 / simulated=模拟数据 / 缺失=mode 未确认且不报成功；
  启停二次确认点名动作+服务器，取消不发请求（后端 confirmed 门禁在
  发请求前）；断连报连接失败；桌面入口仅 ready+授权 HTTPS 无凭据；
  快照只读。旧 `server_control_request`（reboot/shutdown 等）保留兼容，
  其响应按 mode 未确认标注、不报真实成功。
- 凭据沿用现有加密存储（前端 AES-GCM 本机加密、不回显），不进日志/聊天；
  系统钥匙串接入未做（无 keyring 依赖），列为缺口。
- 六响应矩阵测试：401/403/无 mode/simulated/real/断连（Rust 单元测试）。

## P4 数据迁移
- `scripts/import-space-board.mjs <export.json> [--out normalized.json]`：
  校验、状态映射、条数对账、导入报告（非对账退出码 1）。
  样例 `scripts/fixtures/space-board-sample.json`，
  测试 `node --test scripts/import-space-board.test.mjs`。
- 应用内导入：调度台弹窗粘贴 JSON → `dispatch_import_board`
  再次校验、按 id 幂等 upsert、返回对账报告。
- **Space 只读过渡**：迁移验收前 Space 版调度台保留只读（不再新增/改动），
  以 Labs 本地库为新写入源；验收后下线 Space 版。导出 JSON 仅作迁移输入，
  不回写 Space。

## 安全
- 新命令仅 manager capability + 运行时 webview label 双重校验；
  远程账号页永不获得。无硬编码凭据。
- 未接真实账号/真实服务器：P5 等 Baxter 部署网址 + 401 + mode=live
  证据；真实启停等姚总确认动作与时间窗。
