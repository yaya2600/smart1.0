// 统一工作台外壳：单行顶栏（36px，合并列表返回 + 一级标签 + 二级视图切换 + 全屏）+ 内容区 + 状态条（26px）。
// 只负责布局与标签点击，会话数据与选中态全部由 Workbench 传入，壳本身不持有状态。
import type { ReactNode } from "react";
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
  /** 返回会话列表（暂隐工作台，保留已打开标签） */
  onBackToList?: () => void;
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
  onBackToList,
  fullscreen,
  onToggleFullscreen,
  subTabs,
  subTab,
  onSubTabChange,
  status,
  children,
}: SessionShellProps) {
  return (
    <div className="flex-1 min-w-0 min-h-0 flex flex-col bg-surface">
      <SessionToolbar
        tabs={tabs}
        selectedKey={selectedKey}
        onSelect={onSelectTab}
        onClose={onCloseTab}
        onBackToList={onBackToList}
        subTabs={subTabs}
        subTab={subTab}
        onSubTabChange={onSubTabChange}
        fullscreen={fullscreen}
        onToggleFullscreen={onToggleFullscreen}
      />
      <div className="flex-1 min-h-0 flex [&>*]:flex-1 [&>*]:min-w-0" data-slot="workbench-body">
        {children}
      </div>
      <SessionStatusBar {...status} />
    </div>
  );
}
