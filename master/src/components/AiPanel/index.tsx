//! 右侧 AI 面板外壳：宽度拖拽、收起竖条、全屏页签、上下文来源与工具活动条。
//!
//! 状态全部走 `lib/panel.ts`：默认 420 px、范围 360–720、收起 48 px、
//! 活动条 28 / 160 两档。组件不直接读写 localStorage，也不发任何网络请求。
//!
//! 对外只暴露默认导出、无 props；App 在 `.shell` 内渲染它。
//! 快捷键与标题栏按钮通过 window 自定义事件接入：
//! - `smartlink:ai-panel:toggle`：展开 / 收起；
//! - `smartlink:ai-panel:fullscreen`：进入 / 退出全屏（进入时同时展开）；
//! - `smartlink:ai-context`：把其他页面的选中对象标进上下文条；label 为空串表示清除该来源。
//!
//! B13 边界：面板不提供主题切换、插件、远程目标、日志级别与审计开关；
//! 这些能力属于系统设置页，不在 AI 面板内重复实现。

import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import "./panel.css";
import { IconBrandMark } from "../icons.tsx";
import { ensureAiChatStarted, getAiChatSnapshot, subscribeAiChat } from "../../lib/aiChatStore";
import {
  AI_PANEL_ACTIVITY_HEIGHT_COLLAPSED,
  AI_PANEL_ACTIVITY_HEIGHT_EXPANDED,
  AI_PANEL_DEFAULT_WIDTH,
  loadAiPanelState,
  saveAiPanelState,
} from "../../lib/panel";
import { ActivityStrip } from "./ActivityStrip.tsx";
import {
  ContextChips,
  isAiContextKind,
  type AiContextKind,
  type AttachedContextItem,
} from "./ContextChips.tsx";
import { Dock, type PanelTab } from "./Dock.tsx";
import AiChatEmbedded from "../../pages/ai/chat/index.tsx";
import { AiOverviewPanel } from "../../pages/ai/overview/AiOverviewPanel.tsx";
import { DistillTab } from "../../pages/ai/distill/DistillTab.tsx";
import MemoryPage from "../../pages/ai/memory/index.tsx";

/** 拖拽过程中的锚点；放 ref 里避免 pointermove 闭包读到旧宽度。 */
interface ResizeAnchor {
  /** 按下时的指针横坐标（clientX）。 */
  startX: number;
  /** 按下时的面板宽度，单位 px。 */
  startWidth: number;
  /** 拖拽前的 body 光标，松开时还原。 */
  previousCursor: string;
  /** 拖拽前的 body 文本选择设置，松开时还原。 */
  previousUserSelect: string;
}

