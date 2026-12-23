// Dispatch board backend panel (P1/P2): workers / approvals / daily
// reports / notifications backed by the Rust `dispatch_*` commands
// (SQLite, local-first). Rendered inside the existing dispatch modal in
// main.ts; the legacy localStorage task list above it is untouched.
import { invoke } from "@tauri-apps/api/core";
import { escapeHtml, t, tHtml } from "./i18n";

interface Worker { id: string; name: string; kind: string; status: string; role: string; enabled: boolean }
interface BTask { id: string; title: string; workerId: string | null; status: string; progress: number; result: string }
interface Approval { id: string; applicant: string; title: string; status: string; recommendation: string; cc: string[]; comments: Array<{ actor: string; text: string }> }
interface Report { id: string; workerId: string; date: string; completion: string; blockers: string }
interface Notif { id: string; kind: string; title: string; status: string; readBy: string[] }
interface Board { workers: Worker[]; tasks: BTask[]; approvals: Approval[]; dailyReports: Report[]; notifications: Notif[] }

let board: Board | null = null;
let boardError = "";
let slipText = "";
let importReport = "";
let loading = false;

export async function loadDispatchBoard(rerender: () => void): Promise<void> {
  if (loading) return;
  loading = true;
  try {
    board = await invoke<Board>("dispatch_get_board");
    boardError = "";
  } catch (e) {
    boardError = String(e);
  } finally {
    loading = false;
    rerender();
  }
}

const approvalLabel: Record<string, string> = {
  pending_summary: "待汇总", pending_decision: "待拍板", allowed: "已批准",
  disallowed: "已驳回", revise: "退回修改", withdrawn: "已撤回",
};

