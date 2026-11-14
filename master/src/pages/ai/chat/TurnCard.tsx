//! 单条对话轮次：用户指令、助手过程、工具轨迹与异常提示。
//!
//! 每个轮次只能读自己的状态；恢复与清除提示直接调用仓库动作，
//! 组件不再维护任何本地副本。

// 组件只依赖三个仓库动作和三个纯函数格式化工具，
// 没有本地状态也没有副作用，纯展示。
import { IconWarning } from "../../../components/icons";
import { clearResyncNotice, resumeSuspendedAiRun } from "../../../lib/aiChatStore";
import type { ChatTurn } from "../../../lib/aiChatState";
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

/** 单轮本体。 */
// 入参用整对象接收而不是解构签名，便于后续加字段时调用方无需全改。
export function TurnCard(props: TurnCardProps) {
// 三者在渲染期都是只读：turn 是快照里的不可变副本，
// activeId 用于定位仓库里的会话，resuming 决定按钮是否禁用。
  const { turn, activeId, resuming } = props;

  // 单根节点便于父级列表直接渲染，不需要 Fragment；
  // 条件块统一用三元返回 null，保持返回类型稳定。
  // 一轮 = 用户气泡 + 助手气泡上下两段，不含外层滚动容器
  return (
    <div className="ai-chat-turn">
      {/* 用户指令原样回显，不做 Markdown 渲染，避免指令里的标记被误解 */}
      <div className="ai-chat-row is-user">
        {/* 指令在发送时已落盘，这里只读快照，恢复历史后内容不变 */}
        <div className="ai-chat-bubble is-user">{turn.instruction}</div>
      </div>
      <div className="ai-chat-row">
        {/* 助手气泡内的顺序固定：状态头 → 工具轨迹 → 正文 → 错误 → 提示条 */}
        <div className="ai-chat-bubble is-assistant">
          {/* 状态颜色由 class 后缀驱动，文案走 statusLabel 统一映射 */}
          <div className="ai-chat-bubble-head">
            {/* 状态值直接拼进 class，取值集合由 aiChatState 的联合类型约束，
                新增状态时类型检查会提醒这里补样式 */}
            <span className={`ai-chat-status is-${turn.state.status}`}>
              {/* 展示用中文名与内部状态值解耦，改文案不影响逻辑判断 */}
              {statusLabel(turn.state.status)}
            </span>
            {/* 时间取轮次开始时刻而非当前时刻，流式输出期间保持不变 */}
            <span className="ai-chat-time">{formatTime(turn.startedAtMs)}</span>
          </div>

          {/* 工具轨迹按调用顺序展示；ok 为 null 表示仍在执行。 */}
          {/* 没有工具调用时整块不渲染，普通问答不会出现空容器；
              使用 details 而非受控展开，避免每个工具都要单独存状态 */}
          {turn.state.tools.length > 0 ? (
            <div className="ai-chat-tools">
              {turn.state.tools.map((tool) => (
                // call_id 由服务端生成，同时充当列表 key 与结果回填的关联键；
                // 折叠态只显示名称与参数摘要，展开才渲染完整输出
                <details className="ai-chat-tool" key={tool.call_id}>
                  {/* summary 是折叠标题，点击展开后显示原始输出；
                      这里不放交互按钮，避免点击冒泡导致折叠状态抖动 */}
                  <summary>
                    {/* 名称缺失时给中文占位，避免出现空白标签 */}
                    <span className="ai-chat-tool-name">{tool.name || "工具"}</span>
                    <span className="ai-chat-tool-arg">
                      {summarizeToolInput(tool.name, tool.input)}
                    </span>
                    <span
                      className={
                        tool.ok === null
                          ? "ai-chat-tool-state"
                          : tool.ok
                            ? "ai-chat-tool-state is-ok"
                            : "ai-chat-tool-state is-error"
                      }
                    >
                      {/* 三态文案与上方 class 一一对应，null 代表结果尚未回填 */}
                      {tool.ok === null ? "执行中" : tool.ok ? "成功" : "失败"}
                    </span>
                  </summary>
                  {/* 输出优先取结果正文，尚未回填时退回参数，
                      保证展开后不会是空块 */}
                  <pre>{toolResultText(tool.content ?? tool.input)}</pre>
                </details>
              ))}
            </div>
          ) : null}

          {/* 有正文就渲染正文；没有正文且仍在执行才显示「处理中」，
              已结束但无正文的空轮次不占位 */}
          {turn.state.text ? (
            <p className="ai-chat-text">{turn.state.text}</p>
          ) : turn.state.status === "running" ? (
            // 占位文案只在执行中出现，收到第一个 token 后立刻被正文取代
            <p className="ai-chat-thinking">AI 正在处理…</p>
          ) : null}

          {/* 运行错误用 alert 角色，屏幕阅读器会主动播报；
              与下面的传输错误分开，前者是任务失败，后者是请求没发出去 */}
          {turn.state.error ? (
            <p className="ai-chat-error" role="alert">
              {turn.state.error}
            </p>
          ) : null}
          {/* 传输错误只提示不重试，重试入口在输入区，由用户决定是否重发 */}
          {turn.transportError ? (
            <p className="ai-chat-transport">
              与运行时的请求暂时失败：{turn.transportError}
            </p>
          ) : null}

          {/* 事件窗口过期只提示不阻塞；用户确认后清掉，避免每轮都刷屏。 */}
          {/* 提示条是一次性的：点「知道了」按会话 + 轮次清掉对应字段 */}
          {turn.state.resyncNotice ? (
            <div className="ai-chat-banner is-warn" role="status">
              {/* 图标尺寸用工具类固定，不在这里写内联 style */}
              {/* 提示条复用既有警告图标，不额外引入新资源 */}
              <IconWarning className="i-14" />
              <span>{turn.state.resyncNotice}</span>
              {/* 清除动作按会话 + 轮次定位，避免误清其他会话的同类提示 */}
              <button
                type="button"
                className="btn btn-soft"
                onClick={() => clearResyncNotice(activeId, turn.id)}
              >
                {/* 按钮只做本地确认，不触发任何网络请求 */}
                知道了
              </button>
            </div>
          ) : null}

          {/* 挂起是服务重启后的中间态：只能恢复（新建 run）或取消。 */}
          {/* 挂起条必须同时有 runId，否则恢复动作没有可续的凭据 */}
          {turn.state.status === "suspended" && turn.runId !== null ? (
            <div className="ai-chat-banner is-warn" role="status">
              <span>
                {/* 说明必须写清「新建 run」与「不重放」，否则用户会以为能从中断点继续 */}
                这次执行已挂起（服务重启或中断）。恢复会新建一次 run，沿用原指令与会话，不重放旧工具调用。
              </span>
              {/* resume 期间按钮禁用，防止连点创建多个 run */}
              <button
                type="button"
                className="btn btn-soft"
                onClick={() => void resumeSuspendedAiRun()}
                disabled={resuming}
              >
                {resuming ? "恢复中…" : "恢复执行"}
              </button>
            </div>
          ) : null}
        </div>
      </div>
    </div>
  );
}
