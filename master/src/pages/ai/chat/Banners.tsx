//! 对话页的状态横幅：其他会话待确认、供应商不可用、状态读取失败与待确认入口。
//!
//! 横幅只负责提示与跳转，不改变 run 状态；停止与重开确认都调用仓库动作。
//! 视觉上用语义 token 区分两档：warn（可继续使用）与 error（配置缺失）。

import { IconWarning } from "../../../components/icons";
import { Button } from "../../../components/ui/button";
import type { AiConversationSummary } from "../../../lib/aiChatStore";
import { dismissAiPending, stopActiveAiRun, switchAiConversation } from "../../../lib/aiChatStore";

/** 横幅共同骨架：圆角描边 + 自动换行，窄屏时按钮落到下一行。 */
const BANNER_BASE =
  "flex flex-wrap items-center gap-2 rounded-md border px-3 py-2 text-[11.5px] leading-relaxed";
/** 提醒档：还没到失败，只是需要用户注意。 */
const BANNER_WARN = "border-warning/30 bg-warning-soft text-warning";
/** 错误档：配置缺失，当前无法发起对话。 */
const BANNER_ERROR = "border-danger-line bg-danger-soft text-danger-strong";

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
// 五种提示互不排斥，按优先级渲染：其他会话待确认 → 无供应商 →
// 缺密钥 → 读取失败 → 待确认入口。
// 所有按钮统一 soft + sm，避免提示区里出现第二个视觉主按钮。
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

  return (
    // 横幅之间留 8px 间距；外层主区负责 padding，这里只管自身排列。
    <div className="flex flex-col gap-2 px-4 pt-3 empty:hidden">
      {/* 只取第一条其他会话做跳转目标，避免一次点按同时切换多个会话。
          这条横幅只提示、不自动切换：主动跳走会打断当前阅读。 */}
      {otherPending.length > 0 ? (
        <div className={`${BANNER_BASE} ${BANNER_WARN}`} role="alert">
          <IconWarning className="i-14 shrink-0" />
          <span className="min-w-0 flex-1">{otherPending.length} 个其他会话正在等待确认。</span>
          <Button
            variant="soft"
            size="sm"
            type="button"
            onClick={() => switchAiConversation(otherPending[0].id)}
          >
            切换过去
          </Button>
        </div>
      ) : null}

      {/* 完全没有可用供应商时给出修复指引；重试与顶栏刷新走同一个回调。
          「无供应商」是配置缺失，文案给出 profile 字段名，减少来回问。 */}
      {aiUnavailable ? (
        <div className={`${BANNER_BASE} ${BANNER_ERROR}`} role="alert">
          <IconWarning className="i-14 shrink-0" />
          <span className="min-w-0 flex-1">
            运行时的 profile 里没有可用的 AI 供应商（Providers 或旧版单供应商）。配好 ApiKeyEnv
            后点「刷新状态」。
          </span>
          <Button variant="soft" size="sm" type="button" onClick={onRefresh} disabled={statusLoading}>
            {statusLoading ? "重试中…" : "重试"}
          </Button>
        </div>
      ) : null}

      {/* 供应商存在但缺密钥：不是错误配置，只是还没配，所以用 warn。 */}
      {providerUnavailable ? (
        <div className={`${BANNER_BASE} ${BANNER_WARN}`} role="alert">
          <IconWarning className="i-14 shrink-0" />
          <span className="min-w-0 flex-1">当前供应商缺少 API key，请在顶部切换到其他可用供应商。</span>
        </div>
      ) : null}

      {/* 读取失败保留旧目录继续用：横幅只提示，不清空已有选择。
          错误文案来自命令返回值，原样展示，不做二次包装。 */}
      {statusError ? (
        <div className={`${BANNER_BASE} ${BANNER_WARN}`} role="alert">
          <IconWarning className="i-14 shrink-0" />
          <span className="min-w-0 flex-1">读取 AI 状态失败：{statusError}</span>
          <Button variant="soft" size="sm" type="button" onClick={onRefresh} disabled={statusLoading}>
            {statusLoading ? "重试中…" : "重试"}
          </Button>
        </div>
      ) : null}

      {/* 用户主动关掉确认弹窗后，不能只剩「等令牌过期」这一条路。
          这条只在「有挂起动作 + 弹窗被关掉」时出现，两个条件缺一不可；
          重新打开只清关闭标记，不改变 run 的任何状态。 */}
      {hasPending && !showConfirm ? (
        <div className={`${BANNER_BASE} ${BANNER_WARN}`} role="alert">
          <IconWarning className="i-14 shrink-0" />
          <span className="min-w-0 flex-1">有一个危险动作仍在等待确认。</span>
          <Button variant="soft" size="sm" type="button" onClick={() => dismissAiPending(null)}>
            重新打开确认
          </Button>
          <Button
            variant="soft"
            size="sm"
            type="button"
            onClick={() => void stopActiveAiRun()}
            disabled={stopping}
          >
            {stopping ? "取消中…" : "取消本次"}
          </Button>
        </div>
      ) : null}
    </div>
  );
}
