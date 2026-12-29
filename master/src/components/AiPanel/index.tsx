//! 右侧 AI 面板外壳：宽度拖拽、全屏页签、上下文采集与工具活动条。
//!
//! 状态全部走 `lib/panel.ts`：默认 240 px、范围 200–720、活动条 28 / 160 两档。
//! 组件不直接读写 localStorage，也不发任何网络请求。
//!
//! 开合由外壳控制：`open === false` 时 App 卸载本组件，不再渲染 48 px 竖条。
//! 标题栏按钮与快捷键由外壳 `App` 直接调 `toggleAi`；面板只监听：
//! - `smartlink:ai-panel:fullscreen`：进入 / 退出全屏（进入时同时展开）；
//! - `smartlink:ai-context`：把其他页面的选中对象标进上下文条；label 为空串表示清除该来源。
//!
//! B13 边界：面板不提供主题切换、插件、远程目标、日志级别与审计开关；
//! 这些能力属于系统设置页，不在 AI 面板内重复实现。

import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import {
  ensureAiChatStarted,
  getAiChatSnapshot,
  refreshAiStatus,
  startNewAiConversation,
  subscribeAiChat,
} from "../../lib/aiChatStore";
import {
  AI_PANEL_ACTIVITY_HEIGHT_COLLAPSED,
  AI_PANEL_ACTIVITY_HEIGHT_EXPANDED,
  AI_PANEL_DEFAULT_WIDTH,
  loadAiPanelState,
  saveAiPanelState,
} from "../../lib/panel";
import {
  focusToAttachedContext,
  getWorkbenchFocus,
  subscribeWorkbenchFocus,
  workbenchFocusKey,
} from "../../lib/workbenchFocusStore";
import { ActivityStrip } from "./ActivityStrip.tsx";
import { isAiContextKind, type AiContextKind, type AttachedContextItem } from "./context.ts";
import { Dock, type PanelTab } from "./Dock.tsx";
import { cn } from "../../lib/utils";
import AiChatEmbedded from "../../pages/ai/chat/index.tsx";
import { AiOverviewPanel } from "../../pages/ai/AiOverviewPanel.tsx";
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

