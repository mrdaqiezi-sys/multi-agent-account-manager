// AI 状态监测仪（动态检测仪）— 接入 Baxter 分享的空间版规格到 Labs。
// 三人分开显示、各自算分；百分制：上下文负担 50 + 异常表现 30 +
// 长度与复杂度 20；五级预警。未知不编造：无真实数据不显示分数，
// 未知项不计入已确认分数、只抬高区间上限（下限 + 最高可达双值）。
// 原空间无数据接口，数据靠口令上报后手动填入；Labs 版填入后
// 本机持久化（localStorage），注明上报时间与来源。
import { escapeHtml } from "./i18n";

type Complexity = "unknown" | "simple" | "medium" | "complex" | "extreme";
type Strictness = "loose" | "standard" | "strict";

interface PersonState {
  source: string; // 上报时间与来源，空 = 等待上报
  occupancyPct: number | null;
  usedTokens: number | null;
  totalTokens: number | null;
  toCompressTokens: number | null;
  rounds: number | null;
  complexity: Complexity;
  forget: number | null;
  repeat: number | null;
  contradiction: number | null;
  drift: number | null;
  handoff: { goal: string; progress: string; prefs: string; materials: string; errors: string; next: string };
}

interface Person { id: string; name: string; role: string; color: string }

const PEOPLE: Person[] = [
  { id: "baxter", name: "Baxter", role: "总经理 · 主对话", color: "#3B82F6" },
  { id: "lotus", name: "Lotus", role: "Zero On 的 Muse", color: "#A855F7" },
  { id: "koda", name: "Koda", role: "Kimura Hinata 的 Muse · Mr.Y Labs 项目负责人", color: "#14B8A6" },
];

const DEFAULT_PREFS =
  "称呼我为姚总，不要叫姚哥；用中文沟通；确认反馈直接说清状态和下一步；付费/扣积分/动用额外额度前必须先经我确认；状态汇报先核最新状态，没验证不要说已完成已同步。";

function emptyState(): PersonState {
  return {
    source: "", occupancyPct: null, usedTokens: null, totalTokens: null,
    toCompressTokens: null, rounds: null, complexity: "unknown",
    forget: null, repeat: null, contradiction: null, drift: null,
    handoff: { goal: "", progress: "", prefs: DEFAULT_PREFS, materials: "", errors: "", next: "" },
  };
}

// Baxter 2026-12-24 18:48 主对话快照（空间版已填入的真实数据）。
function baxterSnapshot(): PersonState {
  const s = emptyState();
  s.source = "2026-12-24 18:48 主对话快照";
  s.occupancyPct = 51; s.usedTokens = 178360; s.totalTokens = 350000; s.toCompressTokens = 93640;
  return s;
}

const STORE_KEY = "mrylabs.aiMonitor.v1";
interface Store { strictness: Strictness; selected: string; people: Record<string, PersonState> }

function loadStore(): Store {
  try {
    const raw = JSON.parse(localStorage.getItem(STORE_KEY) || "null");
    if (raw && raw.people) return raw as Store;
  } catch { /* fall through */ }
  return {
    strictness: "standard", selected: "baxter",
    people: { baxter: baxterSnapshot(), lotus: emptyState(), koda: emptyState() },
  };
}
let store: Store = loadStore();
let generatedDoc = "";
let notice = "";

function save() { try { localStorage.setItem(STORE_KEY, JSON.stringify(store)); } catch { /* ignore */ } }

const STRICT_MULT: Record<Strictness, number> = { loose: 0.8, standard: 1, strict: 1.25 };
const COMPLEXITY_SCORE: Record<Complexity, number | null> = {
  unknown: null, simple: 2, medium: 5, complex: 8, extreme: 10,
};
const COMPLEXITY_LABEL: Record<Complexity, string> = {
  unknown: "未知", simple: "简单", medium: "中等", complex: "复杂", extreme: "极复杂",
};

