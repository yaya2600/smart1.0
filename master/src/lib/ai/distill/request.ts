// 蒸馏链路的请求封装：把「调接口 + 判可保存 + 错误中文化」收在一处。
//
// 现状说明（重要）：
// 蒸馏与入库仍然走 `knowledgeApi`，因为知识库通道本轮不在迁移写集内
// （命令层没有对应的 invoke 封装）。这里只做薄包装：
// 1. 组件不再直接感知接口签名，后续换成 command 只改本文件；
// 2. 错误统一转成中文，避免把 Rust/HTTP 的原始字符串甩到界面上；
// 3. 可保存判定只有一份实现，勾选计数与提交过滤不会出现分歧。
//
// 不变量：本文件不持有状态、不弹提示、不吞异常，失败一律向上抛。

import { describeInvokeError } from "../../aiRun";
import { distillSession, saveKnowledge } from "../../knowledgeApi";
import type { DistillResult, KnowledgeEntry } from "../../knowledgeApi";
import type { DistillCandidate } from "./types";

/** 蒸馏失败时的兜底文案；调用方拿到的永远是可直接展示的中文。 */
const FALLBACK_DISTILL_ERROR = "请求失败，请重试";

/**
 * 去掉标题或正文为空的候选。
 *
 * 为什么在提交前过滤而不是在展示时过滤：操作员需要看到模型到底吐了什么，
 * 空条目留在列表里可以提示「这次蒸馏质量不高」，但绝不能写进知识库。
 */
export function isSavable(entry: DistillCandidate): boolean {
  return entry.title.trim().length > 0 && entry.content.trim().length > 0;
}

/** 把任意异常还原成可读中文；识别不了的异常回落到兜底文案。 */
export function describeDistillError(caught: unknown): string {
  return describeInvokeError(caught) || FALLBACK_DISTILL_ERROR;
}

/**
 * 类型名转界面中文名；转出给展示层用。
 *
 * 让展示组件从本文件拿，而不是自己去 import 知识库模块：
 * 知识库通道是唯一还留着 REST 的地方，把入口收在一处，将来替换时只改这里。
 */
export { knowledgeKindLabel } from "../../knowledgeApi";
/**
 * 请求一次会话蒸馏。
 *
 * 该调用只读会话历史、不写库；返回的 `entries` 是候选，
 * 必须由操作员勾选后再调 `saveSelectedKnowledge` 才可能落库。
 */
export async function loadDistillCandidates(
  sessionId: string,
  provider: string | null,
  model: string | null,
): Promise<DistillResult> {
  // 空串在这里等价于「由服务端决定」，所以 null 与 undefined 都要归一成 undefined。
  return distillSession(sessionId, provider ?? undefined, model ?? undefined);
}

/**
 * 批量写入候选条目；同标题会更新服务器上的原条目而不是新增。
 *
 * @param sessionId 来源会话；null 表示人工整理，不挂会话。
 * @param entries 已由调用方按 `isSavable` 过滤过的条目。
 */
export async function saveSelectedKnowledge(
  sessionId: string | null,
  entries: DistillCandidate[],
): Promise<KnowledgeEntry[]> {
  return saveKnowledge(sessionId, entries);
}