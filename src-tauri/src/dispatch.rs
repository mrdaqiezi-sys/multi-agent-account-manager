//! AI dispatch board (调度台) backend — P1/P2 of the Labs dispatch+server
//! migration. Local-first: data lives in `dispatch.db` (SQLite, WAL,
//! 0600 on unix) inside the app data dir, tables `dispatch_*`, schema
//! versioned via `PRAGMA user_version` (same migration style as
//! storage.rs). No credentials are stored here. Commands are manager-
//! webview only (capability + runtime label check); remote account pages
//! never receive them.
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Manager, State};

pub const BOSS_WORKER_ID: &str = "boss";
const SCHEMA_VERSION: i64 = 1;
const MAX_ATTACHMENT_BYTES: i64 = 10 * 1024 * 1024;
const ATTACHMENT_EXTS: &[&str] = &[
  "png", "jpg", "jpeg", "gif", "webp", "pdf", "txt", "md", "csv", "json", "zip", "docx", "xlsx",
];

fn now_ms() -> i64 {
  SystemTime::now()
    .duration_since(UNIX_EPOCH)
    .map(|d| d.as_millis() as i64)
    .unwrap_or(0)
}
fn new_id(prefix: &str) -> String {
  format!("{prefix}-{}", uuid::Uuid::new_v4())
}
fn clean(v: &str, max: usize) -> String {
  v.trim().chars().take(max).collect()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Worker {
  pub id: String,
  pub name: String,
  pub kind: String, // agent | external | human
  pub specialty: String,
  pub color: String,
  pub status: String, // online | busy | offline | stopped | unknown
  pub role: String,   // boss | worker
  pub enabled: bool,
  pub created_at: i64,
  pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Task {
  pub id: String,
  pub title: String,
  pub description: String,
  pub worker_id: Option<String>,
  pub status: String, // queued | running | review | done | blocked | stopped
  pub progress: i64,
  pub result: String,
  pub priority: String,
  pub parent_id: Option<String>,
  pub created_at: i64,
  pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Approval {
  pub id: String,
  pub applicant: String,
  pub title: String,
  pub background: String,
  pub options: Vec<String>,
  pub recommendation: String,
  pub status: String, // pending_summary|pending_decision|allowed|disallowed|revise|withdrawn
  pub cc: Vec<String>,
  pub comments: Vec<Value>,
  pub decided_by: String,
  pub decision_note: String,
  pub created_at: i64,
  pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DailyReport {
  pub id: String,
  pub worker_id: String,
  pub date: String,
  pub arrangement: String,
  pub progress: String,
  pub completion: String,
  pub blockers: String,
  pub created_at: i64,
  pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Notification {
  pub id: String,
  pub kind: String, // notice | urge | cc | comment
  pub ref_id: String,
  pub title: String,
  pub body: String,
  pub recipients: Vec<String>,
  pub cc: Vec<String>,
  pub comments: Vec<Value>,
  pub attachment: Option<Value>, // metadata placeholder only, never executed
  pub status: String,            // active | withdrawn
  pub read_by: Vec<String>,
  pub created_at: i64,
  pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Board {
  pub workers: Vec<Worker>,
  pub tasks: Vec<Task>,
  pub approvals: Vec<Approval>,
  pub daily_reports: Vec<DailyReport>,
  pub notifications: Vec<Notification>,
  pub events: Vec<Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DispatchResult {
  pub task: Task,
  pub mode: String, // agent | external_slip
  pub slip: Option<String>,
}

pub struct DispatchStore {
  conn: Mutex<Connection>,
  init_error: Option<String>,
}

fn restrict(path: &Path, mode: u32) {
  #[cfg(unix)]
  {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
  }
  #[cfg(not(unix))]
  let _ = (path, mode);
}

impl DispatchStore {
  pub fn open(app_data_dir: &Path) -> Self {
    match Self::open_inner(app_data_dir) {
      Ok(conn) => Self { conn: Mutex::new(conn), init_error: None },
      Err(e) => Self {
        conn: Mutex::new(Connection::open_in_memory().expect("in-memory sqlite")),
        init_error: Some(e),
      },
    }
  }

  fn open_inner(dir: &Path) -> Result<Connection, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("创建数据目录失败: {e}"))?;
    restrict(dir, 0o700);
    let path = dir.join("dispatch.db");
    let conn = Connection::open(&path).map_err(|e| format!("打开调度台数据库失败: {e}"))?;
    restrict(&path, 0o600);
    Self::migrate(&conn)?;
    Ok(conn)
  }

  #[cfg(test)]
  fn open_memory() -> Self {
    let conn = Connection::open_in_memory().unwrap();
    Self::migrate(&conn).unwrap();
    Self { conn: Mutex::new(conn), init_error: None }
  }

  fn migrate(conn: &Connection) -> Result<(), String> {
    let version: i64 = conn
      .query_row("PRAGMA user_version", [], |r| r.get(0))
      .map_err(|e| e.to_string())?;
    let _ = conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;");
    if version < 1 {
      conn
        .execute_batch(
          "CREATE TABLE IF NOT EXISTS dispatch_workers(
             id TEXT PRIMARY KEY, name TEXT NOT NULL, kind TEXT NOT NULL,
             specialty TEXT NOT NULL DEFAULT '', color TEXT NOT NULL DEFAULT '',
             status TEXT NOT NULL DEFAULT 'unknown', role TEXT NOT NULL DEFAULT 'worker',
             enabled INTEGER NOT NULL DEFAULT 1, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
           CREATE TABLE IF NOT EXISTS dispatch_tasks(
             id TEXT PRIMARY KEY, title TEXT NOT NULL, description TEXT NOT NULL DEFAULT '',
             worker_id TEXT, status TEXT NOT NULL DEFAULT 'queued', progress INTEGER NOT NULL DEFAULT 0,
             result TEXT NOT NULL DEFAULT '', priority TEXT NOT NULL DEFAULT 'normal',
             parent_id TEXT, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
           CREATE TABLE IF NOT EXISTS dispatch_approvals(
             id TEXT PRIMARY KEY, applicant TEXT NOT NULL, title TEXT NOT NULL,
             background TEXT NOT NULL DEFAULT '', options_json TEXT NOT NULL DEFAULT '[]',
             recommendation TEXT NOT NULL DEFAULT '', status TEXT NOT NULL DEFAULT 'pending_summary',
             cc_json TEXT NOT NULL DEFAULT '[]', comments_json TEXT NOT NULL DEFAULT '[]',
             decided_by TEXT NOT NULL DEFAULT '', decision_note TEXT NOT NULL DEFAULT '',
             created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
           CREATE TABLE IF NOT EXISTS dispatch_daily_reports(
             id TEXT PRIMARY KEY, worker_id TEXT NOT NULL, date TEXT NOT NULL,
             arrangement TEXT NOT NULL DEFAULT '', progress TEXT NOT NULL DEFAULT '',
             completion TEXT NOT NULL DEFAULT '', blockers TEXT NOT NULL DEFAULT '',
             created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
             UNIQUE(worker_id, date));
           CREATE TABLE IF NOT EXISTS dispatch_notifications(
             id TEXT PRIMARY KEY, kind TEXT NOT NULL, ref_id TEXT NOT NULL DEFAULT '',
             title TEXT NOT NULL, body TEXT NOT NULL DEFAULT '',
             recipients_json TEXT NOT NULL DEFAULT '[]', cc_json TEXT NOT NULL DEFAULT '[]',
             comments_json TEXT NOT NULL DEFAULT '[]', attachment_json TEXT,
             status TEXT NOT NULL DEFAULT 'active', read_by_json TEXT NOT NULL DEFAULT '[]',
             created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
           CREATE TABLE IF NOT EXISTS dispatch_events(
             id INTEGER PRIMARY KEY AUTOINCREMENT, actor TEXT NOT NULL DEFAULT '',
             action TEXT NOT NULL, entity TEXT NOT NULL, entity_id TEXT NOT NULL,
             detail TEXT NOT NULL DEFAULT '', created_at INTEGER NOT NULL);
           CREATE TABLE IF NOT EXISTS server_ops(
             id INTEGER PRIMARY KEY AUTOINCREMENT, actor TEXT NOT NULL DEFAULT '',
             server_name TEXT NOT NULL DEFAULT '', action TEXT NOT NULL,
             outcome TEXT NOT NULL, mode TEXT NOT NULL DEFAULT '', created_at INTEGER NOT NULL);",
        )
        .map_err(|e| format!("调度台表迁移失败: {e}"))?;
      conn
        .execute_batch(&format!("PRAGMA user_version={SCHEMA_VERSION};"))
        .map_err(|e| e.to_string())?;
    }
    // Seed the boss seat (姚总) — the only seat allowed to decide approvals.
    let now = now_ms();
    conn
      .execute(
        "INSERT OR IGNORE INTO dispatch_workers(id,name,kind,specialty,color,status,role,enabled,created_at,updated_at)
         VALUES(?1,'姚总','human','总裁/CEO 拍板席位','','online','boss',1,?2,?2)",
        params![BOSS_WORKER_ID, now],
      )
      .map_err(|e| e.to_string())?;
    Ok(())
  }

  fn ready(&self) -> Result<(), String> {
    match &self.init_error {
      Some(e) => Err(format!("调度台数据库不可用: {e}")),
      None => Ok(()),
    }
  }

  fn event(conn: &Connection, actor: &str, action: &str, entity: &str, id: &str, detail: &str) {
    let _ = conn.execute(
      "INSERT INTO dispatch_events(actor,action,entity,entity_id,detail,created_at) VALUES(?1,?2,?3,?4,?5,?6)",
      params![actor, action, entity, id, clean(detail, 500), now_ms()],
    );
  }

  pub fn log_server_op(&self, actor: &str, server: &str, action: &str, outcome: &str, mode: &str) {
    if self.init_error.is_some() {
      return;
    }
    if let Ok(conn) = self.conn.lock() {
      let _ = conn.execute(
        "INSERT INTO server_ops(actor,server_name,action,outcome,mode,created_at) VALUES(?1,?2,?3,?4,?5,?6)",
        params![actor, clean(server, 80), action, outcome, mode, now_ms()],
      );
    }
  }
}

// ---------- row mappers ----------
fn worker_row(r: &rusqlite::Row) -> rusqlite::Result<Worker> {
  Ok(Worker {
    id: r.get(0)?, name: r.get(1)?, kind: r.get(2)?, specialty: r.get(3)?,
    color: r.get(4)?, status: r.get(5)?, role: r.get(6)?,
    enabled: r.get::<_, i64>(7)? != 0, created_at: r.get(8)?, updated_at: r.get(9)?,
  })
}
fn task_row(r: &rusqlite::Row) -> rusqlite::Result<Task> {
  Ok(Task {
    id: r.get(0)?, title: r.get(1)?, description: r.get(2)?, worker_id: r.get(3)?,
    status: r.get(4)?, progress: r.get(5)?, result: r.get(6)?, priority: r.get(7)?,
    parent_id: r.get(8)?, created_at: r.get(9)?, updated_at: r.get(10)?,
  })
}
fn strs(v: &str) -> Vec<String> {
  serde_json::from_str(v).unwrap_or_default()
}
fn vals(v: &str) -> Vec<Value> {
  serde_json::from_str(v).unwrap_or_default()
}
fn approval_row(r: &rusqlite::Row) -> rusqlite::Result<Approval> {
  Ok(Approval {
    id: r.get(0)?, applicant: r.get(1)?, title: r.get(2)?, background: r.get(3)?,
    options: strs(&r.get::<_, String>(4)?), recommendation: r.get(5)?, status: r.get(6)?,
    cc: strs(&r.get::<_, String>(7)?), comments: vals(&r.get::<_, String>(8)?),
    decided_by: r.get(9)?, decision_note: r.get(10)?, created_at: r.get(11)?, updated_at: r.get(12)?,
  })
}
fn report_row(r: &rusqlite::Row) -> rusqlite::Result<DailyReport> {
  Ok(DailyReport {
    id: r.get(0)?, worker_id: r.get(1)?, date: r.get(2)?, arrangement: r.get(3)?,
    progress: r.get(4)?, completion: r.get(5)?, blockers: r.get(6)?,
    created_at: r.get(7)?, updated_at: r.get(8)?,
  })
}
fn notif_row(r: &rusqlite::Row) -> rusqlite::Result<Notification> {
  let att: Option<String> = r.get(8)?;
  Ok(Notification {
    id: r.get(0)?, kind: r.get(1)?, ref_id: r.get(2)?, title: r.get(3)?, body: r.get(4)?,
    recipients: strs(&r.get::<_, String>(5)?), cc: strs(&r.get::<_, String>(6)?),
    comments: vals(&r.get::<_, String>(7)?),
    attachment: att.and_then(|s| serde_json::from_str(&s).ok()),
    status: r.get(9)?, read_by: strs(&r.get::<_, String>(10)?),
    created_at: r.get(11)?, updated_at: r.get(12)?,
  })
}

const WORKER_COLS: &str = "id,name,kind,specialty,color,status,role,enabled,created_at,updated_at";
const TASK_COLS: &str = "id,title,description,worker_id,status,progress,result,priority,parent_id,created_at,updated_at";
const APPROVAL_COLS: &str = "id,applicant,title,background,options_json,recommendation,status,cc_json,comments_json,decided_by,decision_note,created_at,updated_at";
const REPORT_COLS: &str = "id,worker_id,date,arrangement,progress,completion,blockers,created_at,updated_at";
const NOTIF_COLS: &str = "id,kind,ref_id,title,body,recipients_json,cc_json,comments_json,attachment_json,status,read_by_json,created_at,updated_at";

fn get_worker(conn: &Connection, id: &str) -> Result<Worker, String> {
  conn
    .query_row(&format!("SELECT {WORKER_COLS} FROM dispatch_workers WHERE id=?1"), params![id], worker_row)
    .map_err(|_| format!("席位不存在: {id}"))
}
fn get_task(conn: &Connection, id: &str) -> Result<Task, String> {
  conn
    .query_row(&format!("SELECT {TASK_COLS} FROM dispatch_tasks WHERE id=?1"), params![id], task_row)
    .map_err(|_| format!("任务不存在: {id}"))
}
fn get_approval(conn: &Connection, id: &str) -> Result<Approval, String> {
  conn
    .query_row(&format!("SELECT {APPROVAL_COLS} FROM dispatch_approvals WHERE id=?1"), params![id], approval_row)
    .map_err(|_| format!("审批单不存在: {id}"))
}
fn get_notif(conn: &Connection, id: &str) -> Result<Notification, String> {
  conn
    .query_row(&format!("SELECT {NOTIF_COLS} FROM dispatch_notifications WHERE id=?1"), params![id], notif_row)
    .map_err(|_| format!("通知不存在: {id}"))
}

fn board(conn: &Connection) -> Result<Board, String> {
  let q = |sql: &str| -> Result<Vec<Value>, String> {
    let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
    let rows = stmt
      .query_map([], |r| {
        Ok(json!({
          "id": r.get::<_, i64>(0)?, "actor": r.get::<_, String>(1)?,
          "action": r.get::<_, String>(2)?, "entity": r.get::<_, String>(3)?,
          "entityId": r.get::<_, String>(4)?, "detail": r.get::<_, String>(5)?,
          "createdAt": r.get::<_, i64>(6)?,
        }))
      })
      .map_err(|e| e.to_string())?;
    rows.collect::<Result<_, _>>().map_err(|e| e.to_string())
  };
  macro_rules! list {
    ($table:expr, $cols:expr, $row:expr) => {{
      let mut stmt = conn
        .prepare(&format!("SELECT {} FROM {} ORDER BY created_at DESC LIMIT 500", $cols, $table))
        .map_err(|e| e.to_string())?;
      let rows = stmt.query_map([], $row).map_err(|e| e.to_string())?;
      rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?
    }};
  }
  Ok(Board {
    workers: list!("dispatch_workers", WORKER_COLS, worker_row),
    tasks: list!("dispatch_tasks", TASK_COLS, task_row),
    approvals: list!("dispatch_approvals", APPROVAL_COLS, approval_row),
    daily_reports: list!("dispatch_daily_reports", REPORT_COLS, report_row),
    notifications: list!("dispatch_notifications", NOTIF_COLS, notif_row),
    events: q("SELECT id,actor,action,entity,entity_id,detail,created_at FROM dispatch_events ORDER BY id DESC LIMIT 100")?,
  })
}

/// Task status transition table. `done` is terminal; `stopped` may resume
/// to `queued`. Same-status is allowed (progress/result updates).
pub fn valid_transition(from: &str, to: &str) -> bool {
  if from == to {
    return matches!(from, "queued" | "running" | "review" | "blocked" | "stopped");
  }
  matches!(
    (from, to),
    ("queued", "running") | ("queued", "blocked") | ("queued", "stopped")
      | ("running", "review") | ("running", "done") | ("running", "blocked") | ("running", "stopped")
      | ("review", "done") | ("review", "running") | ("review", "blocked")
      | ("blocked", "queued") | ("blocked", "running") | ("blocked", "stopped")
      | ("stopped", "queued")
  )
}

/// Pure dispatch gate: returns mode ("agent"/"external_slip") or the exact
/// refusal reason. Checked before any state change.
pub fn dispatch_gate(task: &Task, worker: Option<&Worker>) -> Result<&'static str, String> {
  if task.status == "done" {
    return Err("任务已完成，不能重复派发".into());
  }
  if task.status == "stopped" {
    return Err("任务已停止，先恢复为待派发再派发".into());
  }
  if task.status == "running" {
    return Err("任务已在进行中，不能重复派发".into());
  }
  let Some(w) = worker else {
    return Err("任务未指派席位，不能派发".into());
  };
  if !w.enabled {
    return Err(format!("席位「{}」已停用，不能派发", w.name));
  }
  if w.status == "stopped" || w.status == "offline" {
    return Err(format!("席位「{}」状态为{}，不能派发", w.name, w.status));
  }
  match w.kind.as_str() {
    "agent" => Ok("agent"),
    "external" => Ok("external_slip"),
    "human" => Err("人工/拍板席位不接派单，请指派 agent 或 external 席位".into()),
    other => Err(format!("未知席位类型: {other}")),
  }
}

pub fn validate_attachment(att: &Value) -> Result<Value, String> {
  let name = att.get("name").and_then(Value::as_str).unwrap_or("");
  let size = att.get("size").and_then(Value::as_i64).unwrap_or(-1);
  let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
  if name.is_empty() || !ATTACHMENT_EXTS.contains(&ext.as_str()) {
    return Err(format!("附件类型不允许（仅 {}）", ATTACHMENT_EXTS.join("/")));
  }
  if !(0..=MAX_ATTACHMENT_BYTES).contains(&size) {
    return Err("附件大小需在 0~10MB 内".into());
  }
  // Metadata placeholder only: content is never stored, opened or executed.
  Ok(json!({"name": clean(name, 120), "size": size,
            "mime": clean(att.get("mime").and_then(Value::as_str).unwrap_or(""), 80),
            "placeholder": true}))
}

// ---------- inputs ----------
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerInput {
  pub id: Option<String>,
  pub name: String,
  pub kind: String,
  pub specialty: Option<String>,
  pub color: Option<String>,
  pub status: Option<String>,
  pub enabled: Option<bool>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskInput {
  pub id: Option<String>,
  pub title: String,
  pub description: Option<String>,
  pub worker_id: Option<String>,
  pub priority: Option<String>,
  pub parent_id: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskPatch {
  pub title: Option<String>,
  pub description: Option<String>,
  pub worker_id: Option<Option<String>>,
  pub status: Option<String>,
  pub progress: Option<i64>,
  pub result: Option<String>,
  pub priority: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalInput {
  pub applicant: String,
  pub title: String,
  pub background: Option<String>,
  pub options: Option<Vec<String>>,
  pub recommendation: Option<String>,
  pub cc: Option<Vec<String>>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportInput {
  pub worker_id: String,
  pub date: String,
  pub arrangement: Option<String>,
  pub progress: Option<String>,
  pub completion: Option<String>,
  pub blockers: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationInput {
  pub kind: Option<String>,
  pub ref_id: Option<String>,
  pub title: String,
  pub body: Option<String>,
  pub recipients: Option<Vec<String>>,
  pub cc: Option<Vec<String>>,
  pub attachment: Option<Value>,
}

fn guard(webview: &tauri::Webview) -> Result<(), String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以访问调度台".into());
  }
  Ok(())
}

#[tauri::command]
pub fn dispatch_get_board(
  webview: tauri::Webview,
  store: State<'_, std::sync::Arc<DispatchStore>>,
) -> Result<Board, String> {
  guard(&webview)?;
  store.ready()?;
  let conn = store.conn.lock().map_err(|_| "调度台锁异常".to_string())?;
  board(&conn)
}

#[tauri::command]
pub fn dispatch_upsert_worker(
  webview: tauri::Webview,
  store: State<'_, std::sync::Arc<DispatchStore>>,
  actor: String,
  input: WorkerInput,
) -> Result<Worker, String> {
  guard(&webview)?;
  store.ready()?;
  let name = clean(&input.name, 60);
  if name.is_empty() {
    return Err("席位名称不能为空".into());
  }
  if !matches!(input.kind.as_str(), "agent" | "external" | "human") {
    return Err("席位类型须为 agent/external/human".into());
  }
  let status = input.status.clone().unwrap_or_else(|| "unknown".into());
  if !matches!(status.as_str(), "online" | "busy" | "offline" | "stopped" | "unknown") {
    return Err("席位状态无效".into());
  }
  let id = input.id.clone().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| new_id("w"));
  if id == BOSS_WORKER_ID && input.kind != "human" {
    return Err("姚总拍板席位类型不可更改".into());
  }
  let conn = store.conn.lock().map_err(|_| "调度台锁异常".to_string())?;
  let now = now_ms();
  let role = if id == BOSS_WORKER_ID { "boss" } else { "worker" };
  conn
    .execute(
      "INSERT INTO dispatch_workers(id,name,kind,specialty,color,status,role,enabled,created_at,updated_at)
       VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?9)
       ON CONFLICT(id) DO UPDATE SET name=?2,kind=?3,specialty=?4,color=?5,status=?6,enabled=?8,updated_at=?9",
      params![id, name, input.kind, clean(input.specialty.as_deref().unwrap_or(""), 120),
              clean(input.color.as_deref().unwrap_or(""), 32), status, role,
              input.enabled.unwrap_or(true) as i64, now],
    )
    .map_err(|e| e.to_string())?;
  DispatchStore::event(&conn, &actor, "upsert_worker", "worker", &id, &name);
  get_worker(&conn, &id)
}

#[tauri::command]
pub fn dispatch_delete_worker(
  webview: tauri::Webview,
  store: State<'_, std::sync::Arc<DispatchStore>>,
  actor: String,
  id: String,
) -> Result<(), String> {
  guard(&webview)?;
  store.ready()?;
  if id == BOSS_WORKER_ID {
    return Err("姚总拍板席位不可删除".into());
  }
  let conn = store.conn.lock().map_err(|_| "调度台锁异常".to_string())?;
  let open: i64 = conn
    .query_row(
      "SELECT COUNT(*) FROM dispatch_tasks WHERE worker_id=?1 AND status NOT IN ('done','stopped')",
      params![id], |r| r.get(0),
    )
    .map_err(|e| e.to_string())?;
  if open > 0 {
    return Err(format!("席位仍有 {open} 个未完成任务，不能删除"));
  }
  conn.execute("DELETE FROM dispatch_workers WHERE id=?1", params![id]).map_err(|e| e.to_string())?;
  DispatchStore::event(&conn, &actor, "delete_worker", "worker", &id, "");
  Ok(())
}

#[tauri::command]
pub fn dispatch_create_task(
  webview: tauri::Webview,
  store: State<'_, std::sync::Arc<DispatchStore>>,
  actor: String,
  input: TaskInput,
) -> Result<Task, String> {
  guard(&webview)?;
  store.ready()?;
  let title = clean(&input.title, 200);
  if title.is_empty() {
    return Err("任务标题不能为空".into());
  }
  let conn = store.conn.lock().map_err(|_| "调度台锁异常".to_string())?;
  if let Some(wid) = &input.worker_id {
    get_worker(&conn, wid)?;
  }
  let id = input.id.clone().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| new_id("t"));
  let now = now_ms();
  conn
    .execute(
      "INSERT INTO dispatch_tasks(id,title,description,worker_id,status,progress,result,priority,parent_id,created_at,updated_at)
       VALUES(?1,?2,?3,?4,'queued',0,'',?5,?6,?7,?7)",
      params![id, title, clean(input.description.as_deref().unwrap_or(""), 4000),
              input.worker_id, input.priority.clone().unwrap_or_else(|| "normal".into()),
              input.parent_id, now],
    )
    .map_err(|e| e.to_string())?;
  DispatchStore::event(&conn, &actor, "create_task", "task", &id, &title);
  get_task(&conn, &id)
}

#[tauri::command]
pub fn dispatch_update_task(
  webview: tauri::Webview,
  store: State<'_, std::sync::Arc<DispatchStore>>,
  actor: String,
  id: String,
  patch: TaskPatch,
) -> Result<Task, String> {
  guard(&webview)?;
  store.ready()?;
  let conn = store.conn.lock().map_err(|_| "调度台锁异常".to_string())?;
  let mut task = get_task(&conn, &id)?;
  if let Some(s) = &patch.status {
    if !valid_transition(&task.status, s) {
      return Err(format!("状态流转不允许: {} -> {}", task.status, s));
    }
    task.status = s.clone();
    if s == "done" {
      task.progress = 100;
    }
  }
  if let Some(t) = &patch.title {
    let t = clean(t, 200);
    if t.is_empty() { return Err("任务标题不能为空".into()); }
    task.title = t;
  }
  if let Some(d) = &patch.description { task.description = clean(d, 4000); }
  if let Some(w) = &patch.worker_id {
    if let Some(wid) = w { get_worker(&conn, wid)?; }
    task.worker_id = w.clone();
  }
  if let Some(p) = patch.progress { task.progress = p.clamp(0, 100); }
  if let Some(r) = &patch.result { task.result = clean(r, 8000); }
  if let Some(p) = &patch.priority { task.priority = clean(p, 16); }
  task.updated_at = now_ms();
  conn
    .execute(
      "UPDATE dispatch_tasks SET title=?2,description=?3,worker_id=?4,status=?5,progress=?6,result=?7,priority=?8,updated_at=?9 WHERE id=?1",
      params![task.id, task.title, task.description, task.worker_id, task.status,
              task.progress, task.result, task.priority, task.updated_at],
    )
    .map_err(|e| e.to_string())?;
  DispatchStore::event(&conn, &actor, "update_task", "task", &id, &task.status);
  Ok(task)
}

#[tauri::command]
pub fn dispatch_delete_task(
  webview: tauri::Webview,
  store: State<'_, std::sync::Arc<DispatchStore>>,
  actor: String,
  id: String,
) -> Result<(), String> {
  guard(&webview)?;
  store.ready()?;
  let conn = store.conn.lock().map_err(|_| "调度台锁异常".to_string())?;
  conn.execute("DELETE FROM dispatch_tasks WHERE id=?1 OR parent_id=?1", params![id])
    .map_err(|e| e.to_string())?;
  DispatchStore::event(&conn, &actor, "delete_task", "task", &id, "");
  Ok(())
}

#[tauri::command]
pub fn dispatch_dispatch_task(
  webview: tauri::Webview,
  store: State<'_, std::sync::Arc<DispatchStore>>,
  actor: String,
  id: String,
) -> Result<DispatchResult, String> {
  guard(&webview)?;
  store.ready()?;
  let conn = store.conn.lock().map_err(|_| "调度台锁异常".to_string())?;
  let task = get_task(&conn, &id)?;
  let worker = match &task.worker_id {
    Some(wid) => Some(get_worker(&conn, wid)?),
    None => None,
  };
  let mode = dispatch_gate(&task, worker.as_ref())?;
  let w = worker.unwrap();
  if !valid_transition(&task.status, "running") {
    return Err(format!("状态 {} 不能派发", task.status));
  }
  let now = now_ms();
  conn
    .execute("UPDATE dispatch_tasks SET status='running',updated_at=?2 WHERE id=?1", params![id, now])
    .map_err(|e| e.to_string())?;
  let slip = if mode == "external_slip" {
    Some(format!(
      "【派单单】\n任务：{}\n负责人席位：{}（external）\n说明：{}\n优先级：{}\n任务ID：{}\n回填：完成后在本机调度台回填结果。",
      task.title, w.name,
      if task.description.is_empty() { "（无）" } else { &task.description },
      task.priority, task.id
    ))
  } else {
    None
  };
  DispatchStore::event(&conn, &actor, "dispatch_task", "task", &id,
                       &format!("mode={mode} worker={}", w.name));
  Ok(DispatchResult { task: get_task(&conn, &id)?, mode: mode.into(), slip })
}

#[tauri::command]
pub fn dispatch_report_result(
  webview: tauri::Webview,
  store: State<'_, std::sync::Arc<DispatchStore>>,
  actor: String,
  id: String,
  result: String,
  complete: bool,
) -> Result<Task, String> {
  guard(&webview)?;
  store.ready()?;
  let conn = store.conn.lock().map_err(|_| "调度台锁异常".to_string())?;
  let task = get_task(&conn, &id)?;
  let to = if complete { "review" } else { &task.status };
  if task.status == "done" {
    return Err("任务已完成，不能回填".into());
  }
  if complete && !valid_transition(&task.status, "review") {
    return Err(format!("状态 {} 不能回填待验收（先派发/恢复）", task.status));
  }
  let now = now_ms();
  conn
    .execute(
      "UPDATE dispatch_tasks SET result=?2,status=?3,progress=CASE WHEN ?4 THEN 100 ELSE progress END,updated_at=?5 WHERE id=?1",
      params![id, clean(&result, 8000), to, complete as i64, now],
    )
    .map_err(|e| e.to_string())?;
  DispatchStore::event(&conn, &actor, "report_result", "task", &id, if complete { "review" } else { "progress" });
  get_task(&conn, &id)
}

// ---------- P2 approvals / reports / notifications ----------
#[tauri::command]
pub fn dispatch_submit_approval(
  webview: tauri::Webview,
  store: State<'_, std::sync::Arc<DispatchStore>>,
  input: ApprovalInput,
) -> Result<Approval, String> {
  guard(&webview)?;
  store.ready()?;
  let title = clean(&input.title, 200);
  if title.is_empty() || input.applicant.trim().is_empty() {
    return Err("审批标题与申请人不能为空".into());
  }
  let conn = store.conn.lock().map_err(|_| "调度台锁异常".to_string())?;
  let id = new_id("a");
  let now = now_ms();
  conn
    .execute(
      "INSERT INTO dispatch_approvals(id,applicant,title,background,options_json,recommendation,status,cc_json,comments_json,created_at,updated_at)
       VALUES(?1,?2,?3,?4,?5,?6,'pending_summary',?7,'[]',?8,?8)",
      params![id, clean(&input.applicant, 60), title,
              clean(input.background.as_deref().unwrap_or(""), 4000),
              serde_json::to_string(&input.options.clone().unwrap_or_default()).unwrap(),
              clean(input.recommendation.as_deref().unwrap_or(""), 1000),
              serde_json::to_string(&input.cc.clone().unwrap_or_default()).unwrap(), now],
    )
    .map_err(|e| e.to_string())?;
  DispatchStore::event(&conn, &input.applicant, "submit_approval", "approval", &id, &title);
  get_approval(&conn, &id)
}

#[tauri::command]
pub fn dispatch_summarize_approval(
  webview: tauri::Webview,
  store: State<'_, std::sync::Arc<DispatchStore>>,
  actor: String,
  id: String,
  recommendation: Option<String>,
) -> Result<Approval, String> {
  guard(&webview)?;
  store.ready()?;
  let conn = store.conn.lock().map_err(|_| "调度台锁异常".to_string())?;
  let a = get_approval(&conn, &id)?;
  if a.status != "pending_summary" {
    return Err(format!("审批状态 {} 不能汇总（仅待汇总）", a.status));
  }
  conn
    .execute(
      "UPDATE dispatch_approvals SET status='pending_decision',recommendation=CASE WHEN ?2='' THEN recommendation ELSE ?2 END,updated_at=?3 WHERE id=?1",
      params![id, clean(recommendation.as_deref().unwrap_or(""), 1000), now_ms()],
    )
    .map_err(|e| e.to_string())?;
  DispatchStore::event(&conn, &actor, "summarize_approval", "approval", &id, "");
  get_approval(&conn, &id)
}

/// Only the boss seat (姚总) may decide. `actor` is a worker id; anything
/// else — including a forged name string — is refused.
pub fn decide_gate(actor_worker: Option<&Worker>, approval: &Approval, decision: &str) -> Result<(), String> {
  if !matches!(decision, "allowed" | "disallowed" | "revise") {
    return Err("拍板结论须为 allowed/disallowed/revise".into());
  }
  match actor_worker {
    Some(w) if w.role == "boss" && w.id == BOSS_WORKER_ID => {}
    _ => return Err("仅姚总席位可拍板审批".into()),
  }
  if approval.status != "pending_decision" {
    return Err(format!("审批状态 {} 不能拍板（仅待拍板）", approval.status));
  }
  Ok(())
}

#[tauri::command]
pub fn dispatch_decide_approval(
  webview: tauri::Webview,
  store: State<'_, std::sync::Arc<DispatchStore>>,
  actor: String,
  id: String,
  decision: String,
  note: Option<String>,
) -> Result<Approval, String> {
  guard(&webview)?;
  store.ready()?;
  let conn = store.conn.lock().map_err(|_| "调度台锁异常".to_string())?;
  let a = get_approval(&conn, &id)?;
  let actor_worker = get_worker(&conn, &actor).ok();
  decide_gate(actor_worker.as_ref(), &a, &decision)?;
  conn
    .execute(
      "UPDATE dispatch_approvals SET status=?2,decided_by=?3,decision_note=?4,updated_at=?5 WHERE id=?1",
      params![id, decision, actor, clean(note.as_deref().unwrap_or(""), 1000), now_ms()],
    )
    .map_err(|e| e.to_string())?;
  DispatchStore::event(&conn, &actor, "decide_approval", "approval", &id, &decision);
  get_approval(&conn, &id)
}

#[tauri::command]
pub fn dispatch_withdraw_approval(
  webview: tauri::Webview,
  store: State<'_, std::sync::Arc<DispatchStore>>,
  actor: String,
  id: String,
) -> Result<Approval, String> {
  guard(&webview)?;
  store.ready()?;
  let conn = store.conn.lock().map_err(|_| "调度台锁异常".to_string())?;
  let a = get_approval(&conn, &id)?;
  if actor != a.applicant && actor != BOSS_WORKER_ID {
    return Err("仅申请人或姚总可撤回审批".into());
  }
  if !matches!(a.status.as_str(), "pending_summary" | "pending_decision") {
    return Err(format!("审批状态 {} 不能撤回", a.status));
  }
  conn
    .execute("UPDATE dispatch_approvals SET status='withdrawn',updated_at=?2 WHERE id=?1",
             params![id, now_ms()])
    .map_err(|e| e.to_string())?;
  DispatchStore::event(&conn, &actor, "withdraw_approval", "approval", &id, "");
  get_approval(&conn, &id)
}

#[tauri::command]
pub fn dispatch_comment(
  webview: tauri::Webview,
  store: State<'_, std::sync::Arc<DispatchStore>>,
  actor: String,
  entity: String, // approval | notification
  id: String,
  text: String,
  cc: Option<Vec<String>>,
) -> Result<Value, String> {
  guard(&webview)?;
  store.ready()?;
  let text = clean(&text, 2000);
  if text.is_empty() {
    return Err("评论不能为空".into());
  }
  let conn = store.conn.lock().map_err(|_| "调度台锁异常".to_string())?;
  let comment = json!({"actor": actor, "text": text, "at": now_ms()});
  match entity.as_str() {
    "approval" => {
      let mut a = get_approval(&conn, &id)?;
      a.comments.push(comment);
      if let Some(cc) = cc { a.cc = cc; }
      conn.execute(
        "UPDATE dispatch_approvals SET comments_json=?2,cc_json=?3,updated_at=?4 WHERE id=?1",
        params![id, serde_json::to_string(&a.comments).unwrap(),
                serde_json::to_string(&a.cc).unwrap(), now_ms()],
      ).map_err(|e| e.to_string())?;
      DispatchStore::event(&conn, &actor, "comment", "approval", &id, "");
      Ok(serde_json::to_value(get_approval(&conn, &id)?).unwrap())
    }
    "notification" => {
      let mut n = get_notif(&conn, &id)?;
      n.comments.push(comment);
      if let Some(cc) = cc { n.cc = cc; }
      conn.execute(
        "UPDATE dispatch_notifications SET comments_json=?2,cc_json=?3,updated_at=?4 WHERE id=?1",
        params![id, serde_json::to_string(&n.comments).unwrap(),
                serde_json::to_string(&n.cc).unwrap(), now_ms()],
      ).map_err(|e| e.to_string())?;
      DispatchStore::event(&conn, &actor, "comment", "notification", &id, "");
      Ok(serde_json::to_value(get_notif(&conn, &id)?).unwrap())
    }
    _ => Err("评论对象须为 approval/notification".into()),
  }
}

#[tauri::command]
pub fn dispatch_upsert_daily_report(
  webview: tauri::Webview,
  store: State<'_, std::sync::Arc<DispatchStore>>,
  actor: String,
  input: ReportInput,
) -> Result<DailyReport, String> {
  guard(&webview)?;
  store.ready()?;
  if input.date.len() != 10 || !input.date.chars().all(|c| c.is_ascii_digit() || c == '-') {
    return Err("日报日期须为 YYYY-MM-DD".into());
  }
  let conn = store.conn.lock().map_err(|_| "调度台锁异常".to_string())?;
  get_worker(&conn, &input.worker_id)?;
  let now = now_ms();
  conn
    .execute(
      "INSERT INTO dispatch_daily_reports(id,worker_id,date,arrangement,progress,completion,blockers,created_at,updated_at)
       VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?8)
       ON CONFLICT(worker_id,date) DO UPDATE SET arrangement=?4,progress=?5,completion=?6,blockers=?7,updated_at=?8",
      params![new_id("r"), input.worker_id, input.date,
              clean(input.arrangement.as_deref().unwrap_or(""), 2000),
              clean(input.progress.as_deref().unwrap_or(""), 2000),
              clean(input.completion.as_deref().unwrap_or(""), 2000),
              clean(input.blockers.as_deref().unwrap_or(""), 2000), now],
    )
    .map_err(|e| e.to_string())?;
  DispatchStore::event(&conn, &actor, "daily_report", "daily_report", &input.worker_id, &input.date);
  conn
    .query_row(
      &format!("SELECT {REPORT_COLS} FROM dispatch_daily_reports WHERE worker_id=?1 AND date=?2"),
      params![input.worker_id, input.date], report_row,
    )
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn dispatch_create_notification(
  webview: tauri::Webview,
  store: State<'_, std::sync::Arc<DispatchStore>>,
  actor: String,
  input: NotificationInput,
) -> Result<Notification, String> {
  guard(&webview)?;
  store.ready()?;
  let kind = input.kind.clone().unwrap_or_else(|| "notice".into());
  if !matches!(kind.as_str(), "notice" | "urge" | "cc" | "comment") {
    return Err("通知类型须为 notice/urge/cc/comment".into());
  }
  let title = clean(&input.title, 200);
  if title.is_empty() {
    return Err("通知标题不能为空".into());
  }
  let attachment = match &input.attachment {
    Some(a) => Some(validate_attachment(a)?),
    None => None,
  };
  let conn = store.conn.lock().map_err(|_| "调度台锁异常".to_string())?;
  let id = new_id("n");
  let now = now_ms();
  conn
    .execute(
      "INSERT INTO dispatch_notifications(id,kind,ref_id,title,body,recipients_json,cc_json,comments_json,attachment_json,status,read_by_json,created_at,updated_at)
       VALUES(?1,?2,?3,?4,?5,?6,?7,'[]',?8,'active','[]',?9,?9)",
      params![id, kind, clean(input.ref_id.as_deref().unwrap_or(""), 80), title,
              clean(input.body.as_deref().unwrap_or(""), 4000),
              serde_json::to_string(&input.recipients.clone().unwrap_or_default()).unwrap(),
              serde_json::to_string(&input.cc.clone().unwrap_or_default()).unwrap(),
              attachment.map(|a| a.to_string()), now],
    )
    .map_err(|e| e.to_string())?;
  DispatchStore::event(&conn, &actor, "create_notification", "notification", &id, &kind);
  get_notif(&conn, &id)
}

#[tauri::command]
pub fn dispatch_notification_action(
  webview: tauri::Webview,
  store: State<'_, std::sync::Arc<DispatchStore>>,
  actor: String,
  id: String,
  action: String, // withdraw | urge | read
) -> Result<Notification, String> {
  guard(&webview)?;
  store.ready()?;
  let conn = store.conn.lock().map_err(|_| "调度台锁异常".to_string())?;
  let n = get_notif(&conn, &id)?;
  match action.as_str() {
    "withdraw" => {
      if n.status != "active" {
        return Err("通知已撤回".into());
      }
      conn.execute("UPDATE dispatch_notifications SET status='withdrawn',updated_at=?2 WHERE id=?1",
                   params![id, now_ms()]).map_err(|e| e.to_string())?;
      DispatchStore::event(&conn, &actor, "withdraw_notification", "notification", &id, "");
      get_notif(&conn, &id)
    }
    "read" => {
      let mut read_by = n.read_by.clone();
      if !read_by.contains(&actor) {
        read_by.push(actor.clone());
      }
      conn.execute("UPDATE dispatch_notifications SET read_by_json=?2,updated_at=?3 WHERE id=?1",
                   params![id, serde_json::to_string(&read_by).unwrap(), now_ms()])
        .map_err(|e| e.to_string())?;
      get_notif(&conn, &id)
    }
    "urge" => {
      if n.status != "active" {
        return Err("已撤回通知不能催办".into());
      }
      let urge_id = new_id("n");
      let now = now_ms();
      conn.execute(
        "INSERT INTO dispatch_notifications(id,kind,ref_id,title,body,recipients_json,cc_json,comments_json,attachment_json,status,read_by_json,created_at,updated_at)
         VALUES(?1,'urge',?2,?3,?4,?5,?6,'[]',NULL,'active','[]',?7,?7)",
        params![urge_id, id, clean(&format!("催办：{}", n.title), 200),
                "请尽快处理并回填进度。", serde_json::to_string(&n.recipients).unwrap(),
                serde_json::to_string(&n.cc).unwrap(), now],
      ).map_err(|e| e.to_string())?;
      DispatchStore::event(&conn, &actor, "urge_notification", "notification", &id, "");
      get_notif(&conn, &urge_id)
    }
    _ => Err("通知动作须为 withdraw/urge/read".into()),
  }
}

// ---------- P4 import (Space export JSON) ----------
pub fn map_task_status(s: &str) -> Option<&'static str> {
  Some(match s {
    "queued" | "todo" | "pending" | "待派发" | "待办" => "queued",
    "running" | "doing" | "in_progress" | "进行中" => "running",
    "review" | "待验收" => "review",
    "done" | "completed" | "已完成" => "done",
    "blocked" | "阻塞" => "blocked",
    "stopped" | "已停止" => "stopped",
    _ => return None,
  })
}
pub fn map_approval_status(s: &str) -> Option<&'static str> {
  Some(match s {
    "pending_summary" | "待汇总" => "pending_summary",
    "pending_decision" | "pending" | "待拍板" | "待审批" => "pending_decision",
    "allowed" | "approved" | "已批准" => "allowed",
    "disallowed" | "rejected" | "已驳回" => "disallowed",
    "revise" | "退回修改" => "revise",
    "withdrawn" | "已撤回" => "withdrawn",
    _ => return None,
  })
}

/// Validate + import a Space board export. Idempotent upsert by id;
/// returns a reconciliation report (in / imported / skipped + errors).
pub fn import_board(conn: &Connection, raw: &Value, actor: &str) -> Result<Value, String> {
  let obj = raw.as_object().ok_or("导入内容须为 JSON 对象")?;
  let arr = |k: &str| -> Vec<Value> {
    obj.get(k).and_then(Value::as_array).cloned().unwrap_or_default()
  };
  let (workers, tasks, approvals) = (arr("workers"), arr("tasks"), arr("approvals"));
  let mut errors: Vec<String> = Vec::new();
  let (mut w_ok, mut t_ok, mut a_ok) = (0usize, 0usize, 0usize);
  let now = now_ms();
  for (i, w) in workers.iter().enumerate() {
    let id = w.get("id").and_then(Value::as_str).unwrap_or("");
    let name = w.get("name").and_then(Value::as_str).unwrap_or("");
    let kind = w.get("kind").and_then(Value::as_str).unwrap_or("agent");
    if id.is_empty() || name.is_empty() || !matches!(kind, "agent" | "external" | "human") {
      errors.push(format!("workers[{i}]: 缺 id/name 或 kind 无效"));
      continue;
    }
    let status = w.get("status").and_then(Value::as_str).unwrap_or("unknown");
    let status = if matches!(status, "online" | "busy" | "offline" | "stopped" | "unknown") { status } else { "unknown" };
    let role = if id == BOSS_WORKER_ID { "boss" } else { "worker" };
    match conn.execute(
      "INSERT INTO dispatch_workers(id,name,kind,specialty,color,status,role,enabled,created_at,updated_at)
       VALUES(?1,?2,?3,?4,?5,?6,?7,1,?8,?8)
       ON CONFLICT(id) DO UPDATE SET name=?2,kind=?3,specialty=?4,color=?5,status=?6,updated_at=?8",
      params![id, clean(name, 60), kind,
              clean(w.get("specialty").and_then(Value::as_str).unwrap_or(""), 120),
              clean(w.get("color").and_then(Value::as_str).unwrap_or(""), 32),
              status, role, now],
    ) {
      Ok(_) => w_ok += 1,
      Err(e) => errors.push(format!("workers[{i}]: {e}")),
    }
  }
  for (i, t) in tasks.iter().enumerate() {
    let id = t.get("id").and_then(Value::as_str).unwrap_or("");
    let title = t.get("title").and_then(Value::as_str).unwrap_or("");
    let status_raw = t.get("status").and_then(Value::as_str).unwrap_or("queued");
    let Some(status) = map_task_status(status_raw) else {
      errors.push(format!("tasks[{i}]: 状态无法映射: {status_raw}"));
      continue;
    };
    if id.is_empty() || title.is_empty() {
      errors.push(format!("tasks[{i}]: 缺 id/title"));
      continue;
    }
    let worker_id = t.get("workerId").or_else(|| t.get("worker_id")).and_then(Value::as_str);
    if let Some(wid) = worker_id {
      if get_worker(conn, wid).is_err() {
        errors.push(format!("tasks[{i}]: 指派席位不存在: {wid}"));
        continue;
      }
    }
    let progress = t.get("progress").and_then(Value::as_i64).unwrap_or(0).clamp(0, 100);
    match conn.execute(
      "INSERT INTO dispatch_tasks(id,title,description,worker_id,status,progress,result,priority,parent_id,created_at,updated_at)
       VALUES(?1,?2,?3,?4,?5,?6,?7,'normal',NULL,?8,?8)
       ON CONFLICT(id) DO UPDATE SET title=?2,description=?3,worker_id=?4,status=?5,progress=?6,result=?7,updated_at=?8",
      params![id, clean(title, 200),
              clean(t.get("description").and_then(Value::as_str).unwrap_or(""), 4000),
              worker_id, status, progress,
              clean(t.get("result").and_then(Value::as_str).unwrap_or(""), 8000), now],
    ) {
      Ok(_) => t_ok += 1,
      Err(e) => errors.push(format!("tasks[{i}]: {e}")),
    }
  }
  for (i, a) in approvals.iter().enumerate() {
    let id = a.get("id").and_then(Value::as_str).unwrap_or("");
    let title = a.get("title").and_then(Value::as_str).unwrap_or("");
    let status_raw = a.get("status").and_then(Value::as_str).unwrap_or("pending_summary");
    let Some(status) = map_approval_status(status_raw) else {
      errors.push(format!("approvals[{i}]: 状态无法映射: {status_raw}"));
      continue;
    };
    if id.is_empty() || title.is_empty() {
      errors.push(format!("approvals[{i}]: 缺 id/title"));
      continue;
    }
    let cc = a.get("cc").cloned().unwrap_or_else(|| json!([]));
    let comments = a.get("comments").cloned().unwrap_or_else(|| json!([]));
    let options = a.get("options").cloned().unwrap_or_else(|| json!([]));
    match conn.execute(
      "INSERT INTO dispatch_approvals(id,applicant,title,background,options_json,recommendation,status,cc_json,comments_json,created_at,updated_at)
       VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?10)
       ON CONFLICT(id) DO UPDATE SET applicant=?2,title=?3,background=?4,options_json=?5,recommendation=?6,status=?7,cc_json=?8,comments_json=?9,updated_at=?10",
      params![id, clean(a.get("applicant").and_then(Value::as_str).unwrap_or(""), 60),
              clean(title, 200),
              clean(a.get("background").and_then(Value::as_str).unwrap_or(""), 4000),
              options.to_string(),
              clean(a.get("recommendation").and_then(Value::as_str).unwrap_or(""), 1000),
              status, cc.to_string(), comments.to_string(), now],
    ) {
      Ok(_) => a_ok += 1,
      Err(e) => errors.push(format!("approvals[{i}]: {e}")),
    }
  }
  let report = json!({
    "workers": {"in": workers.len(), "imported": w_ok, "skipped": workers.len() - w_ok},
    "tasks": {"in": tasks.len(), "imported": t_ok, "skipped": tasks.len() - t_ok},
    "approvals": {"in": approvals.len(), "imported": a_ok, "skipped": approvals.len() - a_ok},
    "errors": errors,
    "reconciled": errors.is_empty(),
  });
  DispatchStore::event(conn, actor, "import_board", "board", "", &report.to_string());
  Ok(report)
}

#[tauri::command]
pub fn dispatch_import_board(
  webview: tauri::Webview,
  store: State<'_, std::sync::Arc<DispatchStore>>,
  actor: String,
  json_text: String,
) -> Result<Value, String> {
  guard(&webview)?;
  store.ready()?;
  if json_text.len() > 5 * 1024 * 1024 {
    return Err("导入 JSON 超过 5MB 上限".into());
  }
  let raw: Value = serde_json::from_str(&json_text).map_err(|e| format!("JSON 解析失败: {e}"))?;
  let conn = store.conn.lock().map_err(|_| "调度台锁异常".to_string())?;
  import_board(&conn, &raw, &actor)
}

/// Open (or reuse) the store for the running app. Called once in setup.
pub fn init_store(app: &AppHandle) -> std::sync::Arc<DispatchStore> {
  let dir = app
    .path()
    .app_data_dir()
    .unwrap_or_else(|_| std::env::temp_dir().join("mry-labs"));
  std::sync::Arc::new(DispatchStore::open(&dir))
}

#[cfg(test)]
mod tests {
  use super::*;

  fn worker(kind: &str, status: &str) -> Worker {
    Worker {
      id: "w1".into(), name: "Lotus".into(), kind: kind.into(), specialty: "".into(),
      color: "".into(), status: status.into(), role: "worker".into(), enabled: true,
      created_at: 0, updated_at: 0,
    }
  }
  fn task(status: &str, worker_id: Option<&str>) -> Task {
    Task {
      id: "t1".into(), title: "x".into(), description: "".into(),
      worker_id: worker_id.map(str::to_string), status: status.into(), progress: 0,
      result: "".into(), priority: "normal".into(), parent_id: None,
      created_at: 0, updated_at: 0,
    }
  }

  #[test]
  fn dispatch_state_machine() {
    assert_eq!(dispatch_gate(&task("queued", Some("w1")), Some(&worker("agent", "online"))).unwrap(), "agent");
    assert_eq!(dispatch_gate(&task("queued", Some("w1")), Some(&worker("external", "busy"))).unwrap(), "external_slip");
    assert!(dispatch_gate(&task("done", Some("w1")), Some(&worker("agent", "online"))).is_err());
    assert!(dispatch_gate(&task("stopped", Some("w1")), Some(&worker("agent", "online"))).is_err());
    assert!(dispatch_gate(&task("running", Some("w1")), Some(&worker("agent", "online"))).is_err());
    assert!(dispatch_gate(&task("queued", None), None).is_err()); // 未指派
    assert!(dispatch_gate(&task("queued", Some("w1")), Some(&worker("agent", "stopped"))).is_err());
    assert!(dispatch_gate(&task("queued", Some("w1")), Some(&worker("agent", "offline"))).is_err());
    assert!(dispatch_gate(&task("queued", Some("boss")), Some(&worker("human", "online"))).is_err());
    let mut disabled = worker("agent", "online");
    disabled.enabled = false;
    assert!(dispatch_gate(&task("queued", Some("w1")), Some(&disabled)).is_err());
    assert!(valid_transition("queued", "running"));
    assert!(valid_transition("review", "done"));
    assert!(!valid_transition("done", "running"));
    assert!(!valid_transition("queued", "done"));
    assert!(!valid_transition("queued", "review"));
  }

  #[test]
  fn approval_only_boss_decides() {
    let store = DispatchStore::open_memory();
    let conn = store.conn.lock().unwrap();
    let boss = get_worker(&conn, BOSS_WORKER_ID).unwrap();
    assert_eq!(boss.role, "boss");
    let approval = Approval {
      id: "a1".into(), applicant: "Baxter".into(), title: "x".into(), background: "".into(),
      options: vec![], recommendation: "".into(), status: "pending_decision".into(),
      cc: vec![], comments: vec![], decided_by: "".into(), decision_note: "".into(),
      created_at: 0, updated_at: 0,
    };
    assert!(decide_gate(Some(&boss), &approval, "allowed").is_ok());
    assert!(decide_gate(Some(&worker("agent", "online")), &approval, "allowed").is_err());
    assert!(decide_gate(None, &approval, "allowed").is_err());
    let mut early = approval.clone();
    early.status = "pending_summary".into();
    assert!(decide_gate(Some(&boss), &early, "allowed").is_err());
    assert!(decide_gate(Some(&boss), &approval, "maybe").is_err());
  }

  #[test]
  fn attachment_placeholder_limits() {
    assert!(validate_attachment(&json!({"name":"a.pdf","size":1024})).is_ok());
    assert!(validate_attachment(&json!({"name":"a.exe","size":1024})).is_err());
    assert!(validate_attachment(&json!({"name":"a.pdf","size":99_000_000})).is_err());
  }

  #[test]
  fn import_reconciliation() {
    let store = DispatchStore::open_memory();
    let conn = store.conn.lock().unwrap();
    let raw = json!({
      "workers": [
        {"id":"lotus","name":"Lotus","kind":"agent","status":"online"},
        {"id":"ext1","name":"外部","kind":"external"},
        {"id":"","name":"bad","kind":"agent"}
      ],
      "tasks": [
        {"id":"t1","title":"做事","workerId":"lotus","status":"doing","progress":40},
        {"id":"t2","title":"坏状态","status":"weird"},
        {"id":"t3","title":"无席位","workerId":"ghost","status":"todo"}
      ],
      "approvals": [
        {"id":"a1","applicant":"Baxter","title":"批一下","status":"待拍板"}
      ]
    });
    let report = import_board(&conn, &raw, "test").unwrap();
    assert_eq!(report["workers"]["imported"], 2);
    assert_eq!(report["workers"]["skipped"], 1);
    assert_eq!(report["tasks"]["imported"], 1);
    assert_eq!(report["tasks"]["skipped"], 2);
    assert_eq!(report["approvals"]["imported"], 1);
    assert_eq!(report["reconciled"], false);
    assert_eq!(get_task(&conn, "t1").unwrap().status, "running");
    assert_eq!(get_approval(&conn, "a1").unwrap().status, "pending_decision");
    // Idempotent re-import: same counts, no duplicates.
    let again = import_board(&conn, &raw, "test").unwrap();
    assert_eq!(again["tasks"]["imported"], 1);
    let b = board(&conn).unwrap();
    assert_eq!(b.tasks.len(), 1);
    assert!(b.workers.iter().any(|w| w.id == BOSS_WORKER_ID));
  }
}
