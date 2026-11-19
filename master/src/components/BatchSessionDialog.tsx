// 批量结束 / 移除会话的确认弹窗。
//
// 与单条 KillSessionDialog 的差异：
// - 一次处理多条，必须在界面上写清「在线 / 离线」各多少，否则操作员无法判断
//   哪些会真正收到退出命令；
// - 三种模式对应本机 Core 的三种删除语义，默认值按选区自动选：
//   全是离线记录时默认「仅删除记录」，避免对收不到命令的 agent 做无效等待；
// - 请求进行中显示 x / N 进度，不允许关闭弹窗，避免结果丢失。
import { useState } from "react";
import { Button } from "./ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "./ui/dialog";
import type { BatchDeleteMode } from "../lib/batchAgentActions";
import { IconWarning } from "./icons";
import { RadioGroup, RadioGroupItem } from "./ui/radio-group";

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
    detail: "下发退出命令，并立即从本机 Core 移除会话，不再等待 Agent 确认。",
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

  // 进度条宽度：没有进度时按 0 处理，避免 NaN 写进 style
  const percent =
    progress && progress.total > 0 ? Math.min(100, Math.round((progress.done / progress.total) * 100)) : 0;

  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next && !running) onClose();
      }}
    >
      <DialogContent className="max-w-[460px]" aria-busy={running} showCloseButton={!running}>
        <DialogHeader>
          <div className="flex items-start gap-3">
            <span
              className="grid size-[34px] flex-none place-items-center rounded-[9px] bg-danger-soft text-danger"
              aria-hidden="true"
            >
              <IconWarning className="i-16" />
            </span>
            <div>
              <DialogTitle>批量处理 {selectedCount} 个会话？</DialogTitle>
              <DialogDescription>
                选择处理方式；确认后会对每个会话各执行一次，操作不可撤销。
              </DialogDescription>
            </div>
          </div>
        </DialogHeader>

        <div className="kill-target">
          <span className="mono">已选 {selectedCount} 项</span>
          <span className="cell-secondary">在线 {activeCount}</span>
          <span className="cell-secondary">离线 {sleepCount}</span>
        </div>

        {/* 单选组由 Radix 管键盘与 ARIA；外层 label 仍负责整块可点。 */}
        <RadioGroup
          className="batch-modes"
          aria-label="批量处理方式"
          value={mode}
          onValueChange={(value) => setMode(value as typeof mode)}
          disabled={running}
        >
          {MODES.map((item) => (
            <label key={item.mode} className={item.mode === mode ? "batch-mode is-active" : "batch-mode"}>
              <RadioGroupItem value={item.mode} />
              <span className="batch-mode-body">
                <strong>{item.label}</strong>
                <span>{item.detail}</span>
              </span>
            </label>
          ))}
        </RadioGroup>

        <p className="kill-warning" id="batchSessionWarning">
          {MODE_WARNINGS[mode]}
        </p>

        {running && progress ? (
          <div className="batch-progress">
            <span className="batch-progress-text">
              正在处理 {progress.done} / {progress.total}
            </span>
            <span className="batch-progress-track">
              <span className="batch-progress-fill" style={{ width: percent + "%" }} />
            </span>
          </div>
        ) : null}

        <DialogFooter>
          <Button variant="ghost" type="button" onClick={onClose} disabled={running} autoFocus>
            取消
          </Button>
          <button
            type="button"
            className={mode === "force" ? "btn btn-danger" : "btn btn-danger-soft"}
            onClick={() => onConfirm(mode)}
            disabled={running || selectedCount === 0}
          >
            {running ? "处理中…" : `执行（${selectedCount} 项）`}
          </button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
