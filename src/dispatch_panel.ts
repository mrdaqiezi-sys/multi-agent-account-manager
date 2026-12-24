// AI 可视化调度台 — 1:1 空间版布局（顶栏指标/席位条/项目+状态筛选/五列看板/
// 列表/健康巡检/最近动态/审批日报通知），单一数据源 = Rust 后端
// dispatch_get_board（SQLite）。平台账号席位与 localStorage 任务区已移除。
// 与空间版同步：粘贴空间 getboard JSON 一键导入（dispatch_import_board），
// 导出 Labs board JSON 可回空间。无空间 API 凭据，不能自动实时拉取——
// 界面如实标注，不假装已同步。
import { invoke } from "@tauri-apps/api/core";
import { escapeHtml, t, tHtml } from "./i18n";

interface Worker {
  id: string; name: string; kind: string; specialty: string; color: string;
  status: string; role: string; capacity: number; enabled: boolean;
}
interface BTask {
  id: string; title: string; description: string; workerId: string | null;
  status: string; progress: number; result: string; priority: string;
  parentId: string | null; createdAt: number; updatedAt: number;
}
interface Approval {
  id: string; applicant: string; title: string; status: string;
  recommendation: string; cc: string[]; comments: Array<{ actor: string; text: string }>;
}
interface Report { id: string; workerId: string; date: string; completion: string; blockers: string }
interface Notif { id: string; kind: string; title: string; status: string; readBy: string[] }
interface BEvent { id: number; actor: string; action: string; entity: string; entityId: string; detail: string; createdAt: number }
interface Board {
  workers: Worker[]; tasks: BTask[]; approvals: Approval[];
  dailyReports: Report[]; notifications: Notif[]; events: BEvent[];
}

const COLUMNS: Array<[string, string]> = [
  ["queued", "待派发"], ["running", "进行中"], ["review", "待验收"],
  ["blocked", "阻塞"], ["done", "已完成"],
];
const STATUS_LABEL: Record<string, string> = {
  queued: "待派发", running: "进行中", review: "待验收",
  blocked: "阻塞", done: "已完成", stopped: "已停止",
};
const PRIORITY_LABEL: Record<string, string> = { high: "高", normal: "中", low: "低" };
const SYNC_KEY = "mrylabs.dispatchSync.v1";

let board: Board | null = null;
let boardError = "";
let loading = false;
let view: "board" | "list" = "board";
let projectFilter = "";
let statusFilter = "";
let seatFilter = "";
let search = "";
let searchFocus = false;
let searchTimer: ReturnType<typeof setTimeout> | null = null;
let notice = ""; // slip / brief / errors shown in the notice box
let importText = "";
let exportText = "";
let smartText = "";
let floorView: "all"|"1"|"2"|"boss" = "all";

interface SyncInfo { atMs: number; workers: number; tasks: number; events: number }
function loadSyncInfo(): SyncInfo | null {
  try {
    const raw = JSON.parse(localStorage.getItem(SYNC_KEY) || "null");
    if (raw && typeof raw.atMs === "number") return raw as SyncInfo;
  } catch { /* ignore */ }
  return null;
}

export async function loadDispatchBoard(rerender: () => void): Promise<void> {
  if (loading) return;
  loading = true;
  try {
    board = await Promise.race([invoke<Board>("dispatch_get_board"), new Promise<never>((_, rej) => setTimeout(() => rej(new Error("调度台加载超时，请关闭后重试")), 15000))]);
    boardError = "";
  } catch (e) {
    boardError = String(e);
  } finally {
    loading = false;
    rerender();
  }
}

// 【项目】/【标签】/【预期产出】 marker lines folded into description on import.
function parseMeta(task: BTask): { project: string; tags: string[]; expected: string; instruction: string } {
  let project = "", expected = "";
  const tags: string[] = [];
  const rest: string[] = [];
  for (const line of (task.description || "").split("\n")) {
    if (line.startsWith("【项目】")) project = line.slice(4).trim();
    else if (line.startsWith("【标签】")) tags.push(...line.slice(4).split(",").map((x) => x.trim()).filter(Boolean));
    else if (line.startsWith("【预期产出】")) expected = line.slice(6).trim();
    else rest.push(line);
  }
  return { project, tags, expected, instruction: rest.join("\n").trim() };
}
function buildDescription(project: string, tags: string, expected: string, instruction: string): string {
  const lines: string[] = [];
  if (project.trim()) lines.push(`【项目】${project.trim()}`);
  if (tags.trim()) lines.push(`【标签】${tags.split(/[,，\s]+/).filter(Boolean).join(",")}`);
  if (expected.trim()) lines.push(`【预期产出】${expected.trim()}`);
  if (instruction.trim()) lines.push(instruction.trim());
  return lines.join("\n");
}
function taskNo(id: string): string {
  return /^\d+$/.test(id) ? `T${id}` : id.length > 14 ? `${id.slice(0, 8)}…` : id;
}
// Reuse one formatter: toLocaleString() per card/event rebuilds Intl
// machinery dozens of times per render.
const timeFmt = new Intl.DateTimeFormat(undefined, {
  year: "numeric", month: "2-digit", day: "2-digit",
  hour: "2-digit", minute: "2-digit", second: "2-digit",
});
function fmtTime(ms: number): string {
  return ms ? timeFmt.format(ms) : "—";
}
function recommendSeat(text: string, workers: Worker[]): Worker | null {
  const rules: Array<[RegExp, string]> = [
    [/视频|短片|剪辑|分镜/, "libtv"],
    [/图片|海报|视觉|插画|封面|生图/, "jimeng"],
    [/长文|剧本|小说|编剧|文案稿/, "deepseek"],
    [/策划|方案|选题|顾问|头脑风暴/, "chatgpt"],
    [/复核|验收|评审|检查|测试报告/, "lotus"],
    [/统筹|派单|协调|排期|汇总/, "baxter"],
    [/代码|开发|bug|修复|发版|构建|接口/i, "koda"],
  ];
  for (const [re, id] of rules) {
    if (re.test(text)) {
      const w = workers.find((x) => x.id === id);
      if (w) return w;
    }
  }
  return workers.find((x) => x.id === "koda") ?? workers.find((x) => x.kind !== "human") ?? null;
}

