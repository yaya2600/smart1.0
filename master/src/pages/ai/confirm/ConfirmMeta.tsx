// 确认弹窗的元信息区：工具、风险等级、条数、剩余有效期、申请人。
//
// 这一块是纯展示，不持有状态，也不做任何判定：`expired` 与 `nowSecs`
// 都由弹窗主组件算好后传进来，保证倒计时只有一处时钟源。
//
// 展示约定：
// 1. 风险等级用固定红色类名，不随主题变化——它要永远比普通文字醒目；
// 2. 剩余有效期过期后同样转红，颜色即状态，操作员不必读数字；
// 3. 申请人可能为空（旧数据），显示「未知」而不是空白。

import { formatCountdown, riskLabel } from "../../../lib/aiRun";
import type { PendingView } from "../../../lib/aiRunTypes";

/** 批量工具在服务端的标识；显示时换成中文，避免操作员误读成某个具体命令。 */
const BATCH_TOOL_ID = "batch";

/** 元信息区入参。 */
export interface ConfirmMetaProps {
  /** 服务端返回的待确认批次。 */
  pending: PendingView;
  /** 令牌是否已过期；决定倒计时颜色。 */
  expired: boolean;
  /** 当前 Unix 秒，每秒由主组件推进一次。 */
  nowSecs: number;
}

/**
 * 计算本批次的动作条数。
 *
 * 三个来源取最大值：
 * - `count` 是服务端给的汇总数，可能为 0（旧版本未填）；
 * - `items.length` 是明细条数，可能比汇总少（服务端只回传前 N 条）；
 * - 下限 1：至少存在一个待确认动作，否则弹窗根本不会出现。
 *
 * 弹窗标题和按钮文案都用它，所以抽出来共用，避免两处算法漂移。
 */
export function pendingCount(pending: PendingView): number {
  return Math.max(pending.count || 0, pending.items.length, 1);
}

/** 五格元信息：工具 / 风险 / 条数 / 剩余有效期 / 申请人。 */
export function ConfirmMeta(props: ConfirmMetaProps) {
  const { pending, expired, nowSecs } = props;
  // 条数算法见 pendingCount：三个来源取大，任一缺失都不会显示 0 项。
  const count = pendingCount(pending);

  return (
    <div className="approval-meta">
      <div>
        <span>工具</span>
        <strong className="mono">
          {pending.tool === BATCH_TOOL_ID ? "批量操作" : pending.tool || "未知工具"}
        </strong>
      </div>
      <div>
        <span>风险</span>
        <strong className="approval-risk-danger">{riskLabel(pending.risk)}</strong>
      </div>
      <div>
        <span>操作条数</span>
        <strong>{count} 项</strong>
      </div>
      <div>
        <span>剩余有效期</span>
        {/* 过期后转红：颜色本身就是状态，不需要额外图标。 */}
        <strong className={expired ? "approval-risk-danger" : ""}>
          {formatCountdown(pending.expires_at_secs, nowSecs)}
        </strong>
      </div>
      <div>
        <span>申请人</span>
        <strong className="mono">{pending.operator || "未知"}</strong>
      </div>
    </div>
  );
}
