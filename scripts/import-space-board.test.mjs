import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { validateAndNormalize } from "./import-space-board.mjs";

test("sample fixture reconciles fully", () => {
  const raw = JSON.parse(readFileSync(new URL("./fixtures/space-board-sample.json", import.meta.url), "utf8"));
  const { normalized, report } = validateAndNormalize(raw);
  assert.equal(report.reconciled, true);
  assert.deepEqual(report.workers, { in: 3, imported: 3, skipped: 0 });
  assert.deepEqual(report.tasks, { in: 3, imported: 3, skipped: 0 });
  assert.deepEqual(report.approvals, { in: 1, imported: 1, skipped: 0 });
  assert.equal(normalized.tasks[0].status, "running");
  assert.equal(normalized.tasks[1].status, "queued");
  assert.equal(normalized.approvals[0].status, "pending_decision");
});

test("bad rows are skipped with errors, counts still reconcile", () => {
  const { report } = validateAndNormalize({
    workers: [{ id: "w1", name: "A", kind: "agent" }, { id: "", name: "bad" }],
    tasks: [
      { id: "t1", title: "ok", workerId: "w1", status: "todo" },
      { id: "t2", title: "bad status", status: "weird" },
      { id: "t3", title: "ghost worker", workerId: "ghost", status: "todo" },
    ],
    approvals: [{ id: "a1", title: "ok", status: "pending" }],
  });
  assert.equal(report.reconciled, false);
  assert.equal(report.workers.imported + report.workers.skipped, report.workers.in);
  assert.equal(report.tasks.imported, 1);
  assert.equal(report.tasks.skipped, 2);
  assert.equal(report.errors.length, 3);
});
