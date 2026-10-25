//! Agent 家族 → 屏幕能力判定。
//!
//! 背景：2590 实时屏幕流由 Specter（Rust + DXGI + Media Foundation H.264）
//! 独占实现。Demon / Archon 是 C/ASM 基座，只有 2510 单张 BMP 截图；
//! Phantom 是 Linux Rust agent，同样只有 2510。若对不支持的家族下发 2590，
//! agent 会把它当成未知命令丢弃，master 侧只会看到「连上了但没有帧」，
//! 二十秒后弹超时，很容易被误判成链路故障。因此能力判定必须集中在一处，
//! 由会话抽屉和屏幕页共同引用，避免两处规则漂移。
import type { AgentKind } from "./sessionTypes";

/**
 * 支持 2590 实时屏幕流的家族。
 *
 * 只有 Specter 实现了 `CommandScreenStream`；新增支持时改这一处即可。
 */
const SCREEN_STREAM_AGENTS: readonly AgentKind[] = ["Specter"];

/** 各家族不支持实时流时的中文原因；Specter 不需要原因，故为空串。 */
const UNSUPPORTED_REASON: Record<AgentKind, string> = {
  Specter: "",
  Archon: "Archon 仅支持 2510 单张截图，实时屏幕流尚未实现",
  Demon: "Demon 仅支持 2510 单张截图，实时屏幕流尚未实现",
  Phantom: "Phantom 仅支持 2510 单张截图，实时屏幕流尚未实现",
};

/**
 * 判断该家族能否接收 2590 并推送 H.264 帧。
 *
 * @param agent 会话记录里的家族字段
 */
export function supportsScreenStream(agent: AgentKind): boolean {
  return SCREEN_STREAM_AGENTS.includes(agent);
}

/**
 * 返回不能推流时展示给操作员的中文原因。
 *
 * @returns 支持时返回 null；不支持时返回可直接放进 title / 提示条的原因
 */
export function screenStreamUnavailableReason(agent: AgentKind): string | null {
  if (supportsScreenStream(agent)) return null;
  return UNSUPPORTED_REASON[agent];
}
