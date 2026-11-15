// 知识库数据通道：会话蒸馏、候选入库、列表检索与删除。
//
// v2 是单进程单二进制，这里全部走 Tauri command 直调进程内 `AiRuntime`，
// 不再有 `/api/v1/ai/knowledge` 这类 REST 路由，也没有可用的 fetch / XHR 通道。
// 参数命名遵循 Tauri 约定：前端送 camelCase，Rust 侧按 snake_case 接收。
import { knowledgeDelete, knowledgeDistill, knowledgeList, knowledgeSave } from "./commands.ts";

/** 列表默认返回条数；核心层会把值夹在 1..=200，这里与页面首屏保持一致。 */
export const DEFAULT_KNOWLEDGE_LIMIT = 100;

/** 知识条目类型：事实 / 步骤 / 经验 / 环境。 */
export type KnowledgeKind = "fact" | "procedure" | "lesson" | "environment";

/** 类型到界面中文名的映射；未知类型回落到「事实」，与核心层解析规则一致。 */
export const KNOWLEDGE_KIND_LABELS: Record<KnowledgeKind, string> = {
  fact: "事实",
  procedure: "步骤",
  lesson: "经验",
  environment: "环境",
};

/** 核心层返回的一条已入库知识；字段名沿用数据库列名，序列化后仍是 snake_case。 */
export interface KnowledgeEntry {
  /** 自增主键，删除时使用。 */
  id: number;
  /** 来源会话 ID；手工录入为空串。 */
  session_id: string;
  /** 条目类型字符串（fact/procedure/lesson/environment）。 */
  kind: string;
  /** 标题，同标题唯一。 */
  title: string;
  /** 正文。 */
  content: string;
  /** 逗号分隔的标签。 */
  tags: string;
  /** 创建时间（Unix 毫秒）。 */
  created_at: number;
  /** 最后更新时间（Unix 毫秒）。 */
  updated_at: number;
  /** 条目来源：manual=人工确认，auto=回合结束自动蒸馏。 */
  origin: string;
  /** 写入该条目的操作员标识；旧数据为空串。 */
  operator: string;
  /** 被注入 AI 上下文的次数；只统计检索命中。 */
  hit_count: number;
  /** 最近一次被注入的时间（Unix 毫秒）；0 表示从未命中。 */
  last_hit_at: number;
  /** 可信度（0-95）：由来源与引用次数推导的参考指标。 */
  confidence: number;
}

/** 蒸馏出来、尚未入库的候选条目。 */
export interface NewKnowledge {
  /** 条目类型；核心层缺省按事实处理。 */
  kind: string;
  /** 标题。 */
  title: string;
  /** 正文。 */
  content: string;
  /** 逗号分隔的标签。 */
  tags: string;
}

/** 一次蒸馏的返回结果。 */
export interface DistillResult {
  /** 来源会话 ID。 */
  session_id: string;
  /** 实际使用的供应商 ID。 */
  provider: string;
  /** 实际使用的模型名。 */
  model: string;
  /** 候选条目；只是候选，不会自动写库。 */
  entries: NewKnowledge[];
}

/** 把任意 kind 规范成界面中文名；未知值按「事实」显示。 */
export function knowledgeKindLabel(kind: string): string {
  const normalized = kind.trim().toLowerCase() as KnowledgeKind;
  return KNOWLEDGE_KIND_LABELS[normalized] ?? KNOWLEDGE_KIND_LABELS.fact;
}

/**
 * 读取知识库列表。
 *
 * `query` 为空串时由 Rust 侧丢弃，列表按更新时间倒序；`limit` 上限由核心层夹取。
 * 命令直接返回 `KnowledgeEntry[]`，没有旧 REST 时代的信封层。
 */
export function fetchKnowledge(
  query = "",
  limit = DEFAULT_KNOWLEDGE_LIMIT,
): Promise<KnowledgeEntry[]> {
  return knowledgeList<KnowledgeEntry[]>(query.trim(), limit);
}

/**
 * 蒸馏一个会话，只返回候选条目。
 *
 * 这条路径不会写库；调用方必须让操作员勾选并确认后再调用 `saveKnowledge`。
 */
export function distillSession(
  sessionId: string,
  provider?: string,
  model?: string,
): Promise<DistillResult> {
  return knowledgeDistill<DistillResult>(sessionId, provider, model);
}

/** 批量写入候选条目；同标题会更新原条目而不是新增，返回入库后的完整条目。 */
export function saveKnowledge(
  sessionId: string | null,
  entries: NewKnowledge[],
): Promise<KnowledgeEntry[]> {
  return knowledgeSave<KnowledgeEntry[]>(sessionId, entries);
}

/** 删除一条知识；返回核心层是否真的删除了记录。 */
export function deleteKnowledge(id: number): Promise<boolean> {
  return knowledgeDelete(id);
}