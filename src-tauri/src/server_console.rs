//! Server console (Altare contract client) — P3 of the migration.
//! Contract: GET /api/status | /api/logs | /api/files,
//! POST /api/control {action: start|stop|restart}, Bearer token.
//! Semantics (acceptance checklist, unchanged from the Space version):
//! - 401/403 → locked: no data shown, never falls back to simulation.
//! - Every payload is labelled by backend `mode`: live / simulated /
//!   unconfirmed. Missing mode never counts as success.
//! - Control needs explicit confirmation naming action + server;
//!   unconfirmed calls are refused before any request is sent.
//! - Disconnect → connection failure, never simulated success.
//! - Desktop entry only when backend says ready + authorized HTTPS URL
//!   without embedded credentials. Snapshot area is read-only.
//! The token arrives from the frontend's existing encrypted-at-rest store,
//! is used only as the Authorization header, and is never logged/returned.
use serde::Serialize;
use serde_json::{json, Value};
use std::sync::Arc;
use tauri::State;

use crate::dispatch::DispatchStore;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerResponse {
  /// locked | ok_live | ok_simulated | mode_unconfirmed |
  /// connection_failed | http_error
  pub outcome: String,
  pub mode: Option<String>, // live | simulated | None (unconfirmed)
  pub mode_label: String,   // 真实数据(mode=live) | 模拟数据 | mode 未确认
  pub locked: bool,
  /// True only for a real (mode=live) success. Simulated payloads are
  /// readable but never reported as real success, esp. for control.
  pub real_success: bool,
  pub status_code: Option<u16>,
  pub data: Option<Value>,
  pub desktop_url: Option<String>,
  pub snapshot: Option<Value>,
  pub message: String,
}

pub fn validate_base_url(base: &str) -> Result<String, String> {
  let base = base.trim().trim_end_matches('/');
  let parsed = url::Url::parse(base).map_err(|_| "后端地址格式无效".to_string())?;
  let loopback = matches!(parsed.host_str(), Some("127.0.0.1") | Some("localhost"));
  if parsed.scheme() != "https" && !(parsed.scheme() == "http" && loopback) {
    return Err("后端地址只接受 https://（本机调试可用 http://127.0.0.1 / localhost）".into());
  }
  if !parsed.username().is_empty() || parsed.password().is_some() {
    return Err("后端地址不得包含账号密码，令牌请填在凭据框".into());
  }
  Ok(base.to_string())
}

/// Desktop entry gate: backend must report ready AND an authorized HTTPS
/// URL with no embedded credentials. Anything else stays disabled.
pub fn desktop_entry_url(data: &Value) -> Option<String> {
  let desktop = data.get("desktop")?;
  if desktop.get("ready").and_then(Value::as_bool) != Some(true) {
    return None;
  }
  let raw = desktop.get("url").and_then(Value::as_str)?;
  let parsed = url::Url::parse(raw).ok()?;
  if parsed.scheme() != "https" || parsed.host_str().is_none() {
    return None;
  }
  if !parsed.username().is_empty() || parsed.password().is_some() {
    return None;
  }
  Some(raw.to_string())
}

/// Snapshot area: read-only projection (slots / last manual / auto-daily).
pub fn snapshot_view(data: &Value) -> Option<Value> {
  let s = data.get("snapshot")?;
  Some(json!({
    "slots": s.get("slots").cloned().unwrap_or(json!([])),
    "lastManualAt": s.get("lastManualAt").cloned().unwrap_or(Value::Null),
    "autoDaily": s.get("autoDaily").and_then(Value::as_bool).unwrap_or(false),
    "readOnly": true,
  }))
}

fn mode_of(data: &Value) -> Option<String> {
  match data.get("mode").and_then(Value::as_str) {
    Some("live") | Some("real") => Some("live".into()),
    Some("simulated") | Some("simulation") | Some("mock") => Some("simulated".into()),
    _ => None,
  }
}

