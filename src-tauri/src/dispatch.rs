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
const SCHEMA_VERSION: i64 = 2;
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
  pub capacity: i64,  // 并发容量（空间版 capacity）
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
             status TEXT NOT NULL DEFAULT 'unknown', role TEXT NOT NULL DEFAULT 'worker', capacity INTEGER NOT NULL DEFAULT 3,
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
    // v2: capacity column for pre-existing v1 databases.
    let has_capacity: bool = conn
      .prepare("PRAGMA table_info(dispatch_workers)")
      .and_then(|mut st| {
        let rows = st.query_map([], |r| r.get::<_, String>(1))?;
        Ok(rows.filter_map(Result::ok).any(|c| c == "capacity"))
      })
      .unwrap_or(false);
    if !has_capacity {
      conn
        .execute_batch("ALTER TABLE dispatch_workers ADD COLUMN capacity INTEGER NOT NULL DEFAULT 3;")
        .map_err(|e| e.to_string())?;
    }
    if version < SCHEMA_VERSION {
      conn
        .execute_batch(&format!("PRAGMA user_version={SCHEMA_VERSION};"))
        .map_err(|e| e.to_string())?;
    }
    // Seed the boss seat (姚总) + the 8 Space seats (1:1 空间版, getboard
    // 实查 2026-12-24). INSERT OR IGNORE: never overwrites user edits.
    // specialty carries the Space role文案; color/capacity as in Space.
    let now = now_ms();
    // (id, name, kind, specialty/role, color, capacity, role)
    let seeds: [(&str, &str, &str, &str, &str, i64, &str); 9] = [
      (BOSS_WORKER_ID, "姚总", "human", "总裁/CEO 拍板席位", "#FACC15", 0, "boss"),
      ("baxter", "Baxter", "agent", "统筹负责人", "#2FD6B5", 4, "worker"),
      ("lotus", "Lotus", "agent", "中级执行复核", "#E879F9", 3, "worker"),
      ("koda", "Koda", "agent", "初级执行开发发版", "#34D399", 3, "worker"),
      ("chatgpt", "ChatGPT", "external", "策划顾问", "#7DD3FC", 5, "worker"),
      ("codex", "Codex", "external", "代码工程师", "#A78BFA", 3, "worker"),
      ("jimeng", "即梦", "external", "视觉生成", "#F5B544", 4, "worker"),
      ("libtv", "LibTV", "external", "视频生成", "#FB7185", 4, "worker"),
      ("deepseek", "DeepSeek", "external", "长文编剧", "#60A5FA", 3, "worker"),
    ];
    for (id, name, kind, specialty, color, capacity, role) in seeds {
      conn
        .execute(
          "INSERT OR IGNORE INTO dispatch_workers(id,name,kind,specialty,color,status,role,capacity,enabled,created_at,updated_at)
           VALUES(?1,?2,?3,?4,?5,'online',?6,?7,1,?8,?8)",
          params![id, name, kind, specialty, color, role, capacity, now],
        )
        .map_err(|e| e.to_string())?;
    }

    // Bundled Space board snapshot (getboard 2026-12-24): first-open /
    // empty DB must not show all-zero board. INSERT OR IGNORE by task id,
    // never overwrites local edits; manual import refreshes afterwards.
    let task_count: i64 = conn.query_row("SELECT COUNT(*) FROM dispatch_tasks", [], |r| r.get(0)).unwrap_or(0);
    if task_count == 0 {
      // (id,title,project,worker,status,progress,priority,updated_at_ms)
      let tasks: [(&str,&str,&str,&str,&str,i64,&str,i64); 12] = [
        ("59","AI 短剧生成平台（雏形已发姚总）","AI短剧","lotus","queued",0,"normal",1798073045491),
        ("30","Mr.Y Labs v0.9.23 三端已发版待验收","Mr.Y Labs","koda","review",90,"high",1798068321650),
        ("31","Mr.Y Labs Mac 三端统一","Mr.Y Labs","koda","running",80,"high",1798068261650),
        ("26","调度台和服务器移进 Labs：真实联调","AI 可视化调度台","lotus","running",55,"high",1798068201650),
        ("33","账号同步证据已补齐待核对","Mr.Y Labs","baxter","review",80,"high",1798068141650),
        ("34","沟通位置与记忆同步定版（三人讨论群聊）","协作规则","baxter","running",100,"high",1798068081650),
        ("11","工作台服务器版已部署（飞书六项齐）待验收","AI 可视化调度台","lotus","review",100,"high",1798036292883),
        ("16","Linux 桌面已通待验收","Altare 服务器","lotus","review",100,"normal",1798036232883),
        ("15","Altare 服务器备份（快照 1/3，定期未开）","Altare 服务器","lotus","running",40,"normal",1798036172883),
        ("8","赚钱项目：等客户回复（样品已发）","自主赚钱项目","baxter","blocked",70,"normal",1798036112883),
        ("9","Fiverr 国家更正申诉待提交","自主赚钱项目","baxter","blocked",30,"normal",1798036052883),
        ("7","短剧《最后一排》第一集待姚总决定","短剧《最后一排》","baxter","review",100,"normal",1798035992883),
      ];
      for (id,title,project,worker,status,progress,priority,updated) in tasks {
        let desc = format!("【项目】{project}\n空间版调度台同步快照（2026-12-24），手动导入 getboard JSON 可刷新。");
        let _ = conn.execute(
          "INSERT OR IGNORE INTO dispatch_tasks(id,title,description,worker_id,status,progress,result,priority,parent_id,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?6,'',?7,NULL,?8,?8)",
          params![id,title,desc,worker,status,progress,priority,updated],
        );
      }
    }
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
    color: r.get(4)?, status: r.get(5)?, role: r.get(6)?, capacity: r.get(7)?,
    enabled: r.get::<_, i64>(8)? != 0, created_at: r.get(9)?, updated_at: r.get(10)?,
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

