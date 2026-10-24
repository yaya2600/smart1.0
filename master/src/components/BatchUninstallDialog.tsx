// 批量卸载 Specter 的确认弹窗。
//
// 与单条 UninstallSessionDialog 的差异：
// - 选区里会混有非 Specter 或离线会话，必须先告诉操作员会跳过多少；
// - 只在可卸载项大于 0 时允许执行，避免发一批注定失败的任务；
// - 请求进行中显示 x / N 进度，不允许关闭，避免结果丢失。
import { useEffect, useState } from "react";
import {
  DEFAULT_UNINSTALL_DELAY_SECONDS,
  type UninstallMode,
} from "../lib/uninstallAgent";
import { IconClose, IconWarning } from "./icons";

/** 两种卸载模式的展示文案；与单条弹窗保持一致。 */
const MODES: { mode: UninstallMode; label: string; detail: string }[] = [
  {
    mode: "persistence",
    label: "仅清持久化",
    detail: "删除注册表 Run 键、启动目录脚本和 PowerShell profile 标记块；保留正在运行的 Agent。",
  },
  {
    mode: "full",
    label: "完整卸载",
    detail: `清理持久化后删除 Agent 自身 exe，并在回包后退出；默认等待 ${DEFAULT_UNINSTALL_DELAY_SECONDS} 秒。`,
  },
];

/** 模式对应的底部警示文案。 */
const MODE_WARNINGS: Record<UninstallMode, string> = {
  persistence: "只断掉自启，不结束当前进程；目标上的 exe 仍然保留。",
  full: "约 3 秒后删除 exe；若某台机器上清理失败，该 Agent 会保持运行，可在输出里查看失败项后重试。",
};

/** 批量卸载弹窗入参。 */
export interface BatchUninstallDialogProps {
  /** 已选会话总数 */
  selectedCount: number;
  /** 其中满足「Specter + 在线」的条数 */
  readyCount: number;
  /** 会被跳过的条数（非 Specter 或离线） */
  skippedCount: number;
  /** 请求是否进行中 */
  running: boolean;
  /** 进度；null 表示尚未开始 */
  progress: { done: number; total: number } | null;
  /** 关闭弹窗；running 时会被忽略 */
  onClose: () => void;
  /** 确认执行 */
  onConfirm: (mode: UninstallMode) => void;
}

/** 批量卸载 Specter 确认弹窗。 */
export function BatchUninstallDialog({
  selectedCount,
  readyCount,
  skippedCount,
  running,
  progress,
  onClose,
  onConfirm,
}: BatchUninstallDialogProps) {
  // 默认完整卸载：入口的常见意图是彻底清理
  const [mode, setMode] = useState<UninstallMode>("full");

  // Esc 关闭；请求进行中不允许中断
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !running) onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [onClose, running]);

  // 进度条宽度：没有进度时按 0 处理，避免 NaN 写进 style
  const percent = progress && progress.total > 0
    ? Math.min(100, Math.round((progress.done / progress.total) * 100))
    : 0;

  return (
    <div
      className="overlay modal-overlay is-open"
      aria-hidden="false"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget && !running) onClose();
      }}
    >
      <div
        className="dialog dialog-sm batch-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="batchUninstallTitle"
        aria-describedby="batchUninstallWarning"
        aria-busy={running}
      >
        <div className="dialog-head">
          <div className="dialog-heading">
            <span className="dialog-icon danger" aria-hidden="true">
              <IconWarning className="i-16" />
            </span>
            <div>
              <h2 id="batchUninstallTitle">批量卸载 Specter？</h2>
              <p>只对选中的 Specter 在线会话下发 3010，操作不可撤销。</p>
            </div>
          </div>
          <button
            type="button"
            className="icon-btn"
            aria-label="关闭批量卸载确认"
            onClick={onClose}
            disabled={running}
          >
            <IconClose className="i-16" />
          </button>
        </div>

        <div className="kill-target">
          <span className="mono">已选 {selectedCount} 项</span>
          <span className="cell-secondary">可卸载 {readyCount}</span>
          <span className="cell-secondary">跳过 {skippedCount}</span>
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
                  name="batch-uninstall-mode"
                  value={item.mode}
                  checked={checked}
                  disabled={running}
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

        <p className="kill-warning" id="batchUninstallWarning">
          {MODE_WARNINGS[mode]}
          {skippedCount > 0
            ? ` 已选中但会被跳过：${skippedCount} 个（非 Specter 或已离线）。`
            : ""}
        </p>

        {running && progress ? (
          <div className="batch-progress" role="status" aria-live="polite">
            <span className="batch-progress-text">
              正在下发 {progress.done} / {progress.total}
            </span>
            <span className="batch-progress-track">
              <span className="batch-progress-fill" style={{ width: percent + "%" }} />
            </span>
          </div>
        ) : null}

        <div className="dialog-foot">
          <button type="button" className="btn btn-ghost" onClick={onClose} disabled={running} autoFocus>
            取消
          </button>
          <button
            type="button"
            className={mode === "full" ? "btn btn-danger" : "btn btn-danger-soft"}
            onClick={() => onConfirm(mode)}
            disabled={running || readyCount === 0}
          >
            {running
              ? "下发中…"
              : readyCount === 0
                ? "没有可卸载的会话"
                : `执行（${readyCount} 项）`}
          </button>
        </div>
      </div>
    </div>
  );
}
