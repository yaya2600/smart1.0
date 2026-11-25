//! 输入框上方的系统提示条：与上下文占用条同处一列，出现时不遮住任何信息。
//!
//! 提示内容来自 composerNotices.ts 的纯函数，状态判断不在组件里做；
//! 动作只复用仓库已有接口（新会话），没有后端支撑的操作一律不画。

import { Button } from "../../../components/ui/button";
import type { ComposerNotice, ComposerNoticeTone } from "./composerNotices.ts";

/** 两种色调的边框 / 底色 / 文字，取全站语义 token，不手写颜色值。 */
const TONE_CLASS: Record<ComposerNoticeTone, string> = {
  warn: "border-warning/30 bg-warning-soft text-warning",
  danger: "border-danger-line bg-danger-soft text-danger-strong",
};

/** 提示条入参。 */
export interface ComposerNoticesProps {
  /** 已算好的提示列表；空数组时整块不渲染。 */
  notices: ComposerNotice[];
  /** 「新会话」动作；由父级绑定仓库动作，组件不直接 import 存储。 */
  onNewConversation: () => void;
}

/** 输入框系统提示条。 */
export function ComposerNotices(props: ComposerNoticesProps) {
  if (props.notices.length === 0) return null;

  return (
    <div className="flex flex-col gap-1">
      {props.notices.map((notice) => (
        <div
          key={notice.key}
          // status 而不是 alert：这是持续状态提示，不是突发错误，屏幕阅读器不必打断朗读。
          role="status"
          className={`flex flex-wrap items-center gap-2 rounded-sm border px-2.5 py-1.5 text-[11px] leading-relaxed ${TONE_CLASS[notice.tone]}`}
        >
          <span className="min-w-0 flex-1">{notice.text}</span>
          {notice.action === "newConversation" ? (
            <Button variant="soft" size="sm" type="button" onClick={props.onNewConversation}>
              新会话
            </Button>
          ) : null}
        </div>
      ))}
    </div>
  );
}