export function renderDispatchBackendPanel(): string {
  if (boardError) {
    return `<div class="account-section-title">${tHtml("调度台后端（本机 SQLite）")}</div>
      <div class="modal-hint">${tHtml("后端不可用：{0}（上方本机任务列表仍可用）", escapeHtml(boardError))}</div>`;
  }
  if (!board) {
    return `<div class="account-section-title">${tHtml("调度台后端（本机 SQLite）")}</div>
      <div class="modal-hint">${tHtml("加载中…")}</div>`;
  }
  const b = board;
  const workerName = (id: string | null) => b.workers.find((w) => w.id === id)?.name ?? (id ?? t("未指派"));
  return `
  <div class="account-section-title">${tHtml("席位（后端）· 通知 {0} 条", b.notifications.filter((n) => n.status === "active").length)}</div>
  <div class="dispatch-seats">
    ${b.workers.map((w) => `<span class="dispatch-seat"><span class="dispatch-dot"></span>${escapeHtml(w.name)}<em>${escapeHtml(w.kind)} · ${escapeHtml(w.status)}${w.role === "boss" ? tHtml(" · 拍板") : ""}</em></span>`).join("")}
  </div>
  <div class="dispatch-new-row">
    <input id="db-worker-name" class="modal-input" maxlength="60" placeholder="${tHtml("新席位名称")}" />
    <select id="db-worker-kind" class="modal-input">
      <option value="agent">agent</option><option value="external">external</option><option value="human">human</option>
    </select>
    <button id="db-worker-add" class="btn" type="button">${tHtml("加席位")}</button>
  </div>
  <div class="account-section-title">${tHtml("后端任务（派发状态机）")}</div>
  <div class="dispatch-new-row">
    <input id="db-task-title" class="modal-input" maxlength="200" placeholder="${tHtml("后端任务标题")}" />
    <select id="db-task-worker" class="modal-input">
      <option value="">${tHtml("未指派")}</option>
      ${b.workers.filter((w) => w.kind !== "human").map((w) => `<option value="${escapeHtml(w.id)}">${escapeHtml(w.name)}</option>`).join("")}
    </select>
    <button id="db-task-add" class="btn" type="button">${tHtml("建任务")}</button>
  </div>
  <div class="dispatch-task-list">
    ${b.tasks.length ? b.tasks.map((task) => `
      <div class="dispatch-task">
        <div class="dispatch-task-head"><strong>${escapeHtml(task.title)}</strong>
          <span class="dispatch-task-meta">${escapeHtml(workerName(task.workerId))} · ${escapeHtml(task.status)} · ${task.progress}%${task.result ? ` · ${escapeHtml(task.result.slice(0, 60))}` : ""}</span>
          <button class="mini-btn" data-db-dispatch="${escapeHtml(task.id)}" type="button">${tHtml("派发")}</button>
          <button class="mini-btn" data-db-report="${escapeHtml(task.id)}" type="button">${tHtml("回填待验收")}</button>
          <button class="mini-btn danger" data-db-task-del="${escapeHtml(task.id)}" type="button">${tHtml("删除")}</button>
        </div>
      </div>`).join("") : `<div class="modal-hint">${tHtml("暂无后端任务")}</div>`}
  </div>
  ${slipText ? `<textarea class="modal-input" rows="6" readonly>${escapeHtml(slipText)}</textarea>` : ""}
  <div class="account-section-title">${tHtml("审批（仅姚总席位可拍板）")}</div>
  <div class="dispatch-new-row">
    <input id="db-approval-title" class="modal-input" maxlength="200" placeholder="${tHtml("审批标题")}" />
    <input id="db-approval-applicant" class="modal-input" maxlength="60" placeholder="${tHtml("申请人")}" />
    <button id="db-approval-add" class="btn" type="button">${tHtml("提交审批")}</button>
  </div>
  <div class="dispatch-task-list">
    ${b.approvals.length ? b.approvals.map((a) => `
      <div class="dispatch-task"><div class="dispatch-task-head"><strong>${escapeHtml(a.title)}</strong>
        <span class="dispatch-task-meta">${escapeHtml(a.applicant)} · ${escapeHtml(approvalLabel[a.status] ?? a.status)}${a.cc.length ? ` · cc ${escapeHtml(a.cc.join(","))}` : ""}${a.comments.length ? ` · ${a.comments.length} 评论` : ""}</span>
        ${a.status === "pending_summary" ? `<button class="mini-btn" data-db-summarize="${escapeHtml(a.id)}" type="button">${tHtml("汇总→待拍板")}</button>` : ""}
        ${a.status === "pending_decision" ? `<button class="mini-btn" data-db-decide="${escapeHtml(a.id)}:allowed" type="button">${tHtml("姚总批准")}</button><button class="mini-btn danger" data-db-decide="${escapeHtml(a.id)}:disallowed" type="button">${tHtml("驳回")}</button><button class="mini-btn" data-db-decide="${escapeHtml(a.id)}:revise" type="button">${tHtml("退回修改")}</button>` : ""}
        ${a.status.startsWith("pending") ? `<button class="mini-btn" data-db-withdraw="${escapeHtml(a.id)}" type="button">${tHtml("撤回")}</button>` : ""}
      </div></div>`).join("") : `<div class="modal-hint">${tHtml("暂无审批单")}</div>`}
  </div>
  <div class="account-section-title">${tHtml("日报 / 通知")}</div>
  <div class="dispatch-new-row">
    <select id="db-report-worker" class="modal-input">
      ${b.workers.map((w) => `<option value="${escapeHtml(w.id)}">${escapeHtml(w.name)}</option>`).join("")}
    </select>
    <input id="db-report-text" class="modal-input" maxlength="500" placeholder="${tHtml("今日完成（日报）")}" />
    <button id="db-report-add" class="btn" type="button">${tHtml("交日报")}</button>
  </div>
  <div class="dispatch-new-row">
    <input id="db-notif-title" class="modal-input" maxlength="200" placeholder="${tHtml("通知标题（附件仅元数据占位，不执行）")}" />
    <button id="db-notif-add" class="btn" type="button">${tHtml("发通知")}</button>
  </div>
  <div class="dispatch-task-list">
    ${b.dailyReports.slice(0, 5).map((r) => `<div class="dispatch-task"><div class="dispatch-task-head"><strong>${escapeHtml(workerName(r.workerId))} 日报 ${escapeHtml(r.date)}</strong><span class="dispatch-task-meta">${escapeHtml(r.completion.slice(0, 80))}${r.blockers ? ` · 阻塞：${escapeHtml(r.blockers.slice(0, 40))}` : ""}</span></div></div>`).join("")}
    ${b.notifications.slice(0, 8).map((n) => `<div class="dispatch-task"><div class="dispatch-task-head"><strong>${escapeHtml(n.title)}</strong>
      <span class="dispatch-task-meta">${escapeHtml(n.kind)} · ${escapeHtml(n.status)} · 已读 ${n.readBy.length}</span>
      ${n.status === "active" ? `<button class="mini-btn" data-db-notif="${escapeHtml(n.id)}:urge" type="button">${tHtml("催办")}</button><button class="mini-btn" data-db-notif="${escapeHtml(n.id)}:read" type="button">${tHtml("已读")}</button><button class="mini-btn danger" data-db-notif="${escapeHtml(n.id)}:withdraw" type="button">${tHtml("撤回")}</button>` : ""}
    </div></div>`).join("")}
  </div>
  <div class="account-section-title">${tHtml("Space 数据导入（P4）")}</div>
  <div class="dispatch-new-row">
    <textarea id="db-import-json" class="modal-input" rows="3" placeholder="${tHtml("粘贴 Space 导出 JSON（workers/tasks/approvals）")}"></textarea>
    <button id="db-import-btn" class="btn" type="button">${tHtml("校验导入")}</button>
  </div>
  ${importReport ? `<textarea class="modal-input" rows="5" readonly>${escapeHtml(importReport)}</textarea>` : ""}
  <div class="modal-hint">${tHtml("Space 版保留只读过渡；导入按 id 幂等对账，报告如上。")}</div>`;
}