const approvalLabel: Record<string, string> = {
  pending_summary: "待汇总", pending_decision: "待拍板", allowed: "已批准",
  disallowed: "已驳回", revise: "退回修改", withdrawn: "已撤回",
};

export function renderDispatchBackendPanel(): string {
  if (boardError) {
    return `<div class="dp-head"><div class="modal-title">${tHtml("AI 可视化调度台")}</div>
      <button id="modal-cancel-btn" class="btn" type="button">${tHtml("关闭")}</button></div>
      <div class="modal-hint">${tHtml("后端不可用：{0}（调度台单一数据源为后端 SQLite，未降级为本地模拟）", escapeHtml(boardError))}</div>`;
  }
  if (!board) {
    return `<div class="dp-head"><div class="modal-title">${tHtml("AI 可视化调度台")}</div>
      <button id="modal-cancel-btn" class="btn" type="button">${tHtml("关闭")}</button></div>
      <div class="modal-hint">${tHtml("加载中…")}</div>`;
  }
  const b = board;
  const workerById = new Map(b.workers.map((w) => [w.id, w]));
  // Perf: one pass for counts/loads/meta instead of filter+parseMeta per
  // metric/seat/column/card on every render.
  const ACTIVE = new Set(["queued", "running", "review", "blocked"]);
  const counts = new Map<string, number>();
  const loads = new Map<string, number>();
  const metaOf = new Map<string, ReturnType<typeof parseMeta>>();
  const projectSet = new Set<string>();
  let unassignedActive = 0;
  let staleRunning = 0;
  const staleBefore = Date.now() - 24 * 3600 * 1000;
  for (const task of b.tasks) {
    counts.set(task.status, (counts.get(task.status) ?? 0) + 1);
    if (ACTIVE.has(task.status)) {
      if (task.workerId) loads.set(task.workerId, (loads.get(task.workerId) ?? 0) + 1);
      else unassignedActive += 1;
    }
    if (task.status === "running" && task.updatedAt < staleBefore) staleRunning += 1;
    const meta = parseMeta(task);
    metaOf.set(task.id, meta);
    if (meta.project) projectSet.add(meta.project);
  }
  const loadOf = (wid: string) => loads.get(wid) ?? 0;
  // Lotus perf pack: cap displayed seat load at capacity (5/4 -> 4/4);
  // overload insight above still uses the real count.
  const loadLabel = (w: Worker) => w.capacity > 0 ? `${Math.min(loadOf(w.id), w.capacity)}/${w.capacity}` : "—";
  const count = (st: string) => counts.get(st) ?? 0;
  const total = b.tasks.length;
  const done = count("done");
  const completionRate = total ? Math.round((done / total) * 100) : 0;
  const projects = [...projectSet].sort();
  const sync = loadSyncInfo();
  const recommended = smartText.trim() ? recommendSeat(smartText, b.workers) : null;
  const searchLower = search.toLowerCase();

  const filtered = b.tasks.filter((task) => {
    const meta = metaOf.get(task.id)!;
    if (projectFilter && meta.project !== projectFilter) return false;
    if (statusFilter && task.status !== statusFilter) return false;
    if (seatFilter && task.workerId !== seatFilter) return false;
    if (search) {
      const hay = `${task.title} ${task.description} ${task.result} ${meta.project} ${meta.tags.join(" ")} ${workerById.get(task.workerId ?? "")?.name ?? ""}`.toLowerCase();
      if (!hay.includes(searchLower)) return false;
    }
    return true;
  });

  const seatChip = (task: BTask): string => {
    const w = task.workerId ? workerById.get(task.workerId) : undefined;
    if (!w) return `<span class="dp-chip dp-chip-none">${tHtml("未指派")}</span>`;
    return `<span class="dp-chip" style="--seat:${escapeHtml(w.color || "#64748B")}"><i></i>${escapeHtml(w.name)}</span>`;
  };

  const taskCard = (task: BTask): string => {
    const meta = metaOf.get(task.id)!;
    const canDispatch = ["queued", "blocked", "review"].includes(task.status);
    return `<article class="dp-card is-${escapeHtml(task.status)}">
      <div class="dp-card-top">
        <span class="dp-no">${escapeHtml(taskNo(task.id))}</span>
        ${meta.project ? `<span class="dp-project">${escapeHtml(meta.project)}</span>` : ""}
        <span class="dp-prio is-${escapeHtml(task.priority)}">${escapeHtml(PRIORITY_LABEL[task.priority] ?? task.priority)}</span>
        ${task.status === "stopped" ? `<span class="dp-prio is-stopped">${tHtml("已停止")}</span>` : ""}
      </div>
      <div class="dp-card-title">${escapeHtml(task.title)}</div>
      ${meta.instruction ? `<div class="dp-card-desc">${escapeHtml(meta.instruction.slice(0, 140))}</div>` : ""}
      ${meta.expected ? `<div class="dp-card-desc">${tHtml("预期：{0}", escapeHtml(meta.expected.slice(0, 80)))}</div>` : ""}
      <div class="dp-card-row">${seatChip(task)}<span class="dp-pct">${task.progress}%</span></div>
      <div class="dispatch-progress-track"><div class="dispatch-progress-fill" style="width:${task.progress}%"></div></div>
      ${task.result ? `<div class="dp-card-result">${escapeHtml(task.result.slice(0, 120))}</div>` : ""}
      <div class="dp-card-meta">${tHtml("更新 {0}", fmtTime(task.updatedAt))}${meta.tags.length ? ` · ${meta.tags.map((x) => `#${escapeHtml(x)}`).join(" ")}` : ""}</div>
      <div class="dp-card-actions">
        ${canDispatch ? `<button class="mini-btn" data-dp-dispatch="${escapeHtml(task.id)}" type="button">${tHtml("派发")}</button>` : ""}
        ${["queued", "running", "blocked", "review"].includes(task.status) ? `<button class="mini-btn" data-dp-stop="${escapeHtml(task.id)}" type="button">${tHtml("停止")}</button>` : ""}
        ${task.status === "stopped" ? `<button class="mini-btn" data-dp-resume="${escapeHtml(task.id)}" type="button">${tHtml("恢复待派发")}</button>` : ""}
        ${task.status === "review" ? `<button class="mini-btn" data-dp-accept="${escapeHtml(task.id)}" type="button">${tHtml("验收通过")}</button><button class="mini-btn danger" data-dp-rework="${escapeHtml(task.id)}" type="button">${tHtml("退回")}</button>` : ""}
        ${task.status !== "done" ? `<button class="mini-btn" data-dp-push="${escapeHtml(task.id)}" type="button">${tHtml("推送催办")}</button>` : ""}
        <button class="mini-btn danger" data-dp-del="${escapeHtml(task.id)}" type="button">${tHtml("删除")}</button>
      </div>
      ${task.status !== "done" ? `<div class="dp-card-row">
        <input class="modal-input dp-inline" data-dp-note="${escapeHtml(task.id)}" maxlength="500" placeholder="${tHtml("回填结果 / 评论…")}" />
        <button class="mini-btn" data-dp-report="${escapeHtml(task.id)}" type="button">${tHtml("回填待验收")}</button>
        <button class="mini-btn" data-dp-comment="${escapeHtml(task.id)}" type="button">${tHtml("评论")}</button>
      </div>` : ""}
    </article>`;
  };

  const byColumn = new Map<string, BTask[]>(COLUMNS.map(([st]) => [st, []]));
  for (const task of filtered) {
    const col = task.status === "stopped" ? "queued" : task.status;
    byColumn.get(col)?.push(task);
  }
  const columnTasks = (st: string) => byColumn.get(st) ?? [];

  const insights: string[] = [];
  if (count("blocked")) insights.push(t("阻塞 {0} 个：需处理后恢复派发", count("blocked")));
  if (count("review")) insights.push(t("待验收 {0} 个：等姚总/复核拍板", count("review")));
  if (unassignedActive) insights.push(t("未指派在办任务 {0} 个", unassignedActive));
  for (const w of b.workers) {
    if (w.capacity > 0 && loadOf(w.id) > w.capacity) {
      insights.push(t("席位 {0} 超载：{1}/{2}", w.name, loadOf(w.id), w.capacity));
    }
  }
  if (staleRunning) insights.push(t("进行中超过 24 小时未更新 {0} 个", staleRunning));
  if (!insights.length) insights.push(t("健康：无阻塞、无超载、无长期未更新任务"));

  const metrics: Array<[string, string]> = [
    [t("任务总数"), String(total)],
    [t("进行中"), String(count("running"))],
    [t("待验收"), String(count("review"))],
    [t("阻塞"), String(count("blocked"))],
    [t("完成率"), `${completionRate}%`],
  ];

  return `
  <div class="dp-head">
    <div>
      <div class="modal-title">${tHtml("AI 可视化调度台")}</div>
      <div class="modal-desc">${sync
        ? tHtml("上次与空间版同步：{0} · 席位 {1} / 任务 {2} / 动态 {3} 条（手动导入）", fmtTime(sync.atMs), sync.workers, sync.tasks, sync.events)
        : tHtml("尚未与空间版同步：粘贴空间 getboard JSON 一键导入（无空间 API 凭据，不能自动实时拉取）")}</div>
    </div>
    <div class="dp-head-actions">
      <button id="dp-refresh" class="btn" type="button">${tHtml("刷新")}</button>
      <button id="dp-brief" class="btn" type="button">${tHtml("生成简报/日报")}</button>
      <button id="modal-cancel-btn" class="btn primary" type="button">${tHtml("关闭")}</button>
    </div>
  </div>
  <div class="dp-3d is-${floorView}">
    <div class="dp-3d-head"><strong>${tHtml("3D 调度中心")}</strong><span>${tHtml("指挥概览 · AI 席位 · 任务进程单 · 审批日报")}</span>
      <span class="dp-3d-nav">
        ${([["all","全景"],["1","一楼 · 执行"],["2","二楼 · 运营"],["boss","姚总"]] as const).map(([v,l])=>`<button class="mini-btn ${floorView===v?"primary-text":""}" data-dp-floor="${v}" type="button">${tHtml(l)}</button>`).join("")}
      </span></div>
    <div class="dp-scene"><div class="dp-building">
      <div class="dp-floor dp-floor-boss ${floorView==="all"||floorView==="boss"?"":"is-dim"}"><span class="dp-floor-tag">${tHtml("姚总 · 总裁办公室")}</span>
        <span class="dp-person" style="--seat:#FACC15"><i>姚</i><em>${tHtml("姚总 拍板")}</em></span>
        <span class="dp-room">${tHtml("审批")} ${b.approvals.filter(a=>a.status.startsWith("pending")).length} · ${tHtml("日报")} ${b.dailyReports.length}</span></div>
      <div class="dp-floor ${floorView==="all"||floorView==="2"?"":"is-dim"}"><span class="dp-floor-tag">${tHtml("二楼 · 运营")}</span>
        ${(b.workers.length?b.workers:[]).filter(w=>["baxter","chatgpt","deepseek","libtv"].includes(w.id)).map(w=>`<button class="dp-person" data-dp-seat="${escapeHtml(w.id)}" type="button" style="--seat:${escapeHtml(w.color)}"><i>${escapeHtml([...w.name][0]??"?")}</i><em>${escapeHtml(w.name)} ${loadLabel(w)}</em></button>`).join("")}
        <span class="dp-room">${tHtml("统筹 / 策划 / 编剧 / 视频")}</span></div>
      <div class="dp-floor ${floorView==="all"||floorView==="1"?"":"is-dim"}"><span class="dp-floor-tag">${tHtml("一楼 · 执行")}</span>
        ${(b.workers.length?b.workers:[]).filter(w=>["lotus","koda","codex","jimeng"].includes(w.id)).map(w=>`<button class="dp-person" data-dp-seat="${escapeHtml(w.id)}" type="button" style="--seat:${escapeHtml(w.color)}"><i>${escapeHtml([...w.name][0]??"?")}</i><em>${escapeHtml(w.name)} ${loadLabel(w)}</em></button>`).join("")}
        <span class="dp-room">${tHtml("开发 / 复核 / 代码 / 视觉")} · ${tHtml("进行中")} ${count("running")} · ${tHtml("阻塞")} ${count("blocked")}</span></div>
      <div class="dp-ground">${tHtml("Mr.Y Labs 调度中心")} · ${total} ${tHtml("任务")} · ${completionRate}%</div></div>
    </div>
  </div>
  <div class="dp-metrics">
    ${metrics.map(([label, v]) => `<div class="dp-metric"><span>${escapeHtml(label)}</span><strong>${escapeHtml(v)}</strong></div>`).join("")}
    <div class="dp-metric"><span>${tHtml("待派发 / 已完成")}</span><strong>${count("queued")} / ${done}</strong></div>
  </div>
  <div class="dp-seats">
    ${b.workers.map((w) => `
      <button class="dp-seat ${seatFilter === w.id ? "is-active" : ""}" data-dp-seat="${escapeHtml(w.id)}" type="button" title="${tHtml("点击按席位筛选")}">
        <span class="dp-avatar" style="background:${escapeHtml(w.color || "#64748B")}">${escapeHtml([...w.name][0] ?? "?")}</span>
        <span class="dp-seat-main"><strong>${escapeHtml(w.name)}${w.role === "boss" ? tHtml(" · 拍板") : ""}</strong>
        <em>${escapeHtml(w.specialty || w.kind)} · ${escapeHtml(w.kind)}</em></span>
        <span class="dp-seat-load">${loadLabel(w)}<i class="dp-dot is-${escapeHtml(w.status)}"></i></span>
      </button>`).join("")}
  </div>
  <div class="dp-smart">
    <input id="dp-smart" class="modal-input" maxlength="200" placeholder="${tHtml("一句话智能派单：如「做一支产品宣传视频」")}" value="${escapeHtml(smartText)}" />
    ${recommended ? `<span class="dp-chip" style="--seat:${escapeHtml(recommended.color || "#64748B")}"><i></i>${tHtml("推荐席位 {0}", escapeHtml(recommended.name))}</span>` : ""}
    <button id="dp-smart-go" class="btn primary" type="button">${tHtml("智能派单")}</button>
    <button id="dp-smart-split" class="btn" type="button">${tHtml("智能拆解")}</button>
  </div>
  <div class="dp-new">
    <input id="dp-new-title" class="modal-input" maxlength="200" placeholder="${tHtml("新任务标题")}" />
    <input id="dp-new-project" class="modal-input" maxlength="60" placeholder="${tHtml("项目")}" list="dp-project-list" />
    <datalist id="dp-project-list">${projects.map((x) => `<option value="${escapeHtml(x)}"></option>`).join("")}</datalist>
    <select id="dp-new-worker" class="modal-input">
      <option value="">${tHtml("未指派")}</option>
      ${b.workers.filter((w) => w.kind !== "human").map((w) => `<option value="${escapeHtml(w.id)}">${escapeHtml(w.name)}（${escapeHtml(w.specialty)}）</option>`).join("")}
    </select>
    <select id="dp-new-priority" class="modal-input">
      <option value="normal">${tHtml("优先级 中")}</option><option value="high">${tHtml("优先级 高")}</option><option value="low">${tHtml("优先级 低")}</option>
    </select>
    <input id="dp-new-tags" class="modal-input" maxlength="80" placeholder="${tHtml("标签（逗号分隔）")}" />
    <button id="dp-new-add" class="btn primary" type="button">${tHtml("派单")}</button>
  </div>
  <div class="dp-new">
    <textarea id="dp-batch" class="modal-input" rows="2" placeholder="${tHtml("批量派单：每行一个任务，可写 标题 @席位名")}"></textarea>
    <button id="dp-batch-go" class="btn" type="button">${tHtml("批量派单")}</button>
    <button class="mini-btn" data-dp-template="research" type="button">${tHtml("模板：调研报告")}</button>
    <button class="mini-btn" data-dp-template="dev" type="button">${tHtml("模板：开发交付")}</button>
    <button class="mini-btn" data-dp-template="review" type="button">${tHtml("模板：评审验收")}</button>
  </div>
  <div class="dp-filters">
    <select id="dp-filter-project" class="modal-input">
      <option value="">${tHtml("全部项目")}</option>
      ${projects.map((x) => `<option value="${escapeHtml(x)}" ${projectFilter === x ? "selected" : ""}>${escapeHtml(x)}</option>`).join("")}
    </select>
    <select id="dp-filter-status" class="modal-input">
      <option value="">${tHtml("全部状态")}</option>
      ${Object.entries(STATUS_LABEL).map(([v, label]) => `<option value="${v}" ${statusFilter === v ? "selected" : ""}>${escapeHtml(label)}</option>`).join("")}
    </select>
    <input id="dp-search" class="modal-input" maxlength="80" placeholder="${tHtml("搜索任务/项目/标签/负责人")}" value="${escapeHtml(search)}" />
    ${seatFilter ? `<button id="dp-seat-clear" class="mini-btn" type="button">${tHtml("清除席位筛选：{0}", escapeHtml(workerById.get(seatFilter)?.name ?? seatFilter))}</button>` : ""}
    <span class="dp-view-toggle">
      <button class="mini-btn ${view === "board" ? "primary-text" : ""}" data-dp-view="board" type="button">${tHtml("看板")}</button>
      <button class="mini-btn ${view === "list" ? "primary-text" : ""}" data-dp-view="list" type="button">${tHtml("列表")}</button>
    </span>
  </div>
  ${notice ? `<textarea class="modal-input dp-notice" rows="5" readonly>${escapeHtml(notice)}</textarea>` : ""}
  ${view === "board" ? `
  <div class="dp-board">
    ${COLUMNS.map(([st, label]) => `
      <section class="dp-col is-${st}">
        <header>${escapeHtml(label)}<em>${columnTasks(st).length}</em></header>
        <div class="dp-col-body">${columnTasks(st).slice(0,30).map(taskCard).join("") || `<div class="modal-hint">${tHtml("无任务")}</div>`}${columnTasks(st).length>30?`<div class="modal-hint">${tHtml("仅显示前30条，共{0}条，请用搜索/筛选缩小范围", columnTasks(st).length)}</div>`:""}</div>
      </section>`).join("")}
  </div>` : `
  <div class="dp-list">
    ${filtered.length ? filtered.slice(0,60).map((task) => {
      const meta = metaOf.get(task.id)!;
      return `<div class="dp-list-row">
        <span class="dp-no">${escapeHtml(taskNo(task.id))}</span>
        <strong>${escapeHtml(task.title)}</strong>
        <span>${escapeHtml(meta.project || "—")}</span>
        ${seatChip(task)}
        <span class="dp-prio is-${escapeHtml(task.priority)}">${escapeHtml(PRIORITY_LABEL[task.priority] ?? task.priority)}</span>
        <span>${escapeHtml(STATUS_LABEL[task.status] ?? task.status)} ${task.progress}%</span>
        <span class="dp-card-meta">${fmtTime(task.updatedAt)}</span>
      </div>`;
    }).join("") : `<div class="modal-hint">${tHtml("无匹配任务")}</div>`}
  </div>`}
  <div class="dp-side">
    <section class="dp-panel">
      <div class="account-section-title">${tHtml("健康巡检")}</div>
      ${insights.map((x) => `<div class="dp-insight">${escapeHtml(x)}</div>`).join("")}
      <div class="account-section-title">${tHtml("与空间版同步")}</div>
      <div class="modal-hint">${tHtml("无空间 API 凭据，不能自动实时拉取，不假装已同步。在空间版导出 getboard JSON 粘贴到下方一键同步；导出 Labs board JSON 可回空间导入。")}</div>
      <div class="dp-new"><input id="dp-server-url" class="modal-input" placeholder="${tHtml("调度台服务器地址 https://…")}" value="${escapeHtml(localStorage.getItem("mrylabs.dispatchServerUrl")||"")}" /><input id="dp-server-token" class="modal-input" type="password" placeholder="${tHtml("令牌（可选，不保存）")}" /><button id="dp-server-sync" class="btn primary" type="button">${tHtml("连服务器同步")}</button></div>
      <textarea id="dp-import" class="modal-input" rows="3" placeholder="${tHtml("粘贴空间 getboard JSON（workers/tasks/events…）")}">${escapeHtml(importText)}</textarea>
      <div class="dp-card-actions">
        <button id="dp-import-go" class="btn primary" type="button">${tHtml("一键同步导入")}</button>
        <button id="dp-export-go" class="btn" type="button">${tHtml("导出 Labs board JSON")}</button>
      </div>
      ${exportText ? `<textarea class="modal-input" rows="5" readonly>${escapeHtml(exportText)}</textarea>` : ""}
    </section>
    <section class="dp-panel">
      <div class="account-section-title">${tHtml("最近动态")}</div>
      <div class="dp-events">
        ${b.events.length ? b.events.slice(0, 30).map((e) => `
          <div class="dp-event"><span>${fmtTime(e.createdAt)}</span>
          <strong>${escapeHtml(e.actor || "—")}</strong>
          <em>${escapeHtml(e.detail || `${e.action} ${e.entity} ${e.entityId}`)}</em></div>`).join("")
          : `<div class="modal-hint">${tHtml("暂无动态")}</div>`}
      </div>
    </section>
  </div>
  <div class="dp-side">
    <section class="dp-panel">
      <div class="account-section-title">${tHtml("审批（仅姚总席位可拍板）")}</div>
      <div class="dp-new">
        <input id="dp-approval-title" class="modal-input" maxlength="200" placeholder="${tHtml("审批标题")}" />
        <input id="dp-approval-applicant" class="modal-input" maxlength="60" placeholder="${tHtml("申请人")}" />
        <button id="dp-approval-add" class="btn" type="button">${tHtml("提交审批")}</button>
      </div>
      ${b.approvals.length ? b.approvals.map((a) => `
        <div class="dp-list-row"><strong>${escapeHtml(a.title)}</strong>
          <span>${escapeHtml(a.applicant)} · ${escapeHtml(approvalLabel[a.status] ?? a.status)}${a.cc.length ? ` · cc ${escapeHtml(a.cc.join(","))}` : ""}${a.comments.length ? ` · ${a.comments.length} 评论` : ""}</span>
          ${a.status === "pending_summary" ? `<button class="mini-btn" data-dp-summarize="${escapeHtml(a.id)}" type="button">${tHtml("汇总→待拍板")}</button>` : ""}
          ${a.status === "pending_decision" ? `<button class="mini-btn" data-dp-decide="${escapeHtml(a.id)}:allowed" type="button">${tHtml("姚总批准")}</button><button class="mini-btn danger" data-dp-decide="${escapeHtml(a.id)}:disallowed" type="button">${tHtml("驳回")}</button><button class="mini-btn" data-dp-decide="${escapeHtml(a.id)}:revise" type="button">${tHtml("退回修改")}</button>` : ""}
          ${a.status.startsWith("pending") ? `<button class="mini-btn" data-dp-withdraw="${escapeHtml(a.id)}" type="button">${tHtml("撤回")}</button>` : ""}
        </div>`).join("") : `<div class="modal-hint">${tHtml("暂无审批单")}</div>`}
    </section>
    <section class="dp-panel">
      <div class="account-section-title">${tHtml("日报 / 通知（{0} 条）", b.notifications.filter((n) => n.status === "active").length)}</div>
      <div class="dp-new">
        <select id="dp-report-worker" class="modal-input">
          ${b.workers.map((w) => `<option value="${escapeHtml(w.id)}">${escapeHtml(w.name)}</option>`).join("")}
        </select>
        <input id="dp-report-text" class="modal-input" maxlength="500" placeholder="${tHtml("今日完成（日报）")}" />
        <button id="dp-report-add" class="btn" type="button">${tHtml("交日报")}</button>
      </div>
      <div class="dp-new">
        <input id="dp-notif-title" class="modal-input" maxlength="200" placeholder="${tHtml("通知标题")}" />
        <button id="dp-notif-add" class="btn" type="button">${tHtml("发通知")}</button>
      </div>
      ${b.dailyReports.slice(0, 5).map((r) => `<div class="dp-list-row"><strong>${escapeHtml(workerById.get(r.workerId)?.name ?? r.workerId)} ${tHtml("日报")} ${escapeHtml(r.date)}</strong><span>${escapeHtml(r.completion.slice(0, 80))}${r.blockers ? ` · ${tHtml("阻塞：{0}", escapeHtml(r.blockers.slice(0, 40)))}` : ""}</span></div>`).join("")}
      ${b.notifications.slice(0, 8).map((n) => `<div class="dp-list-row"><strong>${escapeHtml(n.title)}</strong>
        <span>${escapeHtml(n.kind)} · ${escapeHtml(n.status)} · ${tHtml("已读 {0}", n.readBy.length)}</span>
        ${n.status === "active" ? `<button class="mini-btn" data-dp-notif="${escapeHtml(n.id)}:urge" type="button">${tHtml("催办")}</button><button class="mini-btn" data-dp-notif="${escapeHtml(n.id)}:read" type="button">${tHtml("已读")}</button><button class="mini-btn danger" data-dp-notif="${escapeHtml(n.id)}:withdraw" type="button">${tHtml("撤回")}</button>` : ""}
      </div>`).join("")}
    </section>
  </div>`;
}

function exportBoardJson(b: Board): string {
  const count = (st: string) => b.tasks.filter((x) => x.status === st).length;
  const total = b.tasks.length;
  return JSON.stringify({
    source: "Mr.Y Labs 调度台",
    exportedAt: new Date().toISOString(),
    workers: b.workers.map((w) => ({
      id: w.id, name: w.name, kind: w.kind, role: w.specialty,
      specialty: w.specialty, color: w.color, capacity: w.capacity, status: w.status,
    })),
    tasks: b.tasks.map((task) => {
      const meta = parseMeta(task);
      return {
        id: task.id, title: task.title, instruction: meta.instruction,
        expectedOutput: meta.expected, project: meta.project, tags: meta.tags,
        priority: task.priority, status: task.status, progress: task.progress,
        result: task.result, workerId: task.workerId, parentId: task.parentId,
        createdAt: task.createdAt, updatedAt: task.updatedAt,
      };
    }),
    approvals: b.approvals,
    dailyReports: b.dailyReports,
    notifications: b.notifications,
    events: b.events.map((e) => ({
      id: e.id, actor: e.actor, text: e.detail || `${e.action} ${e.entity} ${e.entityId}`,
      createdAt: e.createdAt,
    })),
    projects: [...new Set(b.tasks.map((x) => parseMeta(x).project).filter(Boolean))],
    metrics: {
      total, queued: count("queued"), running: count("running"),
      review: count("review"), blocked: count("blocked"), done: count("done"),
      completionRate: total ? Math.round((count("done") / total) * 100) : 0,
    },
  }, null, 2);
}

export function bindDispatchBackendPanel(rerender: () => void): void {
  const actor = "manager";
  document.querySelectorAll("[data-dp-floor]").forEach((el)=>el.addEventListener("click",()=>{ floorView=(el as HTMLElement).dataset.dpFloor as typeof floorView; rerender(); }));
  const val = (sel: string) =>
    document.querySelector<HTMLInputElement | HTMLSelectElement | HTMLTextAreaElement>(sel)?.value.trim() ?? "";
  const run = async (fn: () => Promise<unknown>) => {
    try {
      await fn();
    } catch (e) {
      notice = `${t("操作失败")}：${String(e)}`;
    }
    await loadDispatchBoard(rerender);
  };
  const createTask = async (
    title: string, workerId: string | null, description = "",
    priority = "normal", parentId: string | null = null,
  ): Promise<string> => {
    const created = await invoke<BTask>("dispatch_create_task", {
      actor, input: { title, description, workerId, priority, parentId },
    });
    return created.id;
  };
  const dispatchOne = async (id: string) => {
    const r = await invoke<{ mode: string; slip: string | null }>("dispatch_dispatch_task", { actor, id });
    notice = r.slip ?? `${t("已真派发（agent 席位）")} · mode=${r.mode}`;
  };

  document.querySelector("#dp-refresh")?.addEventListener("click", () => void loadDispatchBoard(rerender));
  document.querySelectorAll<HTMLButtonElement>("[data-dp-view]").forEach((btn) =>
    btn.addEventListener("click", () => { view = btn.dataset.dpView === "list" ? "list" : "board"; rerender(); }));
  document.querySelectorAll<HTMLButtonElement>("[data-dp-seat]").forEach((btn) =>
    btn.addEventListener("click", () => {
      seatFilter = seatFilter === btn.dataset.dpSeat ? "" : (btn.dataset.dpSeat ?? "");
      rerender();
    }));
  document.querySelector("#dp-seat-clear")?.addEventListener("click", () => { seatFilter = ""; rerender(); });
  document.querySelector<HTMLSelectElement>("#dp-filter-project")?.addEventListener("change", (ev) => {
    projectFilter = (ev.currentTarget as HTMLSelectElement).value; rerender();
  });
  document.querySelector<HTMLSelectElement>("#dp-filter-status")?.addEventListener("change", (ev) => {
    statusFilter = (ev.currentTarget as HTMLSelectElement).value; rerender();
  });
  const searchEl = document.querySelector<HTMLInputElement>("#dp-search");
  // Perf: debounce search — previously every keystroke rebuilt the whole
  // app DOM. 160ms after typing stops is imperceptible, rebuilds once.
  searchEl?.addEventListener("input", () => {
    search = searchEl.value;
    searchFocus = true;
    if (searchTimer) clearTimeout(searchTimer);
    searchTimer = setTimeout(() => { searchTimer = null; rerender(); }, 160);
  });
  if (searchFocus && searchEl) {
    searchFocus = false;
    searchEl.focus();
    searchEl.setSelectionRange(searchEl.value.length, searchEl.value.length);
  }
  const smartEl = document.querySelector<HTMLInputElement>("#dp-smart");
  smartEl?.addEventListener("input", () => { smartText = smartEl.value; });
  smartEl?.addEventListener("change", () => rerender()); // refresh 推荐席位 chip
  document.querySelector("#dp-smart-go")?.addEventListener("click", () => void run(async () => {
    const title = val("#dp-smart");
    if (!title || !board) return;
    const seat = recommendSeat(title, board.workers);
    const id = await createTask(title, seat?.id ?? null);
    smartText = "";
    if (seat) await dispatchOne(id);
  }));
  document.querySelector("#dp-smart-split")?.addEventListener("click", () => void run(async () => {
    const title = val("#dp-smart");
    if (!title || !board) return;
    const seat = recommendSeat(title, board.workers);
    const parentId = await createTask(title, seat?.id ?? null, t("智能拆解父任务"));
    const phases: Array<[string, string]> = [
      [t("方案/策划"), "chatgpt"], [t("执行实现"), seat?.id ?? "koda"],
      [t("复核验收"), "lotus"], [t("汇总交付"), "baxter"],
    ];
    for (const [phase, wid] of phases) {
      await createTask(`${title} · ${phase}`, board.workers.some((w) => w.id === wid) ? wid : null, "", "normal", parentId);
    }
    smartText = "";
    notice = t("已智能拆解为 {0} 个子任务（父任务 {1}）", phases.length, taskNo(parentId));
  }));
  document.querySelector("#dp-new-add")?.addEventListener("click", () => void run(async () => {
    const title = val("#dp-new-title");
    if (!title) return;
    await createTask(
      title, val("#dp-new-worker") || null,
      buildDescription(val("#dp-new-project"), val("#dp-new-tags"), "", ""),
      val("#dp-new-priority") || "normal",
    );
  }));
  document.querySelector("#dp-batch-go")?.addEventListener("click", () => void run(async () => {
    const lines = val("#dp-batch").split(/\r?\n/).map((x) => x.trim()).filter(Boolean).slice(0, 50);
    for (const line of lines) {
      const m = line.match(/^(.*?)\s*@([^@]+)$/);
      const seatName = m ? m[2].trim() : "";
      const seat = board?.workers.find((w) => w.name.toLowerCase() === seatName.toLowerCase());
      await createTask(m ? m[1].trim() : line, seat?.id ?? null);
    }
    if (lines.length) notice = t("批量派单 {0} 个任务", lines.length);
  }));
  document.querySelectorAll<HTMLButtonElement>("[data-dp-template]").forEach((btn) =>
    btn.addEventListener("click", () => void run(async () => {
      const tpl: Record<string, Array<[string, string]>> = {
        research: [[t("调研：收集资料"), "chatgpt"], [t("调研：对比分析"), "deepseek"], [t("调研：输出报告"), "lotus"]],
        dev: [[t("开发：方案设计"), "baxter"], [t("开发：实现"), "koda"], [t("开发：测试验收"), "lotus"]],
        review: [[t("评审：初稿"), "chatgpt"], [t("评审：互评打分"), "lotus"], [t("评审：综合定稿"), "baxter"]],
      };
      for (const [title, wid] of tpl[btn.dataset.dpTemplate ?? ""] ?? []) {
        await createTask(title, board?.workers.some((w) => w.id === wid) ? wid : null);
      }
    })));
  document.querySelector("#dp-brief")?.addEventListener("click", () => {
    if (!board) return;
    const b = board;
    const count = (st: string) => b.tasks.filter((x) => x.status === st).length;
    notice = [
      `${t("AI 调度台简报/日报")} ${new Date().toLocaleString()}`,
      t("任务 {0} · 待派发 {1} · 进行中 {2} · 待验收 {3} · 阻塞 {4} · 已完成 {5} · 完成率 {6}%",
        b.tasks.length, count("queued"), count("running"), count("review"), count("blocked"), count("done"),
        b.tasks.length ? Math.round((count("done") / b.tasks.length) * 100) : 0),
      ...b.tasks.map((x) => `- [${STATUS_LABEL[x.status] ?? x.status}] ${taskNo(x.id)} ${x.title} @${b.workers.find((w) => w.id === x.workerId)?.name ?? t("未指派")} ${x.progress}%`),
    ].join("\n");
    rerender();
  });

  const noteOf = (id: string) =>
    document.querySelector<HTMLInputElement>(`[data-dp-note="${CSS.escape(id)}"]`)?.value.trim() ?? "";
  const patch = (id: string, p: Record<string, unknown>) =>
    invoke("dispatch_update_task", { actor, id, patch: p });
  document.querySelectorAll<HTMLButtonElement>("[data-dp-dispatch]").forEach((btn) =>
    btn.addEventListener("click", () => void run(() => dispatchOne(btn.dataset.dpDispatch ?? ""))));
  document.querySelectorAll<HTMLButtonElement>("[data-dp-stop]").forEach((btn) =>
    btn.addEventListener("click", () => void run(() => patch(btn.dataset.dpStop ?? "", { status: "stopped" }))));
  document.querySelectorAll<HTMLButtonElement>("[data-dp-resume]").forEach((btn) =>
    btn.addEventListener("click", () => void run(() => patch(btn.dataset.dpResume ?? "", { status: "queued" }))));
  document.querySelectorAll<HTMLButtonElement>("[data-dp-accept]").forEach((btn) =>
    btn.addEventListener("click", () => void run(() => patch(btn.dataset.dpAccept ?? "", { status: "done", progress: 100 }))));
  document.querySelectorAll<HTMLButtonElement>("[data-dp-rework]").forEach((btn) =>
    btn.addEventListener("click", () => void run(() => patch(btn.dataset.dpRework ?? "", { status: "running" }))));
  document.querySelectorAll<HTMLButtonElement>("[data-dp-del]").forEach((btn) =>
    btn.addEventListener("click", () => void run(() =>
      invoke("dispatch_delete_task", { actor, id: btn.dataset.dpDel }))));
  document.querySelectorAll<HTMLButtonElement>("[data-dp-push]").forEach((btn) =>
    btn.addEventListener("click", () => void run(async () => {
      const task = board?.tasks.find((x) => x.id === btn.dataset.dpPush);
      await invoke("dispatch_create_notification", {
        actor,
        input: { kind: "urge", refId: btn.dataset.dpPush, title: `${t("催办")}：${task?.title ?? ""}` },
      });
      notice = t("已推送催办通知");
    })));
  document.querySelectorAll<HTMLButtonElement>("[data-dp-report]").forEach((btn) =>
    btn.addEventListener("click", () => void run(() =>
      invoke("dispatch_report_result", {
        actor, id: btn.dataset.dpReport,
        result: noteOf(btn.dataset.dpReport ?? "") || t("已回填，待验收"), complete: true,
      }))));
  document.querySelectorAll<HTMLButtonElement>("[data-dp-comment]").forEach((btn) =>
    btn.addEventListener("click", () => void run(async () => {
      const text = noteOf(btn.dataset.dpComment ?? "");
      if (!text) { notice = t("评论不能为空"); return; }
      await invoke("dispatch_comment", { actor, entity: "task", id: btn.dataset.dpComment, text, cc: null });
      notice = t("评论已记录到最近动态");
    })));

  document.querySelector<HTMLTextAreaElement>("#dp-import")?.addEventListener("input", (ev) => {
    importText = (ev.currentTarget as HTMLTextAreaElement).value;
  });
  document.querySelector("#dp-server-sync")?.addEventListener("click", () => void run(async () => {
      const url = val("#dp-server-url"); if (!url) { notice = t("请填调度台服务器地址"); return; }
      localStorage.setItem("mrylabs.dispatchServerUrl", url);
      const r = await invoke<{workers:number;tasks:number;events:number;source:string}>("dispatch_sync_from_server", { actor, baseUrl: url, token: val("#dp-server-token") });
      localStorage.setItem(SYNC_KEY, JSON.stringify({ atMs: Date.now(), workers: r.workers, tasks: r.tasks, events: r.events }));
      notice = `${t("已连服务器同步")}：${r.source} · ${r.workers}/${r.tasks}/${r.events}`;
    }));
    document.querySelector("#dp-import-go")?.addEventListener("click", () => void run(async () => {
    const text = val("#dp-import");
    if (!text) { notice = t("请先粘贴空间 getboard JSON"); return; }
    const report = await invoke<{
      workers: { imported: number }; tasks: { imported: number };
      events: { imported: number }; syncedAtMs: number;
    }>("dispatch_import_board", { actor, jsonText: text });
    const info: SyncInfo = {
      atMs: report.syncedAtMs || Date.now(),
      workers: report.workers.imported, tasks: report.tasks.imported, events: report.events.imported,
    };
    try { localStorage.setItem(SYNC_KEY, JSON.stringify(info)); } catch { /* ignore */ }
    importText = "";
    notice = `${t("与空间版同步完成（手动导入）")}：\n${JSON.stringify(report, null, 2)}`;
  }));
  document.querySelector("#dp-export-go")?.addEventListener("click", () => {
    if (!board) return;
    exportText = exportBoardJson(board);
    notice = t("已导出 Labs board JSON（下方文本框，可复制回空间版导入）");
    rerender();
  });

  document.querySelector("#dp-approval-add")?.addEventListener("click", () => void run(() =>
    invoke("dispatch_submit_approval", {
      input: { title: val("#dp-approval-title"), applicant: val("#dp-approval-applicant") || actor },
    })));
  document.querySelectorAll<HTMLButtonElement>("[data-dp-summarize]").forEach((btn) =>
    btn.addEventListener("click", () => void run(() =>
      invoke("dispatch_summarize_approval", { actor, id: btn.dataset.dpSummarize, recommendation: null }))));
  document.querySelectorAll<HTMLButtonElement>("[data-dp-decide]").forEach((btn) =>
    btn.addEventListener("click", () => void run(() => {
      const [id, decision] = (btn.dataset.dpDecide ?? "").split(":");
      // Boss seat only; backend re-checks role, UI cannot forge it.
      return invoke("dispatch_decide_approval", { actor: "boss", id, decision, note: null });
    })));
  document.querySelectorAll<HTMLButtonElement>("[data-dp-withdraw]").forEach((btn) =>
    btn.addEventListener("click", () => void run(() =>
      invoke("dispatch_withdraw_approval", { actor: "boss", id: btn.dataset.dpWithdraw }))));
  document.querySelector("#dp-report-add")?.addEventListener("click", () => void run(() =>
    invoke("dispatch_upsert_daily_report", {
      actor,
      input: { workerId: val("#dp-report-worker"), date: new Date().toISOString().slice(0, 10), completion: val("#dp-report-text") },
    })));
  document.querySelector("#dp-notif-add")?.addEventListener("click", () => void run(() =>
    invoke("dispatch_create_notification", { actor, input: { kind: "notice", title: val("#dp-notif-title") } })));
  document.querySelectorAll<HTMLButtonElement>("[data-dp-notif]").forEach((btn) =>
    btn.addEventListener("click", () => void run(() => {
      const [id, action] = (btn.dataset.dpNotif ?? "").split(":");
      return invoke("dispatch_notification_action", { actor, id, action });
    })));
}