interface Score {
  hasData: boolean;
  confirmed: number; // 已确认下限（向下取整展示）
  maxPossible: number; // 未知补齐后最高
  context: number | null; // /50
  anomaly: number | null; // /30，已确认部分
  anomalyMax: number;
  length: number | null; // /20，已确认部分
  lengthMax: number;
  unknownCount: number;
}

function scoreOf(s: PersonState): Score {
  const mult = STRICT_MULT[store.strictness];
  const hasData = s.occupancyPct != null || s.rounds != null || s.complexity !== "unknown"
    || s.forget != null || s.repeat != null || s.contradiction != null || s.drift != null;
  let unknownCount = 0;

  let context: number | null = null;
  if (s.occupancyPct != null) context = Math.min(50, (s.occupancyPct / 100) * 50);
  else unknownCount += 1;

  const anomalyItems: Array<[number | null, number]> = [
    [s.forget, 4], [s.repeat, 4], [s.contradiction, 5], [s.drift, 3],
  ];
  let anomalyKnown = 0; let anomalyUnknownMax = 0; let anomalyAny = false;
  for (const [count, weight] of anomalyItems) {
    if (count == null) { anomalyUnknownMax += weight * 3 * mult; unknownCount += 1; }
    else { anomalyKnown += count * weight * mult; anomalyAny = true; }
  }
  const anomaly = anomalyAny ? Math.min(30, anomalyKnown) : null;
  const anomalyMax = Math.min(30, anomalyKnown + anomalyUnknownMax);

  let lengthKnown = 0; let lengthUnknownMax = 0; let lengthAny = false;
  if (s.rounds == null) { lengthUnknownMax += 10 * mult; unknownCount += 1; }
  else { lengthKnown += Math.min(10, (s.rounds / 100) * 10) * mult; lengthAny = true; }
  const cx = COMPLEXITY_SCORE[s.complexity];
  if (cx == null) { lengthUnknownMax += 10 * mult; unknownCount += 1; }
  else { lengthKnown += cx * mult; lengthAny = true; }
  const length = lengthAny ? Math.min(20, lengthKnown) : null;
  const lengthMax = Math.min(20, lengthKnown + lengthUnknownMax);

  const confirmedRaw = (context ?? 0) + (anomaly ?? 0) + (length ?? 0);
  const maxRaw = (context ?? 50) + anomalyMax + lengthMax;
  return {
    hasData,
    confirmed: Math.floor(confirmedRaw),
    maxPossible: Math.min(100, Math.ceil(maxRaw)),
    context, anomaly, anomalyMax, length, lengthMax, unknownCount,
  };
}

function bandOf(score: number): [string, string] {
  if (score < 25) return ["状态正常", "#22C55E"];
  if (score < 45) return ["轻度疲劳", "#A3E635"];
  if (score < 65) return ["注意风险", "#F59E0B"];
  if (score < 85) return ["建议切换对话", "#F97316"];
  return ["优先交接", "#EF4444"];
}

function fmtNum(n: number | null): string {
  return n == null ? "未知" : n.toLocaleString("en-US");
}

function metricRow(label: string, value: string, unknown: boolean): string {
  return `<div class="aim-metric"><span>${escapeHtml(label)}</span><strong class="${unknown ? "aim-unknown" : ""}">${escapeHtml(value)}</strong></div>`;
}

