// 账号风控防护（防封号）：合法合规的自我限频与一致性检查。
// 不绕过平台规则、不伪造指纹、不破解验证；只做：
// 1) 代理一致性体检（同平台多号共用同一出口、无代理多号、动态轮换 IP、时区不一致）
// 2) 发送频率限制（同账号最小间隔，群发逐个间隔）
// 3) 异常信号识别（限流/验证码/需重新登录）→ 自动冷却 + 提醒用户手动处理
// 三端（Windows / Mac / Android）共用同一前端逻辑，行为一致。

export interface GuardAccountLike {
  providerId: string;
  uuid: string;
  alias: string;
  authState?: string;
  proxyUrl?: string | null;
  proxyPoolId?: string | null;
  proxyPoolNodeId?: string | null;
  timezone?: string | null;
}

export interface GuardPoolLike {
  id: string;
  name: string;
  timezone?: string | null;
  dynamicRotating?: boolean;
}

export type GuardRiskLevel = "high" | "medium" | "low";

export interface GuardRisk {
  level: GuardRiskLevel;
  code:
    | "shared_proxy_same_provider"
    | "no_proxy_multi_account"
    | "dynamic_rotating_ip"
    | "timezone_mismatch"
    | "auth_abnormal";
  message: string;
  accountKeys: string[];
}

export function guardAccountKey(providerId: string, uuid: string): string {
  return `${providerId}:${uuid.toLowerCase()}`;
}

/** 代理出口标识：优先池+节点，其次直连 proxyUrl 的 host:port（不含凭据）。 */
export function proxyExitId(acc: GuardAccountLike): string | null {
  if (acc.proxyPoolId) {
    return `pool:${acc.proxyPoolId}:${acc.proxyPoolNodeId ?? "auto"}`;
  }
  const raw = (acc.proxyUrl ?? "").trim();
  if (!raw) return null;
  try {
    const u = new URL(raw.includes("://") ? raw : `http://${raw}`);
    return `url:${u.protocol}//${u.hostname}:${u.port}`;
  } catch {
    return "url:unparsed";
  }
}

export function assessAccountRisks(
  accounts: GuardAccountLike[],
  pools: GuardPoolLike[]
): GuardRisk[] {
  const risks: GuardRisk[] = [];
  const poolById = new Map(pools.map((p) => [p.id, p]));

  // 同平台多账号共用同一代理出口
  const byExit = new Map<string, GuardAccountLike[]>();
  for (const acc of accounts) {
    const exit = proxyExitId(acc);
    if (!exit) continue;
    const k = `${acc.providerId}|${exit}`;
    byExit.set(k, [...(byExit.get(k) ?? []), acc]);
  }
  for (const group of byExit.values()) {
    if (group.length >= 2) {
      risks.push({
        level: "high",
        code: "shared_proxy_same_provider",
        message: `${group.length} 个同平台账号共用同一代理出口（${group
          .map((a) => a.alias)
          .join("、")}），建议每号固定独立节点`,
        accountKeys: group.map((a) => guardAccountKey(a.providerId, a.uuid)),
      });
    }
  }

  // 同平台多账号未配代理（共用本机出口 IP）
  const noProxyByProvider = new Map<string, GuardAccountLike[]>();
  for (const acc of accounts) {
    if (proxyExitId(acc)) continue;
    noProxyByProvider.set(acc.providerId, [
      ...(noProxyByProvider.get(acc.providerId) ?? []),
      acc,
    ]);
  }
  for (const group of noProxyByProvider.values()) {
    if (group.length >= 2) {
      risks.push({
        level: "medium",
        code: "no_proxy_multi_account",
        message: `${group.length} 个同平台账号未配代理、共用本机出口（${group
          .map((a) => a.alias)
          .join("、")}），建议绑定固定代理`,
        accountKeys: group.map((a) => guardAccountKey(a.providerId, a.uuid)),
      });
    }
  }

  for (const acc of accounts) {
    const pool = acc.proxyPoolId ? poolById.get(acc.proxyPoolId) : undefined;
    if (pool?.dynamicRotating) {
      risks.push({
        level: "medium",
        code: "dynamic_rotating_ip",
        message: `「${acc.alias}」所在代理池「${pool.name}」开启了动态轮换，出口 IP 频繁变化易触发风控，建议固定节点`,
        accountKeys: [guardAccountKey(acc.providerId, acc.uuid)],
      });
    }
    if (pool?.timezone && acc.timezone && pool.timezone !== acc.timezone) {
      risks.push({
        level: "low",
        code: "timezone_mismatch",
        message: `「${acc.alias}」账号时区 ${acc.timezone} 与代理池时区 ${pool.timezone} 不一致，建议对齐`,
        accountKeys: [guardAccountKey(acc.providerId, acc.uuid)],
      });
    }
    if (acc.authState && acc.authState !== "authenticated" && acc.authState !== "unknown") {
      risks.push({
        level: "low",
        code: "auth_abnormal",
        message: `「${acc.alias}」登录状态异常（${acc.authState}），请手动重新登录，不要反复重试`,
        accountKeys: [guardAccountKey(acc.providerId, acc.uuid)],
      });
    }
  }

  const order: Record<GuardRiskLevel, number> = { high: 0, medium: 1, low: 2 };
  return risks.sort((a, b) => order[a.level] - order[b.level]);
}

