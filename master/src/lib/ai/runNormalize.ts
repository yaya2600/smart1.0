//! AI run 的纯解析函数：会话 ID 规范化、供应商与模型回退。
//!
//! 这一层不碰网络、不碰状态机，只做「服务端给的值能不能用」的判断，
//! 方便被 store、页面和单测共同复用。

import type { AiProvider, AiStatus } from "../aiRunTypes.ts";

/**
 * 规范化服务端返回的会话 ID。
 *
 * 历史版本的服务端不返回 `session_id`，直接调用 `.trim()` 会让界面在 run
 * 已经启动后抛 TypeError，表现为「AI 对话失败并提示重试」。这里把缺失或
 * 非字符串的值统一收敛成 null，由调用方决定是否沿用本地会话 ID。
 */
export function normalizeServerSessionId(value: unknown): string | null {
  if (typeof value !== "string") return null;
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : null;
}

/**
 * 解析当前应该显示的供应商。
 *
 * 优先使用会话里保存的选择；供应商被 profile 删除后回落到默认供应商，
 * 再回落到目录第一项。返回 null 表示服务端没有配置任何供应商。
 */
export function resolveProvider(
  status: AiStatus | null,
  requestedId: string | null,
): AiProvider | null {
  // 防御半初始化状态：providers 可能不存在，不能直接读 length。
  const providers = status?.providers ?? [];
  if (providers.length === 0) return null;
  if (requestedId) {
    const requested = providers.find((provider) => provider.id === requestedId);
    if (requested !== undefined) return requested;
  }
  if (status?.default_provider) {
    const fallback = providers.find((provider) => provider.id === status.default_provider);
    if (fallback !== undefined) return fallback;
  }
  return providers[0] ?? null;
}

/**
 * 解析当前供应商下应该显示的模型。
 *
 * 会话保存的模型可能因 profile 调整而消失，因此同样做回退：
 * 指定模型 → 供应商默认模型 → 模型列表第一项。
 */
export function resolveModel(
  provider: AiProvider | null,
  requestedModel: string | null,
): string | null {
  if (provider === null) return null;
  if (requestedModel && provider.models.includes(requestedModel)) return requestedModel;
  if (provider.models.includes(provider.default_model)) return provider.default_model;
  return provider.models[0] ?? null;
}