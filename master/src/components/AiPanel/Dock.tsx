//! 面板顶栏：将原「智能助手顶栏」与「对话工具条」合并为单行；全屏时下方追加三页签。
//!
//! 合并后单行从左到右：
//! - 对话页签：会话列表按钮(☰) + 会话标题（双击复位 240 px） + 新会话(+) / 同步(↻) / 宽度切换 / 模型设置 / 全屏 / 收起；
//! - 概览/记忆页签：品牌图标 +「智能助手」+ 宽度切换 / 模型设置 / 全屏 / 收起。

import {
  IconBrandMark,
  IconMenu,
  IconPlus,
  IconRefresh,
  IconSliders,
  IconWinMax,
  IconWinMin,
} from "../icons.tsx";
import { Button } from "../ui/button";

/** 面板页签；顺序即渲染顺序。 */
export type PanelTab = "chat" | "overview" | "memory";

/** 页签展示文案；放在一处避免 Dock 与调用方各写一份。 */
export const PANEL_TABS: { id: PanelTab; label: string }[] = [
  { id: "chat", label: "对话" },
  { id: "overview", label: "概览" },
  { id: "memory", label: "长期记忆" },
];

/** 顶栏入参。 */
export interface DockProps {
  /** 是否全屏；全屏才显示页签。 */
  fullscreen: boolean;
  /** 当前面板宽度（px），用于在 240 / 380 两档间切换提示。 */
  width: number;
  /** 当前页签。 */
  activeTab: PanelTab;
  /** 是否在对话页签（单行内展示会话列表、标题、同步与新会话动作）。 */
  showChatActions: boolean;
  /** 当前对话标题；对话页签下优先展示。 */
  chatTitle: string;
  /** AI 状态刷新是否在途。 */
  statusLoading: boolean;
  /** 打开会话列表抽屉。 */
  onOpenSidebar: () => void;
  /** 同步 AI 状态。 */
  onRefresh: () => void;
  /** 新建会话。 */
  onNewConversation: () => void;
  /** 在 240 px 窄栏与 380 px 舒适档之间切换。 */
  onToggleWidthPreset: () => void;
  /** 切换全屏。 */
  onFullscreen: () => void;
  /** 收起面板。 */
  onCollapse: () => void;
  /** 双击标题复位宽度。 */
  onResetWidth: () => void;
  /** 切换页签。 */
  onTabChange: (tab: PanelTab) => void;
}

/** 请求主线程打开设置页的模型服务页签。
 *
 * 使用 window 自定义事件而不是路由跳转：面板不持有路由上下文，
 * App 层负责在非设置页时导航过去，设置页自己负责切到 detail.tab 指定的页签。
 */
function openModelSettings() {
  window.dispatchEvent(new CustomEvent("smartlink:settings:open", { detail: { tab: "model" } }));
}

/** 面板单行顶栏。 */
export function Dock(props: DockProps) {
  const displayTitle = props.showChatActions ? props.chatTitle || "智能助手" : "智能助手";

  return (
    <>
      <div className="ai-panel-dock">
        {props.showChatActions ? (
          <Button
            variant="ghost"
            size="icon-sm"
            type="button"
            className="size-6 shrink-0"
            onClick={props.onOpenSidebar}
            aria-label="打开会话列表"
            title="会话列表"
          >
            <IconMenu className="i-14" />
          </Button>
        ) : (
          <IconBrandMark style={{ width: 14, height: 14, borderRadius: 4, flexShrink: 0 }} />
        )}

        <div
          className="ai-panel-dock-title"
          onDoubleClick={props.onResetWidth}
          title={`${displayTitle}（双击复位为 240 px）`}
        >
          <span className="truncate">{displayTitle}</span>
        </div>

        <div className="ai-panel-dock-actions">
          {props.showChatActions ? (
            <>
              <Button
                variant="primary"
                size="icon-sm"
                type="button"
                className="size-6"
                onClick={props.onNewConversation}
                aria-label="新会话"
                title="新会话"
              >
                <IconPlus className="i-12" />
              </Button>
              <Button
                variant="ghost"
                size="icon-sm"
                type="button"
                className="size-6"
                onClick={props.onRefresh}
                disabled={props.statusLoading}
                aria-label="同步状态"
                title={props.statusLoading ? "读取中…" : "同步状态"}
              >
                <IconRefresh className="i-12" />
              </Button>
            </>
          ) : null}
          {props.fullscreen ? null : (
            <Button
              variant="ghost"
              size="sm"
              type="button"
              className="h-6 px-1 font-mono text-[10px] text-text-3"
              onClick={props.onToggleWidthPreset}
              aria-label={props.width < 310 ? "切换到 380px 舒适宽度" : "恢复 240px 紧凑宽度"}
              title={props.width < 310 ? "加宽到 380 px" : "恢复 240 px 窄栏"}
            >
              {props.width < 310 ? "380" : "240"}
            </Button>
          )}
          <Button
            variant="ghost"
            size="icon-sm"
            type="button"
            className="size-6"
            onClick={openModelSettings}
            aria-label="模型设置"
            title="模型设置"
          >
            <IconSliders className="i-12" />
          </Button>
          <Button
            variant="ghost"
            size="icon-sm"
            type="button"
            className="size-6"
            onClick={props.onFullscreen}
            aria-label={props.fullscreen ? "退出全屏" : "全屏显示"}
            title={props.fullscreen ? "退出全屏" : "全屏显示"}
          >
            <IconWinMax className="i-12" />
          </Button>
          <Button
            variant="ghost"
            size="icon-sm"
            type="button"
            className="size-6"
            onClick={props.onCollapse}
            aria-label="收起面板"
            title="收起面板"
          >
            <IconWinMin className="i-12" />
          </Button>
        </div>
      </div>

      {props.fullscreen ? (
        <div className="ai-panel-tabs" role="tablist" aria-label="智能助手页签">
          {PANEL_TABS.map((tab) => (
            <button
              key={tab.id}
              type="button"
              role="tab"
              aria-selected={props.activeTab === tab.id}
              className={props.activeTab === tab.id ? "ai-panel-tab is-active" : "ai-panel-tab"}
              onClick={() => props.onTabChange(tab.id)}
            >
              {tab.label}
            </button>
          ))}
        </div>
      ) : null}
    </>
  );
}
