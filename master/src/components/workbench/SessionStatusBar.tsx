// 工作台底部状态条：26px 单行，显示当前会话的协议、地址、状态、桌面流实时指标（如有）与提示。
// 纯展示组件；没有选中会话时只留右侧快捷键提示，不伪造空数据。
import type { RemoteSessionState } from "../../lib/remoteApi";
import { protocolLabel, SESSION_STATE_TEXT, type WorkbenchProtocol } from "../../lib/workbenchTabs";
import { ScreenFooterInline, type ScreenFooterProps } from "../../pages/screen/ScreenFooter";

import { Badge } from "../ui/badge";
/** 状态条数据。 */
export interface WorkbenchStatus {
  /** 当前会话协议；null 表示没有选中会话 */
  protocol: WorkbenchProtocol | null;
  /** host:port；没有会话时为空串 */
  address: string;
  /** 会话状态；没有会话时为 null */
  state: RemoteSessionState | null;
  /** 右侧提示文案（快捷键等） */
  hint: string;
  /** 桌面监控实时指标；存在时内联并入本行，避免底栏叠两行 */
  screenMetrics?: ScreenFooterProps | null;
}

/** 会话状态对应的语义色类。 */
const STATE_TONE: Record<RemoteSessionState, string> = {
  connecting: "text-warning",
  ready: "text-success",
  failed: "text-danger",
  closed: "text-text-3",
};

/** 底栏指标分隔条。 */
const SEP = "w-px h-[11px] bg-line-strong flex-none";

/** 工作台状态条。 */
export function SessionStatusBar({ protocol, address, state, hint, screenMetrics }: WorkbenchStatus) {
  return (
    <div className="flex-none flex items-center gap-1.5 h-[26px] px-2.5 border-t border-line bg-surface overflow-hidden whitespace-nowrap text-[length:var(--fs-2xs)] text-text-3">
      {protocol !== null ? (
        <>
          <Badge
            tone={protocol === "ssh" ? "info" : protocol === "rdp" ? "warning" : "success"}
            title={hint || undefined}
          >
            {protocolLabel(protocol)}
          </Badge>
          <span className="flex-none font-mono text-text-2" title={hint || undefined}>
            {address}
          </span>
          {/* 展示桌面实时指标时省略「就绪」与静态提示，把整行宽度留给延迟/帧率/丢帧/首帧 */}
          {!screenMetrics && state !== null ? (
            <span className={`flex-none ${STATE_TONE[state]}`}>{SESSION_STATE_TEXT[state]}</span>
          ) : null}
        </>
      ) : null}
      {screenMetrics ? (
        <>
          <span className={SEP} aria-hidden="true" />
          <ScreenFooterInline {...screenMetrics} />
        </>
      ) : (
        <span className="ml-auto shrink-[2] min-w-0 overflow-hidden text-ellipsis" title={hint}>
          {hint}
        </span>
      )}
    </div>
  );
}
