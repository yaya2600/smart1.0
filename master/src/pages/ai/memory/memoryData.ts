//! 长期记忆页面的纯逻辑：作用域目标、去重、标签与格式化。
//!
//! 不依赖 React 与 Tauri，可直接在 node 测试里跑；页面组件只负责摆放。
//! 类型从 memoryApi 只做 type-only 引入，避免测试时把 invoke 桥拖进来。

import type { MemoryEntry, MemoryKind, MemoryScope } from "../../../lib/memoryApi.ts";

/** 搜索输入防抖时长（毫秒）；停止输入后才更新过滤词。 */
export const FILTER_DEBOUNCE_MS = 320;

/** 历史查询的并发批大小；标题多时避免一次打满 invoke 队列。 */
export const HISTORY_BATCH_SIZE = 6;

/** 全局与交战作用域的固定键，与 Rust 侧一致。 */
export const FIXED_SCOPE_KEY = "default";

/** 作用域筛选值；`all` 表示聚合查看。 */
export type ScopeFilter = "all" | MemoryScope;

/** 一次列表查询的目标（作用域 + 作用域键）。 */
export interface MemoryTarget {
  scope: MemoryScope;
  scopeKey: string;
}

/** 作用域筛选项；顺序即界面顺序。 */
export const SCOPE_FILTERS: { value: ScopeFilter; label: string }[] = [
  { value: "all", label: "全部" },
  { value: "agent", label: "主机" },
  { value: "global", label: "全局" },
  { value: "run", label: "本次会话" },
  { value: "engagement", label: "本次交战" },
];

/** 作用域中文名。 */
export const SCOPE_LABELS: Record<MemoryScope, string> = {
  run: "本次会话",
  agent: "主机",
  engagement: "本次交战",
  global: "全局",
};

/** 类型中文名。 */
export const KIND_LABELS: Record<MemoryKind, string> = {
  fact: "事实",
  preference: "偏好",
  procedure: "流程",
  outcome: "结论",
  lesson: "教训",
};

/** 手工补录可选的类型；与 KIND_LABELS 顺序一致。 */
export const KIND_OPTIONS: MemoryKind[] = ["fact", "preference", "procedure", "outcome", "lesson"];

/** 写入来源中文名；未知值原样显示。 */
export const SOURCE_LABELS: Record<string, string> = {
  tool: "工具",
  user: "人工",
  skill: "技能",
  distill: "蒸馏",
};

/** 把异常还原成可读中文。 */
export function errorText(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause);
}

/** Unix 毫秒 → 本地时间；0 或非法值给占位符。 */
export function formatTime(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) return "未知时间";
  const date = new Date(ms);
  if (Number.isNaN(date.getTime())) return "未知时间";
  return date.toLocaleString("zh-CN", {
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    hour12: false,
  });
}

/** 未知类型按事实显示；CSS 仍按原始值匹配颜色。 */
export function kindLabel(kind: string): string {
  return KIND_LABELS[kind.trim().toLowerCase() as MemoryKind] ?? KIND_LABELS.fact;
}

/** 作用域名称；未知值原样显示。 */
export function scopeLabel(scope: string): string {
  return SCOPE_LABELS[scope.trim().toLowerCase() as MemoryScope] ?? scope;
}

/** 按主键去重，保留更新时间较新的那条。 */
export function dedupe(entries: MemoryEntry[]): MemoryEntry[] {
  const byId = new Map<number, MemoryEntry>();
  for (const entry of entries) {
    const previous = byId.get(entry.id);
    if (previous === undefined || previous.updated_at < entry.updated_at) {
      byId.set(entry.id, entry);
    }
  }
  return [...byId.values()].sort((left, right) => right.updated_at - left.updated_at);
}

/** 根据筛选条件算出要查的作用域列表。 */
export function buildTargets(filter: ScopeFilter, key: string): MemoryTarget[] {
  const trimmed = key.trim();
  if (filter === "all") {
    const targets: MemoryTarget[] = [
      { scope: "global", scopeKey: FIXED_SCOPE_KEY },
      { scope: "engagement", scopeKey: FIXED_SCOPE_KEY },
    ];
    if (trimmed !== "") {
      targets.push({ scope: "agent", scopeKey: trimmed });
      targets.push({ scope: "run", scopeKey: trimmed });
    }
    return targets;
  }
  if (filter === "global" || filter === "engagement") {
    return [{ scope: filter, scopeKey: FIXED_SCOPE_KEY }];
  }
  return trimmed === "" ? [] : [{ scope: filter, scopeKey: trimmed }];
}

/** 某个作用域键是否必须由用户填写。 */
export function needsScopeKey(filter: ScopeFilter): boolean {
  return filter === "agent" || filter === "run";
}
