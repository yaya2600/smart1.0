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
  const list = event.currentTarget.closest(".workbench-tabs-list");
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
    <div className="workbench-tabs">
      {onBackToList && !fullscreen ? (
        <Button
          type="button"
          size="sm"
          variant="ghost"
          className="workbench-back-btn"
          title="返回会话列表（保留已打开标签）"
          aria-label="返回会话列表"
          onClick={onBackToList}
        >
          <ArrowLeft className="size-3.5" />
          <span className="workbench-back-label">列表</span>
        </Button>
      ) : null}
      <div
        className="workbench-tabs-list"
        role="tablist"
        aria-label="工作台标签（Ctrl+Tab 切换，Alt+1 到 9 直达）"
      >
        {tabs.map((tab, index) => {
          const selected = tab.key === selectedKey;
          return (
            <div
              key={tab.key}
              className={selected ? "workbench-tab is-selected" : "workbench-tab"}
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
                className="workbench-tab-main"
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
                <span className="workbench-tab-name">{tab.label}</span>
              </Button>
              {tab.closable ? (
                <Button
                  type="button"
                  size="icon-sm"
                  variant="ghost"
                  className="workbench-tab-close"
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
      <div className="workbench-tabs-tail">
        {subTabs.length > 0 && onSubTabChange ? (
          <div className="workbench-subtabs-inline" role="tablist" aria-label="会话视图">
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
                  className="workbench-subtab-pill"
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
