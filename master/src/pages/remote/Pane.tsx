// 远程页单栏：标题 + 可选操作区 + 内容体。
// 结构对齐现有 .panel /.panel-head 的视觉层级，但用独立类名，避免与全局面板规则耦合。
import type { ReactNode } from "react";

/**
 * 单栏容器。
 * @param title 栏标题
 * @param actions 右上角操作区（可选）
 * @param children 内容体
 */
export function Pane({
  title,
  actions,
  children,
}: {
  title: string;
  actions?: ReactNode;
  children: ReactNode;
}) {
  return (
    <section className="remote-pane" aria-label={title}>
      <header className="remote-pane-head">
        <h3 className="remote-pane-title">{title}</h3>
        {actions ? <div className="remote-pane-actions">{actions}</div> : null}
      </header>
      <div className="remote-pane-body">{children}</div>
    </section>
  );
}