/** 面板本体；开合受控于外壳，收起即由外壳卸载。 */
export default function AiPanel({ open, onCollapse }: { open: boolean; onCollapse: () => void }) {
  // 初始值只从持久化状态读一次；之后任何变更都先落盘再更新内存。
  const [state, setState] = useState(loadAiPanelState);
  const [chatSidebarOpen, setChatSidebarOpen] = useState(false);
  const [contextItems, setContextItems] = useState<AttachedContextItem[]>([]);
  // 订阅对话标题与刷新状态，供合并后的单行 Dock 直接展示。
  const chatSnapshot = useSyncExternalStore(subscribeAiChat, getAiChatSnapshot, getAiChatSnapshot);
  // 订阅工作台当前焦点（WP-2.1）；用户手动叉掉当前焦点时按焦点键临时隐藏，切新焦点后自动恢复。
  const workbenchFocus = useSyncExternalStore(
    subscribeWorkbenchFocus,
    getWorkbenchFocus,
    getWorkbenchFocus,
  );
  const focusKey = workbenchFocusKey(workbenchFocus);
  const [dismissedFocusKey, setDismissedFocusKey] = useState<string | null>(null);
  const focusKeyRef = useRef(focusKey);
  focusKeyRef.current = focusKey;

  // 拖拽锚点；null 表示当前没有在拖。
  const resizeAnchor = useRef<ResizeAnchor | null>(null);

  // 首次挂载拉起对话仓库、接外部事件；卸载时全部注销。
  useEffect(() => {
    ensureAiChatStarted();

    const handleFullscreen = () => {
      setState((prev) => saveAiPanelState({ fullscreen: !prev.fullscreen, open: true }));
    };

    const handleContext = (event: Event) => {
      const detail = (event as CustomEvent<unknown>).detail;
      if (detail === null || typeof detail !== "object") return;
      const record = detail as Record<string, unknown>;
      // 只接受约定的五类来源与字符串标签，其他 detail 一律忽略。
      if (!isAiContextKind(record.kind) || typeof record.label !== "string") return;
      // 日志文件名不再作为上下文：它没有路径也没有内容，AI 侧也没有直接读日志文件的工具，
      // 挂在输入框上方只会让用户误以为模型已经读过该日志；日志页同时已停止上报。
      if (record.kind === "log") return;
      const kind = record.kind as AiContextKind;
      const label = record.label.trim();
      // 用户手动叉掉 session / remote chip 时，同步记住当前焦点键避免立刻又冒出来。
      if (label.length === 0 && (kind === "session" || kind === "remote")) {
        setDismissedFocusKey(focusKeyRef.current);
      }
      setContextItems((prev) => {
        // label 为空串是来源页面发出的清除信号：用户取消了多选或列表清空，旧 chip 必须一并消失。
        if (label.length === 0) return prev.filter((existing) => existing.kind !== kind);
        const item: AttachedContextItem = { kind, label, payload: record.payload };
        // 同一来源只保留最新一条，避免过期文件或日志一直挂着。
        return [...prev.filter((existing) => existing.kind !== kind), item];
      });
    };

    window.addEventListener("smartlink:ai-panel:fullscreen", handleFullscreen);
    window.addEventListener("smartlink:ai-context", handleContext);
    return () => {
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

  /** 双击标题复位到默认 240 px。 */
  const resetWidth = () => {
    setState(saveAiPanelState({ width: AI_PANEL_DEFAULT_WIDTH }));
  };

  /** 全屏 / 退出全屏；进入时强制展开。 */
  const toggleFullscreen = () => {
    setState((prev) => saveAiPanelState({ fullscreen: !prev.fullscreen, open: true }));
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

  // 把工作台实时焦点与手动选中文件合并；切到新焦点后自动取代旧 session/remote chip。
  const mergedContextItems = useMemo(() => {
    const focusChip = dismissedFocusKey === focusKey ? null : focusToAttachedContext(workbenchFocus);
    const nonFocus = contextItems.filter((item) => item.kind !== "session" && item.kind !== "remote");
    return focusChip ? [focusChip, ...nonFocus] : contextItems;
  }, [contextItems, dismissedFocusKey, focusKey, workbenchFocus]);

  // 非全屏只显示对话；全屏按页签切换。
  const effectiveTab: PanelTab = state.fullscreen ? state.activeTab : "chat";
  const setActiveTab = (tab: PanelTab) => {
    setState(saveAiPanelState({ activeTab: tab }));
  };
  let tabContent;
  if (effectiveTab === "overview") {
    tabContent = <AiOverviewPanel />;
  } else if (effectiveTab === "memory") {
    tabContent = <MemoryPage />;
  } else {
    tabContent = (
      <AiChatEmbedded
        attachedContext={mergedContextItems}
        sidebarOpen={chatSidebarOpen}
        onSidebarOpenChange={setChatSidebarOpen}
      />
    );
  }

  // 收起时用 display:none 隐藏而不卸载（WP-2.2）：保留草稿、滚动位置与已展开的工具轨迹。
  const panelStyle = !open
    ? { display: "none" as const }
    : state.fullscreen
      ? undefined
      : { width: state.width };

  return (
    <aside
      className={cn(
        "relative flex-none min-w-0 min-h-0 flex flex-col bg-surface border-l border-line",
        state.fullscreen &&
          open &&
          "fixed top-[var(--titlebar-h)] bottom-[var(--statusbar-h)] left-0 right-0 z-[65] bg-background border-l-0 shadow-[var(--shadow-pop)]",
      )}
      style={panelStyle}
      aria-hidden={!open}
      aria-label="智能助手"
    >
      {/* 全屏态占满工作区，不再提供宽度拖拽。 */}
      {state.fullscreen ? null : (
        <div
          className="absolute top-0 bottom-0 -left-[3px] z-[3] w-1.5 cursor-col-resize touch-none after:content-[''] after:absolute after:inset-y-0 after:left-[2px] after:w-0.5 after:bg-transparent after:transition-colors hover:after:bg-accent-line active:after:bg-accent-line"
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
        activeTab={state.activeTab}
        showChatActions={effectiveTab === "chat"}
        chatTitle={chatSnapshot.title}
        statusLoading={chatSnapshot.statusLoading}
        onOpenSidebar={() => setChatSidebarOpen(true)}
        onRefresh={() => void refreshAiStatus()}
        onNewConversation={startNewAiConversation}
        onFullscreen={toggleFullscreen}
        onCollapse={onCollapse}
        onResetWidth={resetWidth}
        onTabChange={setActiveTab}
      />

      <div className="flex-1 min-w-0 min-h-0 flex flex-col overflow-hidden">{tabContent}</div>

      <ActivityStrip height={state.activityHeight} onToggle={toggleActivity} />
    </aside>
  );
}
