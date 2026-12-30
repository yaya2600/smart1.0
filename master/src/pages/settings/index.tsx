// 系统设置页：七个页签统一挂在同一个面板里。
//
// 页签拆分口径（v3）：监听管理 / 载荷生成 / 模型服务 / 技能工具 / MCP 服务 / 界面设置 / 关于诊断。
// 监听与载荷从原侧栏一级入口并入设置，降低主导航层级；每个页签自己负责取数与错误提示，
// 本文件只做选中态与挂载，不重复取数。页面里没有 fetch / XHR / WebSocket，数据只走 Tauri command。
import { useEffect, useState } from "react";
import { useLocation } from "react-router-dom";
import { Button } from "../../components/ui/button";
import { PanelHeader, PanelTitle, PanelTitleGroup } from "../../components/ui/panel-header";
import { cn } from "../../lib/utils";
import {
  IconCode,
  IconDownload,
  IconGraph,
  IconInfo,
  IconRadar,
  IconShield,
  IconSliders,
} from "../../components/icons";
import { Listeners } from "../Listeners";
import { Payloads } from "../Payloads";
import { AboutTab } from "./AboutTab";
import { InterfaceTab } from "./InterfaceTab";
import { McpTab } from "./McpTab";
import { ModelTab } from "./ModelTab";
import { SkillsTab } from "./SkillsTab";

/** 页签键；顺序即界面顺序。 */
type SettingsTabKey = "listeners" | "payloads" | "model" | "skills" | "mcp" | "interface" | "about";

/** 页签定义：文案固定，顺序固定。 */
const TABS: { key: SettingsTabKey; label: string }[] = [
  { key: "listeners", label: "监听管理" },
  { key: "payloads", label: "载荷生成" },
  { key: "model", label: "模型服务" },
  { key: "skills", label: "技能工具" },
  { key: "mcp", label: "MCP 服务" },
  { key: "interface", label: "界面设置" },
  { key: "about", label: "关于诊断" },
];

/** 判断字符串是否为合法页签键；window 事件内容不可信，必须先做类型守卫。 */
function isSettingsTabKey(value: string): value is SettingsTabKey {
  return TABS.some((tab) => tab.key === value);
}

/** 页签图标；与文案一一对应，避免在数组里塞 JSX 造成无谓重渲染。 */
function TabIcon({ tabKey }: { tabKey: SettingsTabKey }) {
  switch (tabKey) {
    case "listeners":
      return <IconRadar className="i-14" />;
    case "payloads":
      return <IconDownload className="i-14" />;
    case "model":
      return <IconShield className="i-14" />;
    case "skills":
      return <IconCode className="i-14" />;
    case "mcp":
      return <IconGraph className="i-14" />;
    case "interface":
      return <IconSliders className="i-14" />;
    case "about":
      return <IconInfo className="i-14" />;
  }
}

/** 设置页默认导出；App.tsx 的 `/settings` 路由直接挂它。 */
export default function SettingsPage() {
  const location = useLocation();
  // 当前页签；默认落在监听管理，原侧栏首项迁入后保持习惯入口。
  const [active, setActive] = useState<SettingsTabKey>("listeners");

  // 支持 /settings?tab=listeners 深链直达指定页签（状态栏快捷入口 / 旧路由重定向使用）。
  useEffect(() => {
    const tab = new URLSearchParams(location.search).get("tab");
    if (tab !== null && isSettingsTabKey(tab)) {
      setActive(tab);
    }
  }, [location.search]);

  // AiPanel 的齿轮按钮通过 window 事件请求打开指定页签（detail.tab）。
  // 事件可能来自任何脚本，先校验对象与取值，非合法页签一律忽略。
  useEffect(() => {
    const handler = (event: Event) => {
      const detail = (event as CustomEvent<{ tab?: unknown }>).detail;
      if (typeof detail !== "object" || detail === null) return;
      const tab = (detail as { tab?: unknown }).tab;
      if (typeof tab !== "string" || !isSettingsTabKey(tab)) return;
      setActive(tab);
    };
    window.addEventListener("smartlink:settings:open", handler);
    return () => window.removeEventListener("smartlink:settings:open", handler);
  }, []);

  return (
    <section className="panel settings-page" aria-label="设置">
      {/* 面板头：标题单独一行，页签条独立成 36px 次级栏，窄屏可横向滚动 */}
      <PanelHeader>
        <PanelTitleGroup>
          <PanelTitle>
            <IconSliders className="i-16" /> 系统设置
          </PanelTitle>
        </PanelTitleGroup>
      </PanelHeader>
      <div
        className="flex-none flex items-center gap-1 h-9 px-4 border-b border-line bg-surface overflow-x-auto whitespace-nowrap [scrollbar-width:none] [&::-webkit-scrollbar]:hidden"
        role="tablist"
        aria-label="设置页签"
      >
        {TABS.map((tab) => {
          const selected = tab.key === active;
          return (
            <Button
              key={tab.key}
              type="button"
              size="sm"
              variant={selected ? "soft" : "ghost"}
              className={cn(
                "shrink-0 gap-1.5",
                selected && "border-accent-line bg-accent-soft text-accent-strong",
              )}
              role="tab"
              id={`settings-tab-${tab.key}`}
              aria-selected={selected}
              aria-controls={`settings-panel-${tab.key}`}
              onClick={() => setActive(tab.key)}
            >
              <TabIcon tabKey={tab.key} />
              {tab.label}
            </Button>
          );
        })}
      </div>

      {/* 页签主体：只渲染当前页签，避免隐藏页签继续轮询或占内存 */}
      <div
        className="settings-body"
        role="tabpanel"
        id={`settings-panel-${active}`}
        aria-labelledby={`settings-tab-${active}`}
      >
        {active === "listeners" ? <Listeners embedded /> : null}
        {active === "payloads" ? <Payloads embedded /> : null}
        {active === "model" ? <ModelTab /> : null}
        {active === "skills" ? <SkillsTab /> : null}
        {active === "mcp" ? <McpTab /> : null}
        {active === "interface" ? <InterfaceTab /> : null}
        {active === "about" ? <AboutTab /> : null}
      </div>
    </section>
  );
}
