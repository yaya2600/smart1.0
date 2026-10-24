// 批量卸载四类 Agent 的确认弹窗。
//
// 与单条 UninstallSessionDialog 的差异：
// - 选区里可能混有多个家族，必须先告诉操作员每个家族会执行什么；
// - 休眠会话会被跳过，弹窗要显示跳过的条数；
// - 只在可卸载项大于 0 时允许执行，避免发一批注定失败的任务；
// - 请求进行中显示 x / N 进度，不允许关闭，避免结果丢失。
import { useEffect, useState } from "react";
import type { AgentKind } from "../lib/sessionTypes";
import {
  DEFAULT_UNINSTALL_DELAY_SECONDS,
  type UninstallMode,
} from "../lib/uninstallAgent";
import { IconClose, IconWarning } from "./icons";

/** 两种卸载模式的展示文案。 */
const MODES: { mode: UninstallMode; label: string; detail: string }[] = [
  {
    mode: "persistence",
    label: "仅清持久化",
    detail:
      "只清理 Specter / Phantom 的自启项并保留进程；Archon 无持久化，仍按完整卸载执行。",
  },
  {
    mode: "full",
    label: "完整卸载",
    detail: `清持久化后删除自身 exe，并在回包后退出；默认等待 ${DEFAULT_UNINSTALL_DELAY_SECONDS} 秒。`,
  },
];

/** 模式对应的底部警示文案。 */
const MODE_WARNINGS: Record<UninstallMode, string> = {
  persistence:
    "只断掉自启，不结束当前进程；目标上的 exe 仍然保留。Demon 不受该模式影响，仍会结束并移除记录。",
  full:
    "Agent 回包后退出；若某台机器上清理失败，该 Agent 会保持运行，可在输出里查看失败项后重试。Demon 不删除宿主 exe。",
};

/** 批量卸载弹窗入参。 */
export interface BatchUninstallDialogProps {
  /** 已选会话总数 */
  selectedCount: number;
  /** 其中在线、可卸载的条数 */
  readyCount: number;
  /** 会被跳过的条数（休眠会话） */
  skippedCount: number;
  /** 可卸载会话里出现的家族，用于提示每个家族的动作 */
  families: readonly AgentKind[];
  /** 请求是否进行中 */
  running: boolean;
  /** 进度；null 表示尚未开始 */
  progress: { done: number; total: number } | null;
  /** 关闭弹窗；running 时会被忽略 */
  onClose: () => void;
  /** 确认执行 */
  onConfirm: (mode: UninstallMode) => void;
}

/** 批量卸载确认弹窗。 */
export function BatchUninstallDialog({
  selectedCount,
  readyCount,
  skippedCount,
  families,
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

  const hasDemon = families.includes("Demon");
  const hasArchon = families.includes("Archon");
  const hasPersistenceModes =
    families.includes("Specter") || families.includes("Phantom");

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
              <h2 id="batchUninstallTitle">批量卸载 Agent？</h2>
              <p>对选中的在线会话按家族自动分派卸载方式，操作不可撤销。</p>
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

        {hasPersistenceModes ? (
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
        ) : null}

        <p className="kill-warning" id="batchUninstallWarning">
          {hasPersistenceModes ? MODE_WARNINGS[mode] : ""}
          {hasDemon ? " Demon 会结束进程并移除服务端记录，不删除宿主 exe。" : ""}
          {hasArchon ? " Archon 没有内置持久化，按完整卸载处理。" : ""}
          {skippedCount > 0
            ? ` 已选中但会被跳过：${skippedCount} 个（休眠会话）。`
            : ""}
        </p>

        {running && progress ? (
          <div className="batch-progress" role="status" aria-live="polite">
            <span className="batch-progress-text">
              正在执行 {progress.done} / {progress.total}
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
              ? "执行中…"
              : readyCount === 0
                ? "没有可卸载的会话"
                : `执行（${readyCount} 项）`}
          </button>
        </div>
      </div>
    </div>
  );
}
