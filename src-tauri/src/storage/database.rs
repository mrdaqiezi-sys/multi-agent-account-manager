use super::*;
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine as _;
use rand::rngs::OsRng;
use rand::RngCore;
use rusqlite::{params, Connection, TransactionBehavior};
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Mutex;

const SCHEMA: i64 = 1;
const TABLES: &[&str] = &[
  "state", "accounts", "groups", "group_members", "conversations", "topics", "proxy_pools",
  "proxy_nodes", "external_agents", "custom_providers", "prompt_templates", "notes",
];
const GROUP_WINDOW: usize = 120;
const DIRECT_WINDOW: usize = 80;

type DbResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;
type Key = (&'static str, String, String);
type Fingerprint = (usize, [u8; 32]);

#[derive(Clone, Copy)]
pub enum MessageWrites<'a> {
  All,
  Only(&'a str),
  Unchanged,
}

#[derive(Default)]
struct Index {
  rows: HashMap<Key, Fingerprint>,
  starts: HashMap<String, usize>,
  /// Rows still stored as legacy plaintext; forced re-encrypt on next save.
  plaintext: HashSet<Key>,
}

const ENC_PREFIX: &str = "enc:v1:";

/// All payload tables except chat messages/tasks (kept searchable for
/// history/media lookup) are encrypted at rest: settings, cloud session,
/// accounts, external agents, custom providers, proxy pools/nodes, notes.
fn encrypt_table(table: &str) -> bool {
  !matches!(table, "messages" | "tasks")
}

#[derive(Clone)]
struct PayloadCipher {
  key: [u8; 32],
}

impl PayloadCipher {
  fn aad(table: &str, owner: &str, id: &str) -> Vec<u8> {
    format!("maam-db-v1\0{table}\0{owner}\0{id}").into_bytes()
  }

  fn encrypt(&self, table: &str, owner: &str, id: &str, plaintext: &str) -> DbResult<String> {
    let cipher = Aes256Gcm::new_from_slice(&self.key)
      .map_err(|_| "初始化本地加密器失败")?;
    let mut nonce = [0u8; 12];
    OsRng.fill_bytes(&mut nonce);
    let aad = Self::aad(table, owner, id);
    let ciphertext = cipher
      .encrypt(Nonce::from_slice(&nonce), Payload { msg: plaintext.as_bytes(), aad: &aad })
      .map_err(|_| "本地数据加密失败")?;
    let mut blob = nonce.to_vec();
    blob.extend_from_slice(&ciphertext);
    Ok(format!(
      "{ENC_PREFIX}{}",
      base64::engine::general_purpose::STANDARD.encode(blob)
    ))
  }

  /// Returns (plaintext, was_encrypted). Legacy plaintext rows are accepted
  /// once and re-encrypted on the next save (see Index::plaintext).
  fn decrypt(&self, table: &str, owner: &str, id: &str, stored: &str) -> DbResult<(String, bool)> {
    let Some(encoded) = stored.strip_prefix(ENC_PREFIX) else {
      return Ok((stored.to_string(), false));
    };
    let blob = base64::engine::general_purpose::STANDARD
      .decode(encoded)
      .map_err(|_| "本地加密数据编码损坏")?;
    if blob.len() <= 12 {
      return Err("本地加密数据损坏".into());
    }
    let cipher = Aes256Gcm::new_from_slice(&self.key)
      .map_err(|_| "初始化本地解密器失败")?;
    let aad = Self::aad(table, owner, id);
    let plaintext = cipher
      .decrypt(
        Nonce::from_slice(&blob[..12]),
        Payload { msg: &blob[12..], aad: &aad },
      )
      .map_err(|_| "本地数据解密失败（密钥不匹配或数据损坏），已停止写入")?;
    Ok((String::from_utf8(plaintext).map_err(|_| "本地加密数据非 UTF-8")?, true))
  }
}

fn restrict_permissions(path: &Path, mode: u32) {
  #[cfg(unix)]
  {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
  }
  #[cfg(not(unix))]
  {
    let _ = (path, mode);
  }
}

fn restrict_database_files(directory: &Path) {
  restrict_permissions(directory, 0o700);
  for name in ["accounts.db", "accounts.db-wal", "accounts.db-shm", "accounts.key"] {
    restrict_permissions(&directory.join(name), 0o600);
  }
}

/// Overwrite then remove a legacy plaintext file. Best-effort on SSD/CoW
/// filesystems; the encrypted database is the source of truth afterwards.
fn secure_delete_file(path: &Path) {
  if let Ok(metadata) = fs::metadata(path) {
    if let Ok(mut file) = fs::OpenOptions::new().write(true).open(path) {
      let zeros = vec![0u8; 8192];
      let mut remaining = metadata.len();
      while remaining > 0 {
        let chunk = remaining.min(zeros.len() as u64) as usize;
        if file.write_all(&zeros[..chunk]).is_err() {
          break;
        }
        remaining -= chunk as u64;
      }
      let _ = file.sync_all();
    }
  }
  let _ = fs::remove_file(path);
}

/// Master key: 0600 key file in the app data directory (0700). The key is
/// never stored in the database, settings, logs, or chat. If an encrypted
/// database exists but the key is gone, refuse to mint a new key (that would
/// silently orphan the data) and stop writes instead.
/// True if any payload row is already encrypted. Used to tell a legacy
/// plaintext database (safe to mint a key and migrate) apart from an
/// encrypted database whose key file was lost (must refuse).
fn database_has_encrypted_rows(directory: &Path) -> DbResult<bool> {
  use rusqlite::OpenFlags;
  let path = directory.join("accounts.db");
  let connection = Connection::open_with_flags(
    &path,
    OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
  )?;
  for table in TABLES {
    let exists: bool = connection.query_row(
      "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
      params![table],
      |row| row.get(0),
    )?;
    if !exists {
      continue;
    }
    let found: bool = connection.query_row(
      &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE payload LIKE ?1)"),
      params![format!("{ENC_PREFIX}%")],
      |row| row.get(0),
    )?;
    if found {
      return Ok(true);
    }
  }
  Ok(false)
}


