// 会话表格行右键菜单：用视口坐标定位，挂到 body 上，避免被表格滚动容器（.table-wrap）裁剪。
import { Fragment, useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import type { RowMenuActionId, RowMenuItem } from "../../lib/rowMenuItems";

/** 菜单与视口边缘的最小间距（px）：贴边时留出空隙，避免菜单紧贴窗口边框难以点中。 */
const MENU_EDGE_GAP = 8;

/** 菜单左上角的视口坐标（已收敛到视口内）。 */
interface MenuPosition {
  /** 距视口左边缘的距离（px） */
  left: number;
  /** 距视口上边缘的距离（px） */
  top: number;
}

export interface RowContextMenuProps {
  /** 菜单位置（视口坐标，来自 mouse 事件 clientX/clientY） */
  x: number;
  y: number;
  /** 菜单条目；空数组时不渲染 */
  items: RowMenuItem[];
  /** 选中某项；禁用项不会触发 */
  onSelect: (id: RowMenuActionId) => void;
  /** 关闭菜单（Esc / 点击外部 / 选中后由父级关闭） */
  onClose: () => void;
}

export function RowContextMenu({ x, y, items, onSelect, onClose }: RowContextMenuProps) {
  const menuRef = useRef<HTMLDivElement | null>(null);
  // 先落在触发点上，布局阶段量到真实尺寸后再翻转收敛，浏览器不会画出中间位置。
  const [position, setPosition] = useState<MenuPosition>({ left: x, top: y });

  // 菜单宽高只有渲染后才可测量，所以放在 useLayoutEffect 里：测量、翻转、重定位都在首帧绘制前完成。
  useLayoutEffect(() => {
    const menu = menuRef.current;
    if (!menu) return;
    const rect = menu.getBoundingClientRect();
    // 右 / 下溢出时把菜单整体收回视口内；窗口比菜单还小时负值由 MENU_EDGE_GAP 兜底。
    const left = Math.max(MENU_EDGE_GAP, Math.min(x, window.innerWidth - rect.width - MENU_EDGE_GAP));
    const top = Math.max(MENU_EDGE_GAP, Math.min(y, window.innerHeight - rect.height - MENU_EDGE_GAP));
    // 坐标没变就复用旧对象，避免多余的重渲染。
    setPosition((prev) => (prev.left === left && prev.top === top ? prev : { left, top }));
  }, [x, y, items]);

  // 键盘 Esc 与外部指针按下都要关闭菜单；两个监听都挂在 document 上，卸载时一并摘除。
  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    const handlePointerDown = (event: PointerEvent) => {
      const target = event.target;
      // 点在菜单内部（含子节点）不关闭，其余位置一律关闭；捕获阶段保证先于页面上的其他点击逻辑执行。
      if (target instanceof Node && menuRef.current?.contains(target)) return;
      onClose();
    };
    document.addEventListener("keydown", handleKeyDown);
    document.addEventListener("pointerdown", handlePointerDown, true);
    return () => {
      document.removeEventListener("keydown", handleKeyDown);
      document.removeEventListener("pointerdown", handlePointerDown, true);
    };
  }, [onClose]);

  if (items.length === 0) return null;

  return createPortal(
    <div
      ref={menuRef}
      className="fixed z-[120] flex flex-col min-w-[168px] max-[820px]:min-w-[148px] p-1 bg-surface border border-line-strong rounded-md shadow-[var(--shadow-pop)] select-none"
      role="menu"
      style={{ left: position.left, top: position.top }}
    >
      {items.map((item) => (
        <Fragment key={item.id}>
          {item.separator ? <div className="h-px mx-1.5 my-1 bg-line" role="separator" /> : null}
          <button
            type="button"
            role="menuitem"
            className="w-full px-2.5 py-1.5 border-0 rounded-sm bg-transparent text-text text-[12.5px] text-left whitespace-nowrap cursor-pointer hover:enabled:bg-surface-2 focus-visible:outline-2 focus-visible:outline-[var(--accent-line)] disabled:text-text-3 disabled:cursor-default disabled:opacity-55"
            disabled={!item.enabled}
            title={item.enabled ? undefined : item.reason}
            onClick={() => {
              if (!item.enabled) return;
              onSelect(item.id);
            }}
          >
            {item.label}
          </button>
        </Fragment>
      ))}
    </div>,
    document.body,
  );
}

export default RowContextMenu;
