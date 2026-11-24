// 设置页：五个页签统一挂在同一个面板里。
//
// 页签拆分口径（v2）：模型服务 / 技能工具 / MCP 服务 / 界面设置 / 关于诊断。
// 每个页签自己负责取数与错误提示，本文件只做选中态与挂载，不重复取数。
// 页面里没有 fetch / XHR / WebSocket，数据只走 Tauri command。
import { useEffect, useState } from "react";
import { Button } from "../../components/ui/button";
import {
  IconCode,
  IconGraph,
  IconInfo,
  IconShield,
  IconSliders,
} from "../../components/icons";
import { AboutTab } from "./AboutTab";
import { InterfaceTab } from "./InterfaceTab";
import { McpTab } from "./McpTab";
import { ModelTab } from "./ModelTab";
import { SkillsTab } from "./SkillsTab";
import "./settings.css";

/** 页签键；顺序即界面顺序。 */
type SettingsTabKey = "model" | "skills" | "mcp" | "interface" | "about";

/** 页签定义：文案固定，顺序固定。 */
const TABS: { key: SettingsTabKey; label: string }[] = [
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
  // 当前页签；默认落在模型服务，常用项先出现。
  const [active, setActive] = useState<SettingsTabKey>("model");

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
      {/* 面板头：标题 + 页签条 */}
      <div className="panel-head settings-head">
        <div className="panel-title-group">
          <span className="panel-title">
            <IconSliders className="i-16" /> 设置
          </span>
        </div>
        <div className="settings-tabs" role="tablist" aria-label="设置页签">
          {TABS.map((tab) => {
            const selected = tab.key === active;
            return (
              <Button
                key={tab.key}
                type="button"
                size="sm"
                variant={selected ? "soft" : "ghost"}
                className={selected ? "settings-tab is-active" : "settings-tab"}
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
      </div>

      {/* 页签主体：只渲染当前页签，避免隐藏页签继续轮询或占内存 */}
      <div
        className="settings-body"
        role="tabpanel"
        id={`settings-panel-${active}`}
        aria-labelledby={`settings-tab-${active}`}
      >
        {active === "model" ? <ModelTab /> : null}
        {active === "skills" ? <SkillsTab /> : null}
        {active === "mcp" ? <McpTab /> : null}
        {active === "interface" ? <InterfaceTab /> : null}
        {active === "about" ? <AboutTab /> : null}
      </div>
    </section>
  );
}