/// Windows: wrap the master key with DPAPI (bound to the Windows user,
/// unlockable only in that user session; combine with Windows Hello /
/// fingerprint sign-in at OS level) and lock the file ACL to the owner.
/// Non-Windows: 0600 file in 0700 app-private dir (Android: app sandbox +
/// biometric app lock). Plaintext hex key files are migrated in place.
#[cfg(windows)]
mod win_key {
  use std::ffi::c_void;
  #[repr(C)]
  struct Blob { cb_data: u32, pb_data: *mut u8 }
  #[link(name = "crypt32")]
  extern "system" {
    fn CryptProtectData(p_in: *const Blob, desc: *const u16, entropy: *const Blob,
      reserved: *mut c_void, prompt: *mut c_void, flags: u32, p_out: *mut Blob) -> i32;
    fn CryptUnprotectData(p_in: *const Blob, desc: *mut *mut u16, entropy: *const Blob,
      reserved: *mut c_void, prompt: *mut c_void, flags: u32, p_out: *mut Blob) -> i32;
  }
  #[link(name = "kernel32")]
  extern "system" { fn LocalFree(h: *mut c_void) -> *mut c_void; }
  pub fn protect(data: &[u8]) -> Option<Vec<u8>> {
    let input = Blob { cb_data: data.len() as u32, pb_data: data.as_ptr() as *mut u8 };
    let mut out = Blob { cb_data: 0, pb_data: std::ptr::null_mut() };
    let ok = unsafe { CryptProtectData(&input, std::ptr::null(), std::ptr::null(),
      std::ptr::null_mut(), std::ptr::null_mut(), 0x1, &mut out) };
    if ok == 0 || out.pb_data.is_null() { return None; }
    let v = unsafe { std::slice::from_raw_parts(out.pb_data, out.cb_data as usize).to_vec() };
    unsafe { LocalFree(out.pb_data as *mut c_void) };
    Some(v)
  }
  pub fn unprotect(data: &[u8]) -> Option<Vec<u8>> {
    let input = Blob { cb_data: data.len() as u32, pb_data: data.as_ptr() as *mut u8 };
    let mut out = Blob { cb_data: 0, pb_data: std::ptr::null_mut() };
    let ok = unsafe { CryptUnprotectData(&input, std::ptr::null_mut(), std::ptr::null(),
      std::ptr::null_mut(), std::ptr::null_mut(), 0x1, &mut out) };
    if ok == 0 || out.pb_data.is_null() { return None; }
    let v = unsafe { std::slice::from_raw_parts(out.pb_data, out.cb_data as usize).to_vec() };
    unsafe { LocalFree(out.pb_data as *mut c_void) };
    Some(v)
  }
  pub fn restrict_acl(path: &std::path::Path) {
    if let Ok(user) = std::env::var("USERNAME") {
      let _ = std::process::Command::new("icacls")
        .arg(path).arg("/inheritance:r").arg("/grant:r").arg(format!("{user}:F"))
        .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
    }
  }
}

fn write_master_key_file(key_path: &Path, key: &[u8; 32]) -> DbResult<()> {
  #[cfg(windows)]
  {
    if let Some(wrapped) = win_key::protect(key) {
      let body = format!("dpapi:v1:{}", base64::engine::general_purpose::STANDARD.encode(wrapped));
      fs::write(key_path, body)?;
      win_key::restrict_acl(key_path);
      return Ok(());
    }
  }
  let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
  fs::write(key_path, hex)?;
  restrict_permissions(key_path, 0o600);
  Ok(())
}

fn load_or_create_master_key(directory: &Path) -> DbResult<PayloadCipher> {
  let key_path = directory.join("accounts.key");
  if key_path.try_exists()? {
    let raw = fs::read_to_string(&key_path)?;
    let trimmed = raw.trim();
    #[cfg(windows)]
    if let Some(encoded) = trimmed.strip_prefix("dpapi:v1:") {
      let wrapped = base64::engine::general_purpose::STANDARD.decode(encoded)
        .map_err(|_| "本地主密钥文件损坏，已停止写入")?;
      let plain = win_key::unprotect(&wrapped)
        .ok_or("DPAPI 解密主密钥失败（非本机用户会话），已停止写入")?;
      if plain.len() != 32 { return Err("本地主密钥文件损坏，已停止写入".into()); }
      let mut key = [0u8; 32]; key.copy_from_slice(&plain);
      win_key::restrict_acl(&key_path);
      return Ok(PayloadCipher { key });
    }
    let hex = trimmed;
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
      return Err("本地主密钥文件损坏，已停止写入".into());
    }
    let mut key = [0u8; 32];
    for (i, byte) in key.iter_mut().enumerate() {
      *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16)
        .map_err(|_| "本地主密钥文件损坏，已停止写入")?;
    }
    restrict_permissions(&key_path, 0o600);
    #[cfg(windows)]
    { let _ = write_master_key_file(&key_path, &key); }
    return Ok(PayloadCipher { key });
  }
  if directory.join("accounts.db").try_exists()? && database_has_encrypted_rows(directory)? {
    // Encrypted rows without the key would be orphaned by minting a new
    // key; refuse. A legacy plaintext database (pre-encryption upgrade,
    // no key file yet) falls through: mint a key and re-encrypt on open.
    return Err("本地主密钥缺失，无法解密已有账号数据库，已停止写入".into());
  }
  let mut key = [0u8; 32];
  OsRng.fill_bytes(&mut key);
  write_master_key_file(&key_path, &key)?;
  Ok(PayloadCipher { key })
}

struct Database {
  connection: Connection,
  index: Index,
  cipher: PayloadCipher,
  directory: PathBuf,
}

pub struct AccountStorage {
  database: Option<Mutex<Database>>,
  legacy: Option<PathBuf>,
  error: Option<String>,
}

fn account_id(provider: &ProviderId, uuid: &str) -> String {
  format!("{}:{uuid}", provider.as_str())
}

fn chat_id(chat: &CueDirectChatRecord) -> String {
  account_id(chat.provider_id.as_ref().unwrap_or(&ProviderId::cue()), &chat.account_uuid)
}

fn direct_owner(id: &str, topic: Option<&str>) -> String {
  format!("direct:{id}:{}", topic.unwrap_or_default())
}

fn create_schema(connection: &Connection) -> DbResult<()> {
  for table in TABLES {
    connection.execute_batch(&format!(
      "CREATE TABLE {table} (
        owner TEXT NOT NULL, id TEXT NOT NULL, position INTEGER NOT NULL,
        payload TEXT NOT NULL, PRIMARY KEY(owner, id)
      ) WITHOUT ROWID;"
    ))?;
  }
  connection.execute_batch(
    "CREATE TABLE threads (
       owner TEXT PRIMARY KEY NOT NULL, first_live INTEGER NOT NULL
     );
     CREATE TABLE messages (
       owner TEXT NOT NULL REFERENCES threads(owner) ON DELETE CASCADE,
       id TEXT NOT NULL, position INTEGER NOT NULL, payload TEXT NOT NULL,
       PRIMARY KEY(owner, id)
     );
     CREATE INDEX message_order ON messages(owner, position);
     CREATE TABLE tasks (
       owner TEXT NOT NULL, id TEXT NOT NULL, payload TEXT NOT NULL,
       PRIMARY KEY(owner, id),
       FOREIGN KEY(owner, id) REFERENCES messages(owner, id) ON DELETE CASCADE
     ) WITHOUT ROWID;"
  )?;
  connection.pragma_update(None, "user_version", SCHEMA)?;
  Ok(())
}

