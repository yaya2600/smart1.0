// 蒸馏弹窗的三种「非列表」状态：加载中、失败、空结果。
//
// 之所以合并成一个组件而不是三段散在 JSX 里：这三种状态互斥，
// 合并后条件判断只写一次，避免出现「加载中同时显示空态」这类叠加错误。
//
// 渲染约定：
// 1. 三态都不渲染候选列表，列表只属于 ready 且有候选的情况；
// 2. 失败态带 role="alert"，屏幕阅读器会朗读失败原因；
// 3. 空态不给「重试」按钮：同一份会话重试一次结果不会变，只会浪费一次模型调用。

import { IconWarning } from "../../../components/icons";
import { Button } from "../../../components/ui/button";
import type { LoadPhase } from "../../../lib/ai/distill/types";

/** 状态块入参。 */
export interface DistillStatusProps {
  /** 当前阶段；`ready` 且有候选时本组件不渲染任何内容。 */
  phase: LoadPhase;
  /** 失败原因；仅 `error` 阶段有值，其余阶段忽略。 */
  error: string | null;
  /** 是否已有候选条目，用于区分「准备就绪」与「空结果」。 */
  hasCandidates: boolean;
  /** 重新发起蒸馏。 */
  onRetry: () => void;
}

/** 按阶段渲染加载、失败或空结果提示。 */
export function DistillStatus(props: DistillStatusProps) {
  // 加载中：只给进度，不给按钮，避免操作员在请求未完成时重复操作。
  if (props.phase === "loading") {
    return (
      <div className="distill-state">
        <span className="distill-spinner" aria-hidden="true" />
        <p>正在读取会话历史并提炼，请稍候…</p>
      </div>
    );
  }

  // 失败：原因 + 重试，文案来自 request.ts 的中文化结果。
  if (props.phase === "error") {
    return (
      <div className="distill-state is-error" role="alert">
        <IconWarning className="i-18" />
        <p>{props.error}</p>
        <Button variant="soft" type="button" onClick={props.onRetry}>
          重试
        </Button>
      </div>
    );
  }

  // 准备就绪但没有候选：说明这段会话信息量不够，引导换会话而不是原地重试。
  if (!props.hasCandidates) {
    return (
      <div className="distill-state">
        <p>本次会话没有提炼出可复用的知识。换一个信息更完整的会话再试。</p>
      </div>
    );
  }

  // 有候选：交给候选列表渲染，本组件让位。
  return null;
}
