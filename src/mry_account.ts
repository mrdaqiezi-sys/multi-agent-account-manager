// Mr.Y Labs local app account (v0.9.14).
// The upstream "official" cloud server URL is empty in this fork, so the
// legacy cloud account can never log in. This module provides an on-device
// app account: username + password, stored ONLY as a salted PBKDF2-SHA256
// hash (WebCrypto). Plaintext passwords are never persisted or hardcoded.
// First run: the owner registers inside the app and sets the password.
// This is a local identity + sync gate, NOT a cloud account: it does not
// create any server-side account and must not be presented as cloud sync.
const ACCOUNT_KEY = "mrylabs.appAccount.v1";
const SESSION_KEY = "mrylabs.appSession.v1";
const SYNC_STATE_KEY = "mrylabs.syncState.v1";
const ITERATIONS = 210_000;

export interface MryAccountRecord {
  username: string;
  saltB64: string;
  hashB64: string;
  iterations: number;
  createdAtMs: number;
}
export interface MrySession { username: string; loggedInAtMs: number }
export interface MrySyncEvidence {
  atMs: number;
  channel: string;
  note: string;
}
export interface MrySyncState {
  lastSyncAtMs: number | null;
  lastSyncChannel: string; // "self_hosted" | "webdav" | "local-backup" | "simple-sync" | ""
  lastSyncNote: string;
  /** Newest-first, capped. Notes must never contain secrets/sync codes. */
  history: MrySyncEvidence[];
}

function b64(bytes: Uint8Array): string {
  let s = "";
  bytes.forEach((b) => { s += String.fromCharCode(b); });
  return btoa(s);
}
function unb64(v: string): Uint8Array {
  const s = atob(v);
  const out = new Uint8Array(s.length);
  for (let i = 0; i < s.length; i++) out[i] = s.charCodeAt(i);
  return out;
}
async function pbkdf2(password: string, salt: Uint8Array, iterations: number): Promise<Uint8Array> {
  const key = await crypto.subtle.importKey(
    "raw", new TextEncoder().encode(password), "PBKDF2", false, ["deriveBits"],
  );
  const bits = await crypto.subtle.deriveBits(
    { name: "PBKDF2", hash: "SHA-256", salt: salt as BufferSource, iterations },
    key, 256,
  );
  return new Uint8Array(bits);
}
function timingSafeEqual(a: Uint8Array, b: Uint8Array): boolean {
  if (a.length !== b.length) return false;
  let diff = 0;
  for (let i = 0; i < a.length; i++) diff |= a[i] ^ b[i];
  return diff === 0;
}