fn cache_start(messages: &[GroupChatMessage], limit: usize) -> usize {
  let mut start = messages.len().saturating_sub(limit);
  if start == 0 {
    return 0;
  }
  for (position, message) in messages.iter().enumerate() {
    if matches!(message.status, GroupReplyStatus::Queued | GroupReplyStatus::Sending
      | GroupReplyStatus::Streaming | GroupReplyStatus::WaitingApproval)
      || message.task.as_ref().is_some_and(|task| task.submission_unconfirmed)
    {
      let parent = message.task.as_ref().and_then(|task| {
        messages[..position].iter().position(|item| item.id == task.user_msg_id)
      }).or_else(|| messages[..position].iter().rposition(|item| item.role == "user"));
      start = start.min(parent.unwrap_or(position));
    }
  }
  start
}

struct Writer<'a> {
  connection: &'a Connection,
  old: &'a Index,
  next: Index,
  messages: MessageWrites<'a>,
  cipher: &'a PayloadCipher,
}

impl Writer<'_> {
  fn put(
    &mut self, table: &'static str, owner: &str, id: &str, position: usize, record: &impl Serialize,
  ) -> DbResult<()> {
    let payload = serde_json::to_string(record)?;
    let key = (table, owner.to_owned(), id.to_owned());
    let stamp = (position, Sha256::digest(payload.as_bytes()).into());
    let force_reencrypt = self.old.plaintext.contains(&key);
    if force_reencrypt || self.old.rows.get(&key) != Some(&stamp) {
      let payload = if encrypt_table(table) {
        self.cipher.encrypt(table, owner, id, &payload)?
      } else {
        payload
      };
      if table == "tasks" {
        self.connection.prepare_cached(
          "INSERT INTO tasks(owner,id,payload) VALUES(?1,?2,?3)
           ON CONFLICT(owner,id) DO UPDATE SET payload=excluded.payload"
        )?.execute(params![owner, id, payload])?;
      } else {
        self.connection.prepare_cached(&format!(
          "INSERT INTO {table}(owner,id,position,payload) VALUES(?1,?2,?3,?4)
           ON CONFLICT(owner,id) DO UPDATE SET position=excluded.position,payload=excluded.payload"
        ))?.execute(params![owner, id, position, payload])?;
      }
    }
    if self.next.rows.insert(key, stamp).is_some() {
      return Err(format!("{table} 中有重复记录，已取消保存").into());
    }
    Ok(())
  }

  fn collection<T: Serialize>(
    &mut self, table: &'static str, owner: &str, items: &[T], id: impl Fn(&T) -> String,
  ) -> DbResult<()> {
    for (position, item) in items.iter().enumerate() {
      self.put(table, owner, &id(item), position, item)?;
    }
    Ok(())
  }

  fn messages(&mut self, owner: String, messages: &[GroupChatMessage], limit: usize) -> DbResult<()> {
    if messages.is_empty() {
      return Ok(());
    }
    let base = self.old.starts.get(&owner).copied().unwrap_or_default();
    let start = base + cache_start(messages, limit);
    if self.next.starts.insert(owner.clone(), start).is_some() {
      return Err("会话标识重复，已取消保存".into());
    }
    if self.old.starts.get(&owner) != Some(&start) {
      self.connection.prepare_cached(
        "INSERT INTO threads(owner,first_live) VALUES(?1,?2)
         ON CONFLICT(owner) DO UPDATE SET first_live=excluded.first_live"
      )?.execute(params![owner, start])?;
    }
    for (offset, message) in messages.iter().enumerate() {
      let position = base + offset;
      let unchanged = match self.messages {
        MessageWrites::All => false,
        MessageWrites::Only(id) => message.id != id,
        MessageWrites::Unchanged => true,
      };
      if unchanged && position >= start {
        let key = ("messages", owner.clone(), message.id.clone());
        if let Some(stamp) = self.old.rows.get(&key).filter(|stamp| stamp.0 == position) {
          if self.next.rows.insert(key, *stamp).is_some() {
            return Err("消息标识重复，已取消保存".into());
          }
          let task_key = ("tasks", owner.clone(), message.id.clone());
          if let Some(task_stamp) = self.old.rows.get(&task_key) {
            self.next.rows.insert(task_key, *task_stamp);
          }
          continue;
        }
      }
      if let Some(task) = &message.task {
        let mut body = message.clone();
        body.task = None;
        self.put("messages", &owner, &message.id, position, &body)?;
        self.put("tasks", &owner, &message.id, position, task)?;
      } else {
        self.put("messages", &owner, &message.id, position, message)?;
      }
    }
    Ok(())
  }

  fn write(mut self, store: &AccountsStoreFile) -> DbResult<Index> {
    self.put("state", "", "settings", 0, &store.settings)?;
    self.put("state", "", "session", 1, &(store.version, &store.last_committed, &store.pending_cleanup))?;
    self.put("state", "", "cloud_account", 2, &store.cloud_account)?;
    self.collection("accounts", "", &store.accounts, |account| account_id(&account.provider_id, &account.uuid))?;
    self.collection("external_agents", "", &store.external_agents, |agent| agent.id.clone())?;
    self.collection("custom_providers", "", &store.custom_providers, |provider| provider.id.clone())?;
    self.collection("prompt_templates", "", &store.prompt_templates, |template| template.id.clone())?;
    self.collection("notes", "", &store.notes, |note| note.id.clone())?;
    for (position, pool) in store.proxy_pools.iter().enumerate() {
      let mut head = pool.clone();
      head.subscription_nodes.clear();
      self.put("proxy_pools", "", &pool.id, position, &head)?;
      self.collection("proxy_nodes", &pool.id, &pool.subscription_nodes, |node| node.id.clone())?;
    }
    for (position, group) in store.group_chats.iter().enumerate() {
      let head = GroupChatRecord {
        id: group.id.clone(), name: group.name.clone(), created_at_ms: group.created_at_ms,
        shared_context: group.shared_context.clone(), shared_skills: group.shared_skills.clone(),
        member_roles: group.member_roles.clone(), workflow_mode: group.workflow_mode,
        max_relay_hops: group.max_relay_hops, commander: group.commander.clone(),
        thread_bindings: group.thread_bindings.clone(), cross_member_context: group.cross_member_context,
        allow_relay_return: group.allow_relay_return,
        max_revisits_per_member: group.max_revisits_per_member,
        task_cards: group.task_cards.clone(),
        relay_templates: group.relay_templates.clone(),
        automation: group.automation.clone(),
        members: Vec::new(), messages: Vec::new(),
      };
      self.put("groups", "", &group.id, position, &head)?;
      self.collection("group_members", &group.id, &group.members, |member| account_id(&member.provider_id, &member.uuid))?;
      self.messages(format!("group:{}", group.id), &group.messages, GROUP_WINDOW)?;
    }
    for (position, chat) in store.cue_direct_chats.iter().enumerate() {
      let id = chat_id(chat);
      let head = CueDirectChatRecord {
        provider_id: chat.provider_id.clone(), account_uuid: chat.account_uuid.clone(),
        thread_url: chat.thread_url.clone(), last_remote_event_id: chat.last_remote_event_id.clone(),
        active_topic_id: chat.active_topic_id.clone(), active_topic_title: chat.active_topic_title.clone(),
        archived_topics: Vec::new(), messages: Vec::new(),
      };
      self.put("conversations", "", &id, position, &head)?;
      self.messages(direct_owner(&id, chat.active_topic_id.as_deref()), &chat.messages, DIRECT_WINDOW)?;
      for (topic_position, topic) in chat.archived_topics.iter().enumerate() {
        let head = DirectChatTopic {
          id: topic.id.clone(), title: topic.title.clone(), thread_url: topic.thread_url.clone(),
          last_remote_event_id: topic.last_remote_event_id.clone(), updated_at_ms: topic.updated_at_ms,
          messages: Vec::new(),
        };
        self.put("topics", &id, &topic.id, topic_position, &head)?;
        self.messages(direct_owner(&id, Some(&topic.id)), &topic.messages, DIRECT_WINDOW)?;
      }
    }

    for owner in self.old.starts.keys() {
      if !self.next.starts.contains_key(owner) {
        self.connection.prepare_cached("DELETE FROM threads WHERE owner=?1")?.execute([owner])?;
      }
    }
    for key @ (table, owner, id) in self.old.rows.keys() {
      if !self.next.rows.contains_key(key) {
        self.connection.prepare_cached(&format!("DELETE FROM {table} WHERE owner=?1 AND id=?2"))?
          .execute(params![owner, id])?;
      }
    }
    self.next.rows.retain(|(table, owner, _), (position, _)| {
      !matches!(*table, "messages" | "tasks") || *position >= self.next.starts[owner]
    });
    Ok(self.next)
  }
}

