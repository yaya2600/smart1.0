//! 单条对话轮次：用户指令、助手过程、工具轨迹与异常提示。
//!
//! 每个轮次只能读自己的状态；恢复与清除提示直接调用仓库动作，
//! 组件不再维护任何本地副本。复制按钮只读快照文本，不写仓库。
//!
//! 样式全部走 Tailwind 语义 token（surface / line / text / warning / danger），
//! 不再依赖 index.css 里的 `.ai-chat-*` 选择器。

// 组件只依赖仓库动作、纯函数格式化工具与 Toast，
// 本地状态仅用于弹窗式反馈，不参与业务状态。
import { IconWarning } from "../../../components/icons";
import { Button } from "../../../components/ui/button";
import { clearResyncNotice, resumeSuspendedAiRun } from "../../../lib/aiChatStore";
import type { ChatTurn } from "../../../lib/aiChatState";
import type { RunStatus } from "../../../lib/aiRunTypes";
import { isTerminal, statusLabel } from "../../../lib/aiRun";
import { MarkdownView } from "./MarkdownView";
import { formatCost } from "./ContextMeter";
import {
  shouldShowStopReason,
  stopReasonClass,
  stopReasonLabel,
  stopReasonTone,
  turnCostUsd,
} from "./stopReason";
import { MessageActions } from "./MessageActions";
import { ReasoningBlock } from "./ReasoningBlock";
import { ToolTrail } from "./ToolTrail";
import { formatDuration, formatTime } from "./format.ts";

/** 单轮入参。 */
// 属性全部必填：调用方已经拿到完整快照，不需要可选兜底。
export interface TurnCardProps {
  /** 轮次数据。 */
  turn: ChatTurn;
  /** 当前会话 id，清除提示时需要定位。 */
  activeId: string;
  /** 恢复请求是否在途。 */
  resuming: boolean;
}

/** run 状态 → 状态胶囊的配色。 */
// 绿色=正常结束，红色=失败，蓝色=进行中，灰色=挂起/取消。
// 联合类型已穷举；default 只给未来新增状态留安全兜底。
function statusPillClass(status: RunStatus): string {
  switch (status) {
    case "queued":
    case "running":
      return "bg-accent-soft text-primary";
    case "completed":
    case "done":
      return "bg-success-soft text-success";
    case "failed":
      return "bg-danger-soft text-danger-strong";
    case "suspended":
    case "cancelled":
      return "bg-surface-3 text-text-3";
    default:
      return "bg-surface-3 text-text-3";
  }
}

