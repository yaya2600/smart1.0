//! 空会话的引导区：说明运行时在哪跑，并给出可直接点击的起步指令。
//!
//! 从 ChatBody 拆出来只为让它保持可读；这里不拿任何状态，纯静态展示。
//! 点击起步指令只写草稿并聚焦输入框，不直接发送——用户仍有改词的机会。

import { IconInfo, IconTerminal } from "../../../components/icons";
import { Button } from "../../../components/ui/button";
import { setAiChatInput } from "../../../lib/aiChatStore";
import { focusAiComposer } from "./composerFocus.ts";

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

/** 起步指令：覆盖「看资产 / 看主机 / 看事件 / 出报告」四条最常用路径。 */
const STARTER_PROMPTS = [
  "列出所有在线 agent，按主机名排序",
  "汇总各主机的系统版本与最近上线时间",
  "查看最近一次监听器事件和对应日志",
  "把当前会话的发现整理成一份报告",
] as const;

/** 写草稿并聚焦输入框：与输入框共用同一套定位逻辑。 */
function applyStarter(text: string) {
  setAiChatInput(text);
  focusAiComposer();
}

/** 空会话引导区。 */
export function EmptyChat() {
  return (
    <div className="mx-auto flex max-w-[560px] flex-col gap-4 py-10">
      <div className="text-center">
        <div className="text-[13px] font-semibold text-text">用自然语言指挥运行时</div>
        <div className="mt-1 text-[12px] text-text-3">
          每个会话有独立的上下文与模型，执行中的任务不会因为切换会话而中断。
        </div>
      </div>

      {/* 起步指令放在说明之前：新用户最先需要的是「点一下就能跑」。
          固定单列：面板只有 240px 时两列会把每条指令挤成三行。 */}
      <div className="grid gap-1.5">
        {STARTER_PROMPTS.map((text) => (
          <Button
            key={text}
            variant="soft"
            size="sm"
            type="button"
            className="h-auto justify-start whitespace-normal px-2.5 py-2 text-left text-[11px] font-normal leading-snug"
            onClick={() => applyStarter(text)}
          >
            {text}
          </Button>
        ))}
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
                <div className="text-[12px] font-semibold text-text-2">{item.title}</div>
                <div className="mt-0.5 text-[11px] leading-relaxed text-text-3">{item.body}</div>
              </div>
            </div>
          );
        })}
      </div>
    </div>
  );
}
