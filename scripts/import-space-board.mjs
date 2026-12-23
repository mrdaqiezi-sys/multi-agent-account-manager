#!/usr/bin/env node
// P4: Space board export -> Mr.Y Labs import validation/normalization.
// Usage: node scripts/import-space-board.mjs <export.json> [--out normalized.json]
// Validates workers/tasks/approvals, maps statuses to the Labs canonical
// set, reconciles counts, prints an import report. The normalized JSON can
// be pasted into the dispatch board import box (dispatch_import_board),
// which re-validates and upserts idempotently by id.
// Space board stays read-only during transition; see
// docs/dispatch-server-migration.md.
import { readFileSync, writeFileSync } from "node:fs";
import { pathToFileURL } from "node:url";

export const TASK_STATUS_MAP = {
  queued: "queued", todo: "queued", pending: "queued", "待派发": "queued", "待办": "queued",
  running: "running", doing: "running", in_progress: "running", "进行中": "running",
  review: "review", "待验收": "review",
  done: "done", completed: "done", "已完成": "done",
  blocked: "blocked", "阻塞": "blocked",
  stopped: "stopped", "已停止": "stopped",
};
export const APPROVAL_STATUS_MAP = {
  pending_summary: "pending_summary", "待汇总": "pending_summary",
  pending_decision: "pending_decision", pending: "pending_decision",
  "待拍板": "pending_decision", "待审批": "pending_decision",
  allowed: "allowed", approved: "allowed", "已批准": "allowed",
  disallowed: "disallowed", rejected: "disallowed", "已驳回": "disallowed",
  revise: "revise", "退回修改": "revise",
  withdrawn: "withdrawn", "已撤回": "withdrawn",
};

export function validateAndNormalize(raw) {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
    throw new Error("导入内容须为 JSON 对象 {workers,tasks,approvals}");
  }
  const errors = [];
  const workersIn = Array.isArray(raw.workers) ? raw.workers : [];
  const tasksIn = Array.isArray(raw.tasks) ? raw.tasks : [];
  const approvalsIn = Array.isArray(raw.approvals) ? raw.approvals : [];

  const workers = [];
  const workerIds = new Set();
  workersIn.forEach((w, i) => {
    const kind = w?.kind ?? "agent";
    if (!w?.id || !w?.name || !["agent", "external", "human"].includes(kind)) {
      errors.push(`workers[${i}]: 缺 id/name 或 kind 无效`);
      return;
    }
    if (workerIds.has(w.id)) {
      errors.push(`workers[${i}]: id 重复 ${w.id}`);
      return;
    }
    workerIds.add(w.id);
    workers.push({
      id: String(w.id), name: String(w.name).slice(0, 60), kind,
      specialty: String(w.specialty ?? "").slice(0, 120),
      color: String(w.color ?? "").slice(0, 32),
      status: ["online", "busy", "offline", "stopped", "unknown"].includes(w.status) ? w.status : "unknown",
    });
  });

  const tasks = [];
  tasksIn.forEach((t, i) => {
    const status = TASK_STATUS_MAP[t?.status ?? "queued"];
    if (!status) { errors.push(`tasks[${i}]: 状态无法映射: ${t?.status}`); return; }
    if (!t?.id || !t?.title) { errors.push(`tasks[${i}]: 缺 id/title`); return; }
    const workerId = t.workerId ?? t.worker_id ?? null;
    if (workerId && !workerIds.has(workerId) && workerId !== "boss") {
      errors.push(`tasks[${i}]: 指派席位不存在: ${workerId}`);
      return;
    }
    tasks.push({
      id: String(t.id), title: String(t.title).slice(0, 200),
      description: String(t.description ?? "").slice(0, 4000),
      workerId, status,
      progress: Math.max(0, Math.min(100, Number(t.progress) || 0)),
      result: String(t.result ?? "").slice(0, 8000),
    });
  });

  const approvals = [];
  approvalsIn.forEach((a, i) => {
    const status = APPROVAL_STATUS_MAP[a?.status ?? "pending_summary"];
    if (!status) { errors.push(`approvals[${i}]: 状态无法映射: ${a?.status}`); return; }
    if (!a?.id || !a?.title) { errors.push(`approvals[${i}]: 缺 id/title`); return; }
    approvals.push({
      id: String(a.id), applicant: String(a.applicant ?? "").slice(0, 60),
      title: String(a.title).slice(0, 200),
      background: String(a.background ?? "").slice(0, 4000),
      options: Array.isArray(a.options) ? a.options.map(String) : [],
      recommendation: String(a.recommendation ?? "").slice(0, 1000),
      status,
      cc: Array.isArray(a.cc) ? a.cc.map(String) : [],
      comments: Array.isArray(a.comments) ? a.comments : [],
    });
  });

  const report = {
    workers: { in: workersIn.length, imported: workers.length, skipped: workersIn.length - workers.length },
    tasks: { in: tasksIn.length, imported: tasks.length, skipped: tasksIn.length - tasks.length },
    approvals: { in: approvalsIn.length, imported: approvals.length, skipped: approvalsIn.length - approvals.length },
    errors,
    reconciled: errors.length === 0,
  };
  return { normalized: { workers, tasks, approvals }, report };
}

function main(argv) {
  const input = argv[2];
  if (!input) {
    console.error("用法: node scripts/import-space-board.mjs <export.json> [--out normalized.json]");
    process.exit(2);
  }
  const outIdx = argv.indexOf("--out");
  const raw = JSON.parse(readFileSync(input, "utf8"));
  const { normalized, report } = validateAndNormalize(raw);
  if (outIdx >= 0 && argv[outIdx + 1]) {
    writeFileSync(argv[outIdx + 1], JSON.stringify(normalized, null, 2));
  }
  console.log(JSON.stringify(report, null, 2));
  process.exit(report.reconciled ? 0 : 1);
}

if (import.meta.url === pathToFileURL(process.argv[1]).href) {
  main(process.argv);
}