export function loadMryAccount(): MryAccountRecord | null {
  try {
    const raw = localStorage.getItem(ACCOUNT_KEY);
    if (!raw) return null;
    const p = JSON.parse(raw) as MryAccountRecord;
    // Reject corrupt/hostile records: a huge iteration count would hang login.
    const iterations = Number(p?.iterations);
    if (!p || typeof p.username !== "string" || !p.saltB64 || !p.hashB64) return null;
    if (!Number.isFinite(iterations) || iterations < 10_000 || iterations > 2_000_000) return null;
    if (unb64(p.saltB64).length < 8 || unb64(p.hashB64).length !== 32) return null;
    return { ...p, iterations };
  } catch { return null; }
}
export function loadMrySession(): MrySession | null {
  try {
    const raw = localStorage.getItem(SESSION_KEY);
    if (!raw) return null;
    const p = JSON.parse(raw) as MrySession;
    const acct = loadMryAccount();
    return p && acct && p.username === acct.username ? p : null;
  } catch { return null; }
}
export function validateMryCredentials(username: string, password: string): string | null {
  if (!/^[A-Za-z0-9._@-]{3,64}$/.test(username.trim())) return "用户名需为 3~64 位字母、数字或 . _ - @";
  if (password.length < 8) return "密码至少 8 位（本机加盐哈希保存，不存明文）";
  return null;
}
export async function registerMryAccount(username: string, password: string): Promise<MrySession> {
  const name = username.trim();
  const err = validateMryCredentials(name, password);
  if (err) throw new Error(err);
  if (loadMryAccount()) throw new Error("本机已注册 Mr.Y Labs 账号，请直接登录（如需换账号先在已登录状态下注销本机账号）");
  const salt = crypto.getRandomValues(new Uint8Array(16));
  const hash = await pbkdf2(password, salt, ITERATIONS);
  const rec: MryAccountRecord = {
    username: name, saltB64: b64(salt), hashB64: b64(hash),
    iterations: ITERATIONS, createdAtMs: Date.now(),
  };
  localStorage.setItem(ACCOUNT_KEY, JSON.stringify(rec));
  const session = { username: name, loggedInAtMs: Date.now() };
  localStorage.setItem(SESSION_KEY, JSON.stringify(session));
  return session;
}
export async function loginMryAccount(username: string, password: string): Promise<MrySession> {
  const acct = loadMryAccount();
  if (!acct) throw new Error("本机尚未注册，请先切换到「注册」设置账号密码");
  if (acct.username !== username.trim()) throw new Error("用户名或密码不正确");
  const hash = await pbkdf2(password, unb64(acct.saltB64), acct.iterations || ITERATIONS);
  if (!timingSafeEqual(hash, unb64(acct.hashB64))) throw new Error("用户名或密码不正确");
  const session = { username: acct.username, loggedInAtMs: Date.now() };
  localStorage.setItem(SESSION_KEY, JSON.stringify(session));
  return session;
}
export function logoutMryAccount(): void {
  try { localStorage.removeItem(SESSION_KEY); } catch { /* ignore */ }
}
/** Remove the local account record entirely (requires an active session). */
export function deleteMryAccount(): void {
  if (!loadMrySession()) throw new Error("请先登录再注销本机账号");
  try {
    localStorage.removeItem(ACCOUNT_KEY);
    localStorage.removeItem(SESSION_KEY);
  } catch { /* ignore */ }
}
function sanitizeSyncEvidence(raw: unknown): MrySyncEvidence[] {
  if (!Array.isArray(raw)) return [];
  return raw
    .filter((x): x is MrySyncEvidence => Boolean(x) && Number.isFinite(Number((x as MrySyncEvidence).atMs)))
    .map((x) => ({
      atMs: Number(x.atMs),
      channel: String(x.channel || "").slice(0, 40),
      note: String(x.note || "").slice(0, 200),
    }))
    .slice(0, 20);
}
export function loadMrySyncState(): MrySyncState {
  try {
    const raw = localStorage.getItem(SYNC_STATE_KEY);
    if (raw) {
      const p = JSON.parse(raw) as Partial<MrySyncState>;
      const history = sanitizeSyncEvidence(p.history);
      // Migrate pre-0.9.21 records (last-sync only) into one evidence entry.
      if (!history.length && p.lastSyncAtMs) {
        history.push({
          atMs: Number(p.lastSyncAtMs),
          channel: String(p.lastSyncChannel || "").slice(0, 40),
          note: String(p.lastSyncNote || "").slice(0, 200),
        });
      }
      return {
        lastSyncAtMs: p.lastSyncAtMs ? Number(p.lastSyncAtMs) : null,
        lastSyncChannel: String(p.lastSyncChannel || ""),
        lastSyncNote: String(p.lastSyncNote || ""),
        history,
      };
    }
  } catch { /* ignore */ }
  return { lastSyncAtMs: null, lastSyncChannel: "", lastSyncNote: "", history: [] };
}
export function recordMrySync(channel: string, note: string): MrySyncState {
  const prev = loadMrySyncState();
  const entry: MrySyncEvidence = {
    atMs: Date.now(),
    channel: channel.slice(0, 40),
    note: note.slice(0, 200),
  };
  const st: MrySyncState = {
    lastSyncAtMs: entry.atMs,
    lastSyncChannel: entry.channel,
    lastSyncNote: entry.note,
    history: [entry, ...prev.history].slice(0, 20),
  };
  try { localStorage.setItem(SYNC_STATE_KEY, JSON.stringify(st)); } catch { /* ignore */ }
  return st;
}