/// Pure response classifier — the six-response matrix lives here:
/// 401 / 403 / missing-mode / simulated / real(live) / disconnect.
pub fn classify(status_code: Option<u16>, body: &str, transport_error: Option<&str>) -> ServerResponse {
  let base = |outcome: &str, message: String| ServerResponse {
    outcome: outcome.into(),
    mode: None,
    mode_label: "mode 未确认".into(),
    locked: false,
    real_success: false,
    status_code,
    data: None,
    desktop_url: None,
    snapshot: None,
    message,
  };
  if let Some(err) = transport_error {
    return base("connection_failed", format!("连接失败：{err}（未降级为模拟数据）"));
  }
  let code = status_code.unwrap_or(0);
  if code == 401 || code == 403 {
    // Locked door: show nothing, fall back to nothing.
    let mut r = base("locked", format!("未授权（HTTP {code}）：已锁门，不展示状态数据"));
    r.locked = true;
    return r;
  }
  if !(200..300).contains(&code) {
    return base("http_error", format!("后端返回 HTTP {code}"));
  }
  let data: Value = serde_json::from_str(body).unwrap_or_else(|_| json!({"raw": body}));
  let mode = mode_of(&data);
  let desktop_url = desktop_entry_url(&data);
  let snapshot = snapshot_view(&data);
  match mode.as_deref() {
    Some("live") => ServerResponse {
      outcome: "ok_live".into(),
      mode,
      mode_label: "真实数据(mode=live)".into(),
      locked: false,
      real_success: true,
      status_code,
      data: Some(data),
      desktop_url,
      snapshot,
      message: "后端返回真实数据（mode=live）".into(),
    },
    Some("simulated") => ServerResponse {
      outcome: "ok_simulated".into(),
      mode,
      mode_label: "模拟数据".into(),
      locked: false,
      real_success: false,
      status_code,
      data: Some(data),
      desktop_url: None, // never enable desktop entry from simulated data
      snapshot,
      message: "后端返回模拟数据（mode=simulated），不代表真实服务器状态".into(),
    },
    _ => ServerResponse {
      outcome: "mode_unconfirmed".into(),
      mode: None,
      mode_label: "mode 未确认".into(),
      locked: false,
      real_success: false,
      status_code,
      data: Some(data),
      desktop_url: None,
      snapshot,
      message: "后端未返回 mode，未确认真假，不报成功".into(),
    },
  }
}

/// Control confirmation gate. Runs before any network call, so cancelling
/// (or never confirming) sends no request.
pub fn control_gate(action: &str, server_name: &str, confirmed: bool) -> Result<(), String> {
  if !matches!(action, "start" | "stop" | "restart") {
    return Err("控制动作须为 start/stop/restart".into());
  }
  if server_name.trim().is_empty() {
    return Err("二次确认须点名服务器".into());
  }
  if !confirmed {
    return Err(format!(
      "未确认：{action} 服务器「{}」需二次确认，已取消且未发送请求",
      server_name.trim()
    ));
  }
  Ok(())
}

/// op: status | logs | files | control:start|stop|restart
#[tauri::command]
pub async fn server_console_request(
  webview: tauri::Webview,
  store: State<'_, Arc<DispatchStore>>,
  base_url: String,
  token: String,
  op: String,
  server_name: Option<String>,
  confirmed: Option<bool>,
) -> Result<ServerResponse, String> {
  if webview.label() != "manager" {
    return Err("仅账号管理页可以调用服务器控制".into());
  }
  let base = validate_base_url(&base_url)?;
  let (method, path, body) = if let Some(action) = op.strip_prefix("control:") {
    control_gate(action, server_name.as_deref().unwrap_or(""), confirmed.unwrap_or(false))?;
    (
      reqwest::Method::POST,
      "/api/control".to_string(),
      Some(json!({"action": action})),
    )
  } else {
    match op.as_str() {
      "status" => (reqwest::Method::GET, "/api/status".into(), None),
      "logs" => (reqwest::Method::GET, "/api/logs?tail=100".into(), None),
      "files" => (reqwest::Method::GET, "/api/files".into(), None),
      _ => return Err("不支持的服务器操作".into()),
    }
  };
  let client = crate::platform::new_reqwest_client_builder()
    .connect_timeout(std::time::Duration::from_secs(8))
    .timeout(std::time::Duration::from_secs(20))
    .redirect(reqwest::redirect::Policy::none())
    .build()
    .map_err(|e| format!("创建请求失败: {e}"))?;
  let mut req = client.request(method, format!("{base}{path}"));
  if !token.trim().is_empty() {
    req = req.bearer_auth(token.trim());
  }
  if let Some(b) = body {
    req = req.json(&b);
  }
  let resp = match req.send().await {
    Ok(r) => r,
    Err(e) => {
      let kind = if e.is_connect() {
        "网络不可达或证书校验失败"
      } else if e.is_timeout() {
        "连接超时"
      } else {
        "请求失败"
      };
      let out = classify(None, "", Some(kind));
      store.log_server_op("manager", server_name.as_deref().unwrap_or(""), &op,
                          &out.outcome, "");
      return Ok(out);
    }
  };
  let code = resp.status().as_u16();
  if resp.status().is_redirection() {
    return Ok(classify(Some(code), "", None));
  }
  let text = resp.text().await.unwrap_or_default();
  let text: String = text.chars().take(64_000).collect();
  let out = classify(Some(code), &text, None);
  store.log_server_op(
    "manager",
    server_name.as_deref().unwrap_or(""),
    &op,
    &out.outcome,
    out.mode.as_deref().unwrap_or(""),
  );
  Ok(out)
}

