// 屏幕流状态 → 角标文案与语义色：独立页与工作台内嵌共用，避免两处漂移。
import type { ScreenStreamStatus } from "../../lib/useScreenStream";

/** 状态 → 角标文案与语义色。 */
export const STATUS_LABEL: Record<ScreenStreamStatus, { text: string; tone: string }> = {
  idle: { text: "未选择会话", tone: "is-idle" },
  connecting: { text: "连接中…", tone: "is-pending" },
  streaming: { text: "实时", tone: "is-live" },
  error: { text: "异常", tone: "is-warn" },
  closed: { text: "已断开", tone: "is-idle" },
};
