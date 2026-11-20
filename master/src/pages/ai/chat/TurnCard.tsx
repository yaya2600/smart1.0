//! 单条对话轮次：用户指令、助手过程、工具轨迹与异常提示。
//!
//! 每个轮次只能读自己的状态；恢复与清除提示直接调用仓库动作，
//! 组件不再维护任何本地副本。复制按钮只读快照文本，不写仓库。
//!
//! 样式全部走 Tailwind 语义 token（surface / line / text / warning / danger），
//! 不再依赖 index.css 里的 `.ai-chat-*` 选择器。

// 组件只依赖仓库动作、纯函数格式化工具与 Toast，
// 本地状态仅用于弹窗式反馈，不参与业务状态。
import { Copy } from "lucide-react";
import { IconChevronDown, IconWarning } from "../../../components/icons";
import { Button } from "../../../components/ui/button";
import { useToast } from "../../../components/ui/toast";
import { clearResyncNotice, resumeSuspendedAiRun } from "../../../lib/aiChatStore";
import type { ChatTurn } from "../../../lib/aiChatState";
import type { RunStatus } from "../../../lib/aiRunTypes";
import { statusLabel, summarizeToolInput, toolResultText } from "../../../lib/aiRun";
import { formatTime } from "./format.ts";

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
// 绿色=正常结束，红色=失败，黄色=待确认，蓝色=进行中，灰色=挂起/取消。
// 联合类型已穷举；default 只给未来新增状态留安全兜底。
function statusPillClass(status: RunStatus): string {
  switch (status) {
    case "queued":
    case "running":
      return "bg-accent-soft text-primary";
    case "awaiting_approval":
    case "waiting_confirm":
      return "bg-warning-soft text-warning";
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

/** 工具调用三态的圆点与标签配色。 */
const TOOL_STATE = {
  running: { dot: "bg-primary animate-pulse", tag: "bg-surface-3 text-text-3", label: "执行中" },
  ok: { dot: "bg-success", tag: "bg-success-soft text-success", label: "成功" },
  error: { dot: "bg-danger", tag: "bg-danger-soft text-danger-strong", label: "失败" },
} as const;

/** 复制按钮的显隐规则。 */
// 桌面端悬停整条消息才显形，避免每轮都多两个按钮；
// 键盘聚焦与窄屏（< lg）强制显示，保证触屏用户不靠 hover 也能点到。
const COPY_BUTTON_CLASS =
  "opacity-0 transition-opacity group-hover:opacity-100 group-focus-within:opacity-100 focus-visible:opacity-100 max-lg:opacity-100";

/** 把文本写入系统剪贴板；返回是否成功，由调用方决定提示文案。 */
// 优先用异步 Clipboard API（Tauri 的 tauri.localhost 属于安全上下文）；
// WebView2 旧版本或权限被拒时退回 textarea + execCommand，避免按钮变成死路。
async function writeClipboardText(text: string): Promise<boolean> {
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // 继续走下面的兜底路径，不在这里提示，避免同一次点击弹两条错误。
  }

  const helper = document.createElement("textarea");
  helper.value = text;
  helper.setAttribute("readonly", "");
  // 固定在视口外并隐藏，避免页面因插入临时节点产生滚动或闪烁。
  helper.style.position = "fixed";
  helper.style.top = "0";
  helper.style.left = "-9999px";
  document.body.appendChild(helper);
  helper.select();
  let copied = false;
  try {
    copied = document.execCommand("copy");
  } catch {
    copied = false;
  } finally {
    document.body.removeChild(helper);
  }
  return copied;
}

/** 单条消息的复制按钮：复制失败时给红色 Toast，不静默吞错。 */
function CopyButton(props: { text: string; label: string }) {
  const toast = useToast();

  // 只复制用户能读到的正文：工具调用摘要有独立的折叠区，
  // 拼进剪贴板会污染「复制这段回答」的预期。
  const handleCopy = async () => {
    const copied = await writeClipboardText(props.text);
    if (copied) {
      toast("已复制", "success");
    } else {
      toast("复制失败：剪贴板不可用", "error");
    }
  };

  return (
    <Button
      variant="ghost"
      size="icon-sm"
      type="button"
      className={`${COPY_BUTTON_CLASS} shrink-0`}
      onClick={() => void handleCopy()}
      title={props.label}
      aria-label={props.label}
    >
      <Copy className="size-3.5" aria-hidden="true" />
    </Button>
  );
}

/** 单轮本体。 */
// 入参用整对象接收而不是解构签名，便于后续加字段时调用方无需全改。
export function TurnCard(props: TurnCardProps) {
  // 三者在渲染期都是只读：turn 是快照里的不可变副本，
  // activeId 用于定位仓库里的会话，resuming 决定按钮是否禁用。
  const { turn, activeId, resuming } = props;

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
        {/* 用户消息常量存在，复制入口始终可用。 */}
        <CopyButton text={turn.instruction} label="复制这条指令" />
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
            {/* 复制按钮靠右，与状态头同一行，不额外占一行高度。 */}
            {assistantText.trim().length > 0 ? (
              <div className="ml-auto flex items-center">
                <CopyButton text={assistantText} label="复制这条回答" />
              </div>
            ) : null}
          </div>

          {/* 工具轨迹按调用顺序展示；ok 为 null 表示仍在执行。
              没有工具调用时整块不渲染，普通问答不会出现空容器；
              使用 details 而非受控展开，避免每个工具都要单独存状态。 */}
          {turn.state.tools.length > 0 ? (
            <div className="mt-2 space-y-1.5">
              {turn.state.tools.map((tool) => {
                // 三态归一：null=执行中，true=成功，false=失败。
                const state =
                  tool.ok === null ? TOOL_STATE.running : tool.ok ? TOOL_STATE.ok : TOOL_STATE.error;
                return (
                  // call_id 由服务端生成，同时充当列表 key 与结果回填的关联键。
                  <details
                    className="group rounded-sm border border-line bg-surface px-2.5 py-1.5"
                    key={tool.call_id}
                  >
                    {/* 折叠态只显示名称、参数摘要与结果状态，展开才渲染完整输出。 */}
                    <summary className="flex cursor-pointer list-none items-center gap-2 [&::-webkit-details-marker]:hidden">
                      {/* 左侧圆点是快速扫读的状态信号，颜色与右侧标签一致。 */}
                      <span className={`size-1.5 shrink-0 rounded-full ${state.dot}`} />
                      {/* 名称缺失时给中文占位，避免出现空白标签。 */}
                      <span className="shrink-0 font-mono text-[11px] font-semibold text-primary">
                        {tool.name || "工具"}
                      </span>
                      {/* 参数摘要单行省略，完整内容展开后在下面看。 */}
                      <span className="min-w-0 flex-1 truncate text-[10.5px] text-text-3">
                        {summarizeToolInput(tool.name, tool.input)}
                      </span>
                      <span
                        className={`shrink-0 rounded-full px-1.5 py-px text-[9.5px] font-semibold leading-none ${state.tag}`}
                      >
                        {state.label}
                      </span>
                      {/* 展开态箭头旋转，提示当前是开还是合。 */}
                      <IconChevronDown className="i-12 shrink-0 text-text-3 transition-transform group-open:rotate-180" />
                    </summary>
                    {/* 输出优先取结果正文，尚未回填时退回参数，保证展开后不会是空块。 */}
                    <pre className="mt-2 max-h-[240px] overflow-auto whitespace-pre-wrap break-words rounded-sm bg-surface-2 p-2 font-mono text-[10.5px] leading-relaxed text-text-2">
                      {toolResultText(tool.content ?? tool.input)}
                    </pre>
                  </details>
                );
              })}
            </div>
          ) : null}

          {/* 有正文就渲染正文；没有正文且仍在执行才显示「处理中」，
              已结束但无正文的空轮次不占位。 */}
          {turn.state.text ? (
            <p className="mt-2 whitespace-pre-wrap break-words text-[12.5px] leading-relaxed text-text">
              {turn.state.text}
            </p>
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
