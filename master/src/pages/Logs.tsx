// 系统日志页：统一承载「运行日志 / 事件流 / 抓取结果」三个视图。
//
// - 「运行日志」= logs/LogPanel.tsx，读 exe 同级 logs/ 下的 tracing 日志文件；
// - 「事件流」= logs/EventPanel.tsx，订阅 `agent:event` 看监听器 / 会话 / 服务端的实时事件；
// - 「抓取结果」= Loot.tsx（embedded），浏览 agent 上传的文件 / 凭据并支持预览与另存。
//
// 抓取结果并入运行日志后，原一级入口取消；数据只走 Tauri command 与 Tauri 事件桥，
// 页面里没有 fetch / XHR / WebSocket。
import { useEffect, useState } from "react";
import { useLocation } from "react-router-dom";
import { IconList } from "../components/icons";
import { LogPanel } from "./logs/LogPanel";
import { EventPanel } from "./logs/EventPanel";
import { Loot } from "./Loot";
import { TabButton } from "../components/ui/tab";
import { PanelHeader, PanelTitle, PanelTitleGroup } from "../components/ui/panel-header";
import { cn } from "../lib/utils";

/** 系统日志页的三个视图；默认看日志文件。 */
type LogsView = "logs" | "events" | "loot";

/** 视图键 → 文案与 aria 标签。 */
const VIEW_TABS: { key: LogsView; label: string }[] = [
  { key: "logs", label: "运行日志" },
  { key: "events", label: "事件流" },
  { key: "loot", label: "抓取结果" },
];

/** 判断字符串是否为合法视图键；URL 参数不可信，必须先做类型守卫。 */
function isLogsView(value: string | null): value is LogsView {
  return value !== null && VIEW_TABS.some((tab) => tab.key === value);
}

export function Logs() {
  const location = useLocation();
  const [view, setView] = useState<LogsView>("logs");

  // 支持 /logs?view=loot 深链直达指定视图（旧抓取结果路由重定向使用）。
  useEffect(() => {
    const next = new URLSearchParams(location.search).get("view");
    if (isLogsView(next)) setView(next);
  }, [location.search]);

  return (
    <section className="panel logs-panel" aria-label="系统日志">
      {/* 面板头：标题 + 视图切换。子面板自己带筛选头，这里只放切换。 */}
      <PanelHeader className="gap-2.5">
        <PanelTitleGroup className="gap-2.5">
          <PanelTitle>
            <IconList className="i-16" /> 系统日志
          </PanelTitle>
          <div
            className="inline-flex items-center gap-0.5 p-[3px] rounded-[9px] bg-surface-3"
            role="tablist"
            aria-label="系统日志视图"
          >
            {VIEW_TABS.map((tab, index) => {
              const active = view === tab.key;
              const prevActive = index > 0 && view === VIEW_TABS[index - 1]?.key;
              return (
                <TabButton
                  key={tab.key}
                  active={active}
                  className={cn(
                    "relative gap-[5px] px-[9px] font-medium",
                    index > 0 &&
                      !active &&
                      !prevActive &&
                      "before:content-[''] before:absolute before:-left-px before:top-1/2 before:w-px before:h-3 before:-translate-y-1/2 before:bg-line",
                  )}
                  role="tab"
                  aria-selected={active}
                  onClick={() => setView(tab.key)}
                >
                  {tab.label}
                </TabButton>
              );
            })}
          </div>
        </PanelTitleGroup>
      </PanelHeader>

      {/* 三个子视图都撑满剩余高度，内部各自滚动 */}
      {view === "logs" ? <LogPanel /> : null}
      {view === "events" ? <EventPanel /> : null}
      {view === "loot" ? <Loot embedded /> : null}
    </section>
  );
}
