// 批量结束 / 移除会话的确认弹窗。
//
// 与单条 KillSessionDialog 的差异：
// - 一次处理多条，必须在界面上写清「在线 / 离线」各多少，否则操作员无法判断
//   哪些会真正收到退出命令；
// - 三种模式对应 teamserver 的三种 DELETE 语义，默认值按选区自动选：
//   全是离线记录时默认「仅删除记录」，避免对收不到命令的 agent 做无效等待；
// - 请求进行中显示 x / N 进度，不允许关闭弹窗，避免结果丢失。
import { useEffect, useState } from "react";
import type { BatchDeleteMode } from "../lib/batchAgentActions";
import { IconClose, IconWarning } from "./icons";

/** 三种处理模式的界面说明；顺序即弹窗中的展示顺序。 */
const MODES: { mode: BatchDeleteMode; label: string; detail: string }[] = [
  {
    mode: "graceful",
    label: "优雅结束",
    detail: "下发退出命令，等 Agent 自己结束进程。离线或休眠的 Agent 可能收不到。",
  },
  {
    mode: "force",
    label: "强制结束",
    detail: "下发退出命令，并立即从 teamserver 移除会话，不再等待 Agent 确认。",
  },
  {
    mode: "deregister",
    label: "仅删除记录",
    detail: "不下发任何命令，只清掉服务端记录。适合清理已经离线的历史会话。",
  },
];

/** 模式对应的后果提示，写在弹窗底部警示区。 */
const MODE_WARNINGS: Record<BatchDeleteMode, string> = {
  graceful: "在线 Agent 收到命令后会退出；未回连的 Agent 仍会保留在列表里。",
  force: "会话会立刻从列表消失，正在执行的任务与未取回的输出将无法继续访问。",
  deregister: "Agent 不会被结束；如果它仍在线，下一次心跳后会重新出现在列表中。",
};

/** 批量弹窗入参。 */
export interface BatchSessionDialogProps {
  /** 已选会话总数 */
  selectedCount: number;
  /** 其中在线的数量 */
  activeCount: number;
  /** 其中离线的数量 */
  sleepCount: number;
  /** 打开时的默认模式 */
  defaultMode: BatchDeleteMode;
  /** 请求是否进行中 */
  running: boolean;
  /** 进度；null 表示尚未开始 */
  progress: { done: number; total: number } | null;
  /** 关闭弹窗；running 时会被忽略 */
  onClose: () => void;
  /** 确认执行 */
  onConfirm: (mode: BatchDeleteMode) => void;
}

/** 批量结束 / 移除会话确认弹窗。 */
export function BatchSessionDialog({
  selectedCount,
  activeCount,
  sleepCount,
  defaultMode,
  running,
  progress,
  onClose,
  onConfirm,
}: BatchSessionDialogProps) {
  // 当前选择的模式；组件只在打开时挂载，因此直接用默认值初始化即可
  const [mode, setMode] = useState<BatchDeleteMode>(defaultMode);

  // Esc 关闭；请求进行中不允许中断，避免留下半批结果无法解释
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
        aria-labelledby="batchSessionTitle"
        aria-describedby="batchSessionWarning"
        aria-busy={running}
      >
        <div className="dialog-head">
          <div className="dialog-heading">
            <span className="dialog-icon danger" aria-hidden="true">
              <IconWarning className="i-16" />
            </span>
            <div>
              <h2 id="batchSessionTitle">批量处理 {selectedCount} 个会话？</h2>
              <p>选择处理方式；确认后会对每个会话各执行一次，操作不可撤销。</p>
            </div>
          </div>
          <button
            type="button"
            className="icon-btn"
            aria-label="关闭批量处理确认"
            onClick={onClose}
            disabled={running}
          >
            <IconClose className="i-16" />
          </button>
        </div>

        <div className="kill-target">
          <span className="mono">已选 {selectedCount} 项</span>
          <span className="cell-secondary">在线 {activeCount}</span>
          <span className="cell-secondary">离线 {sleepCount}</span>
        </div>

        <div className="batch-modes" role="radiogroup" aria-label="批量处理方式">
          {MODES.map((item) => {
            const checked = item.mode === mode;
            return (
              <label
                key={item.mode}
                className={checked ? "batch-mode is-active" : "batch-mode"}
              >
                <input
                  type="radio"
                  name="batch-delete-mode"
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

        <p className="kill-warning" id="batchSessionWarning">
          {MODE_WARNINGS[mode]}
        </p>

        {running && progress ? (
          <div className="batch-progress" role="status" aria-live="polite">
            <span className="batch-progress-text">
              正在处理 {progress.done} / {progress.total}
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
            className={mode === "force" ? "btn btn-danger" : "btn btn-danger-soft"}
            onClick={() => onConfirm(mode)}
            disabled={running || selectedCount === 0}
          >
            {running ? "处理中…" : `执行（${selectedCount} 项）`}
          </button>
        </div>
      </div>
    </div>
  );
}
