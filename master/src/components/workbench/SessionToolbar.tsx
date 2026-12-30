// 工作台单行顶栏：列表返回 + 一级会话标签 + 右侧内联二级视图切换 + 全屏开关。
// 纯展示：选中 / 关闭 / 返回 / 切视图 / 全屏全部回调给 Workbench，自身不取数、不轮询。
import type { KeyboardEvent as ReactKeyboardEvent } from "react";
import { ArrowLeft, Maximize2, Minimize2, X } from "lucide-react";
import { Button } from "../ui/button";
import type { RemoteSessionState } from "../../lib/remoteApi";
import {
  protocolLabel,
  type SubTabDef,
  type SubTabId,
  type WorkbenchProtocol,
} from "../../lib/workbenchTabs";

import { TabButton } from "../ui/tab";
import { Badge } from "../ui/badge";
import { cn } from "../../lib/utils";
/** 一个一级标签。 */
export interface WorkbenchTab {
  /** 稳定键：会话用 `s-<sessionId>`，供解析回会话 id */
  key: string;
  /** 显示名（只放主机地址，保证标签等宽等基线） */
  label: string;
  /** 悬停提示：带端口与状态，标签条本身不显示这些字 */
  hint: string;
  /** 协议角标 */
  protocol: WorkbenchProtocol;
  /** 会话状态 */
  state: RemoteSessionState;
  /** 是否带关闭按钮 */
  closable: boolean;
}

/** 顶栏内联二级视图的紧凑标签，省掉重复的「管理」二字。 */
function compactSubTabLabel(label: string): string {
  return label.endsWith("管理") ? label.slice(0, -2) : label;
}

interface SessionToolbarProps {
  tabs: WorkbenchTab[];
  /** 当前选中的标签键 */
  selectedKey: string;
  onSelect: (key: string) => void;
  onClose: (key: string) => void;
  /** 暂隐工作台回到会话列表（保留已打开标签） */
  onBackToList?: () => void;
  /** 二级视图切换项；为空时不渲染（例如 RDP 画面占满） */
  subTabs?: SubTabDef[];
  /** 当前二级视图 */
  subTab?: SubTabId | null;
  onSubTabChange?: (id: SubTabId) => void;
  fullscreen: boolean;
  onToggleFullscreen: () => void;
}

/** 标签条内左右方向键 / Home / End 移动选中项并同步焦点。 */
function moveTabFocus(
  event: ReactKeyboardEvent<HTMLButtonElement>,
  index: number,
  tabs: WorkbenchTab[],
  onSelect: (key: string) => void,
): void {
  let nextIndex: number;
  switch (event.key) {
    case "ArrowRight":
      nextIndex = (index + 1) % tabs.length;
      break;
    case "ArrowLeft":
      nextIndex = (index - 1 + tabs.length) % tabs.length;
      break;
    case "Home":
      nextIndex = 0;
      break;
    case "End":
      nextIndex = tabs.length - 1;
      break;
    default:
      return;
  }
  event.preventDefault();
  event.stopPropagation();
  const next = tabs[nextIndex];
  if (!next) return;
  onSelect(next.key);
  const list = event.currentTarget.closest('[role="tablist"]');
  const buttons = list
    ? Array.from(list.querySelectorAll<HTMLButtonElement>('[role="tab"]'))
    : [];
  buttons[nextIndex]?.focus();
}

