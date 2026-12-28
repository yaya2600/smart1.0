// 运行日志页：薄壳，只负责「运行日志 / 事件流」两个视图的切换。
//
// - 「运行日志」= logs/LogPanel.tsx，读 exe 同级 logs/ 下的 tracing 日志文件；
// - 「事件流」= logs/EventPanel.tsx，订阅 `agent:event` 看监听器 / 会话 / 服务端的实时事件；
// - 事件流不再是侧栏一级菜单，进这里切页签即可。
//
// 数据只走 Tauri command 与 Tauri 事件桥，页面里没有 fetch / XHR / WebSocket。
import { useState } from "react";
import { IconList } from "../components/icons";
import { LogPanel } from "./logs/LogPanel";
import { EventPanel } from "./logs/EventPanel";

import { TabButton } from "../components/ui/tab";
/** 运行日志页的两个视图；默认看日志文件。 */
type LogsView = "logs" | "events";

export function Logs() {
  const [view, setView] = useState<LogsView>("logs");

  return (
    <section className="panel logs-panel" aria-label="运行日志">
      {/* 面板头：标题 + 视图切换。子面板自己带筛选头，这里只放切换。 */}
      <div className="panel-head">
        <div className="panel-title-group">
          <span className="panel-title">
            <IconList className="i-16" /> 运行日志
          </span>
          <div className="segmented" role="tablist" aria-label="运行日志视图">
            <TabButton
              active={view === "logs"}
              className="seg"
              role="tab"
              aria-selected={view === "logs"}
              onClick={() => setView("logs")}
            >
              运行日志
            </TabButton>
            <TabButton
              active={view === "events"}
              className="seg"
              role="tab"
              aria-selected={view === "events"}
              onClick={() => setView("events")}
            >
              事件流
            </TabButton>
          </div>
        </div>
      </div>

      {/* 两个子面板都撑满剩余高度，内部各自滚动 */}
      {view === "logs" ? <LogPanel /> : <EventPanel />}
    </section>
  );
}
