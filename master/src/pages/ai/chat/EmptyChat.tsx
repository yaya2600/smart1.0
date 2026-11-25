//! 空会话的引导区：说明运行时在哪跑、能做什么。
//!
//! 从 ChatBody 拆出来只为让它保持可读；这里不拿任何状态，纯静态展示。

import { IconInfo, IconTerminal } from "../../../components/icons";

/** 空态卡片上的两条说明。 */
const EMPTY_HINTS = [
  {
    icon: IconTerminal,
    title: "在本机进程内运行",
    body: "AI 与 C2 业务同进程，不需要额外服务，也没有外部端口。",
  },
  {
    icon: IconInfo,
    title: "查资产、发指令、收结果",
    body: "自然语言描述目标，运行时会调用工具并把过程展示在这条会话里。",
  },
] as const;

/** 空会话引导区。 */
export function EmptyChat() {
  return (
    <div className="mx-auto flex max-w-[520px] flex-col gap-4 py-10">
      <div className="text-center">
        <div className="text-[13px] font-semibold text-text">用自然语言指挥运行时</div>
        <div className="mt-1 text-[11.5px] text-text-3">
          每个会话有独立的上下文与模型，执行中的任务不会因为切换会话而中断。
        </div>
      </div>
      <div className="grid gap-2">
        {EMPTY_HINTS.map((item) => {
          const Icon = item.icon;
          return (
            <div
              key={item.title}
              className="flex items-start gap-3 rounded-md border border-line bg-surface-2 px-3 py-2.5"
            >
              <Icon className="i-14 mt-0.5 shrink-0 text-primary" />
              <div className="min-w-0">
                <div className="text-[11.5px] font-semibold text-text-2">{item.title}</div>
                <div className="mt-0.5 text-[11px] leading-relaxed text-text-3">{item.body}</div>
              </div>
            </div>
          );
        })}
      </div>
    </div>
  );
}
