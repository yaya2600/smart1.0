// 远程页空态：图标 + 主文案 + 可选说明 + 可选操作按钮。
// 纯展示组件，不读任何后端数据；按钮由调用方传入，保持空态与业务动作解耦。
import type { ReactNode } from "react";
import { IconMonitor } from "../../components/icons";

/**
 * 空态容器。
 * @param title 主文案（必填）
 * @param description 补充说明（可选）
 * @param icon 自定义图标（可选，默认显示器）
 * @param action 主操作（可选，例如「＋会话」）
 */
export function EmptyState({
  title,
  description,
  icon,
  action,
}: {
  title: string;
  description?: string;
  icon?: ReactNode;
  action?: ReactNode;
}) {
  return (
    <div className="ui-empty remote-empty">
      <span className="remote-empty-icon" aria-hidden="true">
        {icon ?? <IconMonitor className="i-20" />}
      </span>
      <p className="remote-empty-title">{title}</p>
      {description ? <p className="remote-empty-desc">{description}</p> : null}
      {action ? <div className="remote-empty-action">{action}</div> : null}
    </div>
  );
}