export function bindDispatchBackendPanel(rerender: () => void): void {
  const actor = "manager";
  const val = (sel: string) => document.querySelector<HTMLInputElement | HTMLSelectElement | HTMLTextAreaElement>(sel)?.value.trim() ?? "";
  const run = async (fn: () => Promise<unknown>) => {
    try {
      await fn();
    } catch (e) {
      boardError = "";
      slipText = `${t("操作失败")}：${String(e)}`;
    }
    await loadDispatchBoard(rerender);
  };
  document.querySelector("#db-worker-add")?.addEventListener("click", () => void run(() =>
    invoke("dispatch_upsert_worker", { actor, input: { name: val("#db-worker-name"), kind: val("#db-worker-kind"), status: "online" } })));
  document.querySelector("#db-task-add")?.addEventListener("click", () => void run(() =>
    invoke("dispatch_create_task", { actor, input: { title: val("#db-task-title"), workerId: val("#db-task-worker") || null } })));
  document.querySelectorAll<HTMLButtonElement>("[data-db-dispatch]").forEach((btn) =>
    btn.addEventListener("click", () => void run(async () => {
      const r = await invoke<{ mode: string; slip: string | null }>("dispatch_dispatch_task", { actor, id: btn.dataset.dbDispatch });
      slipText = r.slip ?? `${t("已真派发（agent 席位）")} · mode=${r.mode}`;
    })));
  document.querySelectorAll<HTMLButtonElement>("[data-db-report]").forEach((btn) =>
    btn.addEventListener("click", () => void run(() =>
      invoke("dispatch_report_result", { actor, id: btn.dataset.dbReport, result: t("已回填，待验收"), complete: true }))));
  document.querySelectorAll<HTMLButtonElement>("[data-db-task-del]").forEach((btn) =>
    btn.addEventListener("click", () => void run(() =>
      invoke("dispatch_delete_task", { actor, id: btn.dataset.dbTaskDel }))));
  document.querySelector("#db-approval-add")?.addEventListener("click", () => void run(() =>
    invoke("dispatch_submit_approval", { input: { title: val("#db-approval-title"), applicant: val("#db-approval-applicant") || actor } })));
  document.querySelectorAll<HTMLButtonElement>("[data-db-summarize]").forEach((btn) =>
    btn.addEventListener("click", () => void run(() =>
      invoke("dispatch_summarize_approval", { actor, id: btn.dataset.dbSummarize, recommendation: null }))));
  document.querySelectorAll<HTMLButtonElement>("[data-db-decide]").forEach((btn) =>
    btn.addEventListener("click", () => void run(() => {
      const [id, decision] = (btn.dataset.dbDecide ?? "").split(":");
      // Boss seat only; backend re-checks role, UI cannot forge it.
      return invoke("dispatch_decide_approval", { actor: "boss", id, decision, note: null });
    })));
  document.querySelectorAll<HTMLButtonElement>("[data-db-withdraw]").forEach((btn) =>
    btn.addEventListener("click", () => void run(() =>
      invoke("dispatch_withdraw_approval", { actor: "boss", id: btn.dataset.dbWithdraw }))));
  document.querySelector("#db-report-add")?.addEventListener("click", () => void run(() =>
    invoke("dispatch_upsert_daily_report", {
      actor,
      input: { workerId: val("#db-report-worker"), date: new Date().toISOString().slice(0, 10), completion: val("#db-report-text") },
    })));
  document.querySelector("#db-notif-add")?.addEventListener("click", () => void run(() =>
    invoke("dispatch_create_notification", { actor, input: { kind: "notice", title: val("#db-notif-title") } })));
  document.querySelectorAll<HTMLButtonElement>("[data-db-notif]").forEach((btn) =>
    btn.addEventListener("click", () => void run(() => {
      const [id, action] = (btn.dataset.dbNotif ?? "").split(":");
      return invoke("dispatch_notification_action", { actor, id, action });
    })));
  document.querySelector("#db-import-btn")?.addEventListener("click", () => void run(async () => {
    const report = await invoke<unknown>("dispatch_import_board", { actor, jsonText: val("#db-import-json") });
    importReport = JSON.stringify(report, null, 2);
  }));
}
