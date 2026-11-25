//! 对话页的状态横幅：供应商不可用与状态读取失败。
//!
//! 横幅只负责提示，不改变 run 状态；重试调用仓库刷新动作。
//! 视觉上只有 warn 一档：配置缺失交给 SetupGuide 的三步卡，不再用红条吓人。

import { IconWarning } from "../../../components/icons";
import { Button } from "../../../components/ui/button";
import { SetupGuide, openModelSettings } from "./SetupGuide";

/** 横幅共同骨架：圆角描边 + 自动换行，窄屏时按钮落到下一行。 */
const BANNER_BASE =
  "flex flex-wrap items-center gap-2 rounded-md border px-3 py-2 text-[11.5px] leading-relaxed";
/** 提醒档：还没到失败，只是需要用户注意。 */
const BANNER_WARN = "border-warning/30 bg-warning-soft text-warning";

/** 横幅入参。 */
// 横幅是纯展示：所有布尔值由页面算好，组件不重复推导，
// 避免「页面认为不可用、横幅认为可用」这类口径分叉。
export interface ChatBannersProps {
  /** 设置里没有任何可用供应商。 */
  aiUnavailable: boolean;
  /** 当前供应商缺少密钥。 */
  providerUnavailable: boolean;
  /** 读取 AI 状态的错误文案；null 表示没有错误。 */
  statusError: string | null;
  /** 状态读取是否在途。 */
  statusLoading: boolean;
  /** 重新读取 AI 状态。 */
  onRefresh: () => void;
}

/** 横幅组。 */
// 三种提示互不排斥，按优先级渲染：无供应商 → 缺密钥 → 读取失败。
// 所有按钮统一 soft + sm，避免提示区里出现第二个视觉主按钮。
export function ChatBanners(props: ChatBannersProps) {
  const { aiUnavailable, providerUnavailable, statusError, statusLoading, onRefresh } = props;

  return (
    // 横幅之间留 8px 间距；外层主区负责 padding，这里只管自身排列。
    <div className="flex flex-col gap-2 px-4 pt-3 empty:hidden">
      {/* 没有可用供应商属于首次配置，不是运行错误：用三步引导卡替代红条，
          让用户看得到下一步点哪里，而不是只收到一句「不可用」。 */}
      {aiUnavailable ? <SetupGuide statusLoading={statusLoading} onRefresh={onRefresh} /> : null}

      {/* 供应商存在但缺密钥：不是错误配置，只是还没配，所以用 warn。 */}
      {providerUnavailable ? (
        <div className={`${BANNER_BASE} ${BANNER_WARN}`} role="alert">
          <IconWarning className="i-14 shrink-0" />
          <span className="min-w-0 flex-1">当前供应商缺少 API key，可以换个供应商，或去设置里补上密钥。</span>
          <Button variant="soft" size="sm" type="button" onClick={openModelSettings}>
            去设置
          </Button>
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
    </div>
  );
}
