//! Clash core (mihomo) integration, Clash Verge style.
//!
//! Why: Clash Verge does not translate subscription nodes. It stores the
//! profile YAML as-is, layers its own ports/controller on top, writes one
//! generated runtime YAML and hands it to the bundled mihomo core binary,
//! driving delay tests through the core's external-controller API.
//!
//! Mr.Y Labs previously translated Clash YAML -> sing-box outbounds, which
//! is lossy (xhttp unsupported, early-data hangs, field drift) and is the
//! root cause of nodes that work in Clash Verge failing here. This module
//! replicates the Verge *pattern* (clean-room, from public mihomo docs):
//! subscription proxy objects are preserved verbatim in
//! `SubscriptionNode::clash_proxy`, and a generated YAML with per-node
//! SOCKS listeners is fed to the unmodified mihomo sidecar process.
//!
//! Licensing: mihomo is GPL-3.0 and ships as a separate sidecar process
//! (mere aggregation); no Clash Verge / mihomo code is copied here.
//! See THIRD_PARTY_NOTICES.md for the compliance checklist.

use serde_json::{json, Value};

use crate::storage::SubscriptionNode;

/// Internal proxy name for node `idx` inside the generated config.
/// Renaming avoids duplicate/emoji name collisions across pools;
/// the user-visible name stays on the SubscriptionNode.
pub fn clash_node_name(idx: usize) -> String {
  format!("labs_node_{idx}")
}

/// Prepare one subscription proxy object for the generated config.
///
/// The object is kept verbatim except for explicit local policy:
/// - renamed to the internal unique name;
/// - `skip-cert-verify`: forced off unless the user explicitly enabled
///   the pool toggle, in which case it is forced on (explicit opt-in);
/// - `interface-name`: set when bypassing a system TUN, removed otherwise
///   (a subscription must not pin our traffic to an arbitrary interface);
/// - `dialer-proxy`: removed (would chain through proxies/groups that are
///   not part of this generated config and could route unexpectedly).
pub fn prepare_clash_proxy(
  node: &SubscriptionNode,
  idx: usize,
  bypass_iface: Option<&str>,
  allow_skip_cert_verify: bool,
) -> Option<Value> {
  let raw = node.clash_proxy.as_ref()?;
  let mut obj = raw.as_object()?.clone();
  obj.insert("name".to_string(), json!(clash_node_name(idx)));
  if allow_skip_cert_verify {
    obj.insert("skip-cert-verify".to_string(), json!(true));
  } else {
    obj.remove("skip-cert-verify");
  }
  match bypass_iface {
    Some(iface) if !iface.is_empty() => {
      obj.insert("interface-name".to_string(), json!(iface));
    }
    _ => {
      obj.remove("interface-name");
    }
  }
  obj.remove("dialer-proxy");
  Some(Value::Object(obj))
}

pub struct ClashConfigOptions<'a> {
  pub controller_port: u16,
  pub secret: &'a str,
  /// Local inbound credentials, matching local_proxy_url() so existing
  /// account proxy URLs work unchanged against Clash listeners.
  pub inbound_user: &'a str,
  pub inbound_pass: &'a str,
  pub bypass_iface: Option<&'a str>,
  pub enable_ipv6: bool,
  pub allow_skip_cert_verify: bool,
}

/// Build the generated runtime config (as JSON value; serialize to YAML).
///
/// `bindings` pairs a local SOCKS listener port with a node index into
/// `nodes`. Every binding gets its own listener pinned to that node via
/// `listeners[].proxy`, so accounts can use different nodes at the same
/// time through one core process (the mihomo-native equivalent of the
/// per-node sing-box inbounds). Nodes without a preserved Clash object
/// are skipped; callers fall back to sing-box for those.
pub fn build_clash_config(
  nodes: &[&SubscriptionNode],
  bindings: &[(u16, usize)],
  opts: &ClashConfigOptions<'_>,
) -> Value {
  let mut proxies = Vec::new();
  let mut usable: Vec<bool> = Vec::with_capacity(nodes.len());
  for (idx, node) in nodes.iter().enumerate() {
    match prepare_clash_proxy(node, idx, opts.bypass_iface, opts.allow_skip_cert_verify) {
      Some(p) => {
        proxies.push(p);
        usable.push(true);
      }
      None => usable.push(false),
    }
  }

  let listeners: Vec<Value> = bindings
    .iter()
    .filter(|(_, idx)| usable.get(*idx).copied().unwrap_or(false))
    .enumerate()
    .map(|(i, (port, idx))| {
      json!({
        "name": format!("labs_in_{i}"),
        "type": "mixed",
        "listen": "127.0.0.1",
        "port": port,
        "proxy": clash_node_name(*idx),
        "udp": true,
        "users": [{ "username": opts.inbound_user, "password": opts.inbound_pass }],
      })
    })
    .collect();

  json!({
    "mixed-port": 0,
    "allow-lan": false,
    "bind-address": "127.0.0.1",
    "mode": "rule",
    "log-level": "warning",
    "ipv6": opts.enable_ipv6,
    "external-controller": format!("127.0.0.1:{}", opts.controller_port),
    "secret": opts.secret,
    "profile": { "store-selected": false, "store-fake-ip": false },
    "dns": {
      "enable": true,
      "ipv6": opts.enable_ipv6,
      "enhanced-mode": "redir-host",
      "nameserver": ["223.5.5.5", "119.29.29.29"],
      "fallback": ["https://dns.alidns.com/dns-query"],
    },
    "proxies": proxies,
    "listeners": listeners,
    "rules": ["MATCH,DIRECT"],
  })
}

