// Specter 卸载确认弹窗：3010 会清理持久化并可能删除 exe，必须二次确认。
//
// 两种模式的产品语义差异很大，界面必须写清楚：
// - 仅清持久化：断掉自启，但保留正在运行的 Agent 和会话；
// - 完整卸载：清持久化 + 删除自身 exe + 回包后退出。
// 视觉沿用 KillSessionDialog 的 .dialog / .kill-target / .kill-warning /
// .batch-modes 结构，保持与现有危险操作弹窗一致。
import { useEffect, useState } from "react";
import type { SessionRecord } from "../lib/sessionTypes";
import {
  DEFAULT_UNINSTALL_DELAY_SECONDS,
  type UninstallMode,
} from "../lib/uninstallAgent";
import { IconClose, IconWarning } from "./icons";

/** 两种卸载模式的展示文案；顺序即弹窗中的顺序。 */
const MODES: { mode: UninstallMode; label: string; detail: string }[] = [
  {
    mode: "persistence",
    label: "仅清持久化",
    detail:
      "删除注册表 Run 键、启动目录脚本和 PowerShell profile 标记块；保留正在运行的 Agent 与会话。",
  },
  {
    mode: "full",
    label: "完整卸载",
    detail: `在清理持久化的基础上删除 Agent 自身 exe，并在回包后退出；默认等待 ${DEFAULT_UNINSTALL_DELAY_SECONDS} 秒。`,
  },
];

/** 模式对应的底部警示文案。 */
const MODE_WARNINGS: Record<UninstallMode, string> = {
  persistence: "只断掉自启，不结束当前进程；目标上的 exe 仍然保留，可随时重新下发完整卸载。",
  full: "约 3 秒后删除 exe，会话随进程退出变为离线；若任一步失败，Agent 会保持运行以便重试。操作不可撤销。",
};

/** 卸载确认弹窗入参。 */
export interface UninstallSessionDialogProps {
  /** 待卸载的真实会话 */
  row: SessionRecord;
  /** 父级卸载请求是否进行中；true 时禁用关闭与确认按钮 */
  uninstalling: boolean;
  /** 关闭弹窗 */
  onClose: () => void;
  /** 确认执行；mode 决定 3010 的 flags */
  onConfirm: (mode: UninstallMode) => void;
}

/** Specter 卸载确认弹窗。 */
export function UninstallSessionDialog({
  row,
  uninstalling,
  onClose,
  onConfirm,
}: UninstallSessionDialogProps) {
  // 默认选中完整卸载：入口按钮的常见意图就是彻底清理
  const [mode, setMode] = useState<UninstallMode>("full");

  // Esc 关闭；请求进行中不允许关闭，避免结果丢失
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !uninstalling) onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [onClose, uninstalling]);

  return (
    <div
      className="overlay modal-overlay is-open"
      aria-hidden="false"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget && !uninstalling) onClose();
      }}
    >
      <div
        className="dialog dialog-sm"
        role="dialog"
        aria-modal="true"
        aria-labelledby="uninstallSessionTitle"
        aria-describedby="uninstallSessionWarning"
        aria-busy={uninstalling}
      >
        <div className="dialog-head">
          <div className="dialog-heading">
            <span className="dialog-icon danger" aria-hidden="true">
              <IconWarning className="i-16" />
            </span>
            <div>
              <h2 id="uninstallSessionTitle">卸载 Specter Agent？</h2>
              <p>清理目标上的持久化与 Agent 文件，操作不可撤销。</p>
            </div>
          </div>
          <button
            type="button"
            className="icon-btn"
            aria-label="关闭卸载确认"
            onClick={onClose}
            disabled={uninstalling}
          >
            <IconClose className="i-16" />
          </button>
        </div>

        <div className="kill-target">
          <span className="mono">{row.id}</span>
          <span className="cell-secondary">{row.host}</span>
          <span className="status-pill is-active">Specter · 活跃</span>
        </div>

        <div className="batch-modes" role="radiogroup" aria-label="卸载方式">
          {MODES.map((item) => {
            const checked = item.mode === mode;
            return (
              <label
                key={item.mode}
                className={checked ? "batch-mode is-active" : "batch-mode"}
              >
                <input
                  type="radio"
                  name="uninstall-mode"
                  value={item.mode}
                  checked={checked}
                  disabled={uninstalling}
                  onChange={() => setMode(item.mode)}
                />
                <span className="batch-mode-body">
                  <strong>{item.label}</strong>
                  <span>{item.detail}</span>
                </span>
              </label>
            );
          })}
        </div>

        <p className="kill-warning" id="uninstallSessionWarning">
          {MODE_WARNINGS[mode]}
        </p>

        <div className="dialog-foot">
          <button
            type="button"
            className="btn btn-ghost"
            onClick={onClose}
            disabled={uninstalling}
            autoFocus
          >
            取消
          </button>
          <button
            type="button"
            className={mode === "full" ? "btn btn-danger" : "btn btn-danger-soft"}
            onClick={() => onConfirm(mode)}
            disabled={uninstalling}
          >
            {uninstalling
              ? "下发中…"
              : mode === "full"
                ? "完整卸载"
                : "仅清持久化"}
          </button>
        </div>
      </div>
    </div>
  );
}
