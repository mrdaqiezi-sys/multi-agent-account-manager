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
export interface MrySyncState {
  lastSyncAtMs: number | null;
  lastSyncChannel: string; // "self_hosted" | "webdav" | "local-backup" | ""
  lastSyncNote: string;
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
    return p && p.username && p.saltB64 && p.hashB64 ? p : null;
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
export function loadMrySyncState(): MrySyncState {
  try {
    const raw = localStorage.getItem(SYNC_STATE_KEY);
    if (raw) return JSON.parse(raw) as MrySyncState;
  } catch { /* ignore */ }
  return { lastSyncAtMs: null, lastSyncChannel: "", lastSyncNote: "" };
}
export function recordMrySync(channel: string, note: string): MrySyncState {
  const st: MrySyncState = { lastSyncAtMs: Date.now(), lastSyncChannel: channel, lastSyncNote: note };
  try { localStorage.setItem(SYNC_STATE_KEY, JSON.stringify(st)); } catch { /* ignore */ }
  return st;
}

// ---- AI dispatch board (调度台), local persistence ----
const DISPATCH_KEY = "mrylabs.dispatchTasks.v1";
export type DispatchTaskStatus = "todo" | "doing" | "review" | "done" | "blocked";
export interface DispatchTask {
  id: string;
  title: string;
  assignee: string;
  status: DispatchTaskStatus;
  progress: number; // 0..100
  updatedAtMs: number;
}
export function loadDispatchTasks(): DispatchTask[] {
  try {
    const raw = localStorage.getItem(DISPATCH_KEY);
    if (!raw) return [];
    const arr = JSON.parse(raw) as DispatchTask[];
    return Array.isArray(arr) ? arr.filter((x) => x && x.id && x.title) : [];
  } catch { return []; }
}
export function saveDispatchTasks(tasks: DispatchTask[]): void {
  try { localStorage.setItem(DISPATCH_KEY, JSON.stringify(tasks.slice(0, 200))); } catch { /* ignore */ }
}
