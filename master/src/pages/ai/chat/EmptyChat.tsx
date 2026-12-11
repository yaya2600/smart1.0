//! 空会话的引导区：说明运行时在哪跑，并给出可直接点击的起步指令。
//!
//! 从 ChatBody 拆出来只为让它保持可读；这里不拿任何状态，纯静态展示。
//! 点击起步指令只写草稿并聚焦输入框，不直接发送——用户仍有改词的机会。

import { IconInfo } from "../../../components/icons";
import { Button } from "../../../components/ui/button";
import { setAiChatInput } from "../../../lib/aiChatStore";
import { focusAiComposer } from "./composerFocus.ts";

/**
 * 底部单行说明：原来两张说明卡片在 240px 面板里占掉半屏，
 * 合并成一行就够讲清「进程内运行、无外部端口」。
 */
const EMPTY_FOOTNOTE = "AI 与 SmartLink 同进程运行 · 无额外服务、无外部端口";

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
    <div className="mx-auto flex max-w-[560px] flex-col gap-4 py-8">
      <div className="text-center">
        <div className="text-[13px] font-semibold text-text">用自然语言指挥运行时</div>
        <div className="mt-1 text-[12px] leading-relaxed text-text-3">
          每个会话独立上下文，切换会话不会中断执行中的任务。
        </div>
      </div>

      {/* 起步指令放在最前：新用户最先需要的是「点一下就能跑」。
          固定单列：面板只有 240px 时两列会把每条指令挤成三行。 */}
      <div className="grid gap-1.5">
        {STARTER_PROMPTS.map((text) => (
          <Button
            key={text}
            variant="soft"
            size="sm"
            type="button"
            className="h-auto justify-start whitespace-normal px-2.5 py-2 text-left text-[12px] font-normal leading-snug"
            onClick={() => applyStarter(text)}
          >
            {text}
          </Button>
        ))}
      </div>

      <div className="flex items-center justify-center gap-1.5 text-[11px] text-text-3">
        <IconInfo className="i-12 shrink-0" />
        <span className="truncate">{EMPTY_FOOTNOTE}</span>
      </div>
    </div>
  );
}