/** 单行工作台顶栏：左侧返回 + 一级标签，右侧内联二级视图切换 + 全屏开关。 */
export function SessionToolbar({
  tabs,
  selectedKey,
  onSelect,
  onClose,
  onBackToList,
  subTabs = [],
  subTab = null,
  onSubTabChange,
  fullscreen,
  onToggleFullscreen,
}: SessionToolbarProps) {
  return (
    <div className="flex-none flex items-center gap-1.5 h-9 px-1.5 border-b border-line bg-surface-2 max-[820px]:gap-1 max-[820px]:px-1">
      {onBackToList && !fullscreen ? (
        <Button
          type="button"
          size="sm"
          variant="ghost"
          className="flex-none h-[26px] gap-1 text-xs text-text-2 max-[820px]:w-[26px] max-[820px]:p-0 max-[820px]:justify-center"
          title="返回会话列表（保留已打开标签）"
          aria-label="返回会话列表"
          onClick={onBackToList}
        >
          <ArrowLeft className="size-3.5" />
          <span className="max-[820px]:hidden">列表</span>
        </Button>
      ) : null}
      <div
        className="flex-1 min-w-0 h-full flex items-stretch gap-0.5 overflow-x-auto overflow-y-hidden overscroll-x-contain snap-x snap-proximity [scrollbar-width:none] [&::-webkit-scrollbar]:hidden"
        role="tablist"
        aria-label="工作台标签（Ctrl+Tab 切换，Alt+1 到 9 直达）"
      >
        {tabs.map((tab, index) => {
          const selected = tab.key === selectedKey;
          return (
            <div
              key={tab.key}
              className="relative flex-none flex items-stretch min-w-0 snap-start"
              role="presentation"
            >
              <Button
                type="button"
                variant="ghost"
                role="tab"
                aria-selected={selected}
                aria-keyshortcuts={`Alt+${index + 1}`}
                tabIndex={selected ? 0 : -1}
                data-workbench-tab={tab.key}
                className={cn(
                  "h-full min-w-0 gap-1.5 py-0 pr-[26px] pl-2 border-0 rounded-none bg-transparent text-text-2 text-xs font-normal leading-none shadow-[inset_0_-2px_0_transparent]",
                  selected
                    ? "bg-surface text-text font-medium shadow-[inset_0_-2px_0_var(--accent)] hover:bg-surface hover:text-text"
                    : "hover:bg-surface/60 hover:text-text",
                  "max-[820px]:gap-1 max-[820px]:pl-1.5 max-[620px]:pl-2",
                )}
                title={`${tab.hint} · Alt+${index + 1} 切换`}
                onClick={() => onSelect(tab.key)}
                onKeyDown={(event) => moveTabFocus(event, index, tabs, onSelect)}
              >
                <Badge
                  tone={tab.protocol === "ssh" ? "info" : tab.protocol === "rdp" ? "warning" : "success"}
                  className="max-[620px]:hidden"
                >
                  {protocolLabel(tab.protocol)}
                </Badge>
                <span className="flex-none h-[18px] leading-[18px] max-w-[150px] overflow-hidden text-ellipsis whitespace-nowrap text-xs max-[820px]:max-w-24 max-[620px]:max-w-28">{tab.label}</span>
              </Button>
              {tab.closable ? (
                <Button
                  type="button"
                  size="icon-sm"
                  variant="ghost"
                  className="absolute top-1/2 right-0.5 -translate-y-1/2"
                  aria-label={`关闭 ${tab.label}`}
                  aria-keyshortcuts="Ctrl+W"
                  title="关闭会话（Ctrl+W 关闭当前）"
                  onClick={() => onClose(tab.key)}
                >
                  <X className="size-3.5" />
                </Button>
              ) : null}
            </div>
          );
        })}
      </div>
      <div className="flex-none flex items-center gap-1.5 ml-auto pl-1.5 max-[820px]:gap-1 max-[820px]:pl-0.5">
        {subTabs.length > 0 && onSubTabChange ? (
          <div className="inline-flex items-center gap-0.5 p-0.5 rounded-[7px] bg-surface-3" role="tablist" aria-label="会话视图">
            {subTabs.map((tab) => {
              const disabled = tab.disabledReason !== undefined;
              const active = tab.id === subTab;
              return (
                <TabButton
                  key={tab.id}
                  role="tab"
                  aria-selected={active}
                  aria-label={tab.label}
                  disabled={disabled}
                  title={tab.disabledReason ?? tab.label}
                  active={active}
                  className={cn("h-6 font-medium max-[820px]:px-1.5", active && "text-text font-semibold")}
                  onClick={() => onSubTabChange(tab.id)}
                >
                  {compactSubTabLabel(tab.label)}
                </TabButton>
              );
            })}
          </div>
        ) : null}
        <Button
          type="button"
          size="icon-sm"
          variant="ghost"
          aria-label={fullscreen ? "退出全屏" : "全屏"}
          title={fullscreen ? "退出全屏（Ctrl+Shift+F）" : "全屏（Ctrl+Shift+F）"}
          onClick={onToggleFullscreen}
        >
          {fullscreen ? <Minimize2 className="size-4" /> : <Maximize2 className="size-4" />}
        </Button>
      </div>
    </div>
  );
}
