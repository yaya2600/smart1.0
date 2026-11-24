// 远程页左右分栏：左窄（目标列表）右宽（会话 / 详情）。
// 拖拽比例、双击复位等交互留到 M2 接入真实会话时再加；这里只固定布局骨架。
import type { ReactNode } from "react";

/** 左右分栏容器；两栏的标题与内容由调用方以 Pane 提供。 */
export function SplitView({ left, right }: { left: ReactNode; right: ReactNode }) {
  return (
    <div className="remote-split">
      {left}
      {right}
    </div>
  );
}