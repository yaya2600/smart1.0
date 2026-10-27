// 知识库 REST 客户端：会话蒸馏、候选入库、列表检索与删除。
//
// 所有请求都经 Rust 侧代理，原因见 apiClient.ts 顶部注释：teamserver 没有
// CORS 响应头且使用自签证书，浏览器 fetch 无法直接访问。
import { apiGetJson, apiSendJson } from "./apiClient.ts";

/** 列表默认返回条数；与服务端默认值一致，页面一次展示足够多的知识。 */
export const DEFAULT_KNOWLEDGE_LIMIT = 100;

/** 知识条目类型：事实 / 步骤 / 经验 / 环境。 */
export type KnowledgeKind = "fact" | "procedure" | "lesson" | "environment";

/** 类型到界面中文名的映射；未知类型回落到「事实」，与服务端解析规则一致。 */
export const KNOWLEDGE_KIND_LABELS: Record<KnowledgeKind, string> = {
  fact: "事实",
  procedure: "步骤",
  lesson: "经验",
  environment: "环境",
};

/** 服务端返回的一条已入库知识。 */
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
  /** 条目类型；服务端缺省按事实处理。 */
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

/** 批量写入接口的响应：返回写入后的完整条目（含数据库 ID）。 */
interface SaveKnowledgeResponse {
  /** 写入或更新后的条目。 */
  entries: KnowledgeEntry[];
}

/** 删除接口的响应。 */
interface DeleteKnowledgeResponse {
  /** 是否真的删除了一条记录；条目已不存在时为 false。 */
  deleted: boolean;
}

/** 把任意 kind 规范成界面中文名；未知值按「事实」显示。 */
export function knowledgeKindLabel(kind: string): string {
  const normalized = kind.trim().toLowerCase() as KnowledgeKind;
  return KNOWLEDGE_KIND_LABELS[normalized] ?? KNOWLEDGE_KIND_LABELS.fact;
}

/**
 * 读取知识库列表。
 *
 * @param query 可选关键词；为空时按更新时间倒序
 * @param limit 返回条数；服务端最多 200
 */
export async function fetchKnowledge(
  query = "",
  limit = DEFAULT_KNOWLEDGE_LIMIT,
): Promise<KnowledgeEntry[]> {
  const params = new URLSearchParams();
  const keyword = query.trim();
  if (keyword) params.set("query", keyword);
  params.set("limit", String(limit));
  return apiGetJson<KnowledgeEntry[]>(`/api/v1/ai/knowledge?${params.toString()}`);
}

/**
 * 蒸馏一个会话，只返回候选条目。
 *
 * 这个接口不会写库；调用方必须让操作员勾选并确认后再调用 `saveKnowledge`。
 */
export async function distillSession(
  sessionId: string,
  provider?: string,
  model?: string,
): Promise<DistillResult> {
  return apiSendJson<DistillResult>(
    "POST",
    `/api/v1/ai/sessions/${encodeURIComponent(sessionId)}/distill`,
    { provider: provider ?? null, model: model ?? null },
  );
}

/** 批量写入候选条目；同标题会更新原条目而不是新增。 */
export async function saveKnowledge(
  sessionId: string | null,
  entries: NewKnowledge[],
): Promise<KnowledgeEntry[]> {
  const response = await apiSendJson<SaveKnowledgeResponse>("POST", "/api/v1/ai/knowledge", {
    session_id: sessionId,
    entries,
  });
  return response.entries;
}

/** 删除一条知识；返回服务端是否真的删除了记录。 */
export async function deleteKnowledge(id: number): Promise<boolean> {
  const response = await apiSendJson<DeleteKnowledgeResponse>(
    "DELETE",
    `/api/v1/ai/knowledge/${id}`,
  );
  return response.deleted === true;
}