const WORKER_COLS: &str = "id,name,kind,specialty,color,status,role,capacity,enabled,created_at,updated_at";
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
    workers: { let mut stmt = conn.prepare(&format!("SELECT {WORKER_COLS} FROM dispatch_workers ORDER BY CASE role WHEN 'boss' THEN 0 ELSE 1 END, rowid ASC LIMIT 500")).map_err(|e| e.to_string())?; let rows = stmt.query_map([], worker_row).map_err(|e| e.to_string())?; rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())? },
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
      | ("review", "done") | ("review", "running") | ("review", "blocked") | ("review", "stopped")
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
  pub capacity: Option<i64>,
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
      "INSERT INTO dispatch_workers(id,name,kind,specialty,color,status,role,capacity,enabled,created_at,updated_at)
       VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?10)
       ON CONFLICT(id) DO UPDATE SET name=?2,kind=?3,specialty=?4,color=?5,status=?6,capacity=?8,enabled=?9,updated_at=?10",
      params![id, name, input.kind, clean(input.specialty.as_deref().unwrap_or(""), 120),
              clean(input.color.as_deref().unwrap_or(""), 32), status, role,
              input.capacity.unwrap_or(3).clamp(0, 99),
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
    "task" => {
      let task = get_task(&conn, &id)?;
      DispatchStore::event(&conn, &actor, "comment", "task", &id,
                           &format!("{}：{}", task.title, text));
      Ok(json!({"taskId": id, "comment": comment}))
    }
    _ => Err("评论对象须为 approval/notification/task".into()),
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

/// Space getboard field helpers: ids may be numbers, timestamps may be
/// epoch-ms numbers or ISO strings, workerId may be a numeric seat id.
fn space_id(v: Option<&Value>) -> String {
  match v {
    Some(Value::String(s)) => s.trim().to_string(),
    Some(Value::Number(n)) => n.to_string(),
    _ => String::new(),
  }
}
fn space_ts(v: Option<&Value>, fallback: i64) -> i64 {
  match v {
    Some(Value::Number(n)) => {
      let x = n.as_i64().unwrap_or(fallback);
      if x > 0 && x < 10_000_000_000 { x * 1000 } else if x > 0 { x } else { fallback }
    }
    Some(Value::String(s)) => {
      // ISO-8601 subset: YYYY-MM-DD[THH:MM:SS] — days-from-civil, no chrono dep.
      let b = s.as_bytes();
      let num = |a: usize, z: usize| s.get(a..z).and_then(|x| x.parse::<i64>().ok());
      if b.len() >= 10 {
        if let (Some(y), Some(m), Some(d)) = (num(0, 4), num(5, 7), num(8, 10)) {
          let (hh, mm, ss) = (num(11, 13).unwrap_or(0), num(14, 16).unwrap_or(0), num(17, 19).unwrap_or(0));
          let yy = if m <= 2 { y - 1 } else { y };
          let era = if yy >= 0 { yy } else { yy - 399 } / 400;
          let yoe = yy - era * 400;
          let mp = (m + 9) % 12;
          let doy = (153 * mp + 2) / 5 + d - 1;
          let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
          let days = era * 146097 + doe - 719468;
          return ((days * 24 + hh) * 3600 + mm * 60 + ss) * 1000;
        }
      }
      fallback
    }
    _ => fallback,
  }
}
fn space_str<'a>(o: &'a Value, keys: &[&str]) -> &'a str {
  keys.iter().find_map(|k| o.get(k).and_then(Value::as_str)).unwrap_or("")
}