/** 面板本体。 */
export default function AiPanel() {
  // 初始值只从持久化状态读一次；之后任何变更都先落盘再更新内存。
  const [state, setState] = useState(loadAiPanelState);
  const [activeTab, setActiveTab] = useState<PanelTab>("chat");
  const [contextItems, setContextItems] = useState<AttachedContextItem[]>([]);

  // 对话仓库快照：这里只取会话标题给上下文条使用。
  const snapshot = useSyncExternalStore(subscribeAiChat, getAiChatSnapshot, getAiChatSnapshot);
  const sessionTitle = snapshot.title || "新会话";

  // 拖拽锚点；null 表示当前没有在拖。
  const resizeAnchor = useRef<ResizeAnchor | null>(null);

  // 首次挂载拉起对话仓库、接外部事件；卸载时全部注销。
  useEffect(() => {
    ensureAiChatStarted();

    const handleToggle = () => {
      setState((prev) => {
        if (prev.open) return saveAiPanelState({ open: false, fullscreen: false });
        return saveAiPanelState({ open: true });
      });
    };

    const handleFullscreen = () => {
      setState((prev) => saveAiPanelState({ fullscreen: !prev.fullscreen, open: true }));
    };

    const handleContext = (event: Event) => {
      const detail = (event as CustomEvent<unknown>).detail;
      if (detail === null || typeof detail !== "object") return;
      const record = detail as Record<string, unknown>;
      // 只接受约定的五类来源与字符串标签，其他 detail 一律忽略。
      if (!isAiContextKind(record.kind) || typeof record.label !== "string") return;
      const kind = record.kind as AiContextKind;
      const label = record.label.trim();
      setContextItems((prev) => {
        // label 为空串是来源页面发出的清除信号：用户取消了多选或列表清空，旧 chip 必须一并消失。
        if (label.length === 0) return prev.filter((existing) => existing.kind !== kind);
        const item: AttachedContextItem = { kind, label, payload: record.payload };
        // 同一来源只保留最新一条，避免过期文件或日志一直挂着。
        return [...prev.filter((existing) => existing.kind !== kind), item];
      });
    };

    window.addEventListener("smartlink:ai-panel:toggle", handleToggle);
    window.addEventListener("smartlink:ai-panel:fullscreen", handleFullscreen);
    window.addEventListener("smartlink:ai-context", handleContext);
    return () => {
      window.removeEventListener("smartlink:ai-panel:toggle", handleToggle);
      window.removeEventListener("smartlink:ai-panel:fullscreen", handleFullscreen);
      window.removeEventListener("smartlink:ai-context", handleContext);
    };
  }, []);

  /** 结束拖拽并还原 body 的临时样式。 */
  const endResize = () => {
    const anchor = resizeAnchor.current;
    if (anchor !== null) {
      document.body.style.cursor = anchor.previousCursor;
      document.body.style.userSelect = anchor.previousUserSelect;
    }
    resizeAnchor.current = null;
  };

  /** 双击标题复位到默认 420 px。 */
  const resetWidth = () => {
    setState(saveAiPanelState({ width: AI_PANEL_DEFAULT_WIDTH }));
  };

  /** 全屏 / 退出全屏；进入时强制展开。 */
  const toggleFullscreen = () => {
    setState((prev) => saveAiPanelState({ fullscreen: !prev.fullscreen, open: true }));
  };

  /** 收起为 48 px 竖条；同时退出全屏，避免下次展开直接盖住工作区。 */
  const collapse = () => {
    setState(saveAiPanelState({ open: false, fullscreen: false }));
  };

  /** 活动条在 28 / 160 两档之间切换。 */
  const toggleActivity = () => {
    setState((prev) =>
      saveAiPanelState({
        activityHeight:
          prev.activityHeight === AI_PANEL_ACTIVITY_HEIGHT_COLLAPSED
            ? AI_PANEL_ACTIVITY_HEIGHT_EXPANDED
            : AI_PANEL_ACTIVITY_HEIGHT_COLLAPSED,
      }),
    );
  };

  /** 移除一个上下文来源；会话来源不会出现在列表里，因此无需特判。 */
  const removeContext = (kind: AiContextKind) => {
    setContextItems((prev) => prev.filter((item) => item.kind !== kind));
  };

  // 收起态：只保留 48 px 竖条，点击整条展开。
  if (!state.open) {
    return (
      <aside className="ai-panel ai-panel-collapsed" aria-label="智能助手（已收起）">
        <button
          type="button"
          className="ai-collapsed-btn"
          aria-label="展开智能助手"
          title="展开智能助手"
          onClick={() => setState(saveAiPanelState({ open: true }))}
        >
          <IconBrandMark style={{ width: 14, height: 14, borderRadius: 4 }} />
          <span className="ai-collapsed-text">智能助手</span>
        </button>
      </aside>
    );
  }

  // 非全屏只显示对话；全屏按页签切换。
  const effectiveTab: PanelTab = state.fullscreen ? activeTab : "chat";
  let tabContent;
  if (effectiveTab === "overview") {
    tabContent = <AiOverviewPanel />;
  } else if (effectiveTab === "distill") {
    tabContent = <DistillTab />;
  } else if (effectiveTab === "memory") {
    tabContent = <MemoryPage />;
  } else {
    tabContent = <AiChatEmbedded attachedContext={contextItems} />;
  }

  return (
    <aside
      className={state.fullscreen ? "ai-panel ai-panel-fullscreen" : "ai-panel"}
      style={state.fullscreen ? undefined : { width: state.width }}
      aria-label="智能助手"
    >
      {/* 全屏态占满工作区，不再提供宽度拖拽。 */}
      {state.fullscreen ? null : (
        <div
          className="ai-panel-resizer"
          role="separator"
          aria-orientation="vertical"
          aria-label="拖动调整智能助手宽度"
          onPointerDown={(event) => {
            event.preventDefault();
            resizeAnchor.current = {
              startX: event.clientX,
              startWidth: state.width,
              previousCursor: document.body.style.cursor,
              previousUserSelect: document.body.style.userSelect,
            };
            event.currentTarget.setPointerCapture(event.pointerId);
            document.body.style.cursor = "col-resize";
            document.body.style.userSelect = "none";
          }}
          onPointerMove={(event) => {
            const anchor = resizeAnchor.current;
            if (anchor === null) return;
            // 面板在右侧：指针向左移动（clientX 变小）应加宽。
            const nextWidth = anchor.startWidth + (anchor.startX - event.clientX);
            setState(saveAiPanelState({ width: nextWidth }));
          }}
          onPointerUp={endResize}
          onPointerCancel={endResize}
        />
      )}

      <Dock
        fullscreen={state.fullscreen}
        activeTab={activeTab}
        onFullscreen={toggleFullscreen}
        onCollapse={collapse}
        onResetWidth={resetWidth}
        onTabChange={setActiveTab}
      />

      <div className="ai-panel-body">
        <ContextChips sessionLabel={sessionTitle} items={contextItems} onRemove={removeContext} />
        {tabContent}
      </div>

      <ActivityStrip height={state.activityHeight} onToggle={toggleActivity} />
    </aside>
  );
}