export type RiskSignalKind = "rate_limited" | "captcha" | "needs_auth" | "banned" | null;

export function classifyRiskSignal(text: string): RiskSignalKind {
  const s = (text ?? "").toLowerCase();
  if (!s) return null;
  if (/封号|封禁|账号已被|account (has been )?(banned|suspended|disabled)|永久限制/.test(s)) {
    return "banned";
  }
  if (/验证码|captcha|人机验证|滑块|verify you are human|安全验证|风控验证/.test(s)) {
    return "captcha";
  }
  if (/429|too many requests|rate.?limit|限流|请求过于频繁|操作频繁|稍后再试/.test(s)) {
    return "rate_limited";
  }
  if (/needs_auth|请重新登录|登录已过期|session expired|unauthorized|401|403/.test(s)) {
    return "needs_auth";
  }
  return null;
}

/** 冷却时长（毫秒）：随连续触发次数指数增长，封顶。 */
export function cooldownMsFor(kind: Exclude<RiskSignalKind, null>, strikes: number): number {
  const base: Record<Exclude<RiskSignalKind, null>, number> = {
    rate_limited: 5 * 60_000,
    captcha: 30 * 60_000,
    needs_auth: 15 * 60_000,
    banned: 24 * 3600_000,
  };
  const factor = Math.min(2 ** Math.max(0, strikes - 1), 8);
  return Math.min(base[kind] * factor, 24 * 3600_000);
}

export interface GuardStateEntry {
  lastSendAtMs: number;
  cooldownUntilMs: number;
  strikes: number;
  lastSignal: string | null;
}

export type GuardState = Record<string, GuardStateEntry>;

const STORAGE_KEY = "maam.accountGuard.v1";

export function loadGuardState(): GuardState {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return {};
    const parsed = JSON.parse(raw) as GuardState;
    return parsed && typeof parsed === "object" ? parsed : {};
  } catch {
    return {};
  }
}

export function saveGuardState(state: GuardState): void {
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(state));
  } catch {
    // 存储不可用时静默降级，不阻断发送
  }
}

export function recordSend(state: GuardState, key: string, nowMs: number): void {
  const entry = state[key] ?? { lastSendAtMs: 0, cooldownUntilMs: 0, strikes: 0, lastSignal: null };
  entry.lastSendAtMs = nowMs;
  state[key] = entry;
}

/** 返回冷却结束时间；已在冷却中则不重复叠加（避免误报刷屏）。 */
export function recordRiskSignal(
  state: GuardState,
  key: string,
  kind: Exclude<RiskSignalKind, null>,
  nowMs: number
): number {
  const entry = state[key] ?? { lastSendAtMs: 0, cooldownUntilMs: 0, strikes: 0, lastSignal: null };
  if (entry.cooldownUntilMs > nowMs && entry.lastSignal === kind) {
    state[key] = entry;
    return entry.cooldownUntilMs;
  }
  entry.strikes += 1;
  entry.lastSignal = kind;
  entry.cooldownUntilMs = nowMs + cooldownMsFor(kind, entry.strikes);
  state[key] = entry;
  return entry.cooldownUntilMs;
}

/**
 * 发送前检查：返回需要等待的毫秒数（频率限制）与被冷却拦截的账号 key 列表。
 * 冷却中的账号不发送（保护账号），频率间隔用等待满足。
 */
export function guardCheck(
  state: GuardState,
  keys: string[],
  minIntervalSecs: number,
  nowMs: number
): { waitMs: number; blockedKeys: string[] } {
  const blockedKeys: string[] = [];
  let waitMs = 0;
  for (const key of keys) {
    const entry = state[key];
    if (!entry) continue;
    if (entry.cooldownUntilMs > nowMs) {
      blockedKeys.push(key);
      continue;
    }
    if (minIntervalSecs > 0 && entry.lastSendAtMs > 0) {
      const elapsed = nowMs - entry.lastSendAtMs;
      const need = minIntervalSecs * 1000 - elapsed;
      if (need > waitMs) waitMs = need;
    }
  }
  return { waitMs: Math.max(0, waitMs), blockedKeys };
}

export function formatCooldownRemaining(untilMs: number, nowMs: number): string {
  const mins = Math.max(1, Math.ceil((untilMs - nowMs) / 60_000));
  if (mins >= 60) return `约 ${Math.round(mins / 60)} 小时`;
  return `约 ${mins} 分钟`;
}