pub fn clash_config_yaml(config: &Value) -> Result<String, String> {
  serde_yaml::to_string(config).map_err(|e| format!("生成 Clash 内核配置失败: {e}"))
}

/// Delay-test URL for one node, mirroring Clash Verge's use of the
/// external-controller API. `probe_url` must already be percent-encoded.
pub fn delay_api_url(controller_port: u16, idx: usize, probe_url_encoded: &str) -> String {
  format!(
    "http://127.0.0.1:{controller_port}/proxies/{}/delay?url={probe_url_encoded}&timeout=6000",
    clash_node_name(idx)
  )
}

#[cfg(desktop)]
pub fn resolve_clash_core_binary() -> Option<std::path::PathBuf> {
  use std::path::PathBuf;
  #[cfg(windows)]
  let exe_name = "clash-core.exe";
  #[cfg(not(windows))]
  let exe_name = "clash-core";

  if let Ok(cur_exe) = std::env::current_exe() {
    if let Some(dir) = cur_exe.parent() {
      let bundled = dir.join(exe_name);
      if bundled.is_file() {
        return Some(bundled);
      }
    }
  }
  let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
  let target_triple = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    "aarch64-apple-darwin"
  } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
    "x86_64-apple-darwin"
  } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
    "x86_64-pc-windows-msvc"
  } else {
    ""
  };
  if !target_triple.is_empty() {
    let dev_name = if cfg!(windows) {
      format!("clash-core-{target_triple}.exe")
    } else {
      format!("clash-core-{target_triple}")
    };
    let dev_path = manifest_dir.join("binaries").join(&dev_name);
    if dev_path.is_file() {
      return Some(dev_path);
    }
  }
  None
}

#[cfg(test)]
mod tests {
  use super::*;

  fn node_with_clash() -> SubscriptionNode {
    SubscriptionNode {
      id: "n1".to_string(),
      name: "住宅-主".to_string(),
      protocol: "vless".to_string(),
      server: "1.2.3.4".to_string(),
      port: 443,
      outbound: json!({"type": "vless"}),
      clash_proxy: Some(json!({
        "name": "住宅-主",
        "type": "vless",
        "server": "1.2.3.4",
        "port": 443,
        "uuid": "11111111-2222-3333-4444-555555555555",
        "network": "ws",
        "tls": true,
        "servername": "cdn.example.com",
        "skip-cert-verify": true,
        "client-fingerprint": "chrome",
        "dialer-proxy": "some-group",
        "interface-name": "eth9",
        "ws-opts": {
          "path": "/ws?ed=2048",
          "headers": {"Host": "cdn.example.com"},
          "max-early-data": 2048,
          "early-data-header-name": "Sec-WebSocket-Protocol"
        }
      })),
      enabled: true,
    }
  }

  #[test]
  fn clash_proxy_preserved_verbatim_with_local_policy() {
    let node = node_with_clash();
    // skip-cert off by default: subscription flag stripped, rest verbatim
    let p = prepare_clash_proxy(&node, 0, None, false).unwrap();
    assert_eq!(p["name"], json!("labs_node_0"));
    assert!(p.get("skip-cert-verify").is_none());
    assert!(p.get("dialer-proxy").is_none());
    assert!(p.get("interface-name").is_none());
    // fields sing-box translation loses stay intact for the Clash core
    assert_eq!(p["ws-opts"]["path"], json!("/ws?ed=2048"));
    assert_eq!(p["ws-opts"]["max-early-data"], json!(2048));
    assert_eq!(p["client-fingerprint"], json!("chrome"));
    // explicit opt-in forces skip-cert on; bypass pins the interface
    let p2 = prepare_clash_proxy(&node, 3, Some("en7"), true).unwrap();
    assert_eq!(p2["skip-cert-verify"], json!(true));
    assert_eq!(p2["interface-name"], json!("en7"));
    assert_eq!(p2["name"], json!("labs_node_3"));
  }

