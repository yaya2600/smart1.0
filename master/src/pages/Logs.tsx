// 系统日志页：统一承载「运行日志 / 事件流 / 抓取结果」三个视图，合并为单一 44px 页头。
//
// 视图分段控件作为 headerLeft 注入当前挂载的子面板头，消除外头 + 内头的双重页头堆叠。
import { useEffect, useState } from "react";
import { useLocation } from "react-router-dom";
import { LogPanel } from "./logs/LogPanel";
import { EventPanel } from "./logs/EventPanel";
import { Loot } from "./Loot";
import { TabButton } from "../components/ui/tab";

/** 系统日志页的三个视图；默认看日志文件。 */
type LogsView = "logs" | "events" | "loot";

/** 视图键 → 文案。 */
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

  // 支持 /logs?view=loot 深链直达指定视图。
  useEffect(() => {
    const next = new URLSearchParams(location.search).get("view");
    if (isLogsView(next)) setView(next);
  }, [location.search]);

  const switcher = (
    <div
      className="inline-flex h-[30px] items-center gap-0.5 rounded-sm bg-surface-3 p-0.5"
      role="tablist"
      aria-label="系统日志视图"
    >
      {VIEW_TABS.map((tab) => {
        const active = view === tab.key;
        return (
          <TabButton
            key={tab.key}
            active={active}
            className="h-[26px] px-2.5 text-xs"
            role="tab"
            aria-selected={active}
            onClick={() => setView(tab.key)}
          >
            {tab.label}
          </TabButton>
        );
      })}
    </div>
  );

  return (
    <section className="panel logs-panel" aria-label="系统日志">
      {view === "logs" ? <LogPanel headerLeft={switcher} /> : null}
      {view === "events" ? <EventPanel headerLeft={switcher} /> : null}
      {view === "loot" ? <Loot embedded headerLeft={switcher} /> : null}
    </section>
  );
}