struct Reader<'a> {
  connection: &'a Connection,
  index: Index,
  full: bool,
  cipher: &'a PayloadCipher,
}

impl Reader<'_> {
  fn collection<T: DeserializeOwned>(&mut self, table: &'static str, owner: &str) -> DbResult<Vec<T>> {
    let mut statement = self.connection.prepare_cached(&format!(
      "SELECT id,position,payload FROM {table} WHERE owner=?1 ORDER BY position"
    ))?;
    let mut rows = statement.query([owner])?;
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
      let id: String = row.get(0)?;
      let position = row.get(1)?;
      let stored: String = row.get(2)?;
      let (payload, was_encrypted) = self.cipher.decrypt(table, owner, &id, &stored)?;
      if encrypt_table(table) && !was_encrypted {
        self.index.plaintext.insert((table, owner.to_owned(), id.clone()));
      }
      self.index.rows.insert((table, owner.to_owned(), id), (position, Sha256::digest(payload.as_bytes()).into()));
      items.push(serde_json::from_str(&payload)?);
    }
    Ok(items)
  }

  fn messages(&mut self, owner: String) -> DbResult<Vec<GroupChatMessage>> {
    let Some(&start) = self.index.starts.get(&owner) else {
      return Ok(Vec::new());
    };
    let mut statement = self.connection.prepare_cached(
      "SELECT m.id,m.position,m.payload,t.payload FROM messages m
       LEFT JOIN tasks t ON m.owner=t.owner AND m.id=t.id
       WHERE m.owner=?1 AND m.position>=?2 ORDER BY m.position"
    )?;
    let first = if self.full { 0 } else { start };
    let mut rows = statement.query(params![&owner, first])?;
    let mut messages = Vec::new();
    while let Some(row) = rows.next()? {
      let id: String = row.get(0)?;
      let position: usize = row.get(1)?;
      let payload: String = row.get(2)?;
      let mut message: GroupChatMessage = serde_json::from_str(&payload)?;
      if message.id != id || position != first + messages.len() {
        return Err("消息标识或顺序不匹配".into());
      }
      if position >= start {
        self.index.rows.insert(("messages", owner.clone(), id.clone()), (position, Sha256::digest(payload.as_bytes()).into()));
      }
      if let Some(task) = row.get::<_, Option<String>>(3)? {
        message.task = Some(serde_json::from_str(&task)?);
        if position >= start {
          self.index.rows.insert(("tasks", owner.clone(), id), (position, Sha256::digest(task.as_bytes()).into()));
        }
      }
      messages.push(message);
    }
    if messages.is_empty() || first + messages.len() <= start {
      return Err("数据库缺少会话消息".into());
    }
    Ok(messages)
  }

  fn load(connection: &Connection, full: bool, cipher: &PayloadCipher) -> DbResult<(AccountsStoreFile, Index)> {
    let mut reader = Reader { connection, full, index: Index::default(), cipher };
    let mut statement = connection.prepare("SELECT owner,first_live FROM threads")?;
    reader.index.starts = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
      .collect::<rusqlite::Result<_>>()?;
    let mut state: Vec<Value> = reader.collection("state", "")?;
    if state.len() < 2 || state.len() > 3 {
      return Err("数据库缺少应用配置".into());
    }
    let cloud_account: CloudAccountSession = if state.len() == 3 {
      serde_json::from_value(state.remove(2))?
    } else {
      CloudAccountSession::default()
    };
    let (version, last_committed, pending_cleanup) = serde_json::from_value(state.remove(1))?;
    if version != STORE_VERSION {
      return Err("不支持此账号数据版本".into());
    }
    let mut store = AccountsStoreFile {
      version, last_committed, pending_cleanup, settings: serde_json::from_value(state.remove(0))?,
      accounts: reader.collection("accounts", "")?,
      group_chats: reader.collection("groups", "")?,
      cue_direct_chats: reader.collection("conversations", "")?,
      external_agents: reader.collection("external_agents", "")?,
      proxy_pools: reader.collection("proxy_pools", "")?,
      custom_providers: reader.collection("custom_providers", "")?,
      prompt_templates: reader.collection("prompt_templates", "")?,
      notes: reader.collection("notes", "")?,
      cloud_account,
    };
    for pool in &mut store.proxy_pools {
      pool.subscription_nodes = reader.collection("proxy_nodes", &pool.id)?;
    }
    for group in &mut store.group_chats {
      group.members = reader.collection("group_members", &group.id)?;
      group.messages = reader.messages(format!("group:{}", group.id))?;
    }
    for chat in &mut store.cue_direct_chats {
      let id = chat_id(chat);
      chat.messages = reader.messages(direct_owner(&id, chat.active_topic_id.as_deref()))?;
      chat.archived_topics = reader.collection("topics", &id)?;
      for topic in &mut chat.archived_topics {
        topic.messages = reader.messages(direct_owner(&id, Some(&topic.id)))?;
      }
    }
    Ok((store, reader.index))
  }
}