/// Validate + import a Space board export (getboard shape or Labs export).
/// Idempotent upsert by id; returns a reconciliation report.
/// Space mapping: instruction→description, expectedOutput/project/tags are
/// folded into description as 【预期产出】/【项目】/【标签】 marker lines
/// (the UI parses them back for cards/filters), numeric workerId resolves
/// through the payload's workers (id→seat), events import into the audit
/// event stream (deduped by space event id).
pub fn import_board(conn: &Connection, raw: &Value, actor: &str) -> Result<Value, String> {
  // Accept {board:{...}} / {data:{...}} wrappers from getboard relays.
  let root = raw
    .get("board")
    .filter(|v| v.is_object())
    .or_else(|| raw.get("data").filter(|v| v.is_object()))
    .unwrap_or(raw);
  let obj = root.as_object().ok_or("导入内容须为 JSON 对象")?;
  let arr = |k: &str| -> Vec<Value> {
    obj.get(k).and_then(Value::as_array).cloned().unwrap_or_default()
  };
  let (workers, tasks, approvals, events) =
    (arr("workers"), arr("tasks"), arr("approvals"), arr("events"));
  let (reports_in, notifs_in) = (arr("dailyReports"), arr("notifications"));
  let mut errors: Vec<String> = Vec::new();
  let (mut w_ok, mut t_ok, mut a_ok, mut e_ok) = (0usize, 0usize, 0usize, 0usize);
  let now = now_ms();
  // Numeric Space seat id -> Labs worker id, built from the payload itself.
  let mut seat_map: std::collections::HashMap<String, String> = Default::default();
  for (i, w) in workers.iter().enumerate() {
    let raw_id = space_id(w.get("id"));
    let name = space_str(w, &["name"]).trim();
    if raw_id.is_empty() || name.is_empty() {
      errors.push(format!("workers[{i}]: 缺 id/name"));
      continue;
    }
    // Space numeric ids land on the seeded seat of the same name when one
    // exists (Baxter/Lotus/Koda/...), else keep the numeric id as string.
    let by_name: Option<String> = conn
      .query_row("SELECT id FROM dispatch_workers WHERE name=?1", params![name], |r| r.get(0))
      .ok();
    let id = by_name.unwrap_or_else(|| raw_id.clone());
    seat_map.insert(raw_id.clone(), id.clone());
    let kind_raw = space_str(w, &["kind", "type"]);
    let kind = match kind_raw {
      "agent" | "external" | "human" => kind_raw,
      "boss" => "human",
      _ if id == BOSS_WORKER_ID => "human",
      _ => "agent",
    };
    let status = space_str(w, &["status"]);
    let status = if matches!(status, "online" | "busy" | "offline" | "stopped" | "unknown") { status } else { "online" };
    // Space role文案 (统筹负责人 etc.) lives in specialty.
    let specialty = {
      let sp = space_str(w, &["specialty", "role", "title", "description"]);
      if sp.is_empty() { name } else { sp }
    };
    let role = if id == BOSS_WORKER_ID { "boss" } else { "worker" };
    let capacity = w.get("capacity").and_then(Value::as_i64).unwrap_or(3).clamp(0, 99);
    match conn.execute(
      "INSERT INTO dispatch_workers(id,name,kind,specialty,color,status,role,capacity,enabled,created_at,updated_at)
       VALUES(?1,?2,?3,?4,?5,?6,?7,?8,1,?9,?9)
       ON CONFLICT(id) DO UPDATE SET name=?2,kind=?3,specialty=?4,color=?5,status=?6,capacity=?8,updated_at=?9",
      params![id, clean(name, 60), kind, clean(specialty, 120),
              clean(space_str(w, &["color"]), 32), status, role, capacity, now],
    ) {
      Ok(_) => w_ok += 1,
      Err(e) => errors.push(format!("workers[{i}]: {e}")),
    }
  }
  for (i, t) in tasks.iter().enumerate() {
    let id = space_id(t.get("id"));
    let title = space_str(t, &["title", "name"]).trim();
    let status_raw = {
      let s = space_str(t, &["status"]);
      if s.is_empty() { "queued" } else { s }
    };
    let Some(status) = map_task_status(status_raw) else {
      errors.push(format!("tasks[{i}]: 状态无法映射: {status_raw}"));
      continue;
    };
    if id.is_empty() || title.is_empty() {
      errors.push(format!("tasks[{i}]: 缺 id/title"));
      continue;
    }
    // workerId: numeric Space id / string id / worker name.
    let worker_raw = space_id(t.get("workerId").or_else(|| t.get("worker_id")).or_else(|| t.get("assigneeId")));
    let worker_name = space_str(t, &["workerName", "assignee", "owner"]).trim();
    let worker_id: Option<String> = if !worker_raw.is_empty() {
      let mapped = seat_map.get(&worker_raw).cloned().unwrap_or_else(|| worker_raw.clone());
      if get_worker(conn, &mapped).is_ok() {
        Some(mapped)
      } else if let Ok(by_name) = conn.query_row(
        "SELECT id FROM dispatch_workers WHERE name=?1", params![worker_raw], |r| r.get::<_, String>(0),
      ) {
        Some(by_name)
      } else {
        errors.push(format!("tasks[{i}]: 指派席位不存在: {worker_raw}"));
        continue;
      }
    } else if !worker_name.is_empty() {
      conn
        .query_row("SELECT id FROM dispatch_workers WHERE name=?1", params![worker_name], |r| r.get::<_, String>(0))
        .ok()
    } else {
      None
    };
    let progress = t.get("progress").and_then(Value::as_i64).unwrap_or(0).clamp(0, 100);
    let project = space_str(t, &["project", "projectName"]).trim();
    let expected = space_str(t, &["expectedOutput", "expected_output"]).trim();
    let tags: Vec<String> = match t.get("tags") {
      Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(|s| s.trim().to_string())).filter(|s| !s.is_empty()).collect(),
      Some(Value::String(s)) => s.split([',', '，', ' ']).map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect(),
      _ => vec![],
    };
    let instruction = space_str(t, &["instruction", "description", "detail"]).trim();
    let mut description = String::new();
    if !project.is_empty() { description.push_str(&format!("【项目】{project}\n")); }
    if !tags.is_empty() { description.push_str(&format!("【标签】{}\n", tags.join(","))); }
    if !expected.is_empty() { description.push_str(&format!("【预期产出】{expected}\n")); }
    description.push_str(instruction);
    let priority = {
      let p = space_str(t, &["priority"]).trim().to_ascii_lowercase();
      match p.as_str() {
        "high" | "p0" | "p1" | "urgent" | "高" => "high",
        "low" | "p3" | "低" => "low",
        _ => "normal",
      }
    };
    let parent_raw = space_id(t.get("parentId").or_else(|| t.get("parent_id")));
    let parent_id = if parent_raw.is_empty() { None } else { Some(parent_raw) };
    let created = space_ts(t.get("createdAt").or_else(|| t.get("created_at")), now);
    let updated = space_ts(t.get("updatedAt").or_else(|| t.get("updated_at")), now);
    match conn.execute(
      "INSERT INTO dispatch_tasks(id,title,description,worker_id,status,progress,result,priority,parent_id,created_at,updated_at)
       VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
       ON CONFLICT(id) DO UPDATE SET title=?2,description=?3,worker_id=?4,status=?5,progress=?6,result=?7,priority=?8,parent_id=?9,updated_at=?11",
      params![id, clean(title, 200), clean(&description, 4000), worker_id, status, progress,
              clean(space_str(t, &["result", "output"]), 8000), priority, parent_id, created, updated],
    ) {
      Ok(_) => t_ok += 1,
      Err(e) => errors.push(format!("tasks[{i}]: {e}")),
    }
  }
  for (i, a) in approvals.iter().enumerate() {
    let id = space_id(a.get("id"));
    let title = space_str(a, &["title"]).trim();
    let status_raw = {
      let s = space_str(a, &["status"]);
      if s.is_empty() { "pending_summary" } else { s }
    };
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
      params![id, clean(space_str(a, &["applicant"]), 60), clean(title, 200),
              clean(space_str(a, &["background"]), 4000), options.to_string(),
              clean(space_str(a, &["recommendation"]), 1000), status,
              cc.to_string(), comments.to_string(), now],
    ) {
      Ok(_) => a_ok += 1,
      Err(e) => errors.push(format!("approvals[{i}]: {e}")),
    }
  }
  // Space 最近动态 → audit events, deduped by space event id.
  for ev in events.iter() {
    let eid = space_id(ev.get("id"));
    let text = space_str(ev, &["text", "message", "title", "detail", "action"]).trim();
    if text.is_empty() {
      continue;
    }
    let entity_id = if eid.is_empty() { format!("space-{}", space_ts(ev.get("createdAt").or_else(|| ev.get("at")), now)) } else { format!("space-{eid}") };
    let exists: i64 = conn
      .query_row("SELECT COUNT(*) FROM dispatch_events WHERE entity='space_event' AND entity_id=?1",
                 params![entity_id], |r| r.get(0))
      .unwrap_or(0);
    if exists > 0 {
      continue;
    }
    let actor_name = space_str(ev, &["actor", "workerName", "by"]);
    let created = space_ts(ev.get("createdAt").or_else(|| ev.get("at")).or_else(|| ev.get("updatedAt")), now);
    if conn
      .execute(
        "INSERT INTO dispatch_events(actor,action,entity,entity_id,detail,created_at) VALUES(?1,'space_event','space_event',?2,?3,?4)",
        params![clean(actor_name, 60), entity_id, clean(text, 500), created],
      )
      .is_ok()
    {
      e_ok += 1;
    }
  }
  // Labs-export round-trip: daily reports + notifications (best effort).
  let mut r_ok = 0usize;
  for r in reports_in.iter() {
    let wid_raw = space_id(r.get("workerId"));
    let wid = seat_map.get(&wid_raw).cloned().unwrap_or(wid_raw);
    let date = space_str(r, &["date"]);
    if wid.is_empty() || date.len() != 10 || get_worker(conn, &wid).is_err() {
      continue;
    }
    if conn
      .execute(
        "INSERT INTO dispatch_daily_reports(id,worker_id,date,arrangement,progress,completion,blockers,created_at,updated_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?8)
         ON CONFLICT(worker_id,date) DO UPDATE SET arrangement=?4,progress=?5,completion=?6,blockers=?7,updated_at=?8",
        params![space_id(r.get("id")), wid, date,
                clean(space_str(r, &["arrangement"]), 2000), clean(space_str(r, &["progress"]), 2000),
                clean(space_str(r, &["completion"]), 2000), clean(space_str(r, &["blockers"]), 2000), now],
      )
      .is_ok()
    {
      r_ok += 1;
    }
  }
  let mut n_ok = 0usize;
  for n in notifs_in.iter() {
    let id = space_id(n.get("id"));
    let title = space_str(n, &["title"]).trim();
    if id.is_empty() || title.is_empty() {
      continue;
    }
    let kind = space_str(n, &["kind"]);
    let kind = if matches!(kind, "notice" | "urge" | "cc" | "comment") { kind } else { "notice" };
    let status = if space_str(n, &["status"]) == "withdrawn" { "withdrawn" } else { "active" };
    if conn
      .execute(
        "INSERT INTO dispatch_notifications(id,kind,ref_id,title,body,recipients_json,cc_json,comments_json,attachment_json,status,read_by_json,created_at,updated_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,NULL,?9,?10,?11,?11)
         ON CONFLICT(id) DO UPDATE SET title=?4,body=?5,status=?9,updated_at=?11",
        params![id, kind, clean(space_str(n, &["refId"]), 80), clean(title, 200),
                clean(space_str(n, &["body"]), 4000),
                n.get("recipients").cloned().unwrap_or_else(|| json!([])).to_string(),
                n.get("cc").cloned().unwrap_or_else(|| json!([])).to_string(),
                n.get("comments").cloned().unwrap_or_else(|| json!([])).to_string(),
                status,
                n.get("readBy").cloned().unwrap_or_else(|| json!([])).to_string(), now],
      )
      .is_ok()
    {
      n_ok += 1;
    }
  }
  let report = json!({
    "workers": {"in": workers.len(), "imported": w_ok, "skipped": workers.len() - w_ok},
    "tasks": {"in": tasks.len(), "imported": t_ok, "skipped": tasks.len() - t_ok},
    "approvals": {"in": approvals.len(), "imported": a_ok, "skipped": approvals.len() - a_ok},
    "events": {"in": events.len(), "imported": e_ok, "skipped": events.len() - e_ok},
    "dailyReports": {"in": reports_in.len(), "imported": r_ok},
    "notifications": {"in": notifs_in.len(), "imported": n_ok},
    "errors": errors,
    "reconciled": errors.is_empty(),
    "syncedAtMs": now,
  });
  DispatchStore::event(conn, actor, "import_board", "board", "",
                       &format!("workers {w_ok}/{} tasks {t_ok}/{} events {e_ok}/{}",
                                workers.len(), tasks.len(), events.len()));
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


