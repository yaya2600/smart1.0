// 侧边导航：6 个主导航 + 底部收起导航。
// 主导航按 AI-REMOTE-DESIGN §12.6 收敛：AI 对话改为右侧面板，知识库并入长期记忆，
// 脚本仓库整页下线（脚本交给 AI 直接建 / 跑 / 删），系统信息并入「系统设置」。
// 运行日志回到一级菜单。顺序与文案固定。
// 导航项不显示任何计数徽章：条数只在页面内看，侧栏保持干净的六个入口。
import {
  ChevronsLeft,
  ChevronsRight,
  Code2,
  KeyRound,
  Monitor,
  Radio,
  ScrollText,
  SlidersHorizontal,
  type LucideIcon,
} from "lucide-react";

/** 路由项：icon 为统一 Lucide 图标组件，label 为界面文案。 */
interface NavEntry {
  /** 唯一路由键，用于高亮与占位页标题 */
  key: string;
  /** 导航文案（统一四字） */
  label: string;
  /** 图标组件 */
  icon: LucideIcon;
}

/** 6 个主导航项：顺序即界面按钮顺序；不放任何计数徽章。 */
const PRIMARY_NAV: NavEntry[] = [
  { key: "overview", label: "会话总览", icon: Monitor },
  { key: "listener", label: "监听管理", icon: Radio },
  { key: "payload", label: "载荷生成", icon: Code2 },
  { key: "loot", label: "抓取结果", icon: KeyRound },
  { key: "logs", label: "运行日志", icon: ScrollText },
  { key: "settings", label: "系统设置", icon: SlidersHorizontal },
];

/**
 * 侧边导航组件。
 * @param activeKey 当前高亮路由键
 * @param onNavigate 点击导航项回调（切换页面）
 * @param collapsed 侧栏是否收起（由 App 持有，便于持久化）
 * @param onToggleCollapse 切换收起/展开
 * @param mobileOpen 窄屏浮层是否打开（820px 以下断点）
 * @param onCloseMobile 关闭窄屏浮层
 */
export function Sidebar({
  activeKey,
  onNavigate,
  collapsed,
  onToggleCollapse,
  mobileOpen,
  onCloseMobile,
}: {
  activeKey: string;
  onNavigate: (key: string) => void;
  collapsed: boolean;
  onToggleCollapse: () => void;
  mobileOpen: boolean;
  onCloseMobile: () => void;
}) {
  // 渲染单个导航按钮
  const renderItem = (entry: NavEntry) => {
    const Icon = entry.icon;
    const active = entry.key === activeKey;
    return (
      <button
        key={entry.key}
        className={active ? "nav-item is-active" : "nav-item"}
        aria-current={active ? "page" : undefined}
        title={entry.label}
        onClick={() => {
          onNavigate(entry.key);
          onCloseMobile();
        }}
      >
        <Icon className="nav-icon size-4 shrink-0" strokeWidth={1.75} aria-hidden="true" />
        <span className="nav-text">{entry.label}</span>
      </button>
    );
  };

  return (
    <aside className={mobileOpen ? "sidebar is-open" : "sidebar"} id="sidebar" aria-label="主导航">
      {/* 主导航 */}
      <nav className="nav">{PRIMARY_NAV.map(renderItem)}</nav>

      {/* 底部：收起导航 */}
      <div className="sidebar-bottom">
        <button
          className="nav-item nav-collapse"
          id="sidebarToggle"
          aria-label={collapsed ? "展开导航" : "收起导航"}
          aria-expanded={collapsed ? "false" : "true"}
          aria-controls="sidebar"
          title={collapsed ? "展开导航" : "收起导航"}
          onClick={onToggleCollapse}
        >
          {collapsed ? (
            <ChevronsRight className="nav-icon size-4 shrink-0" strokeWidth={1.75} aria-hidden="true" />
          ) : (
            <ChevronsLeft className="nav-icon size-4 shrink-0" strokeWidth={1.75} aria-hidden="true" />
          )}
          <span className="nav-text">{collapsed ? "展开导航" : "收起导航"}</span>
        </button>
      </div>
    </aside>
  );
}
