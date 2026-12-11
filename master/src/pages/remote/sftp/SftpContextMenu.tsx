//! SFTP 文件管理右键菜单：贴光标定位、自动防出界、支持快捷键提示与危险项配色。
//!
//! 为什么单独封装：Tauri WebView 没有原生菜单栏语义，桌面文件管理器的高频动作
//! （上传 / 下载 / 编辑 / 重命名 / 删除 / 新建 / 复制路径）全部收进右键菜单，
//! 才能把界面顶部的按钮堆彻底清空。

import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";

/** 菜单项或分隔线。 */
export type ContextMenuEntry =
  | { kind: "separator"; id: string }
  | {
      kind: "item";
      id: string;
      label: string;
      icon?: ReactNode;
      shortcut?: string;
      danger?: boolean;
      disabled?: boolean;
      onSelect: () => void;
    };

/** 右键菜单状态：null 表示关闭。 */
export interface ContextMenuState {
  x: number;
  y: number;
  items: ContextMenuEntry[];
}

/** 贴边留白（像素），防止菜单紧贴窗口边缘被裁切。 */
const VIEWPORT_MARGIN_PX = 8;

/** 浮动右键菜单本体。 */
export function SftpContextMenu({
  menu,
  onClose,
}: {
  menu: ContextMenuState | null;
  onClose: () => void;
}) {
  const ref = useRef<HTMLDivElement | null>(null);
  const [pos, setPos] = useState<{ left: number; top: number }>({ left: 0, top: 0 });

  useLayoutEffect(() => {
    if (!menu) return;
    const node = ref.current;
    const width = node?.offsetWidth ?? 180;
    const height = node?.offsetHeight ?? 200;
    const maxLeft = Math.max(VIEWPORT_MARGIN_PX, window.innerWidth - width - VIEWPORT_MARGIN_PX);
    const maxTop = Math.max(VIEWPORT_MARGIN_PX, window.innerHeight - height - VIEWPORT_MARGIN_PX);
    setPos({
      left: Math.min(Math.max(VIEWPORT_MARGIN_PX, menu.x), maxLeft),
      top: Math.min(Math.max(VIEWPORT_MARGIN_PX, menu.y), maxTop),
    });
  }, [menu]);

  useEffect(() => {
    if (!menu) return;
    const handlePointerDown = (event: PointerEvent) => {
      if (ref.current && !ref.current.contains(event.target as Node)) {
        onClose();
      }
    };
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    const handleDismiss = () => onClose();

    window.addEventListener("pointerdown", handlePointerDown, true);
    window.addEventListener("keydown", handleKeyDown);
    window.addEventListener("blur", handleDismiss);
    window.addEventListener("resize", handleDismiss);
    return () => {
      window.removeEventListener("pointerdown", handlePointerDown, true);
      window.removeEventListener("keydown", handleKeyDown);
      window.removeEventListener("blur", handleDismiss);
      window.removeEventListener("resize", handleDismiss);
    };
  }, [menu, onClose]);

  if (!menu) return null;

  return (
    <div
      ref={ref}
      className="sftp-ctx-menu"
      style={{ left: pos.left, top: pos.top }}
      role="menu"
      onContextMenu={(event) => event.preventDefault()}
    >
      {menu.items.map((item) => {
        if (item.kind === "separator") {
          return <div key={item.id} className="sftp-ctx-sep" role="separator" />;
        }
        return (
          <button
            key={item.id}
            type="button"
            role="menuitem"
            disabled={item.disabled}
            className={`sftp-ctx-item${item.danger ? " is-danger" : ""}`}
            onClick={() => {
              onClose();
              item.onSelect();
            }}
          >
            <span className="sftp-ctx-icon" aria-hidden="true">
              {item.icon}
            </span>
            <span className="sftp-ctx-label">{item.label}</span>
            {item.shortcut ? <span className="sftp-ctx-shortcut">{item.shortcut}</span> : null}
          </button>
        );
      })}
    </div>
  );
}
