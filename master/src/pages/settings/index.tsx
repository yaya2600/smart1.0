// 系统设置页：左侧 176px 分组导航 + 右侧内容区，消除原三层叠头（外头+页签栏+内头）。
//
// 分组口径：
// - 基础设施：监听管理 / 载荷生成
// - 智能助手：模型服务 / 技能工具 / MCP 服务
// - 应用：界面设置 / 关于诊断
// 每个子页签自己负责取数与错误提示，本文件只做导航与挂载。
import { useEffect, useState } from "react";
import { useLocation } from "react-router-dom";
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

/** 分组导航定义。 */
const TAB_GROUPS: { group: string; items: { key: SettingsTabKey; label: string }[] }[] = [
  {
    group: "基础设施",
    items: [
      { key: "listeners", label: "监听管理" },
      { key: "payloads", label: "载荷生成" },
    ],
  },
  {
    group: "智能助手",
    items: [
      { key: "model", label: "模型服务" },
      { key: "skills", label: "技能工具" },
      { key: "mcp", label: "MCP 服务" },
    ],
  },
  {
    group: "应用",
    items: [
      { key: "interface", label: "界面设置" },
      { key: "about", label: "关于诊断" },
    ],
  },
];

const ALL_KEYS: SettingsTabKey[] = TAB_GROUPS.flatMap((g) => g.items.map((item) => item.key));

/** 判断字符串是否为合法页签键；window 事件内容不可信，必须先做类型守卫。 */
function isSettingsTabKey(value: string): value is SettingsTabKey {
  return ALL_KEYS.includes(value as SettingsTabKey);
}

/** 页签图标；与文案一一对应。 */
function TabIcon({ tabKey }: { tabKey: SettingsTabKey }) {
  switch (tabKey) {
    case "listeners":
      return <IconRadar className="size-3.5 shrink-0" />;
    case "payloads":
      return <IconDownload className="size-3.5 shrink-0" />;
    case "model":
      return <IconShield className="size-3.5 shrink-0" />;
    case "skills":
      return <IconCode className="size-3.5 shrink-0" />;
    case "mcp":
      return <IconGraph className="size-3.5 shrink-0" />;
    case "interface":
      return <IconSliders className="size-3.5 shrink-0" />;
    case "about":
      return <IconInfo className="size-3.5 shrink-0" />;
  }
}

/** 设置页默认导出；App.tsx 的 `/settings` 路由直接挂它。 */
export default function SettingsPage() {
  const location = useLocation();
  const [active, setActive] = useState<SettingsTabKey>("listeners");

  // 支持 /settings?tab=listeners 深链直达指定页签。
  useEffect(() => {
    const tab = new URLSearchParams(location.search).get("tab");
    if (tab !== null && isSettingsTabKey(tab)) {
      setActive(tab);
    }
  }, [location.search]);

  // AiPanel 齿轮按钮通过 window 事件请求切页签（detail.tab）。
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
    <section
      className="panel settings-page !flex-row max-[760px]:!flex-col"
      aria-label="系统设置"
    >
      {/* 左侧分组侧栏：桌面 176px 固宽，窄屏退化为单行横滚栏 */}
      <nav
        className={cn(
          "flex w-[176px] shrink-0 flex-col gap-4 overflow-y-auto border-r border-line bg-surface-2 px-2 py-3",
          "max-[760px]:w-full max-[760px]:flex-row max-[760px]:items-center max-[760px]:gap-1 max-[760px]:overflow-x-auto max-[760px]:border-b max-[760px]:border-r-0 max-[760px]:px-2 max-[760px]:py-1.5",
        )}
        role="tablist"
        aria-label="设置分类"
      >
        {TAB_GROUPS.map((section) => (
          <div key={section.group} className="flex flex-col gap-0.5 max-[760px]:flex-row max-[760px]:gap-1">
            <div className="px-2 pb-1 text-[11px] font-medium tracking-[0.04em] text-text-3 max-[760px]:hidden">
              {section.group}
            </div>
            {section.items.map((tab) => {
              const selected = tab.key === active;
              return (
                <button
                  key={tab.key}
                  type="button"
                  role="tab"
                  id={`settings-tab-${tab.key}`}
                  aria-selected={selected}
                  aria-controls={`settings-panel-${tab.key}`}
                  className={cn(
                    "flex h-8 w-full items-center gap-2 rounded-sm px-2.5 text-left text-[12.5px] whitespace-nowrap transition-colors cursor-pointer max-[760px]:w-auto",
                    selected
                      ? "bg-surface font-medium text-text shadow-[var(--shadow-1)] ring-1 ring-line"
                      : "text-text-2 hover:bg-surface/60 hover:text-text",
                  )}
                  onClick={() => setActive(tab.key)}
                >
                  <span className={selected ? "text-primary" : "text-text-3"}>
                    <TabIcon tabKey={tab.key} />
                  </span>
                  <span>{tab.label}</span>
                </button>
              );
            })}
          </div>
        ))}
      </nav>

      {/* 右侧内容主体：只挂载当前激活页签 */}
      <div
        className="flex min-h-0 min-w-0 flex-1 flex-col bg-surface"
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