fn conversations<'a>(
  groups: &'a mut [GroupChatRecord],
  chats: &'a mut [CueDirectChatRecord],
) -> impl Iterator<Item = (String, &'a mut Vec<GroupChatMessage>, usize)> {
  let groups = groups.iter_mut().map(|group| {
    (format!("group:{}", group.id), &mut group.messages, GROUP_WINDOW)
  });
  let direct = chats.iter_mut().flat_map(|chat| {
    let id = chat_id(chat);
    let active = direct_owner(&id, chat.active_topic_id.as_deref());
    std::iter::once((active, &mut chat.messages, DIRECT_WINDOW))
      .chain(chat.archived_topics.iter_mut().map(move |topic| {
        (direct_owner(&id, Some(&topic.id)), &mut topic.messages, DIRECT_WINDOW)
      }))
  });
  groups.chain(direct)
}

fn trim_cache(store: &mut AccountsStoreFile) {
  for (_, messages, limit) in conversations(&mut store.group_chats, &mut store.cue_direct_chats) {
    let start = cache_start(messages, limit);
    messages.drain(..start);
  }
}

fn prepare_topics(store: &mut AccountsStoreFile) {
  for chat in &mut store.cue_direct_chats {
    if chat.active_topic_id.is_none() && chat.messages.len() > DIRECT_WINDOW {
      chat.active_topic_id = Some(format!("topic-{}", Uuid::new_v4().simple()));
    }
  }
}

fn recover_interrupted(store: &mut AccountsStoreFile) -> bool {
  let mut changed = false;
  let groups = store.group_chats.iter_mut().flat_map(|group| &mut group.messages);
  let direct = store.cue_direct_chats.iter_mut().flat_map(|chat| {
    chat.messages.iter_mut().chain(chat.archived_topics.iter_mut().flat_map(|topic| &mut topic.messages))
  });
  for message in groups.chain(direct) {
    if matches!(message.status, GroupReplyStatus::Queued | GroupReplyStatus::Sending | GroupReplyStatus::Streaming) {
      changed = true;
      if let Some(task) = &mut message.task {
        task.submission_unconfirmed |= message.status == GroupReplyStatus::Streaming;
      }
      if message.task.is_some() || message.content.trim().is_empty() {
        message.status = GroupReplyStatus::Error;
        message.error.get_or_insert_with(|| "上次应用退出时未完成生成".to_string());
      } else {
        message.status = GroupReplyStatus::Done;
      }
    } else if message.status == GroupReplyStatus::WaitingApproval {
      let in_mem_only = message.pending_approval.as_ref().is_none_or(|ap| {
        matches!(ap.provider.as_str(), "desktop" | "webview_input" | "webview_click")
      });
      if in_mem_only {
        changed = true;
        let had_req = message.pending_approval.take().is_some();
        message.status = GroupReplyStatus::Error;
        message.error.get_or_insert_with(|| {
          if had_req {
            "上次应用退出导致待确认操作已中断，请重试".to_string()
          } else {
            "上次授权请求状态不完整".to_string()
          }
        });
      }
    }
  }
  changed
}

impl Database {
  fn filter_history(&self, store: &mut AccountsStoreFile) -> DbResult<()> {
    let mut query = self.connection.prepare_cached(
      "SELECT EXISTS(SELECT 1 FROM messages WHERE owner=?1 AND id=?2 AND position<?3)"
    )?;
    for (owner, messages, _) in conversations(&mut store.group_chats, &mut store.cue_direct_chats) {
      let Some(&start) = self.index.starts.get(&owner).filter(|start| **start > 0) else {
        continue;
      };
      let mut duplicates = HashSet::new();
      for message in messages.iter() {
        if !self.index.rows.contains_key(&("messages", owner.clone(), message.id.clone()))
          && query.query_row(params![owner, &message.id, start], |row| row.get::<_, bool>(0))?
        {
          duplicates.insert(message.id.clone());
        }
      }
      if !duplicates.is_empty() {
        messages.retain(|message| !duplicates.contains(&message.id));
      }
    }
    Ok(())
  }

  fn open(directory: &Path) -> DbResult<(Self, AccountsStoreFile)> {
    fs::create_dir_all(directory)?;
    restrict_permissions(directory, 0o700);
    let cipher = load_or_create_master_key(directory)?;
    let path = directory.join("accounts.db");
    let legacy = directory.join("accounts.json");
    let backup = directory.join("accounts.json.bak");
    let mut connection = Connection::open(path)?;
    connection.busy_timeout(std::time::Duration::from_secs(5))?;
    connection.execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=NORMAL;")?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = transaction.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let mut migrated = false;
    let (mut store, index) = match version {
      0 => {
        let nonempty: bool = transaction.query_row(
          "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table')", [], |row| row.get(0)
        )?;
        if nonempty || backup.try_exists()? {
          return Err("账号数据库未初始化且存在旧数据，已停止写入".into());
        }
        migrated = legacy.try_exists()?;
        let mut source = if migrated { read_legacy(&legacy)? } else { AccountsStoreFile::default() };
        prepare_topics(&mut source);
        create_schema(&transaction)?;
        let writer = Writer { connection: &transaction, old: &Index::default(), next: Index::default(), messages: MessageWrites::All, cipher: &cipher };
        writer.write(&source)?;
        let (copy, index) = Reader::load(&transaction, true, &cipher)?;
        if copy != source {
          return Err("账号数据导入校验失败".into());
        }
        let check: String = transaction.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
        if check != "ok" {
          return Err("数据库完整性校验失败".into());
        }
        (copy, index)
      }
      SCHEMA => Reader::load(&transaction, false, &cipher)?,
      _ => return Err("数据库版本不兼容，请使用更新版本的叠号".into()),
    };
    transaction.commit()?;
    connection.execute_batch("PRAGMA journal_mode=WAL;")?;
    restrict_database_files(directory);
    // Legacy plaintext copies must not survive migration.
    if migrated {
      secure_delete_file(&legacy);
      trim_cache(&mut store);
    }
    if backup.try_exists().unwrap_or(false) {
      secure_delete_file(&backup);
    }
    let mut database = Self {
      connection,
      index,
      cipher,
      directory: directory.to_path_buf(),
    };
    if recover_interrupted(&mut store) {
      database.save(&mut store, MessageWrites::All)?;
    }
    // Legacy plaintext rows (pre-encryption upgrade): re-encrypt now and
    // purge the old plaintext pages instead of waiting for a later save.
    if !database.index.plaintext.is_empty() {
      database.save(&mut store, MessageWrites::All)?;
      let _ = database.connection.execute_batch(
        "PRAGMA secure_delete=ON; PRAGMA wal_checkpoint(TRUNCATE); VACUUM;",
      );
      restrict_database_files(directory);
    }
    Ok((database, store))
  }

