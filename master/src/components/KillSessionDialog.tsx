// 结束会话确认弹窗：会终止 agent 进程或移除会话注册，必须二次确认。
//
// 视觉沿用 pic/index.html 的 #killModal 结构：.kill-target + .kill-warning +
// .dialog-foot；卡片四角使用统一 .dialog 的 16px 圆角，窄屏下不溢出。
// 两种模式差异必须在界面写清楚，避免操作员误以为「优雅结束」会立刻断开。
import { useEffect, useState } from "react";
import type { SessionRecord } from "../lib/sessionTypes";
import { IconClose, IconWarning } from "./icons";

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

  // Esc 关闭；请求进行中不允许关闭，避免结果丢失
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !killing) onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [killing, onClose]);

  // 点击确认：先记录模式，再交给父级发起真实请求
  const confirm = (force: boolean) => {
    setPendingForce(force);
    onConfirm(force);
  };

  return (
    <div
      className="overlay modal-overlay is-open"
      aria-hidden="false"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget && !killing) onClose();
      }}
    >
      <div
        className="dialog dialog-sm"
        role="dialog"
        aria-modal="true"
        aria-labelledby="killSessionTitle"
        aria-describedby="killSessionWarning"
        aria-busy={killing}
      >
        <div className="dialog-head">
          <div className="dialog-heading">
            <span className="dialog-icon danger" aria-hidden="true">
              <IconWarning className="i-16" />
            </span>
            <div>
              <h2 id="killSessionTitle">结束会话？</h2>
              <p>将终止 Agent 或从 teamserver 移除该会话，操作不可撤销。</p>
            </div>
          </div>
          <button
            type="button"
            className="icon-btn"
            aria-label="关闭结束会话确认"
            onClick={onClose}
            disabled={killing}
          >
            <IconClose className="i-16" />
          </button>
        </div>

        <div className="kill-target">
          <span className="mono">{row.id}</span>
          <span className="cell-secondary">{row.host}</span>
          <span className={isActive ? "status-pill is-active" : "status-pill is-sleep"}>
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
            <span>立即从 teamserver 注册表移除会话，不再等待 Agent 确认。</span>
          </div>
        </div>

        <p className="kill-warning" id="killSessionWarning">
          结束后，正在执行的任务与尚未取回的输出将无法继续访问；需要重新回连才能恢复会话。
        </p>

        <div className="dialog-foot">
          <button
            type="button"
            className="btn btn-ghost"
            onClick={onClose}
            disabled={killing}
            autoFocus
          >
            取消
          </button>
          <button
            type="button"
            className="btn btn-danger-soft"
            onClick={() => confirm(false)}
            disabled={killing}
          >
            {killing && pendingForce === false ? "结束中…" : "优雅结束"}
          </button>
          <button
            type="button"
            className="btn btn-danger"
            onClick={() => confirm(true)}
            disabled={killing}
          >
            {killing && pendingForce === true ? "结束中…" : "强制结束"}
          </button>
        </div>
      </div>
    </div>
  );
}