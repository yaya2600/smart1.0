// Agent 工作台内容：一个一级标签对应一个 Agent，四个二级视图共用同一实例池。
//
// 为什么懒挂载：ProcessPanel 挂载即下发 ps、FileBrowser 挂载即读目录，
// 一次打开四个会凭空打三条任务。只有用户第一次点进某页才挂载，之后常驻只切 display，
// 转身回来不重新取数、不丢滚动位置。
import { useEffect, useState } from "react";
import { Terminal } from "../../pages/Terminal";
import { Screen } from "../../pages/Screen";
import type { ScreenFooterProps } from "../../pages/screen/ScreenFooter";
import { FileBrowser } from "../../pages/files/FileBrowser";
import { ProcessPanel } from "../../pages/process/ProcessPanel";
import type { AgentTab, SubTabId } from "../../lib/workbenchTabs";
import type { ScreenUdpEndpoint } from "../../lib/screenStreamCommand";

/** 四个视图的固定顺序；渲染顺序与标签条一致，切换时不做 DOM 重排。 */
const STAGE_SUBS: SubTabId[] = ["terminal", "screen", "files", "process"];

/** 隐藏视图的共享样式：占满剩余高度、不撑破容器。 */
const STAGE_STYLE = {
  flex: "1 1 0",
  minHeight: 0,
  flexDirection: "column",
  overflow: "hidden",
} as const;

export interface AgentPaneProps {
  /** 当前一级标签对应的 Agent */
  agent: AgentTab;
  /** 当前二级标签；该 Agent 不是选中项时为 null */
  subTab: SubTabId | null;
  /** 屏幕流 UDP 端点；缺失时 agent 回落旧行为 */
  screenUdpEndpoint?: ScreenUdpEndpoint;
  /** 该一级标签是否处于选中态 */
  active: boolean;
  /** 屏幕监控页指标变化回调，用于与工作台底部状态条合并为单行 */
  onScreenMetricsChange?: (metrics: ScreenFooterProps | null) => void;
}

/** Agent 工作台内容池。 */
export function AgentPane({
  agent,
  subTab,
  screenUdpEndpoint,
  active,
  onScreenMetricsChange,
}: AgentPaneProps) {
  // 已经挂载过的视图：只增不减，保证切回来时终端缓冲、目录位置都还在
  const [mounted, setMounted] = useState<SubTabId[]>([]);

  useEffect(() => {
    if (subTab === null) return;
    setMounted((prev) => (prev.includes(subTab) ? prev : [...prev, subTab]));
  }, [subTab]);

  return (
    <div className="flex-1 min-h-0 flex-col overflow-hidden" style={{ display: active ? "flex" : "none", ...STAGE_STYLE }}>
      {STAGE_SUBS.filter((sub) => mounted.includes(sub)).map((sub) => {
        // 只有「本 Agent 被选中」且「当前二级标签命中」时才允许后台任务运行
        const visible = active && subTab === sub;
        return (
          <div
            key={sub}
            className="flex-1 min-h-0 flex-col overflow-hidden"
            style={{ display: visible ? "flex" : "none", ...STAGE_STYLE }}
          >
            {sub === "terminal" ? (
              <Terminal agentId={agent.id} active={visible} />
            ) : sub === "screen" ? (
              <Screen
                agentId={agent.id}
                screenUdpEndpoint={screenUdpEndpoint}
                active={visible}
                onMetricsChange={onScreenMetricsChange}
              />
            ) : sub === "files" ? (
              <FileBrowser agentId={agent.id} active={visible} />
            ) : (
              <ProcessPanel agentId={agent.id} host={agent.host} active={visible} />
            )}
          </div>
        );
      })}
    </div>
  );
}
