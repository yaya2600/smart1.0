// 四类 Agent 的卸载确认弹窗。
//
// 界面必须按家族写清真实动作，否则操作员会误以为 Demon 也会删文件：
// - Specter：清注册表 Run 键 / 启动目录 / PowerShell profile，完整模式再删 exe；
// - Phantom：清 crontab @reboot / systemd 用户服务 / shell rc，完整模式再删 exe；
// - Archon：没有内置持久化，完整模式只删自身磁盘文件并退出注入线程；
// - Demon：源码冻结，只能下发退出命令并移除服务端记录，宿主 exe 原样保留。
import { useEffect, useState } from "react";
import type { SessionRecord } from "../lib/sessionTypes";
import {
  DEFAULT_UNINSTALL_DELAY_SECONDS,
  type UninstallMode,
  uninstallModesFor,
} from "../lib/uninstallAgent";
import { IconClose, IconWarning } from "./icons";

/** 单个家族的模式文案；键为「家族 + 模式」，避免四套分支散在 JSX 里。 */
const MODE_DETAILS: Record<string, string> = {
  "Specter:persistence":
    "删除注册表 Run 键、启动目录脚本和 PowerShell profile 标记块；保留正在运行的 Agent 与会话。",
  "Specter:full": `清理上述持久化后删除 Agent 自身 exe，并在回包后退出；默认等待 ${DEFAULT_UNINSTALL_DELAY_SECONDS} 秒。`,
  "Phantom:persistence":
    "从 crontab 移除 @reboot 行，删除 systemd 用户服务与 shell rc 标记块；保留正在运行的进程。",
  "Phantom:full": `清理上述持久化后 unlink 自身 exe，并在回包后退出；默认等待 ${DEFAULT_UNINSTALL_DELAY_SECONDS} 秒。`,
  "Archon:full":
    "Archon 没有内置持久化；删除自身磁盘文件后退出注入线程。反射加载（无磁盘文件）时自动跳过删除。",
};

/** 模式的中文名。 */
const MODE_LABELS: Record<UninstallMode, string> = {
  persistence: "仅清持久化",
  full: "完整卸载",
};

/** Demon 没有模式可选，单独说明它实际执行的三步动作。 */
const DEMON_DETAIL =
  "执行动作：下发 CommandExit(92) → 每 0.5 秒确认 Active 变为 false → 移除服务端记录；" +
  "宿主进程（例如 notepad.exe）继续运行。";

/** 各家族的底部警示文案。 */
const AGENT_WARNINGS: Record<string, string> = {
  Specter:
    "完整卸载约 3 秒后删除 exe，会话随进程退出变为离线；若任一步失败，Agent 会保持运行以便重试。操作不可撤销。",
  Phantom:
    "Linux 允许删除正在运行的 exe，目录项会立即消失；进程在回包后退出。若有清理项失败，进程保持运行以便重试。",
  Archon:
    "只退出 Agent 注入的线程，宿主进程（例如 notepad.exe）继续运行；若为反射加载则不会删除任何文件。",
  Demon:
    "会下发退出命令，确认 Agent 停止回调后移除服务端记录。Demon 不支持自删除，宿主 exe（可能是系统进程）不会被删除。操作不可撤销。",
};

/** 卸载确认弹窗入参。 */
export interface UninstallSessionDialogProps {
  /** 待卸载的真实会话 */
  row: SessionRecord;
  /** 父级卸载请求是否进行中；true 时禁用关闭与确认按钮 */
  uninstalling: boolean;
  /** 关闭弹窗 */
  onClose: () => void;
  /** 确认执行；mode 决定 3010 的 flags，Demon 忽略该参数 */
  onConfirm: (mode: UninstallMode) => void;
}

/** 单个会话的卸载确认弹窗。 */
export function UninstallSessionDialog({
  row,
  uninstalling,
  onClose,
  onConfirm,
}: UninstallSessionDialogProps) {
  const modes = uninstallModesFor(row.agent);
  // 默认选中完整卸载：入口按钮的常见意图就是彻底清理
  const initialMode: UninstallMode = modes.includes("full") ? "full" : "persistence";
  const [mode, setMode] = useState<UninstallMode>(initialMode);

  // Esc 关闭；请求进行中不允许关闭，避免结果丢失
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !uninstalling) onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [onClose, uninstalling]);

  const warning = AGENT_WARNINGS[row.agent] ?? AGENT_WARNINGS.Demon!;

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
              <h2 id="uninstallSessionTitle">
                {row.agent === "Demon" ? "结束 Demon 会话？" : `卸载 ${row.agent} Agent？`}
              </h2>
              <p>
                {row.agent === "Demon"
                  ? "下发退出命令并移除服务端记录，宿主 exe 原样保留。"
                  : "清理目标上的持久化与 Agent 文件，操作不可撤销。"}
              </p>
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
          <span className="status-pill is-active">{row.agent} · 活跃</span>
        </div>

        {modes.length > 0 ? (
          <div className="batch-modes" role="radiogroup" aria-label="卸载方式">
            {modes.map((item) => {
              const checked = item === mode;
              return (
                <label
                  key={item}
                  className={checked ? "batch-mode is-active" : "batch-mode"}
                >
                  <input
                    type="radio"
                    name="uninstall-mode"
                    value={item}
                    checked={checked}
                    disabled={uninstalling}
                    onChange={() => setMode(item)}
                  />
                  <span className="batch-mode-body">
                    <strong>{MODE_LABELS[item]}</strong>
                    <span>{MODE_DETAILS[`${row.agent}:${item}`] ?? ""}</span>
                  </span>
                </label>
              );
            })}
          </div>
        ) : (
          <p className="kill-warning">{DEMON_DETAIL}</p>
        )}

        <p className="kill-warning" id="uninstallSessionWarning">
          {warning}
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
            className={
              row.agent === "Demon" || mode === "full"
                ? "btn btn-danger"
                : "btn btn-danger-soft"
            }
            onClick={() => onConfirm(mode)}
            disabled={uninstalling}
          >
            {uninstalling
              ? "执行中…"
              : row.agent === "Demon"
                ? "结束会话并移除记录"
                : MODE_LABELS[mode]}
          </button>
        </div>
      </div>
    </div>
  );
}
