// 工作台一级标签条：每个已打开会话一个标签；列表与标签条同屏，不再单列「会话列表」项。
// 纯展示：选中 / 关闭 / 全屏全部回调给 Workbench，自身不取数、不轮询。
import { Maximize2, Minimize2, X } from "lucide-react";
import { Button } from "../ui/button";
import type { RemoteSessionState } from "../../lib/remoteApi";
import { protocolLabel, SESSION_STATE_TEXT, type WorkbenchProtocol } from "../../lib/workbenchTabs";

/** 一个一级标签。 */
export interface WorkbenchTab {
  /** 稳定键：会话用 `s-<sessionId>`，供解析回会话 id */
  key: string;
  /** 显示名 */
  label: string;
  /** 协议角标 */
  protocol: WorkbenchProtocol;
  /** 会话状态 */
  state: RemoteSessionState;
  /** 是否带关闭按钮 */
  closable: boolean;
}

interface SessionToolbarProps {
  tabs: WorkbenchTab[];
  /** 当前选中的标签键 */
  selectedKey: string;
  onSelect: (key: string) => void;
  onClose: (key: string) => void;
  fullscreen: boolean;
  onToggleFullscreen: () => void;
}

/** 一级标签条 + 右侧全屏开关。 */
export function SessionToolbar({
  tabs,
  selectedKey,
  onSelect,
  onClose,
  fullscreen,
  onToggleFullscreen,
}: SessionToolbarProps) {
  return (
    <div className="workbench-tabs" role="tablist" aria-label="工作台标签">
      {tabs.map((tab) => {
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
              className="workbench-tab-main"
              title={tab.label}
              onClick={() => onSelect(tab.key)}
            >
              <span className={`workbench-badge is-${tab.protocol}`}>{protocolLabel(tab.protocol)}</span>
              <span className="workbench-tab-name">{tab.label}</span>
              <span className={`workbench-tab-state is-${tab.state}`}>{SESSION_STATE_TEXT[tab.state]}</span>
            </Button>
            {tab.closable ? (
              <Button
                type="button"
                size="icon-sm"
                variant="ghost"
                className="workbench-tab-close"
                aria-label={`关闭 ${tab.label}`}
                title="关闭会话"
                onClick={() => onClose(tab.key)}
              >
                <X className="size-3.5" />
              </Button>
            ) : null}
          </div>
        );
      })}
      <div className="workbench-tabs-tail">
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
