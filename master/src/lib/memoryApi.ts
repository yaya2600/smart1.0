/**
 * 长期记忆的 Tauri 桥。
 *
 * 数据全部来自 `core/src/ai/run.rs` 的同名方法（`memory_list` / `memory_history` /
 * `memory_write` / `memory_delete`），页面里禁止 fetch / XHR / WebSocket。
 *
 * 命令名已登记进 `lib/commands.ts` 的 `CMD` 表，Rust 侧同名 `#[tauri::command]`
 * 已在 `generate_handler!` 注册，键名必须两端完全一致。
 */
import { call, CMD } from "./commands";

/** 列表上限：与 `core/src/ai/memory.rs` 的 `MAX_MEMORY_LIST_LIMIT` 对齐，Rust 侧会再钳一次。 */
export const MAX_MEMORY_LIST_LIMIT = 200;

/** 记忆作用域：本次会话 / 按主机 / 本次交战 / 全局。 */
export type MemoryScope = "run" | "agent" | "engagement" | "global";

/** 记忆类型。 */
export type MemoryKind = "fact" | "preference" | "procedure" | "outcome" | "lesson";

/** 写入来源：工具 / 人工 / 技能 / 蒸馏。 */
export type MemorySource = "tool" | "user" | "skill" | "distill";

/** 可信度：经过人工确认的才 trusted，工具输出一律 untrusted。 */
export type MemoryTrust = "trusted" | "untrusted";

/**
 * 一条记忆。字段名沿用数据库列名，Rust 侧未加 serde rename，序列化后是 snake_case。
 */
export interface MemoryEntry {
  /** 自增主键，删除时使用。 */
  id: number;
  /** 作用域（run / agent / engagement / global）。 */
  scope: string;
  /** 作用域键：run_id / agent_id，全局与交战固定 `default`。 */
  scope_key: string;
  /** 归属 agent；交战与全局作用域可为空串。 */
  agent_id: string;
  /** 标题，同作用域同标题唯一。 */
  title: string;
  /** 正文（纯文本）。 */
  content: string;
  /** 写入来源（tool / user / skill / distill）。 */
  source: string;
  /** 可信度（trusted / untrusted）。 */
  trust: string;
  /** 首次写入时间（Unix 毫秒）。 */
  created_at: number;
  /** 最近更新时间（Unix 毫秒）。 */
  updated_at: number;
  /** 过期时间（Unix 毫秒）；0 表示不过期。 */
  expires_at: number;
  /** 类型（fact / preference / procedure / outcome / lesson）。 */
  kind: string;
  /** 置信度 0..1。 */
  confidence: number;
  /** 证据来源说明，可空。 */
  provenance: string;
  /** 产生该记忆的 run id；手工写入为空串。 */
  source_run_id: string;
  /** 被哪条新记忆取代；null 表示当前有效。 */
  superseded_by: number | null;
  /** 软删除时间（Unix 毫秒）；0 表示未删除。 */
  deleted_at: number;
  /** 最近一次被检索命中的时间（Unix 毫秒）；0 表示从未命中。 */
  last_hit_at: number;
  /** 容量归档时间（Unix 毫秒）；0 表示未归档。 */
  archived_at: number;
}

/** 待写入的记忆；缺省字段由存储层补齐。 */
export interface NewMemory {
  /** 标题，必填。 */
  title: string;
  /** 正文，必填。 */
  content: string;
  /** 类型；空串按 fact 处理。 */
  kind: string;
  /** 置信度；null 由 Rust 侧补默认值。 */
  confidence: number | null;
  /** 证据来源说明，可空。 */
  provenance: string;
  /** 产生该记忆的 run id，可空。 */
  source_run_id: string;
}

/** 手工写入的完整参数。 */
export interface WriteMemoryInput {
  /** 作用域。 */
  scope: MemoryScope;
  /** 作用域键，必须非空。 */
  scopeKey: string;
  /** 归属 agent；非 agent 作用域传空串。 */
  agentId: string;
  /** 记忆内容。 */
  entry: NewMemory;
  /** 写入来源。 */
  source: MemorySource;
  /** 可信度。 */
  trust: MemoryTrust;
  /** 操作员标识；v2 单用户固定为 `local`。 */
  operator: string;
}

/** 删除参数。 */
export interface DeleteMemoryInput {
  /** 作用域。 */
  scope: MemoryScope;
  /** 作用域键。 */
  scopeKey: string;
  /** 要删除的记忆主键。 */
  id: number;
  /** 操作员标识。 */
  operator: string;
}

/** 四个命令名已登记进 `lib/commands.ts` 的 `CMD` 表，这里直接取用。 */
const MEMORY_LIST = CMD.memoryList;
const MEMORY_HISTORY = CMD.memoryHistory;
const MEMORY_WRITE = CMD.memoryWrite;
const MEMORY_DELETE = CMD.memoryDelete;

/** 列出一个作用域下的当前有效记忆，按更新时间倒序。 */
export function listMemories(
  scope: MemoryScope,
  scopeKey: string,
  limit = MAX_MEMORY_LIST_LIMIT,
): Promise<MemoryEntry[]> {
  return call<MemoryEntry[]>(MEMORY_LIST, { scope, scopeKey, limit });
}

/** 列出一个标题的历史版本链（含被取代的旧值与墓碑），按写入顺序倒序。 */
export function historyMemories(
  scope: MemoryScope,
  scopeKey: string,
  title: string,
  limit = MAX_MEMORY_LIST_LIMIT,
): Promise<MemoryEntry[]> {
  return call<MemoryEntry[]>(MEMORY_HISTORY, { scope, scopeKey, title, limit });
}

/** 写入一条记忆；同作用域同标题会更新而不是新增，返回落库后的条目。 */
export function writeMemory(input: WriteMemoryInput): Promise<MemoryEntry> {
  return call<MemoryEntry>(MEMORY_WRITE, {
    scope: input.scope,
    scopeKey: input.scopeKey,
    agentId: input.agentId,
    entry: input.entry,
    source: input.source,
    trust: input.trust,
    operator: input.operator,
  });
}

/** 软删一条记忆；返回是否真的删掉了。 */
export function deleteMemory(input: DeleteMemoryInput): Promise<boolean> {
  return call<boolean>(MEMORY_DELETE, {
    scope: input.scope,
    scopeKey: input.scopeKey,
    id: input.id,
    operator: input.operator,
  });
}