function renderCard(p: Person): string {
  const s = store.people[p.id] || emptyState();
  const sc = scoreOf(s);
  const selected = store.selected === p.id;
  const badge = !sc.hasData ? "等待上报" : sc.unknownCount > 0 ? "部分已填入" : "已填入";
  const [band, bandColor] = bandOf(sc.confirmed);
  const scoreHtml = sc.hasData
    ? `<div class="aim-card-score"><strong>${sc.confirmed}</strong><span>/100 分 · ${escapeHtml(band)}</span></div>
       <div class="aim-card-sub">已确认下限，未知项补齐后最高 ${sc.maxPossible} 分（${escapeHtml(bandOf(sc.maxPossible)[0])}）</div>`
    : `<div class="aim-card-score"><strong>未知</strong></div>
       <div class="aim-card-sub">尚无真实数据，不显示分数、不冒充正常</div>`;
  const anomalyVal = (v: number | null) => (v == null ? "未知" : `${v} 次`);
  return `
  <button class="aim-card ${selected ? "selected" : ""}" data-aim-select="${p.id}" type="button">
    <div class="aim-card-head">
      <span class="aim-avatar" style="background:${p.color}">${escapeHtml(p.name[0])}</span>
      <span class="aim-card-name"><strong>${escapeHtml(p.name)}</strong><em>${escapeHtml(p.role)}</em></span>
      <span class="aim-badge">${escapeHtml(badge)}</span>
    </div>
    ${scoreHtml}
    <div class="aim-metrics">
      ${metricRow("上下文占用", s.occupancyPct == null ? "未知" : `${s.occupancyPct}%`, s.occupancyPct == null)}
      ${metricRow("对话轮数", s.rounds == null ? "未知" : `${s.rounds}`, s.rounds == null)}
      ${metricRow("话题复杂度", COMPLEXITY_LABEL[s.complexity], s.complexity === "unknown")}
      ${metricRow("遗忘指令", anomalyVal(s.forget), s.forget == null)}
      ${metricRow("重复错误", anomalyVal(s.repeat), s.repeat == null)}
      ${metricRow("逻辑矛盾", anomalyVal(s.contradiction), s.contradiction == null)}
      ${metricRow("偏离任务", anomalyVal(s.drift), s.drift == null)}
    </div>
    <div class="aim-riskbar" aria-hidden="true">
      <i style="background:#22C55E"></i><i style="background:#A3E635"></i><i style="background:#F59E0B"></i><i style="background:#F97316"></i><i style="background:#EF4444"></i>
      ${sc.hasData ? `<b style="left:${Math.min(100, sc.confirmed)}%;border-color:${bandColor}"></b>` : ""}
    </div>
    <div class="aim-card-source">${escapeHtml(s.source || "暂无真实数据，等待本人在群里上报")} ${selected ? "· 正在查看 ↓" : "· 填入上报数据 ›"}</div>
  </button>`;
}

function gaugeSvg(sc: Score): string {
  // 半圆仪表盘：已确认弧 + 未知区间浅色弧
  const r = 80; const cx = 100; const cy = 100;
  const arc = (from: number, to: number, color: string, width: number) => {
    const a1 = Math.PI * (1 - from / 100); const a2 = Math.PI * (1 - to / 100);
    const x1 = cx + r * Math.cos(a1); const y1 = cy - r * Math.sin(a1);
    const x2 = cx + r * Math.cos(a2); const y2 = cy - r * Math.sin(a2);
    return `<path d="M ${x1.toFixed(1)} ${y1.toFixed(1)} A ${r} ${r} 0 0 1 ${x2.toFixed(1)} ${y2.toFixed(1)}" fill="none" stroke="${color}" stroke-width="${width}" stroke-linecap="round"/>`;
  };
  const [, bandColor] = bandOf(sc.confirmed);
  return `<svg class="aim-gauge" viewBox="0 0 200 115" role="img" aria-label="风险仪表盘">
    ${arc(0, 100, "rgba(148,163,184,.25)", 14)}
    ${sc.hasData && sc.maxPossible > sc.confirmed ? arc(sc.confirmed, sc.maxPossible, "rgba(245,158,11,.35)", 14) : ""}
    ${sc.hasData && sc.confirmed > 0 ? arc(0, sc.confirmed, bandColor, 14) : ""}
    <text x="100" y="82" text-anchor="middle" class="aim-gauge-num">${sc.hasData ? sc.confirmed : "未知"}</text>
    <text x="100" y="102" text-anchor="middle" class="aim-gauge-sub">${sc.hasData ? `/100 · ${bandOf(sc.confirmed)[0]}` : "等待上报"}</text>
  </svg>`;
}