// ---- AI dispatch board (调度台), local persistence ----
const DISPATCH_KEY = "mrylabs.dispatchTasks.v1";
export type DispatchTaskStatus = "todo" | "doing" | "review" | "done" | "blocked";
export interface DispatchTaskLog { atMs: number; text: string }
export interface DispatchTask {
  id: string;
  title: string;
  assignee: string;
  status: DispatchTaskStatus;
  progress: number; // 0..100
  updatedAtMs: number;
  priority?: "high" | "normal" | "low";
  parentId?: string | null; // 拆解子任务
  approval?: "pending" | "approved" | "rejected" | null; // 审批
  createdAtMs?: number;
  log?: DispatchTaskLog[]; // 执行记录
}
const DISPATCH_STATUSES: DispatchTaskStatus[] = ["todo", "doing", "review", "done", "blocked"];
export function sanitizeDispatchTasks(raw: unknown): DispatchTask[] {
  if (!Array.isArray(raw)) return [];
  const out: DispatchTask[] = [];
  for (const x of raw as Array<Partial<DispatchTask>>) {
    const title = String(x?.title || "").trim().slice(0, 120);
    if (!x?.id || !title) continue;
    const progress = Number(x.progress);
    out.push({
      id: String(x.id).slice(0, 80),
      title,
      assignee: String(x.assignee || "").trim().slice(0, 40),
      status: DISPATCH_STATUSES.includes(x.status as DispatchTaskStatus)
        ? (x.status as DispatchTaskStatus)
        : "todo",
      progress: Number.isFinite(progress) ? Math.max(0, Math.min(100, Math.round(progress))) : 0,
      updatedAtMs: Number.isFinite(Number(x.updatedAtMs)) ? Number(x.updatedAtMs) : 0,
      priority: x.priority === "high" || x.priority === "low" ? x.priority : "normal",
      parentId: x.parentId ? String(x.parentId).slice(0, 80) : null,
      approval: x.approval === "pending" || x.approval === "approved" || x.approval === "rejected" ? x.approval : null,
      createdAtMs: Number.isFinite(Number(x.createdAtMs)) ? Number(x.createdAtMs) : (Number(x.updatedAtMs) || 0),
      log: Array.isArray(x.log) ? x.log.slice(0, 30).map((l) => ({ atMs: Number(l?.atMs) || 0, text: String(l?.text || "").slice(0, 200) })).filter((l) => l.text) : [],
    });
    if (out.length >= 200) break;
  }
  return out;
}
export function loadDispatchTasks(): DispatchTask[] {
  try {
    const raw = localStorage.getItem(DISPATCH_KEY);
    if (!raw) return [];
    return sanitizeDispatchTasks(JSON.parse(raw));
  } catch { return []; }
}
export function saveDispatchTasks(tasks: DispatchTask[]): void {
  try {
    localStorage.setItem(DISPATCH_KEY, JSON.stringify(sanitizeDispatchTasks(tasks)));
  } catch { /* ignore */ }
}

// ---- Server control token: AES-GCM encrypted at rest (device-local key) ----
// Scope honesty: this protects against casual plaintext exposure in local
// storage; the key lives on this device, it is NOT a user-password vault.
const SERVER_TOKEN_KEY = "mrylabs.serverTokenEnc.v1";
const SERVER_DEVICE_KEY = "mrylabs.serverDeviceKey.v1";
async function serverDeviceKey(): Promise<CryptoKey> {
  let raw = "";
  try { raw = localStorage.getItem(SERVER_DEVICE_KEY) || ""; } catch { /* ignore */ }
  if (!raw) {
    raw = b64(crypto.getRandomValues(new Uint8Array(32)));
    try { localStorage.setItem(SERVER_DEVICE_KEY, raw); } catch { /* ignore */ }
  }
  return crypto.subtle.importKey("raw", unb64(raw) as BufferSource, "AES-GCM", false, ["encrypt", "decrypt"]);
}
export async function saveServerTokenEncrypted(token: string): Promise<void> {
  if (!token) { try { localStorage.removeItem(SERVER_TOKEN_KEY); } catch { /* ignore */ } return; }
  const key = await serverDeviceKey();
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const cipher = await crypto.subtle.encrypt({ name: "AES-GCM", iv: iv as BufferSource }, key, new TextEncoder().encode(token));
  try { localStorage.setItem(SERVER_TOKEN_KEY, JSON.stringify({ iv: b64(iv), data: b64(new Uint8Array(cipher)) })); } catch { /* ignore */ }
}
export async function loadServerTokenEncrypted(): Promise<string> {
  try {
    const raw = localStorage.getItem(SERVER_TOKEN_KEY);
    if (!raw) return "";
    const { iv, data } = JSON.parse(raw);
    const key = await serverDeviceKey();
    const plain = await crypto.subtle.decrypt({ name: "AES-GCM", iv: unb64(iv) as BufferSource }, key, unb64(data) as BufferSource);
    return new TextDecoder().decode(plain);
  } catch { return ""; }
}
export function hasServerTokenEncrypted(): boolean {
  try { return Boolean(localStorage.getItem(SERVER_TOKEN_KEY)); } catch { return false; }
}