/// Labs 连服务器同步：调度台跑在服务器里时，GET {base}/api/dispatch/board
/// （回退 /api/board），Bearer token 可选，拉回后走同一 import_board 入库。
#[tauri::command]
pub async fn dispatch_sync_from_server(
  webview: tauri::Webview,
  store: State<'_, std::sync::Arc<DispatchStore>>,
  actor: String,
  base_url: String,
  token: String,
) -> Result<Value, String> {
  guard(&webview)?;
  store.ready()?;
  let base = base_url.trim().trim_end_matches('/');
  if !(base.starts_with("https://") || base.starts_with("http://127.0.0.1") || base.starts_with("http://localhost")) {
    return Err("服务器地址须为 https（本机调试可用 http://127.0.0.1）".into());
  }
  let client = crate::platform::new_reqwest_client_builder()
    .timeout(std::time::Duration::from_secs(20)).build().map_err(|e| e.to_string())?;
  let mut last_err = String::new();
  for path in ["/api/dispatch/board", "/api/board", "/api/dispatch/getboard"] {
    let mut req = client.get(format!("{base}{path}"));
    if !token.trim().is_empty() { req = req.bearer_auth(token.trim()); }
    match req.send().await {
      Ok(resp) if resp.status().is_success() => {
        let raw: Value = resp.json().await.map_err(|e| format!("服务器 board JSON 解析失败: {e}"))?;
        let conn = store.conn.lock().map_err(|_| "调度台锁异常".to_string())?;
        let mut report = import_board(&conn, &raw, &actor)?;
        if let Some(o) = report.as_object_mut() { o.insert("source".into(), json!(format!("{base}{path}"))); }
        return Ok(report);
      }
      Ok(resp) => last_err = format!("{path} HTTP {}", resp.status()),
      Err(e) => last_err = format!("{path} {e}"),
    }
  }
  Err(format!("连服务器同步失败：{last_err}"))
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
      color: "".into(), status: status.into(), role: "worker".into(), capacity: 3, enabled: true,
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
  #[test]
  fn seed_seats_and_space_getboard_import() {
    let store = DispatchStore::open_memory();
    let conn = store.conn.lock().unwrap();
    let b = board(&conn).unwrap();
    assert_eq!(b.workers.len(), 9); // 姚总 + 8 空间席位
    assert_eq!(b.workers[0].id, BOSS_WORKER_ID);
    let baxter = b.workers.iter().find(|w| w.id == "baxter").unwrap();
    assert_eq!(baxter.color, "#2FD6B5");
    assert_eq!(baxter.capacity, 4);
    assert_eq!(baxter.specialty, "统筹负责人");
    let chatgpt = b.workers.iter().find(|w| w.id == "chatgpt").unwrap();
    assert_eq!(chatgpt.kind, "external");
    assert_eq!(chatgpt.capacity, 5);
    // Space getboard shape: numeric ids, instruction/expectedOutput/
    // project/tags, numeric workerId, events.
    let raw = json!({
      "workers": [
        {"id": 1, "name": "Baxter", "kind": "agent", "role": "统筹负责人", "color": "#2FD6B5", "capacity": 4},
        {"id": 3, "name": "Koda", "kind": "agent", "role": "初级执行开发发版", "color": "#34D399", "capacity": 3}
      ],
      "tasks": [
        {"id": 26, "title": "调度台还原", "instruction": "1:1 还原空间版",
         "expectedOutput": "可用看板", "project": "Mr.Y Labs", "tags": ["调度台", "P0"],
         "priority": "high", "status": "running", "progress": 60,
         "workerId": 3, "updatedAt": "2026-12-24T00:30:00Z"}
      ],
      "events": [{"id": 99, "actor": "Baxter", "text": "派发 T26 给 Koda", "createdAt": 1766500000000i64}],
      "metrics": {"total": 1, "running": 1}
    });
    let report = import_board(&conn, &raw, "test").unwrap();
    assert_eq!(report["workers"]["imported"], 2);
    assert_eq!(report["tasks"]["imported"], 1);
    assert_eq!(report["events"]["imported"], 1);
    let task = get_task(&conn, "26").unwrap();
    assert_eq!(task.worker_id.as_deref(), Some("koda")); // 数字 workerId→席位
    assert_eq!(task.priority, "high");
    assert!(task.description.contains("【项目】Mr.Y Labs"));
    assert!(task.description.contains("【标签】调度台,P0"));
    assert!(task.description.contains("【预期产出】可用看板"));
    assert!(task.description.contains("1:1 还原空间版"));
    assert!(task.updated_at > 1_700_000_000_000);
    // Re-import: events deduped, no duplicate tasks/workers.
    let again = import_board(&conn, &raw, "test").unwrap();
    assert_eq!(again["events"]["imported"], 0);
    let b2 = board(&conn).unwrap();
    assert_eq!(b2.tasks.len(), 1);
    assert_eq!(b2.workers.len(), 9);
    assert!(b2.events.iter().any(|e| e["detail"].as_str().unwrap_or("").contains("派发 T26")));
  }
}