/** 单轮本体。 */
// 入参用整对象接收而不是解构签名，便于后续加字段时调用方无需全改。
export function TurnCard(props: TurnCardProps) {
  // 三者在渲染期都是只读：turn 是快照里的不可变副本，
  // activeId 用于定位仓库里的会话，resuming 决定按钮是否禁用。
  const { turn, activeId, resuming } = props;

  // 停止原因与费用都是纯函数推导出来的展示值，组件不参与判断。
  const showStopReason = isTerminal(turn.state.status) && shouldShowStopReason(turn.state.stop_reason);
  const costUsd = turnCostUsd(turn.state);

  // 助手正文是复制按钮的唯一内容来源；空正文不渲染按钮，
  // 避免「复制了一个空字符串」这种没有反馈价值的操作。
  const assistantText = turn.state.text;

  // 一轮 = 用户气泡 + 助手气泡上下两段，不含外层滚动容器。
  return (
    <div className="space-y-2">
      {/* 用户指令原样回显，不做 Markdown 渲染，避免指令里的标记被误解。 */}
      <div className="group flex items-start justify-end gap-1">
        {/* 指令在发送时已落盘，这里只读快照，恢复历史后内容不变。 */}
        <div className="max-w-[min(720px,88%)] whitespace-pre-wrap break-words rounded-md rounded-br-sm border border-accent-line bg-accent-soft px-3 py-2 text-[12px] leading-relaxed text-navy">
          {turn.instruction}
        </div>
        {/* 动作行常驻用户侧：复制与编辑重发是改指令的主要入口。 */}
        <MessageActions
          role="user"
          turnId={turn.id}
          instruction={turn.instruction}
          text={turn.instruction}
          busy={turn.state.status === "running"}
        />
      </div>

      <div className="flex">
        {/* 助手气泡内的顺序固定：状态头 → 工具轨迹 → 正文 → 错误 → 提示条。 */}
        <div className="group max-w-[min(760px,94%)] rounded-md rounded-bl-sm border border-line bg-surface-2 px-3.5 py-3 shadow-[var(--shadow-1)]">
          <div className="flex items-center gap-2">
            {/* 状态颜色由状态值映射，文案走 statusLabel 统一映射。 */}
            <span
              className={`rounded-full px-2 py-0.5 text-[10px] font-semibold leading-none ${statusPillClass(turn.state.status)}`}
            >
              {statusLabel(turn.state.status)}
            </span>
            {/* 时间取轮次开始时刻而非当前时刻，流式输出期间保持不变。 */}
            <span className="text-[10px] text-text-3">{formatTime(turn.startedAtMs)}</span>
            {/* 用时只在终态显示：执行中没有结束时刻，写「已用」反而一直在跳。 */}
            {isTerminal(turn.state.status) && turn.endedAtMs !== null ? (
              <span className="text-[10px] text-text-3">
                用时 {formatDuration(turn.endedAtMs - turn.startedAtMs) || "未知"}
              </span>
            ) : null}
            {/* 非正常结束才补一枚原因胶囊：轮次上限、循环、供应商错误都要能一眼看到。 */}
            {showStopReason ? (
              <span
                className={`rounded-full px-1.5 py-0.5 text-[10px] font-medium leading-none ${stopReasonClass(stopReasonTone(turn.state.stop_reason))}`}
                title="本轮结束原因"
              >
                {stopReasonLabel(turn.state.stop_reason)}
              </span>
            ) : null}
            {/* 费用角标：只有终态且确实花了钱才显示；$0 通常是没有配置单价。 */}
            {costUsd !== null ? (
              <span className="text-[10px] tabular-nums text-text-3" title="本轮估算成本">
                {formatCost(costUsd)}
              </span>
            ) : null}
            {/* 动作行靠右，与状态头同一行，不额外占一行高度。 */}
            <div className="ml-auto flex items-center">
              <MessageActions
                role="assistant"
                turnId={turn.id}
                instruction={turn.instruction}
                text={assistantText}
                busy={turn.state.status === "running"}
              />
            </div>
          </div>

          {/* 工具轨迹收进一个折叠块：长任务动辄十几步，平铺会把正文挤到屏幕外。
              步数、失败数与进度都在折叠标题上，要看细节再展开。 */}
          {turn.state.tools.length > 0 ? <ToolTrail tools={turn.state.tools} /> : null}

          {/* 思考流放在工具轨迹之后、正文之前：先看模型怎么想，再看答案。 */}
          <ReasoningBlock
            turnId={turn.id}
            text={turn.state.reasoning}
            streaming={turn.state.status === "running"}
          />

          {/* 有正文就渲染正文；没有正文且仍在执行才显示「处理中」，
              已结束但无正文的空轮次不占位。 */}
          {turn.state.text ? (
            // 正文按 Markdown 渲染；流式期间允许半截围栏，组件内部会临时补闭合。
            <MarkdownView text={turn.state.text} streaming={turn.state.status === "running"} />
          ) : turn.state.status === "running" ? (
            // 占位文案只在执行中出现，收到第一个 token 后立刻被正文取代。
            <p className="mt-2 animate-pulse text-[12px] text-text-3">AI 正在处理…</p>
          ) : null}

          {/* 运行错误用 alert 角色，屏幕阅读器会主动播报；
              与下面的传输错误分开，前者是任务失败，后者是请求没发出去。 */}
          {turn.state.error ? (
            <p
              className="mt-2 rounded-sm border border-danger-line bg-danger-soft px-2.5 py-1.5 text-[11.5px] leading-relaxed text-danger-strong"
              role="alert"
            >
              {turn.state.error}
            </p>
          ) : null}
          {/* 传输错误只提示不重试，重试入口在输入区，由用户决定是否重发。 */}
          {turn.transportError ? (
            <p className="mt-2 text-[11px] leading-relaxed text-text-3">
              与运行时的请求暂时失败：{turn.transportError}
            </p>
          ) : null}

          {/* 事件窗口过期只提示不阻塞；用户确认后清掉，避免每轮都刷屏。 */}
          {turn.state.resyncNotice ? (
            <div
              className="mt-2 flex flex-wrap items-center gap-2 rounded-sm border border-warning/30 bg-warning-soft px-2.5 py-1.5 text-[11px] leading-relaxed text-warning"
              role="status"
            >
              <IconWarning className="i-14 shrink-0" />
              <span className="min-w-0 flex-1">{turn.state.resyncNotice}</span>
              {/* 清除动作按会话 + 轮次定位，避免误清其他会话的同类提示。 */}
              <Button
                variant="soft"
                size="sm"
                type="button"
                onClick={() => clearResyncNotice(activeId, turn.id)}
              >
                知道了
              </Button>
            </div>
          ) : null}

          {/* 挂起是服务重启后的中间态：只能恢复（新建 run）或取消。 */}
          {/* 挂起条必须同时有 runId，否则恢复动作没有可续的凭据。 */}
          {turn.state.status === "suspended" && turn.runId !== null ? (
            <div
              className="mt-2 flex flex-wrap items-center gap-2 rounded-sm border border-warning/30 bg-warning-soft px-2.5 py-1.5 text-[11px] leading-relaxed text-warning"
              role="status"
            >
              <span className="min-w-0 flex-1">
                这次执行已挂起（服务重启或中断）。恢复会新建一次 run，沿用原指令与会话，不重放旧工具调用。
              </span>
              {/* resume 期间按钮禁用，防止连点创建多个 run。 */}
              <Button
                variant="soft"
                size="sm"
                type="button"
                onClick={() => void resumeSuspendedAiRun()}
                disabled={resuming}
              >
                {resuming ? "恢复中…" : "恢复执行"}
              </Button>
            </div>
          ) : null}
        </div>
      </div>
    </div>
  );
}
