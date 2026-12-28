// 结束会话确认弹窗：会终止 agent 进程或移除会话注册，必须二次确认。
//
// 视觉沿用 pic/index.html 的 #killModal 结构：.kill-target + .kill-warning +
// .dialog-foot；卡片四角使用统一 .dialog 的 16px 圆角，窄屏下不溢出。
// 两种模式差异必须在界面写清楚，避免操作员误以为「优雅结束」会立刻断开。
import { useEffect, useState } from "react";
import { Button } from "./ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "./ui/dialog";
import type { SessionRecord } from "../lib/sessionTypes";
import { IconWarning } from "./icons";

/** 结束会话确认弹窗入参。 */
export interface KillSessionDialogProps {
  /** 待结束的真实会话 */
  row: SessionRecord;
  /** 父级结束请求是否进行中；true 时禁用关闭与两个确认按钮 */
  killing: boolean;
  /** 关闭弹窗 */
  onClose: () => void;
  /**
   * 确认结束。
   * @param force true=立即从注册表移除；false=下发退出命令等 agent 自行退出
   */
  onConfirm: (force: boolean) => void;
}

/** 结束会话确认弹窗。 */
export function KillSessionDialog({ row, killing, onClose, onConfirm }: KillSessionDialogProps) {
  // 用户点的是哪一种结束：用于只让被点按钮显示「结束中…」
  const [pendingForce, setPendingForce] = useState<boolean | null>(null);
  const isActive = row.status === "active";

  // 请求结束后复位按钮文案；失败时弹窗保留，可重新选择模式
  useEffect(() => {
    if (!killing) setPendingForce(null);
  }, [killing]);

  // 点击确认：先记录模式，再交给父级发起真实请求
  const confirm = (force: boolean) => {
    setPendingForce(force);
    onConfirm(force);
  };

  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next && !killing) onClose();
      }}
    >
      <DialogContent className="max-w-[408px]" aria-busy={killing} showCloseButton={!killing}>
        <DialogHeader>
          <div className="flex items-start gap-3">
            <span
              className="grid size-[34px] flex-none place-items-center rounded-[9px] bg-danger-soft text-danger"
              aria-hidden="true"
            >
              <IconWarning className="i-16" />
            </span>
            <div>
              <DialogTitle>结束会话？</DialogTitle>
              <DialogDescription>将终止 Agent 或从本机 Core 移除该会话，操作不可撤销。</DialogDescription>
            </div>
          </div>
        </DialogHeader>

        <div className="kill-target">
          <span className="mono">{row.id}</span>
          <span className="cell-secondary">{row.host}</span>
          <span className={isActive ? "ui-badge status-pill is-active" : "ui-badge status-pill is-sleep"}>
            {isActive ? "活跃" : "休眠"}
          </span>
        </div>

        <div className="kill-modes">
          <div className="kill-mode">
            <strong>优雅结束</strong>
            <span>下发退出命令，等 Agent 自行结束进程。离线或休眠的 Agent 可能收不到。</span>
          </div>
          <div className="kill-mode">
            <strong>强制结束</strong>
            <span>立即从本机 Core 的会话表移除，不再等待 Agent 确认。</span>
          </div>
        </div>

        <p className="kill-warning" id="killSessionWarning">
          结束后，正在执行的任务与尚未取回的输出将无法继续访问；需要重新回连才能恢复会话。
        </p>

        <DialogFooter>
          <Button variant="ghost" type="button" onClick={onClose} disabled={killing} autoFocus>
            取消
          </Button>
          <Button variant="danger-soft" type="button" onClick={() => confirm(false)} disabled={killing}>
            {killing && pendingForce === false ? "结束中…" : "优雅结束"}
          </Button>
          <Button variant="danger" type="button" onClick={() => confirm(true)} disabled={killing}>
            {killing && pendingForce === true ? "结束中…" : "强制结束"}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