  #[test]
  fn clash_config_listeners_pin_nodes_and_controller_is_loopback() {
    let a = node_with_clash();
    let mut b = node_with_clash();
    b.id = "n2".to_string();
    b.clash_proxy = None; // URI-origin node: sing-box fallback
    let nodes: Vec<&SubscriptionNode> = vec![&a, &b];
    let cfg = build_clash_config(
      &nodes,
      &[(21001, 0), (21002, 1)],
      &ClashConfigOptions {
        controller_port: 19090,
        secret: "s3cret",
        inbound_user: "maam-test",
        inbound_pass: "secretpass",
        bypass_iface: None,
        enable_ipv6: false,
        allow_skip_cert_verify: false,
      },
    );
    assert_eq!(cfg["external-controller"], json!("127.0.0.1:19090"));
    assert_eq!(cfg["allow-lan"], json!(false));
    assert_eq!(cfg["proxies"].as_array().unwrap().len(), 1);
    let listeners = cfg["listeners"].as_array().unwrap();
    assert_eq!(listeners.len(), 1);
    assert_eq!(listeners[0]["port"], json!(21001));
    assert_eq!(listeners[0]["proxy"], json!("labs_node_0"));
    assert_eq!(listeners[0]["listen"], json!("127.0.0.1"));
    let yaml = clash_config_yaml(&cfg).unwrap();
    assert!(yaml.contains("labs_node_0"));
    assert!(yaml.contains("external-controller: 127.0.0.1:19090"));
  }
}

/// Android: the core ships as `libclashcore.so` in jniLibs and is extracted
/// to the app's nativeLibraryDir (the only exec-permitted location for
/// bundled code). It runs as a separate process, preserving the
/// mere-aggregation licensing shape. Config is passed via `-config`
/// (base64) so no writable config file is needed.
#[cfg(target_os = "android")]
pub fn resolve_android_clash_core() -> Option<std::path::PathBuf> {
  let maps = std::fs::read_to_string("/proc/self/maps").ok()?;
  for line in maps.lines() {
    for marker in ["libclashcore.so", "libdiehao_sing_box.so"] {
      if let Some(pos) = line.find(marker) {
        let path_start = line[..pos].rfind('/').map(|i| {
          // walk back to the start of the absolute path
          line[..=i].rfind(' ').map(|s| s + 1).unwrap_or(0)
        })?;
        let lib_path = &line[path_start..pos + marker.len()];
        let dir = std::path::Path::new(lib_path).parent()?;
        let candidate = dir.join("libclashcore.so");
        if candidate.is_file() {
          return Some(candidate);
        }
      }
    }
  }
  None
}

#[cfg(target_os = "android")]
fn base64_encode(data: &[u8]) -> String {
  const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
  for chunk in data.chunks(3) {
    let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
    out.push(TABLE[(b[0] >> 2) as usize] as char);
    out.push(TABLE[(((b[0] & 3) << 4) | (b[1] >> 4)) as usize] as char);
    out.push(if chunk.len() > 1 {
      TABLE[(((b[1] & 15) << 2) | (b[2] >> 6)) as usize] as char
    } else {
      '='
    });
    out.push(if chunk.len() > 2 {
      TABLE[(b[2] & 63) as usize] as char
    } else {
      '='
    });
  }
  out
}

#[cfg(target_os = "android")]
pub fn spawn_android_clash_core(
  bin: &std::path::Path,
  yaml: &str,
) -> Result<std::process::Child, String> {
  use std::process::{Command, Stdio};
  let mut cmd = Command::new(bin);
  cmd
    .arg("-config")
    .arg(base64_encode(yaml.as_bytes()))
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
  // Working dir for cache.db etc.: derive /data/data/<pkg>/cache from the
  // native library path (/data/app/.../<pkg>-.../lib/arm64/...).
  if let Some(pkg) = bin
    .ancestors()
    .filter_map(|p| p.file_name().and_then(|n| n.to_str()))
    .find_map(|name| {
      let (pkg, _) = name.split_once('-')?;
      (pkg.contains('.') && !pkg.starts_with("~~")).then(|| pkg.to_string())
    })
  {
    let cache = std::path::PathBuf::from(format!("/data/data/{pkg}/cache/clash-core"));
    if std::fs::create_dir_all(&cache).is_ok() {
      cmd.current_dir(&cache);
      cmd.arg("-d").arg(&cache);
    }
  }
  cmd
    .spawn()
    .map_err(|e| format!("启动 Clash 内核失败: {e}"))
}
