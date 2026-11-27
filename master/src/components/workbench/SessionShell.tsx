// 统一工作台外壳：一级标签条（36px）+ 二级标签条（按协议，可为空）+ 内容区 + 状态条（24px）。
// 只负责布局与标签点击，会话数据与选中态全部由 Workbench 传入，壳本身不持有状态。
import type { ReactNode } from "react";
import { Button } from "../ui/button";
import { SessionToolbar, type WorkbenchTab } from "./SessionToolbar";
import { SessionStatusBar, type WorkbenchStatus } from "./SessionStatusBar";
import type { SubTabDef, SubTabId } from "../../lib/workbenchTabs";

interface SessionShellProps {
  /** 一级标签 */
  tabs: WorkbenchTab[];
  /** 当前一级标签键 */
  selectedKey: string;
  onSelectTab: (key: string) => void;
  onCloseTab: (key: string) => void;
  fullscreen: boolean;
  onToggleFullscreen: () => void;
  /** 二级标签；空数组表示该协议没有二级标签（RDP 画面占满） */
  subTabs: SubTabDef[];
  /** 当前二级标签；没有二级标签时为 null */
  subTab: SubTabId | null;
  onSubTabChange: (id: SubTabId) => void;
  /** 底部状态条 */
  status: WorkbenchStatus;
  /** 内容区 */
  children: ReactNode;
}

/** 统一工作台外壳。 */
export function SessionShell({
  tabs,
  selectedKey,
  onSelectTab,
  onCloseTab,
  fullscreen,
  onToggleFullscreen,
  subTabs,
  subTab,
  onSubTabChange,
  status,
  children,
}: SessionShellProps) {
  return (
    <div className="workbench">
      <SessionToolbar
        tabs={tabs}
        selectedKey={selectedKey}
        onSelect={onSelectTab}
        onClose={onCloseTab}
        fullscreen={fullscreen}
        onToggleFullscreen={onToggleFullscreen}
      />
      {subTabs.length > 0 ? (
        <div className="workbench-subtabs" role="tablist" aria-label="会话视图">
          {subTabs.map((tab) => {
            const disabled = tab.disabledReason !== undefined;
            return (
              <Button
                key={tab.id}
                type="button"
                size="sm"
                variant={tab.id === subTab ? "soft" : "ghost"}
                className={tab.id === subTab ? "workbench-subtab is-active" : "workbench-subtab"}
                role="tab"
                aria-selected={tab.id === subTab}
                disabled={disabled}
                title={tab.disabledReason}
                onClick={() => onSubTabChange(tab.id)}
              >
                {tab.label}
              </Button>
            );
          })}
        </div>
      ) : null}
      <div className="workbench-body">{children}</div>
      <SessionStatusBar {...status} />
    </div>
  );
}