function suggestions(p: Person, s: PersonState, sc: Score): string[] {
  const out: string[] = [];
  if (!sc.hasData) {
    out.push(`暂无 ${p.name} 的真实数据：在群里发送口令「状态检测」请其上报，拿到后填入下方表单自动算分。`);
    return out;
  }
  if (sc.unknownCount > 0) {
    out.push(`先补齐未知项（共 ${sc.unknownCount} 项未评估）；补齐前总分只是下限，真实风险最高可达 ${sc.maxPossible} 分（${bandOf(sc.maxPossible)[0]}）。`);
  }
  if (s.occupancyPct != null && s.occupancyPct >= 50) {
    out.push(`上下文已过半（${s.occupancyPct}%）：后续指令尽量一次说清、减少来回确认，关键决定当场记录。`);
  }
  if (sc.confirmed >= 65) out.push("已达建议切换区间：先生成交接文档，再开新对话继续，避免遗忘指令和重复错误。");
  else if (sc.confirmed >= 45) out.push("注意风险区间：重要决定写进调度台/记忆，复杂任务拆小步确认。");
  if (out.length === 0) out.push("状态正常，继续保持；有新上报时更新填入即可。");
  return out;
}

function numInput(id: string, label: string, value: number | null, placeholder: string): string {
  return `<label class="aim-field"><span>${escapeHtml(label)}</span>
    <input id="${id}" type="number" min="0" inputmode="numeric" value="${value == null ? "" : value}" placeholder="${escapeHtml(placeholder)}" /></label>`;
}

function anomalyCounter(key: string, label: string, weight: number, desc: string, value: number | null): string {
  return `<div class="aim-counter">
    <div class="aim-counter-main"><strong>${escapeHtml(label)}</strong><em>每次 ${weight} 分 · ${escapeHtml(desc)}</em></div>
    <button class="mini-btn" data-aim-anomaly-none="${key}" type="button">无</button>
    <button class="mini-btn" data-aim-anomaly-step="${key}:-1" type="button">−</button>
    <span class="aim-counter-val">${value == null ? "未知" : value}</span>
    <button class="mini-btn" data-aim-anomaly-step="${key}:1" type="button">+</button>
  </div>`;
}

