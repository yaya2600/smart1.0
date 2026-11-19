// 危险动作确认弹窗（拆分版主组件）。
//
// 一次模型回复里可能产生多个危险动作（例如批量注销 12 个 agent）。服务端
// 把它们合并成一个批次、签发一个覆盖全批次的令牌，所以这里只弹一次、
// 只点一次确认。
//
// 安全边界：
// 1. 没有任何自动批准路径，也不轮询后自动确认；
// 2. 确认令牌只在内存里传递，不显示、不写日志、不落 localStorage；
// 3. 界面只提供「确认一次」与「拒绝执行」，没有批量放行开关；
// 4. 令牌过期或用户关闭弹窗后，服务端等待上限到达即按取消处理；
// 5. 危险模式只做关键词提醒，可能漏判，不是安全边界。
//
// 拆分说明：元信息区见 ConfirmMeta，摘要与明细见 ConfirmItems；
// 本文件只保留状态机、请求与弹窗外壳。

// 组件只依赖 aiRun 的命令封装，不直接接触任何 HTTP 细节。
import { useEffect, useState } from "react";
import { Button } from "../../../components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "../../../components/ui/dialog";
import { confirmAiRun, denyAiRun, describeInvokeError } from "../../../lib/aiRun";
import type { PendingView, RunSnapshot } from "../../../lib/aiRunTypes";
import { IconClose, IconWarning } from "../../../components/icons";
import { ConfirmItems } from "./ConfirmItems";
import { ConfirmMeta, pendingCount } from "./ConfirmMeta";

// 倒计时与自动关闭的节奏统一放在常量里，避免 JSX 里散落魔法数字。
/** 令牌过期后自动关闭弹窗的延迟（毫秒）：留 3 秒给操作员看清「已过期」。 */
// 令牌过期后的收尾延迟固定为 3 秒，足够操作员看到过期提示。
const EXPIRED_AUTO_CLOSE_MS = 3000;

/** 倒计时刷新间隔（毫秒）：显示粒度到秒，1 秒刷新一次即可。 */
const COUNTDOWN_TICK_MS = 1000;

// 授权范围常量与后端枚举保持一致，避免手写字符串漂移。
/** 确认时使用的授权范围：只批准当前批次一次，不做 run 级放行。 */
const APPROVAL_SCOPE_ONCE = "once";

// 服务端没给错误原因时才使用兜底文案，正常错误优先走 describeInvokeError。
/** 确认失败且服务端未给出原因时的兜底文案。 */
const CONFIRM_FALLBACK_ERROR = "确认失败，请重试";

// 弹窗入参保持最小：批次内容、run ID 和两个结果回调。
/** 弹窗入参。 */
export interface AiConfirmDialogProps {
  /** 当前 run ID。 */
  runId: string;
  /** 服务端返回的待确认批次。 */
  pending: PendingView;
  /** 关闭弹窗；不会批准动作。 */
  onClose: () => void;
  /** 确认或拒绝成功后回灌服务端快照；父组件据此继续推进。 */
  onResolved: (snapshot: RunSnapshot) => void;
}

// 错误翻译集中在一个函数，确认与拒绝共用同一套兜底文案。
/** 把任意异常还原成可读中文。 */
function describeError(caught: unknown): string {
  // 统一走 aiRun 的错误翻译，保持与其他调用的文案一致。
  return describeInvokeError(caught) || CONFIRM_FALLBACK_ERROR;
}