#[cfg(test)]
mod tests {
  use super::*;

  /// Six-response matrix against a simulated backend payload set.
  #[test]
  fn six_response_matrix() {
    // 1) 401 → locked, no data
    let r = classify(Some(401), r#"{"mode":"live","cpu":1}"#, None);
    assert_eq!(r.outcome, "locked");
    assert!(r.locked && r.data.is_none() && !r.real_success);
    // 2) 403 → locked, no data
    let r = classify(Some(403), "forbidden", None);
    assert_eq!(r.outcome, "locked");
    assert!(r.data.is_none());
    // 3) missing mode → unconfirmed, never success
    let r = classify(Some(200), r#"{"ok":true}"#, None);
    assert_eq!(r.outcome, "mode_unconfirmed");
    assert!(!r.real_success && r.mode.is_none());
    // 4) simulated → labelled, not real success, desktop disabled
    let r = classify(
      Some(200),
      r#"{"mode":"simulated","desktop":{"ready":true,"url":"https://example.com/d"}}"#,
      None,
    );
    assert_eq!(r.outcome, "ok_simulated");
    assert_eq!(r.mode_label, "模拟数据");
    assert!(!r.real_success && r.desktop_url.is_none());
    // 5) real/live → success, desktop only with ready+https+no creds
    let r = classify(
      Some(200),
      r#"{"mode":"live","desktop":{"ready":true,"url":"https://example.com/d"},
          "snapshot":{"slots":[1,2],"lastManualAt":"2026-12-23","autoDaily":true}}"#,
      None,
    );
    assert_eq!(r.outcome, "ok_live");
    assert!(r.real_success);
    assert_eq!(r.desktop_url.as_deref(), Some("https://example.com/d"));
    assert_eq!(r.snapshot.unwrap()["readOnly"], true);
    let r = classify(
      Some(200),
      r#"{"mode":"live","desktop":{"ready":true,"url":"https://user:pass@example.com/d"}}"#,
      None,
    );
    assert!(r.desktop_url.is_none());
    let r = classify(
      Some(200),
      r#"{"mode":"live","desktop":{"ready":false,"url":"https://example.com/d"}}"#,
      None,
    );
    assert!(r.desktop_url.is_none());
    // 6) disconnect → connection failure, no simulated fallback
    let r = classify(None, "", Some("网络不可达"));
    assert_eq!(r.outcome, "connection_failed");
    assert!(r.data.is_none() && !r.real_success);
  }

  #[test]
  fn control_requires_named_confirmation() {
    assert!(control_gate("stop", "baxter", false).is_err()); // cancel → no request
    assert!(control_gate("stop", "", true).is_err());
    assert!(control_gate("wipe", "baxter", true).is_err());
    assert!(control_gate("restart", "baxter", true).is_ok());
  }

  #[test]
  fn base_url_rules() {
    assert!(validate_base_url("https://example.com/").is_ok());
    assert!(validate_base_url("http://127.0.0.1:8080").is_ok());
    assert!(validate_base_url("http://example.com").is_err());
    assert!(validate_base_url("https://user:pass@example.com").is_err());
  }
}