export function renderAiMonitorPanel(): string {
  const p = PEOPLE.find((x) => x.id === store.selected) || PEOPLE[0];
  const s = store.people[p.id] || emptyState();
  const sc = scoreOf(s);
  const remaining = s.usedTokens != null && s.totalTokens != null ? s.totalTokens - s.usedTokens : null;
  const strictBtn = (v: Strictness, label: string) =>
    `<button class="mini-btn ${store.strictness === v ? "primary" : ""}" data-aim-strict="${v}" type="button">${label}</button>`;
  const cxBtn = (v: Complexity) =>
    `<button class="mini-btn ${s.complexity === v ? "primary" : ""}" data-aim-complexity="${v}" type="button">${COMPLEXITY_LABEL[v]}</button>`;

  return `
  <div class="aim-wrap">
    <div class="aim-head">
      <div>
        <div class="modal-title">AI 状态监测仪 · 三人状态监测</div>
        <div class="modal-desc">Baxter、Lotus、Koda 分开显示、各自算分。未知不编造：无真实数据标未知·等待上报，不显示假分数。本页无法直接读取三人对话，靠口令上报后填入算分；填入数据保存在本机。</div>
      </div>
      <button id="modal-cancel-btn" class="btn primary" type="button">关闭</button>
    </div>
    ${notice ? `<div class="aim-notice">${escapeHtml(notice)}</div>` : ""}
    <div class="aim-cards">${PEOPLE.map(renderCard).join("")}</div>

    <div class="aim-detail">
      <div class="aim-gauge-box">
        ${gaugeSvg(sc)}
        <div class="aim-bands">
          <span>状态正常 0–24</span><span>轻度疲劳 25–44</span><span>注意风险 45–64</span><span>建议切换 65–84</span><span>优先交接 85–100</span>
        </div>
        ${sc.hasData ? `<div class="aim-card-sub">已确认 ${sc.confirmed} 分，未知项补齐后最高可达 ${sc.maxPossible} 分（${escapeHtml(bandOf(sc.maxPossible)[0])}）</div>` : ""}
      </div>
      <div class="aim-breakdown">
        <div class="aim-section-title">分项评分（百分制）· ${escapeHtml(p.name)}</div>
        ${metricRow("上下文负担 /50", sc.context == null ? "未知/50" : `${sc.context.toFixed(1)}/50 · 占用 ${s.occupancyPct}%（${fmtNum(s.usedTokens)} / ${fmtNum(s.totalTokens)} tokens，剩余 ${fmtNum(remaining)}，距压缩触发 ${fmtNum(s.toCompressTokens)}）`, sc.context == null)}
        ${metricRow("异常表现 /30", sc.anomaly == null ? `未知/30 · 四项均未评估，最高可加 ${sc.anomalyMax.toFixed(0)} 分` : `${sc.anomaly.toFixed(1)}/30 · 最高可达 ${sc.anomalyMax.toFixed(0)}`, sc.anomaly == null)}
        ${metricRow("长度与复杂度 /20", sc.length == null ? `未知/20 · 轮数与复杂度均未知，最高可加 ${sc.lengthMax.toFixed(0)} 分` : `${sc.length.toFixed(1)}/20 · 最高可达 ${sc.lengthMax.toFixed(0)}`, sc.length == null)}
        <div class="aim-section-title">改善建议</div>
        <ul class="aim-suggest">${suggestions(p, s, sc).map((x) => `<li>${escapeHtml(x)}</li>`).join("")}</ul>
        <div class="aim-section-title">检测严格程度（三人共用）</div>
        <div class="aim-row">${strictBtn("loose", "宽松")}${strictBtn("standard", "标准")}${strictBtn("strict", "严格")}
          <span class="aim-hint">标准：按口径原值计分，适合日常工作对话；宽松 ×0.8、严格 ×1.25（作用于异常与长度复杂度）</span></div>
        <div class="aim-section-title">口令检测</div>
        <div class="aim-row">
          <button class="mini-btn" data-aim-copy="状态检测" type="button">复制口令「状态检测」</button>
          <button class="mini-btn" data-aim-copy="你降智了吗" type="button">复制口令「你降智了吗」</button>
          <span class="aim-hint">在群里发送口令，请其按真实可访问的对话信息上报占用率、轮数、复杂度和四项异常</span>
        </div>
      </div>
    </div>

    <div class="aim-form">
      <div class="aim-section-title">上报数据填入 · ${escapeHtml(p.name)}（留空即未知）</div>
      <label class="aim-field aim-field-wide"><span>上报时间与来源</span>
        <input id="aim-source" type="text" value="${escapeHtml(s.source)}" placeholder="如 2026-12-24 19:30 群聊上报" /></label>
      <label class="aim-field aim-field-wide"><span>上下文占用率 ${s.occupancyPct == null ? "未知" : `${s.occupancyPct}%`}</span>
        <input id="aim-occupancy-range" type="range" min="0" max="100" value="${s.occupancyPct ?? 0}" /></label>
      <div class="aim-grid">
        ${numInput("aim-occupancy", "占用率 %", s.occupancyPct, "留空未知")}
        ${numInput("aim-used", "已用 tokens", s.usedTokens, "留空未知")}
        ${numInput("aim-total", "总容量 tokens", s.totalTokens, "留空未知")}
        ${numInput("aim-compress", "距压缩触发 tokens", s.toCompressTokens, "留空未知")}
        ${numInput("aim-rounds", "对话轮数（可填约数）", s.rounds, "留空未知")}
      </div>
      <div class="aim-row"><span class="aim-hint">话题复杂度</span>${(["unknown", "simple", "medium", "complex", "extreme"] as Complexity[]).map(cxBtn).join("")}</div>
      <div class="aim-section-title">异常表现（没留意保持未知，确认没发生点「无」）</div>
      ${anomalyCounter("forget", "遗忘指令", 4, "忘了前面定的称呼、规则、格式或已确认的决定", s.forget)}
      ${anomalyCounter("repeat", "重复错误", 4, "同一个错误被纠正后又犯，或重复已否定的方案", s.repeat)}
      ${anomalyCounter("contradiction", "逻辑矛盾", 5, "前后说法不一致，数字、状态、结论互相打架", s.contradiction)}
      ${anomalyCounter("drift", "偏离任务", 3, "答非所问、跑题，或擅自缩小、改变任务范围", s.drift)}
      <div class="aim-row">
        ${p.id === "baxter" ? `<button class="mini-btn" id="aim-restore-snapshot" type="button">恢复 18:48 快照</button>` : ""}
        <button class="mini-btn" id="aim-clear-person" type="button">清空此人数据，恢复等待上报</button>
      </div>
    </div>

    <div class="aim-form">
      <div class="aim-section-title">一键生成交接文档 · ${escapeHtml(p.name)}</div>
      ${([["goal", "任务目标"], ["progress", "工作进度"], ["prefs", "个人偏好"], ["materials", "重要资料"], ["errors", "历史错误"], ["next", "下一步操作"]] as Array<[keyof PersonState["handoff"], string]>)
        .map(([key, label]) => `<label class="aim-field aim-field-wide"><span>${label}</span>
          <textarea id="aim-handoff-${key}" rows="2">${escapeHtml(s.handoff[key])}</textarea></label>`).join("")}
      <div class="aim-row">
        <button class="btn primary" id="aim-gen-doc" type="button">生成交接文档</button>
        <button class="mini-btn" id="aim-copy-doc" type="button" ${generatedDoc ? "" : "disabled"}>复制全文</button>
        <button class="mini-btn" id="aim-download-doc" type="button" ${generatedDoc ? "" : "disabled"}>下载 .md</button>
      </div>
      ${generatedDoc ? `<pre class="aim-doc">${escapeHtml(generatedDoc)}</pre>` : ""}
      <div class="aim-hint">未知项不参与已确认分数，只抬高区间上限——不编造、不估算冒充实测；分数是提醒工具，不代表模型真实智力变化。</div>
    </div>
  </div>`;
}