// 组件内部只维护请求状态与倒计时，不缓存令牌内容。
/** 危险动作确认弹窗。 */
export function AiConfirmDialog({ runId, pending, onClose, onResolved }: AiConfirmDialogProps) {
  // 三个请求状态分开存放，确认与拒绝可以各自显示进度。
  // 确认请求在途：禁止重复点击与 Esc 关闭，避免请求结果丢失。
  const [submitting, setSubmitting] = useState(false);
  // 拒绝请求在途：与确认互斥，两个按钮同时禁用。
  const [denying, setDenying] = useState(false);
  // 确认/拒绝失败原因；成功或重新提交时清空。
  const [error, setError] = useState<string | null>(null);
  // 当前秒数只由计时器推进，避免渲染时反复读系统时间造成抖动。
  // 当前 Unix 秒，用于实时刷新剩余有效期。
  const [nowSecs, setNowSecs] = useState(() => Math.floor(Date.now() / 1000));

  // 计时器只在挂载期间存在，卸载时立即清理，防止写已卸载组件。
  // 每秒推进倒计时；过期后确认与拒绝按钮立即禁用。
  useEffect(() => {
    const timer = window.setInterval(() => {
      setNowSecs(Math.floor(Date.now() / 1000));
    }, COUNTDOWN_TICK_MS);
    return () => window.clearInterval(timer);
  }, []);

  // 过期判断只比较服务端令牌时间与本地秒数，不信任本地倒计时。
  // 服务端令牌到期时间早于当前秒即为过期，界面不再允许任何提交。
  const expired = nowSecs >= pending.expires_at_secs;
  // busy 同时覆盖确认与拒绝，任何时刻最多只有一个动作在途。
  // 任一请求在途都视为忙：两个动作互斥，避免并发改动同一个 run 的状态。
  const busy = submitting || denying;

  // Esc / 遮罩点击的关闭语义由 Radix Dialog 统一处理：onOpenChange 里再按 busy 拦一次。

  // 过期后自动关闭只是界面收尾，服务端已按取消处理，不会再执行动作。
  // 令牌过期后自动收尾：弹窗停留没有意义，3 秒后自行关闭让操作员重新下达指令。
  useEffect(() => {
    if (!expired) return;
    const timer = window.setTimeout(() => {
      onClose();
    }, EXPIRED_AUTO_CLOSE_MS);
    return () => window.clearTimeout(timer);
  }, [expired, onClose]);

  // 确认与拒绝的可用性完全由 expired 与 busy 派生，不在按钮上重复判断。
  // 过期或忙时都不能确认；过期后服务端已按取消处理，拒绝也没有意义。
  const canConfirm = !expired && !busy;
  const canDeny = !expired && !busy;
  // 条数算法集中在 pendingCount，标题与按钮共用同一口径。
  const count = pendingCount(pending);
  const batched = count > 1;

  // 确认只提交当前批次令牌，scope 固定为 once，不提供 run 级放行。
  /** 提交确认令牌；成功后由父组件用快照接管状态。 */
  const handleConfirm = async () => {
    if (!canConfirm) return;
    setSubmitting(true);
    setError(null);
    try {
      // 只批准当前批次：界面不提供 run 级放行开关。
      const snapshot = await confirmAiRun(runId, pending.token, APPROVAL_SCOPE_ONCE);
      onResolved(snapshot);
    } catch (caught) {
      setError(describeError(caught));
    } finally {
      setSubmitting(false);
    }
  };

  // 拒绝是整批拒绝，成功后同样用服务端快照覆盖本地状态。
  /** 拒绝整批动作；服务端把 run 收尾为 `confirm_denied`，什么都不会执行。 */
  const handleDeny = async () => {
    if (!canDeny) return;
    setDenying(true);
    setError(null);
    try {
      const snapshot = await denyAiRun(runId);
      onResolved(snapshot);
    } catch (caught) {
      setError(describeError(caught));
    } finally {
      setDenying(false);
    }
  };

  // 弹窗外壳不负责业务判定，所有可执行性都由上面的 state 派生。
  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next && !busy) onClose();
      }}
    >
      <DialogContent className="max-w-[620px]" showCloseButton={false} aria-describedby="aiConfirmDesc">
        {/* 标题区同时提供关闭按钮；请求在途时关闭会被禁用。 */}
        <DialogHeader className="flex flex-row items-start gap-3">
          <span
            className="grid size-[34px] flex-none place-items-center rounded-[9px] bg-danger-soft text-danger"
            aria-hidden="true"
          >
            <IconWarning className="i-18" />
          </span>
          <div className="min-w-0 flex-1">
            <div className="flex items-start justify-between gap-3">
              <DialogTitle id="aiConfirmTitle" className="mt-px text-[16px]">
                {batched ? `危险操作待确认（${count} 项）` : "危险操作待确认"}
              </DialogTitle>
              <Button
                variant="ghost"
                size="icon"
                type="button"
                aria-label="关闭确认弹窗"
                title="关闭（不会批准动作）"
                onClick={onClose}
                disabled={busy}
              >
                <IconClose className="i-16" />
              </Button>
            </div>
            <DialogDescription id="aiConfirmDesc" className="mt-1 text-[11px]">
              AI 已暂停执行。核对下面的动作后点一次确认，整批一起执行。
            </DialogDescription>
          </div>
        </DialogHeader>

        {/* 安全提示始终显示，提醒关键词提醒不是安全边界。 */}
        <p className="approval-hint" role="note">
          关键词提醒可能漏掉等价写法；它不是安全边界，请核对完整命令与目标（参数已脱敏，超长内容截断显示）。
        </p>

        {/* 五格元信息：工具、风险、条数、剩余有效期、申请人。 */}
        <ConfirmMeta pending={pending} expired={expired} nowSecs={nowSecs} />

        {/* 操作摘要与逐条明细；明细是操作员做决定的唯一依据。 */}
        <ConfirmItems pending={pending} />

        {/* 过期提示压过普通错误，告诉操作员本次动作不会执行。 */}
        {expired ? (
          <p className="approval-error" role="alert">
            确认令牌已过期，本次动作不会执行。弹窗即将关闭，请重新下达指令。
          </p>
        ) : null}

        {/* 请求失败只显示可读原因，不自动重试，避免重复提交。 */}
        {error ? (
          <p className="approval-error" role="alert">
            {error}
          </p>
        ) : null}

        {/* 底部三按钮：取消、整批拒绝、整批确认；后两者互斥。 */}
        <DialogFooter>
          <Button variant="soft" type="button" onClick={onClose} disabled={busy} autoFocus>
            取消
          </Button>
          <Button variant="soft" type="button" onClick={() => void handleDeny()} disabled={!canDeny}>
            {denying ? "拒绝中…" : "拒绝执行"}
          </Button>
          <Button variant="danger" type="button" onClick={() => void handleConfirm()} disabled={!canConfirm}>
            {submitting ? "确认中…" : batched ? `全部执行（${count} 项）` : "确认执行"}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
