//! 对话页的状态横幅：其他会话待确认、供应商不可用、状态读取失败与待确认入口。
//!
//! 横幅只负责提示与跳转，不改变 run 状态；停止与重开确认都调用仓库动作。

import { IconWarning } from "../../../components/icons";
import type { AiConversationSummary } from "../../../lib/aiChatStore";
import { dismissAiPending, stopActiveAiRun, switchAiConversation } from "../../../lib/aiChatStore";

/** 横幅入参。 */
// 横幅是纯展示：所有布尔值由页面算好，组件不重复推导，
// 避免「页面认为不可用、横幅认为可用」这类口径分叉。
export interface ChatBannersProps {
  /** 除当前会话外，仍在等待确认的会话。 */
  otherPending: AiConversationSummary[];
  /** profile 里没有任何可用供应商。 */
  aiUnavailable: boolean;
  /** 当前供应商缺少密钥。 */
  providerUnavailable: boolean;
  /** 读取 AI 状态的错误文案；null 表示没有错误。 */
  statusError: string | null;
  /** 状态读取是否在途。 */
  statusLoading: boolean;
  /** 当前轮次是否有等待确认的动作。 */
  hasPending: boolean;
  /** 确认弹窗当前是否可见。 */
  showConfirm: boolean;
  /** 停止请求是否在途。 */
  stopping: boolean;
  /** 重新读取 AI 状态。 */
  onRefresh: () => void;
}

/** 横幅组。 */
// 五种提示互不排斥，按「其他会话待确认 → 无供应商 → 缺密钥 →
// 读取失败 → 待确认入口」的顺序渲染，重要程度自上而下递减。
export function ChatBanners(props: ChatBannersProps) {
  const {
    otherPending,
    aiUnavailable,
    providerUnavailable,
    statusError,
    statusLoading,
    hasPending,
    showConfirm,
    stopping,
    onRefresh,
  } = props;

  // 横幅区不做折叠：每条都对应一个明确的用户动作，藏起来只会让人多绕一步。
  // 五条提示的渲染顺序与优先级一致，越靠上越需要立刻处理。
  // 所有按钮统一用 soft 样式，避免提示区里出现第二个视觉主按钮。
  return (
    <>
      {/* 只取第一条其他会话做跳转目标，避免一次点按同时切换多个会话。 */}
      {/* 其他会话有待确认动作时给一个跳转入口，避免只看见当前会话。 */}
      {/* 这条横幅只提示、不切换：用户可能正在看当前会话， */}
      {/* 主动跳走会打断阅读，所以把决定权留给按钮。 */}
      {otherPending.length > 0 ? (
        <div className="ai-chat-banner is-warn" role="alert">
          <IconWarning className="i-14" />
          <span>{otherPending.length} 个其他会话正在等待确认。</span>
          <button
            type="button"
            className="btn btn-soft"
            onClick={() => switchAiConversation(otherPending[0].id)}
          >
            切换过去
          </button>
        </div>
      ) : null}

      {/* 完全没有可用供应商时给出修复指引； */}
      {/* 重试按钮与顶栏刷新走同一个回调。 */}
      {/* 「无供应商」是配置缺失，文案给出 profile 字段名，减少来回问。 */}
      {/* 这条横幅与缺密钥那条互斥：连供应商都没有时不会走到下一分支。 */}
      {aiUnavailable ? (
        <div className="ai-chat-banner is-error" role="alert">
          <IconWarning className="i-14" />
          <span>
            运行时的 profile 里没有可用的 AI 供应商（Providers 或旧版单供应商）。
            配好 ApiKeyEnv 后点「刷新状态」。
          </span>
          <button type="button" className="btn btn-soft" onClick={onRefresh} disabled={statusLoading}>
            {statusLoading ? "重试中…" : "重试"}
          </button>
        </div>
      ) : null}

      {/* 供应商存在但缺密钥：这不是错误配置，只是还没配， */}
      {/* 所以用 warn 而不是 error。 */}
      {/* 缺密钥只需换一家供应商，不需要改 profile，因此单独成条。 */}
      {providerUnavailable ? (
        <div className="ai-chat-banner is-warn" role="alert">
          <IconWarning className="i-14" />
          <span>当前供应商缺少 API key，请在顶部切换到其他可用供应商。</span>
        </div>
      ) : null}

      {/* 读取失败保留旧目录继续用：横幅只提示，不清空已有选择。 */}
      {/* 错误文案来自命令返回值，原样展示，不做二次包装。 */}
      {statusError ? (
        <div className="ai-chat-banner is-warn" role="alert">
          <IconWarning className="i-14" />
          <span>读取 AI 状态失败：{statusError}</span>
          <button type="button" className="btn btn-soft" onClick={onRefresh} disabled={statusLoading}>
            {statusLoading ? "重试中…" : "重试"}
          </button>
        </div>
      ) : null}

      {/* 用户关掉了确认弹窗时保留一个入口，避免只能等超时。 */}
      {/* 用户主动关掉确认弹窗后，不能只剩「等令牌过期」这一条路。 */}
      {/* 这条横幅只在「有挂起动作 + 弹窗被关掉」时出现，两个条件缺一不可。 */}
      {/* 重新打开只清关闭标记，不会改变 run 的任何状态。 */}
      {hasPending && !showConfirm ? (
        // 两个出口：重新打开确认，或直接取消本次 run。
        // 取消是破坏性动作，所以按钮用 soft 样式并显示进行态。
        <div className="ai-chat-pending" role="alert">
          <IconWarning className="i-14" />
          <span>有一个危险动作仍在等待确认。</span>
          <button type="button" className="btn btn-soft" onClick={() => dismissAiPending(null)}>
            重新打开确认
          </button>
          <button
            type="button"
            className="btn btn-soft"
            onClick={() => void stopActiveAiRun()}
            disabled={stopping}
          >
            {stopping ? "取消中…" : "取消本次"}
          </button>
        </div>
      ) : null}
    </>
  );
}