function current(): PersonState {
  if (!store.people[store.selected]) store.people[store.selected] = emptyState();
  return store.people[store.selected];
}

function parseNum(el: HTMLInputElement | null): number | null {
  if (!el || el.value.trim() === "") return null;
  const n = Number(el.value);
  return Number.isFinite(n) && n >= 0 ? n : null;
}

export function bindAiMonitorPanel(rerender: () => void): void {
  const update = () => { save(); rerender(); };
  document.querySelectorAll<HTMLElement>("[data-aim-select]").forEach((el) =>
    el.addEventListener("click", () => { store.selected = el.dataset.aimSelect || "baxter"; generatedDoc = ""; notice = ""; update(); }));
  document.querySelectorAll<HTMLElement>("[data-aim-strict]").forEach((el) =>
    el.addEventListener("click", () => { store.strictness = (el.dataset.aimStrict as Strictness) || "standard"; update(); }));
  document.querySelectorAll<HTMLElement>("[data-aim-complexity]").forEach((el) =>
    el.addEventListener("click", () => { current().complexity = (el.dataset.aimComplexity as Complexity) || "unknown"; update(); }));
  document.querySelectorAll<HTMLElement>("[data-aim-copy]").forEach((el) =>
    el.addEventListener("click", async () => {
      try { await navigator.clipboard.writeText(el.dataset.aimCopy || ""); notice = `口令「${el.dataset.aimCopy}」已复制，去群里发送即可。`; }
      catch { notice = `复制失败，请手动发送口令「${el.dataset.aimCopy}」。`; }
      rerender();
    }));
  document.querySelectorAll<HTMLElement>("[data-aim-anomaly-none]").forEach((el) =>
    el.addEventListener("click", () => {
      const key = el.dataset.aimAnomalyNone as "forget" | "repeat" | "contradiction" | "drift";
      current()[key] = 0; update();
    }));
  document.querySelectorAll<HTMLElement>("[data-aim-anomaly-step]").forEach((el) =>
    el.addEventListener("click", () => {
      const [key, delta] = (el.dataset.aimAnomalyStep || "").split(":");
      const k = key as "forget" | "repeat" | "contradiction" | "drift";
      const s = current();
      s[k] = Math.max(0, (s[k] ?? 0) + Number(delta || 0));
      update();
    }));

  const bindNum = (id: string, apply: (s: PersonState, v: number | null) => void) => {
    const el = document.getElementById(id) as HTMLInputElement | null;
    el?.addEventListener("change", () => { apply(current(), parseNum(el)); update(); });
  };
  bindNum("aim-occupancy", (s, v) => { s.occupancyPct = v == null ? null : Math.min(100, v); });
  bindNum("aim-used", (s, v) => {
    s.usedTokens = v;
    if (v != null && s.totalTokens) s.occupancyPct = Math.round((v / s.totalTokens) * 100);
  });
  bindNum("aim-total", (s, v) => {
    s.totalTokens = v;
    if (v && s.usedTokens != null) s.occupancyPct = Math.round((s.usedTokens / v) * 100);
  });
  bindNum("aim-compress", (s, v) => { s.toCompressTokens = v; });
  bindNum("aim-rounds", (s, v) => { s.rounds = v; });

  const range = document.getElementById("aim-occupancy-range") as HTMLInputElement | null;
  range?.addEventListener("change", () => { current().occupancyPct = Number(range.value); update(); });
  const source = document.getElementById("aim-source") as HTMLInputElement | null;
  source?.addEventListener("change", () => { current().source = source.value.trim(); update(); });

  document.getElementById("aim-restore-snapshot")?.addEventListener("click", () => {
    store.people.baxter = baxterSnapshot(); notice = "已恢复 Baxter 18:48 快照。"; update();
  });
  document.getElementById("aim-clear-person")?.addEventListener("click", () => {
    store.people[store.selected] = emptyState(); generatedDoc = ""; notice = "已清空，恢复等待上报。"; update();
  });

  (["goal", "progress", "prefs", "materials", "errors", "next"] as Array<keyof PersonState["handoff"]>).forEach((key) => {
    const el = document.getElementById(`aim-handoff-${key}`) as HTMLTextAreaElement | null;
    el?.addEventListener("change", () => { current().handoff[key] = el.value; save(); });
  });

  document.getElementById("aim-gen-doc")?.addEventListener("click", () => {
    const p = PEOPLE.find((x) => x.id === store.selected) || PEOPLE[0];
    const s = current(); const sc = scoreOf(s);
    generatedDoc = [
      `# 交接文档 · ${p.name}`,
      ``,
      `- 数据来源：${s.source || "未知·等待上报"}`,
      `- 状态分数：${sc.hasData ? `${sc.confirmed}/100（${bandOf(sc.confirmed)[0]}），未知补齐后最高 ${sc.maxPossible} 分` : "未知（无真实数据）"}`,
      `- 上下文占用：${s.occupancyPct == null ? "未知" : `${s.occupancyPct}%（${fmtNum(s.usedTokens)} / ${fmtNum(s.totalTokens)} tokens）`}`,
      ``,
      `## 任务目标`, s.handoff.goal || "（未填）", ``,
      `## 工作进度`, s.handoff.progress || "（未填）", ``,
      `## 个人偏好`, s.handoff.prefs || "（未填）", ``,
      `## 重要资料`, s.handoff.materials || "（未填）", ``,
      `## 历史错误`, s.handoff.errors || "（未填）", ``,
      `## 下一步操作`, s.handoff.next || "（未填）", ``,
    ].join("\n");
    notice = "交接文档已生成，及时复制或下载保存。";
    rerender();
  });
  document.getElementById("aim-copy-doc")?.addEventListener("click", async () => {
    try { await navigator.clipboard.writeText(generatedDoc); notice = "交接文档全文已复制。"; }
    catch { notice = "复制失败，请手动选中下方文档复制。"; }
    rerender();
  });
  document.getElementById("aim-download-doc")?.addEventListener("click", () => {
    const blob = new Blob([generatedDoc], { type: "text/markdown;charset=utf-8" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url; a.download = `交接文档-${store.selected}.md`; a.click();
    URL.revokeObjectURL(url);
  });
}
