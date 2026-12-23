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

## 2026-12-24 调度台 1:1 空间版 + 同步 + 服务器联调（基线 651083d，未发版）
- 调度台全屏/近全屏（`dispatch_panel.ts` 单一数据源 = 后端
  `dispatch_get_board`；平台账号席位与 localStorage 任务区已移除）：
  顶栏标题+指标卡（总数/进行中/待验收/阻塞/完成率）、席位条
  （彩色头像首字/角色/专长/负载容量/状态点，点击筛选）、项目+状态
  筛选+搜索、五列看板（待派发/进行中/待验收/阻塞/已完成）任务卡
  （T 编号/项目/优先级/标题/负责人彩色 chip/进度条%/结果摘要/更新
  时间/标签）、列表视图、健康巡检+最近动态、审批/日报/通知保留；
  一句话智能派单（关键词推荐席位）、智能拆解、模板、批量、派发/
  停止/恢复/推送催办/刷新/评论/回填/验收。安卓小屏看板五列横向
  滚动（每列 78vw）不截断；三端共用前端。
- 种子席位（INSERT OR IGNORE，不覆盖用户改动）：姚总 boss + Baxter
  统筹负责人 #2FD6B5 cap4、Lotus 中级执行复核 #E879F9 cap3、Koda
  初级执行开发发版 #34D399 cap3、ChatGPT 策划顾问 #7DD3FC external
  cap5、Codex 代码工程师 #A78BFA cap3、即梦 视觉生成 #F5B544 cap4、
  LibTV 视频生成 #FB7185 cap4、DeepSeek 长文编剧 #60A5FA cap3；
  role 文案存 specialty，新增 capacity 列（schema v2 迁移）。
- 与空间版同步：粘贴空间 getboard JSON 一键导入
  （`dispatch_import_board` 扩展映射：instruction→description，
  expectedOutput/project/tags 拼 【预期产出】/【项目】/【标签】 行，
  数字 workerId 经 payload workers 映射到同名种子席位，events 导入
  最近动态并按 space id 去重，支持 {board}/{data} 包裹）；同步状态
  显示上次同步时间/条数；导出 Labs board JSON（含
  metrics/projects/events）可回空间。**无空间 API 凭据，不能自动
  实时拉取，界面如实标注，不假装已同步。**
- 服务器：预置服务器名 `baxter`（地址空白，真实 Altare 地址/凭据
  未提供、不编造，界面明示填入后一键联调）；契约统一
  `GET /api/status|logs|files`、`POST /api/control{action:start|stop|restart}`，
  前端文案与动作映射已对齐（start/stop/restart-service→start/stop/restart），
  reboot/shutdown 无契约已移除动作并禁用标注，前端不再调用旧
  `/api/actions` 通道；状态/资源、日志、文件、控制结果分区展示并
  带 mode 标注，401/403 锁门清空分区；二次确认须输入
  「确认执行 baxter」点名服务器；配置（名/地址）存 localStorage 并
  纳入账号同步范围说明，令牌 AES-GCM 加密保存不回显。
- 本地 mock 联调证据（2026-12-24，`scripts/mock-altare-server.py`，
  127.0.0.1:18765，dummy 令牌，mode=simulated）：
  - 无令牌/错令牌 `GET /api/status` → HTTP 401（锁门）；
  - `GET /api/status` 200 simulated（service/resources/desktop/snapshot）；
  - `GET /api/logs` 200 simulated lines；`GET /api/files` 200 simulated files；
  - `POST /api/control` start/stop/restart 均 200 simulated 并切换 service 状态；
  - `POST /api/control {action:reboot}` → HTTP 400（无契约拒绝）。
  Rust `classify` 六响应矩阵单测覆盖 401/403 锁门、simulated 不报
  真实成功、mode 缺失不报成功。真实 Altare 联调待地址/凭据填入后
  在面板点「一键联调」实测 status/logs/files，启停走二次确认。
