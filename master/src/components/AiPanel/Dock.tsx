//! 面板顶栏：标题、模型设置入口、全屏与收起；全屏时下方追加三页签。
//!
//! B12 命名统一：面板标题「智能助手」、齿轮入口「模型设置」。
//! 页签固定三项：对话 / 概览 / 长期记忆。
//! 双击标题复位宽度，等价于回到默认 240 px。

import { IconBrandMark, IconSliders, IconWinMax, IconWinMin } from "../icons.tsx";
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

/** 面板顶栏。 */
export function Dock(props: DockProps) {
  return (
    <>
      <div className="ai-panel-dock">
        <div className="ai-panel-dock-title" onDoubleClick={props.onResetWidth} title="双击复位为 240 px">
          <IconBrandMark style={{ width: 14, height: 14, borderRadius: 4 }} />
          <span>智能助手</span>
        </div>

        <div className="ai-panel-dock-actions">
          {props.fullscreen ? null : (
            <Button
              variant="ghost"
              size="sm"
              type="button"
              className="h-6 px-1.5 font-mono text-[10px] text-text-3"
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
            onClick={openModelSettings}
            aria-label="模型设置"
            title="模型设置"
          >
            <IconSliders className="i-14" />
          </Button>
          <Button
            variant="ghost"
            size="icon-sm"
            type="button"
            onClick={props.onFullscreen}
            aria-label={props.fullscreen ? "退出全屏" : "全屏显示"}
            title={props.fullscreen ? "退出全屏" : "全屏显示"}
          >
            <IconWinMax className="i-14" />
          </Button>
          <Button
            variant="ghost"
            size="icon-sm"
            type="button"
            onClick={props.onCollapse}
            aria-label="收起面板"
            title="收起面板"
          >
            <IconWinMin className="i-14" />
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
