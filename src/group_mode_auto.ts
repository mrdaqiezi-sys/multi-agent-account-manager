// 群聊模式自动选择（本地规则，无网络/无模型调用）。
// 根据用户输入的任务类型推荐四种群聊工作模式之一，并给出可展示的理由。
// 规则优先级：显式点名模式 > 评审意图 > 指挥官（复杂多步拆解派发）
//           > 接力（顺序依赖） > 并行（多角度/短问答/默认）。
import type { GroupWorkflowMode } from "./types";

export interface GroupModeRecommendation {
  mode: GroupWorkflowMode;
  /** 给用户看的推荐理由（中文，界面明示）。 */
  reason: string;
  /** 命中的信号标签，便于界面/日志说明。 */
  signals: string[];
}

export const GROUP_MODE_LABELS: Record<GroupWorkflowMode, string> = {
  parallel: "并行",
  review: "评审",
  a2a_relay: "接力",
  commander: "指挥官",
};

const has = (text: string, words: string[]): string | null => {
  for (const w of words) {
    if (text.includes(w)) return w;
  }
  return null;
};

export function recommendGroupMode(
  rawText: string,
  memberCount = 0
): GroupModeRecommendation {
  const text = (rawText ?? "").trim();
  const lower = text.toLowerCase();
  const len = text.length;

  if (!text) {
    return {
      mode: "parallel",
      reason: "尚未输入任务，默认并行：多成员同时回答",
      signals: ["empty"],
    };
  }
  if (memberCount > 0 && memberCount < 2) {
    return {
      mode: "parallel",
      reason: "群内成员不足 2 人，单成员直接回答（并行）",
      signals: ["single-member"],
    };
  }

  // 1) 用户显式点名模式 —— 最高优先级。
  const explicit: Array<[GroupWorkflowMode, string[]]> = [
    ["commander", ["指挥官模式", "用指挥官", "统筹拆解", "拆解派发", "分工派活", "派发给", "commander mode"]],
    ["review", ["评审模式", "互评", "互相评审", "打分", "评分", "评审打分", "review mode"]],
    ["a2a_relay", ["接力模式", "a2a接力", "a2a 接力", "顺序接力", "relay mode"]],
    ["parallel", ["并行模式", "同时回答", "一起回答", "各自回答", "parallel mode"]],
  ];
  for (const [mode, words] of explicit) {
    const hit = has(lower, words);
    if (hit) {
      return {
        mode,
        reason: `你提到了「${hit}」，按${GROUP_MODE_LABELS[mode]}模式执行`,
        signals: [`explicit:${hit}`],
      };
    }
  }

  // 2) 评审意图：评价/审查/挑错/对比取舍已有方案或产出。
  const reviewHit = has(lower, [
    "评审", "审查", "审核", "挑错", "找问题", "找漏洞", "代码审查", "code review",
    "评价一下", "点评", "优缺点", "哪个好", "哪种更好", "对比分析", "比较一下",
    "方案对比", "可行性", "风险评估", "验收", "复核", "把关",
  ]);
  if (reviewHit) {
    return {
      mode: "review",
      reason: `任务含「${reviewHit}」，适合评审：成员互评打分后综合定稿`,
      signals: [`review:${reviewHit}`],
    };
  }

  // 3) 指挥官：复杂多步 / 大型任务，需要拆解分工再汇总。
  const numberedSteps = (text.match(/(^|\n)\s*(\d+[.、)]|[-*•])\s+/g) ?? []).length;
  const commanderHit = has(lower, [
    "统筹", "拆解", "分工", "派活", "派发", "分配任务", "整体规划", "系统地",
    "从零搭建", "完整实现", "全套", "端到端", "项目", "工程", "重构整个",
    "多模块", "多个文件", "并行推进", "汇总验收",
  ]);
  if (commanderHit && (len >= 80 || numberedSteps >= 2)) {
    return {
      mode: "commander",
      reason: `任务含「${commanderHit}」且篇幅较长，适合指挥官：一个统筹拆解派发、汇总验收`,
      signals: [`commander:${commanderHit}`, `len:${len}`],
    };
  }
  if (len >= 600 || numberedSteps >= 4) {
    return {
      mode: "commander",
      reason:
        numberedSteps >= 4
          ? `任务含 ${numberedSteps} 个条目，适合指挥官拆解派发后汇总`
          : `任务较长（${len} 字），适合指挥官拆解派发后汇总`,
      signals: [`long:${len}`, `steps:${numberedSteps}`],
    };
  }

  // 4) 接力：明确顺序依赖 / 在前一步产出上继续加工。
  const relayHit = has(lower, [
    "依次", "顺序", "轮流", "一个接一个", "接着上", "在上一步", "基于上一",
    "先写再", "先出初稿", "初稿然后", "润色", "改写", "续写", "接龙",
    "逐步完善", "迭代完善", "一步步", "分步骤", "先…再", "先...再",
  ]);
  const sequentialPair = /先[^。；\n]{1,40}(再|然后|之后)/.test(text);
  if (relayHit || sequentialPair) {
    return {
      mode: "a2a_relay",
      reason: `任务含顺序依赖${relayHit ? `「${relayHit}」` : "（先…再…）"}，适合接力：成员按 A2A 顺序接力加工`,
      signals: [`relay:${relayHit ?? "先…再"}`],
    };
  }

  // 5) 并行：多角度/头脑风暴/短问答/默认。
  const parallelHit = has(lower, [
    "头脑风暴", "多角度", "各自", "分别给出", "不同看法", "集思广益",
    " brainstorm", "几个方案", "多种方案", "大家说说", "都说说",
  ]);
  if (parallelHit) {
    return {
      mode: "parallel",
      reason: `任务含「${parallelHit.trim()}」，适合并行：多成员同时独立回答`,
      signals: [`parallel:${parallelHit.trim()}`],
    };
  }
  if (len <= 120) {
    return {
      mode: "parallel",
      reason: "短任务/问答，适合并行：多成员同时回答便于对比",
      signals: [`short:${len}`],
    };
  }
  return {
    mode: "parallel",
    reason: "未命中评审/接力/指挥官信号，默认并行：多成员同时回答",
    signals: ["default"],
  };
}