  fn save(&mut self, store: &mut AccountsStoreFile, messages: MessageWrites<'_>) -> DbResult<()> {
    prepare_topics(store);
    if matches!(messages, MessageWrites::All) {
      self.filter_history(store)?;
    }
    let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let writer = Writer { connection: &transaction, old: &self.index, next: Index::default(), messages, cipher: &self.cipher };
    let next = writer.write(store)?;
    transaction.commit()?;
    restrict_database_files(&self.directory);
    self.index = next;
    trim_cache(store);
    Ok(())
  }
}

impl AccountStorage {
  pub(super) fn open(legacy: &Path) -> (Self, AccountsStoreFile, Option<String>) {
    let directory = legacy.parent().unwrap_or_else(|| Path::new("."));
    match Database::open(directory) {
      Ok((database, store)) => (
        Self { database: Some(Mutex::new(database)), legacy: None, error: None }, store, None
      ),
      Err(error) => {
        let database = directory.join("accounts.db");
        let uninitialized = match database.try_exists() {
          Ok(false) => true,
          Ok(true) => Connection::open_with_flags(&database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .and_then(|connection| connection.query_row(
              "SELECT (SELECT user_version FROM pragma_user_version)=0 AND NOT EXISTS(SELECT 1 FROM sqlite_master)",
              [], |row| row.get::<_, bool>(0)
            )).unwrap_or(false),
          Err(_) => false,
        };
        if uninitialized && matches!(directory.join("accounts.json.bak").try_exists(), Ok(false)) {
          if let Ok(mut store) = read_legacy(legacy) {
            recover_interrupted(&mut store);
            return (
              Self { database: None, legacy: Some(legacy.to_path_buf()), error: None }, store,
              Some(format!("数据迁移未完成，暂用原存储，下次启动自动重试：{error}")),
            );
          }
        }
        let notice = format!("无法加载本地账号数据，已停止写入并保留原文件：{error}");
        (
          Self { database: None, legacy: None, error: Some(notice.clone()) },
          AccountsStoreFile::default(), Some(notice),
        )
      }
    }
  }

  pub fn error(&self) -> Option<&str> {
    self.error.as_deref()
  }

  pub fn history_starts(&self) -> HashMap<String, usize> {
    let Some(database) = self.database.as_ref().and_then(|database| database.lock().ok()) else {
      return HashMap::new();
    };
    database.index.starts.iter().filter(|(_, start)| **start > 0)
      .map(|(key, start)| (key.clone(), *start)).collect()
  }

  pub fn include_history(
    &self, groups: &mut [GroupChatRecord], chats: &mut [CueDirectChatRecord],
  ) -> Result<(), String> {
    let Some(database) = &self.database else {
      return Ok(());
    };
    let database = database.lock().map_err(|_| "数据库状态异常")?;
    for (owner, messages, _) in conversations(groups, chats) {
      let start = database.index.starts.get(&owner).copied().unwrap_or_default();
      if start == 0 {
        continue;
      }
      let mut history = Self::read_history(&database.connection, &owner, start, start)?;
      history.append(messages);
      *messages = history;
    }
    Ok(())
  }

  pub fn find_sync_blob_sha256(&self, safe_name: &str) -> Option<String> {
    let database = self.database.as_ref()?.lock().ok()?;
    let mut statement = database
      .connection
      .prepare_cached("SELECT payload FROM messages WHERE instr(payload, ?1) > 0")
      .ok()?;
    let mut rows = statement.query([safe_name]).ok()?;
    while let Ok(Some(row)) = rows.next() {
      let Ok(payload) = row.get::<_, String>(0) else {
        continue;
      };
      let Ok(message) = serde_json::from_str::<GroupChatMessage>(&payload) else {
        continue;
      };
      if let Some(sha) = message.media.into_iter().find_map(|m| {
        if m.local_path.as_deref().map(str::trim) == Some(safe_name) {
          m.sync_blob_sha256
        } else {
          None
        }
      }) {
        return Some(sha);
      }
    }
    None
  }

  pub fn history(directory: &Path, owner: &str, before: usize) -> Result<Vec<GroupChatMessage>, String> {
    let mut connection = Connection::open_with_flags(
      directory.join("accounts.db"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
    ).map_err(|error| error.to_string())?;
    connection
      .busy_timeout(std::time::Duration::from_secs(5))
      .map_err(|error| error.to_string())?;
    let transaction = connection.transaction().map_err(|error| error.to_string())?;
    let start: usize = transaction.query_row(
      "SELECT COALESCE((SELECT first_live FROM threads WHERE owner=?1), 0)", [owner], |row| row.get(0)
    ).map_err(|error| error.to_string())?;
    if before == 0 || before > start {
      return Err("当前会话已变更，请重新加载".into());
    }
    Self::read_history(&transaction, owner, before, 40)
  }

  fn read_history(
    connection: &Connection, owner: &str, before: usize, limit: usize,
  ) -> Result<Vec<GroupChatMessage>, String> {
    let mut statement = connection.prepare_cached(
      "SELECT m.payload,t.payload FROM messages m
       LEFT JOIN tasks t ON m.owner=t.owner AND m.id=t.id
       WHERE m.owner=?1 AND m.position<?2 ORDER BY m.position DESC LIMIT ?3"
    ).map_err(|error| error.to_string())?;
    let rows = statement.query_map(params![owner, before, limit], |row| {
      Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
    })
      .map_err(|error| error.to_string())?;
    let mut messages = Vec::new();
    for row in rows {
      let (payload, task) = row.map_err(|error| error.to_string())?;
      let mut message: GroupChatMessage = serde_json::from_str(&payload).map_err(|error| error.to_string())?;
      message.task = task.as_deref().map(serde_json::from_str).transpose().map_err(|error| error.to_string())?;
      messages.push(message);
    }
    if messages.len() != limit.min(before) {
      return Err("历史消息读取不完整".to_string());
    }
    messages.reverse();
    Ok(messages)
  }

  pub fn save(&mut self, store: &mut AccountsStoreFile, messages: MessageWrites<'_>) -> Result<(), String> {
    if let Some(database) = &mut self.database {
      return database.get_mut().map_err(|_| "数据库状态异常".to_string())?
        .save(store, messages).map_err(|error| format!("保存本地数据失败：{error}"));
    }
    if let Some(legacy) = &self.legacy {
      return save_store_atomic(legacy, store);
    }
    Err(self.error.clone().unwrap_or_else(|| "本地存储不可用".to_string()))
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  struct TempDir(PathBuf);

  impl TempDir {
    fn new(prefix: &str) -> Self {
      let path = std::env::temp_dir().join(format!("diehao-db-{prefix}-{}", Uuid::new_v4().simple()));
      fs::create_dir_all(&path).unwrap();
      Self(path)
    }
  }

  impl Drop for TempDir {
    fn drop(&mut self) {
      let _ = fs::remove_dir_all(&self.0);
    }
  }

  fn make_msg(id: &str, role: &str, content: &str, status: GroupReplyStatus) -> GroupChatMessage {
    GroupChatMessage {
      id: id.to_string(),
      role: role.to_string(),
      sender: None,
      sender_name: if role == "user" { "我".to_string() } else { "AI".to_string() },
      content: content.to_string(),
      created_at_ms: 1_700_000_000_000,
      status,
      targets: Vec::new(),
      error: None,
      stage_label: None,
      hop_depth: 0,
      auto_routed_channel: None,
      media: Vec::new(),
      pending_approval: None,
      remote_id: None,
      note_actions: Vec::new(),
      reply_to_id: None,
      task: None,
    }
  }

  fn make_group(id: &str, messages: Vec<GroupChatMessage>) -> GroupChatRecord {
    GroupChatRecord {
      id: id.to_string(),
      name: "Test Group".to_string(),
      members: Vec::new(),
      created_at_ms: 1_700_000_000_000,
      messages,
      shared_context: String::new(),
      shared_skills: Vec::new(),
      member_roles: Vec::new(),
      workflow_mode: GroupWorkflowMode::Parallel,
      max_relay_hops: 2,
      commander: None,
      thread_bindings: Vec::new(),
      cross_member_context: true,
      allow_relay_return: true,
      max_revisits_per_member: 3,
      task_cards: Vec::new(),
      relay_templates: Vec::new(),
      automation: Default::default(),
    }
  }

  #[test]
  fn legacy_json_migrates_to_sqlite_and_securely_deletes_plaintext() {
    let dir = TempDir::new("migrate");
    let legacy = dir.0.join("accounts.json");
    let mut initial = AccountsStoreFile::default();
    initial.group_chats.push(make_group(
      "g1",
      vec![
        make_msg("m1", "user", "hello", GroupReplyStatus::Done),
        make_msg("m2", "assistant", "world", GroupReplyStatus::Done),
      ],
    ));
    save_store_atomic(&legacy, &initial).unwrap();

    let (storage, store, notice) = AccountStorage::open(&legacy);
    assert!(notice.is_none());
    assert!(storage.error().is_none());
    assert!(dir.0.join("accounts.db").exists());
    assert!(!dir.0.join("accounts.json.bak").exists());
    assert!(!legacy.exists());
    assert_eq!(store.group_chats.len(), 1);
    assert_eq!(store.group_chats[0].messages.len(), 2);

    drop(storage);
    let (reopened, restored, notice2) = AccountStorage::open(&legacy);
    assert!(notice2.is_none());
    assert!(reopened.error().is_none());
    assert_eq!(restored, store);
  }

  #[test]
  fn sliding_window_history_pagination_and_include_history() {
    let dir = TempDir::new("window");
    let legacy = dir.0.join("accounts.json");
    let (mut storage, mut store, notice) = AccountStorage::open(&legacy);
    assert!(notice.is_none());

    let msgs: Vec<GroupChatMessage> = (0..135)
      .map(|i| make_msg(&format!("m{i}"), "user", &format!("msg-{i}"), GroupReplyStatus::Done))
      .collect();
    store.group_chats.push(make_group("g1", msgs));
    storage.save(&mut store, MessageWrites::All).unwrap();

    assert_eq!(store.group_chats[0].messages.len(), GROUP_WINDOW);
    assert_eq!(store.group_chats[0].messages[0].id, "m15");
    assert_eq!(storage.history_starts().get("group:g1").copied(), Some(15));

    let page = AccountStorage::history(&dir.0, "group:g1", 15).unwrap();
    assert_eq!(page.len(), 15);
    assert_eq!(page[0].id, "m0");
    assert_eq!(page[14].id, "m14");

    let mut groups_copy = store.group_chats.clone();
    let mut chats_copy = store.cue_direct_chats.clone();
    storage.include_history(&mut groups_copy, &mut chats_copy).unwrap();
    assert_eq!(groups_copy[0].messages.len(), 135);
    assert_eq!(groups_copy[0].messages[0].id, "m0");
    assert_eq!(groups_copy[0].messages[134].id, "m134");
  }

  #[test]
  fn filter_history_deduplicates_already_archived_messages_on_sync() {
    let dir = TempDir::new("dedup");
    let legacy = dir.0.join("accounts.json");
    let (mut storage, mut store, _) = AccountStorage::open(&legacy);

    let msgs: Vec<GroupChatMessage> = (0..130)
      .map(|i| make_msg(&format!("m{i}"), "user", &format!("msg-{i}"), GroupReplyStatus::Done))
      .collect();
    store.group_chats.push(make_group("g1", msgs));
    storage.save(&mut store, MessageWrites::All).unwrap();
    assert_eq!(storage.history_starts().get("group:g1").copied(), Some(10));

    store.group_chats[0]
      .messages
      .insert(0, make_msg("m2", "user", "msg-2", GroupReplyStatus::Done));
    store.group_chats[0]
      .messages
      .push(make_msg("m130", "user", "msg-130", GroupReplyStatus::Done));
    storage.save(&mut store, MessageWrites::All).unwrap();

    assert_eq!(storage.history_starts().get("group:g1").copied(), Some(11));
    assert_eq!(store.group_chats[0].messages.len(), GROUP_WINDOW);
    assert_eq!(store.group_chats[0].messages.last().unwrap().id, "m130");
  }

  #[test]
  fn interrupted_streaming_task_recovers_and_pins_cache_window() {
    let dir = TempDir::new("recover");
    let legacy = dir.0.join("accounts.json");
    let (mut storage, mut store, _) = AccountStorage::open(&legacy);

    let mut msgs: Vec<GroupChatMessage> = (0..130)
      .map(|i| make_msg(&format!("m{i}"), "user", &format!("msg-{i}"), GroupReplyStatus::Done))
      .collect();
    let mut streaming = make_msg("m6", "assistant", "partial", GroupReplyStatus::Streaming);
    streaming.task = Some(Box::new(GroupReplyTask::new("m5", "prompt", GroupTaskKind::CommanderPlan)));
    msgs[6] = streaming;

    store.group_chats.push(make_group("g1", msgs));
    storage.save(&mut store, MessageWrites::All).unwrap();
    drop(storage);

    let (reopened, restored, notice) = AccountStorage::open(&legacy);
    assert!(notice.is_none());
    assert_eq!(reopened.history_starts().get("group:g1").copied(), Some(5));
    let recovered = restored.group_chats[0]
      .messages
      .iter()
      .find(|m| m.id == "m6")
      .expect("streaming task should remain in live window");
    assert_eq!(recovered.status, GroupReplyStatus::Error);
    assert!(recovered.task.as_ref().unwrap().submission_unconfirmed);
  }

  #[test]
  fn find_sync_blob_sha256_locates_media_in_cold_history() {
    let dir = TempDir::new("cold-media");
    let legacy = dir.0.join("accounts.json");
    let (mut storage, mut store, _) = AccountStorage::open(&legacy);

    let mut msgs: Vec<GroupChatMessage> = (0..130)
      .map(|i| make_msg(&format!("m{i}"), "user", &format!("msg-{i}"), GroupReplyStatus::Done))
      .collect();
    msgs[0].media.push(GroupMediaAttachment {
      kind: "image".to_string(),
      url: "https://example.invalid/a.png".to_string(),
      mime_type: Some("image/png".to_string()),
      name: Some("a.png".to_string()),
      local_path: Some("cold_shot_1.png".to_string()),
      text_preview: None,
      size_bytes: Some(1024),
      sync_blob_sha256: Some("deadbeef1234".to_string()),
    });
    store.group_chats.push(make_group("g1", msgs));
    storage.save(&mut store, MessageWrites::All).unwrap();

    assert!(store.group_chats[0].messages.iter().all(|m| m.id != "m0"));
    assert_eq!(
      storage.find_sync_blob_sha256("cold_shot_1.png").as_deref(),
      Some("deadbeef1234")
    );
    assert!(storage.find_sync_blob_sha256("missing.png").is_none());
  }

  #[test]
  fn payload_cipher_roundtrip_and_aad_binding() {
    let cipher = PayloadCipher { key: [7u8; 32] };
    let stored = cipher.encrypt("state", "", "settings", "{\"api_key\":\"fake-secret\"}").unwrap();
    assert!(stored.starts_with(ENC_PREFIX));
    assert!(!stored.contains("fake-secret"));
    let (plain, was_encrypted) = cipher.decrypt("state", "", "settings", &stored).unwrap();
    assert!(was_encrypted);
    assert!(plain.contains("fake-secret"));
    // Ciphertext is bound to table/owner/id: transplanting must fail.
    assert!(cipher.decrypt("accounts", "", "settings", &stored).is_err());
    assert!(cipher.decrypt("state", "", "cloud_account", &stored).is_err());
    // Legacy plaintext is reported so the writer re-encrypts it.
    let (_, was_encrypted) = cipher.decrypt("state", "", "settings", "{}").unwrap();
    assert!(!was_encrypted);
  }

  #[test]
  fn sensitive_payloads_encrypted_at_rest_and_key_file_0600() {
    let dir = TempDir::new("encrypted");
    let legacy = dir.0.join("accounts.json");
    let (mut storage, mut store, notice) = AccountStorage::open(&legacy);
    assert!(notice.is_none());
    store.settings.webdav.password = "fake-webdav-password".to_string();
    storage.save(&mut store, MessageWrites::All).unwrap();
    drop(storage);
    let db_bytes = fs::read(dir.0.join("accounts.db")).unwrap();
    assert!(!db_bytes.windows(18).any(|w| w == b"fake-webdav-passwo"));
    #[cfg(unix)]
    {
      use std::os::unix::fs::PermissionsExt;
      let mode = fs::metadata(dir.0.join("accounts.key")).unwrap().permissions().mode() & 0o777;
      assert_eq!(mode, 0o600);
      let db_mode = fs::metadata(dir.0.join("accounts.db")).unwrap().permissions().mode() & 0o777;
      assert_eq!(db_mode, 0o600);
    }
    let (_, restored, notice2) = AccountStorage::open(&legacy);
    assert!(notice2.is_none());
    assert_eq!(restored.settings.webdav.password, "fake-webdav-password");
  }

  #[test]
  fn legacy_plaintext_db_without_key_migrates_and_reencrypts() {
    let dir = TempDir::new("legacy-plaintext");
    let legacy = dir.0.join("accounts.json");
    // Create an encrypted db, then simulate a pre-encryption install by
    // rewriting payloads to plaintext and deleting the key file.
    let (mut storage, mut store, _) = AccountStorage::open(&legacy);
    store.settings.webdav.password = "fake-legacy-password".to_string();
    storage.save(&mut store, MessageWrites::All).unwrap();
    drop(storage);
    {
      // Faithful downgrade: decrypt every payload back to plaintext.
      let hex = fs::read_to_string(dir.0.join("accounts.key")).unwrap();
      let mut key = [0u8; 32];
      for (i, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex.trim()[i * 2..i * 2 + 2], 16).unwrap();
      }
      let cipher = PayloadCipher { key };
      let connection = Connection::open(dir.0.join("accounts.db")).unwrap();
      for table in TABLES {
        let rows: Vec<(String, String, String)> = {
          let mut stmt = connection
            .prepare(&format!("SELECT owner,id,payload FROM {table}"))
            .unwrap();
          let mapped = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap();
          mapped.collect::<rusqlite::Result<_>>().unwrap()
        };
        for (owner, id, payload) in rows {
          let (plain, _) = cipher.decrypt(table, &owner, &id, &payload).unwrap();
          connection
            .execute(
              &format!("UPDATE {table} SET payload=?1 WHERE owner=?2 AND id=?3"),
              params![plain, owner, id],
            )
            .unwrap();
        }
      }
    }
    fs::remove_file(dir.0.join("accounts.key")).unwrap();

    let (storage2, restored, notice) = AccountStorage::open(&legacy);
    assert!(notice.is_none(), "legacy plaintext db must open: {notice:?}");
    assert!(storage2.error().is_none());
    assert_eq!(restored.settings.webdav.password, "fake-legacy-password");
    assert!(dir.0.join("accounts.key").exists(), "new key minted");
    drop(storage2);
    let db_bytes = fs::read(dir.0.join("accounts.db")).unwrap();
    assert!(
      !db_bytes.windows(19).any(|w| w == b"fake-legacy-passwor"),
      "plaintext must be re-encrypted and purged on open"
    );
  }

  #[test]
  fn encrypted_db_without_key_is_refused() {
    let dir = TempDir::new("encrypted-no-key");
    let legacy = dir.0.join("accounts.json");
    let (mut storage, mut store, _) = AccountStorage::open(&legacy);
    store.settings.webdav.password = "fake-secret".to_string();
    storage.save(&mut store, MessageWrites::All).unwrap();
    drop(storage);
    fs::remove_file(dir.0.join("accounts.key")).unwrap();

    let (storage2, _, notice) = AccountStorage::open(&legacy);
    assert!(notice.is_some());
    assert!(storage2.error().is_some());
    assert!(!dir.0.join("accounts.key").exists(), "must not mint orphan key");
  }

  #[test]
  fn corrupt_database_stops_writes_and_reports_error() {
    let dir = TempDir::new("corrupt");
    let legacy = dir.0.join("accounts.json");
    fs::write(dir.0.join("accounts.db"), b"not-a-sqlite-file").unwrap();
    fs::write(dir.0.join("accounts.json.bak"), b"{}").unwrap();

    let (mut storage, mut store, notice) = AccountStorage::open(&legacy);
    assert!(notice.is_some());
    assert!(storage.error().is_some());
    assert!(storage.save(&mut store, MessageWrites::All).is_err());
  }
}
