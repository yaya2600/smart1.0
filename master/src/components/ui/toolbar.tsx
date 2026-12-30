// 工具栏通用控件：紧凑下拉选择 + 动作菜单。
//
// 页面头部工具条统一用这两种控件收纳多选项/多动作，避免一排分段按钮把标题区
// 挤成多行；所有按钮高度保持 28px 左右，与 Button size="sm" 对齐。
import * as React from "react";
import { useEffect, useRef, useState } from "react";
import { ChevronDown } from "lucide-react";
import { Button, type ButtonProps } from "./button";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "./select";

/** 工具栏下拉选项。 */
export interface ToolbarSelectOption {
  /** 提交给调用方的值。 */
  value: string;
  /** 触发器与菜单里展示的文案（可带计数）。 */
  label: string;
  /** 是否禁止选择该项。 */
  disabled?: boolean;
}

/** 工具栏紧凑下拉选择；用于帧率、分辨率、筛选口径等 2~8 个互斥选项。 */
export interface ToolbarSelectProps {
  /** 当前值；必须与某个 option.value 一致。 */
  value: string;
  /** 候选项列表。 */
  options: readonly ToolbarSelectOption[];
  /** 选中变化回调。 */
  onChange: (value: string) => void;
  /** 无障碍标签。 */
  ariaLabel: string;
  /** 悬停提示（说明该筛选/档位的作用）。 */
  title?: string;
  /** 是否禁用。 */
  disabled?: boolean;
  /** 触发器额外类名（宽度等场景微调）。 */
  className?: string;
}

export function ToolbarSelect({
  value,
  options,
  onChange,
  ariaLabel,
  title,
  disabled = false,
  className,
}: ToolbarSelectProps) {
  return (
    <Select value={value} onValueChange={onChange} disabled={disabled}>
      <SelectTrigger
        className={[
          "h-[30px] w-auto min-w-[84px] max-w-[220px] shrink-0 rounded-sm border-input bg-surface px-2.5 text-xs text-text-2 shadow-none hover:bg-surface-2 hover:text-text",
          className ?? "",
        ]
          .join(" ")
          .trim()}
        aria-label={ariaLabel}
        title={title ?? ariaLabel}
      >
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        {options.map((option) => (
          <SelectItem key={option.value} value={option.value} disabled={option.disabled}>
            {option.label}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
}

/** 动作菜单的一项。 */
export interface ActionMenuItem {
  /** React key，同菜单内唯一。 */
  id: string;
  /** 菜单文案。 */
  label: string;
  /** 可选的右侧快捷键/说明文案。 */
  hint?: string;
  /** 可选的左侧图标节点。 */
  icon?: React.ReactNode;
  /** 视觉语义：danger 用红色文字强调破坏性操作。 */
  tone?: "default" | "danger";
  /** 是否禁用该项。 */
  disabled?: boolean;
  /** 是否在菜单中隐藏（不参与渲染）。 */
  hidden?: boolean;
  /** 点击后的动作。 */
  onSelect: () => void;
}

/** 工具栏动作菜单：触发器按钮 + 浮层菜单。 */
export interface ActionMenuProps {
  /** 触发器文案。 */
  label?: React.ReactNode;
  /** 触发器左侧图标。 */
  icon?: React.ReactNode;
  /** 隐藏默认下拉箭头（用于纯 `···` 图标按钮触发器）。 */
  hideChevron?: boolean;
  /** 菜单项列表。 */
  items: readonly ActionMenuItem[];
  /** 无障碍标签。 */
  ariaLabel: string;
  /** 悬停提示。 */
  title?: string;
  /** 是否禁用整体菜单。 */
  disabled?: boolean;
  /** 菜单对齐方向；默认左对齐，靠近右边缘时用 right。 */
  align?: "left" | "right";
  /** 触发器按钮变体。 */
  variant?: ButtonProps["variant"];
  /** 触发器按钮尺寸。 */
  size?: ButtonProps["size"];
  /** 触发器额外类名。 */
  className?: string;
}

export function ActionMenu({
  label,
  icon,
  hideChevron = false,
  items,
  ariaLabel,
  title,
  disabled = false,
  align = "left",
  variant = "ghost",
  size = "sm",
  className,
}: ActionMenuProps) {
  const [open, setOpen] = useState(false);
  const rootRef = useRef<HTMLDivElement>(null);
  const visibleItems = items.filter((item) => !item.hidden);

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (event: MouseEvent) => {
      if (rootRef.current && !rootRef.current.contains(event.target as Node)) {
        setOpen(false);
      }
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") setOpen(false);
    };
    window.addEventListener("mousedown", onPointerDown);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("mousedown", onPointerDown);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [open]);

  if (visibleItems.length === 0) return null;

  return (
    <div className="relative shrink-0" ref={rootRef}>
      <Button
        size={size}
        variant={variant}
        type="button"
        disabled={disabled}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-label={ariaLabel}
        title={title ?? ariaLabel}
        className={[
          variant === "ghost"
            ? "border-line-strong bg-surface font-medium hover:border-[var(--line-hover-strong)] hover:bg-surface-2"
            : "",
          className ?? "",
        ]
          .join(" ")
          .trim()}
        onClick={() => setOpen((value) => !value)}
      >
        {icon}
        {label}
        {hideChevron ? null : <ChevronDown className="size-3" />}
      </Button>
      {open && !disabled ? (
        <div
          role="menu"
          aria-label={ariaLabel}
          className={[
            "absolute top-full z-[80] mt-1 min-w-[176px] rounded-md border border-line-strong bg-surface p-1 shadow-[var(--shadow-pop)]",
            align === "right" ? "right-0" : "left-0",
          ].join(" ")}
        >
          {visibleItems.map((item) => (
            <Button
              key={item.id}
              type="button"
              role="menuitem"
              size="sm"
              variant="ghost"
              disabled={item.disabled}
              className={[
                "h-7 w-full justify-between gap-3 border-0 px-2 text-xs",
                item.tone === "danger" ? "text-danger hover:bg-danger-soft hover:text-danger" : "",
              ]
                .join(" ")
                .trim()}
              onClick={() => {
                setOpen(false);
                item.onSelect();
              }}
            >
              <span className="flex min-w-0 items-center gap-2">
                {item.icon}
                <span className="truncate">{item.label}</span>
              </span>
              {item.hint ? (
                <span className="shrink-0 font-mono text-[11px] opacity-65">{item.hint}</span>
              ) : null}
            </Button>
          ))}
        </div>
      ) : null}
    </div>
  );
}
