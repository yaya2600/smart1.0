// 会话批量操作工具条：选中至少一行后出现在面板头与表格之间。
// 只负责展示与回调，真正的批量请求在 Overview 里发起，便于统一处理刷新与 Toast。
import { IconClose, IconWarning } from "./icons";

/** 工具条入参。 */
export interface BatchSessionBarProps {
  /** 已选会话数 */
  count: number;
  /** 批量请求是否进行中；进行中时禁用按钮 */
  running: boolean;
  /** 清空选区 */
  onClear: () => void;
  /** 打开批量处理确认弹窗 */
  onOpen: () => void;
  /** 打开批量卸载确认弹窗（只对选中的 Specter 在线会话生效） */
  onOpenUninstall: () => void;
}

/** 会话批量操作工具条。 */
export function BatchSessionBar({
  count,
  running,
  onClear,
  onOpen,
  onOpenUninstall,
}: BatchSessionBarProps) {
  return (
    <div className="batch-bar" role="region" aria-label="批量操作">
      <div className="batch-info">
        <span className="batch-count">已选 {count} 项</span>
        <span className="batch-hint">Ctrl 单击多选，Shift 单击连选；也可勾选行首复选框</span>
      </div>
      <div className="batch-actions">
        <button type="button" className="btn btn-ghost" onClick={onClear} disabled={running}>
          <IconClose className="i-12" />
          清除选择
        </button>
        <button type="button" className="btn btn-danger-soft" onClick={onOpen} disabled={running}>
          <IconWarning className="i-12" />
          结束会话…
        </button>
        <button
          type="button"
          className="btn btn-danger-soft"
          onClick={onOpenUninstall}
          disabled={running}
          title="只对选中的 Specter 在线会话下发 3010 卸载命令"
        >
          <IconWarning className="i-12" />
          卸载 Specter…
        </button>
      </div>
    </div>
  );
}
