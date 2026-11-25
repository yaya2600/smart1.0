// 侧边导航：7 个主导航 + 底部收起导航。
// 主导航按 AI-REMOTE-DESIGN §12.6 收敛：AI 对话改为右侧面板，知识库并入长期记忆，
// 脚本仓库整页下线（脚本交给 AI 直接建 / 跑 / 删），系统信息并入「系统设置」。
// 运行日志回到一级菜单。顺序与文案固定。
// 徽章数字取 useServerStatus 的真实探测结果，不再沿用原型里的演示计数。
import {
  IconChevrons,
  IconDownload,
  IconGrid,
  IconKey,
  IconList,
  IconMonitor,
  IconRadar,
  IconSliders,
} from "./icons";
import type { ServerStatus } from "../lib/useServerStatus";

/** 路由项：icon 为 React 组件，label 为界面文案。 */
interface NavEntry {
  /** 唯一路由键，用于高亮与占位页标题 */
  key: string;
  /** 导航文案（统一四字） */
  label: string;
  /** 图标组件 */
  icon: typeof IconGrid;
}

/** 7 个主导航项：顺序即界面按钮顺序；徽章值在组件内按实时状态计算。 */
const PRIMARY_NAV: NavEntry[] = [
  { key: "overview", label: "会话总览", icon: IconGrid },
  { key: "remote", label: "远程控制", icon: IconMonitor },
  { key: "listener", label: "监听管理", icon: IconRadar },
  { key: "payload", label: "载荷生成", icon: IconDownload },
  { key: "loot", label: "抓取结果", icon: IconKey },
  { key: "logs", label: "运行日志", icon: IconList },
  { key: "settings", label: "系统设置", icon: IconSliders },
];

/**
 * 导航键 → 徽章数字。
 *
 * 未连接时返回 undefined（不渲染徽章），避免把 0 或过期计数当成真实在线数。
 * 计数为 null 表示对应接口尚未成功返回，同样不显示，绝不把「没拿到」显示成 0。
 * 载荷与运行日志没有计数口径，保持不显示。
 *
 * @param key 导航键
 * @param status 本机 Core 健康快照
 */
function navBadge(key: string, status: ServerStatus): string | undefined {
  if (status.connected !== true) return undefined;
  let value: number | null;
  switch (key) {
    case "overview":
      // 会话总览徽章 = 本机 Core 记录的 agent 总数（活跃 + 超时）
      value = status.agentsTotal;
      break;
    case "listener":
      // 监听管理徽章 = 监听器总数（运行 + 停止）
      value = status.listenersTotal;
      break;
    default:
      value = null;
  }
  return value === null ? undefined : String(value);
}

/**
 * 侧边导航组件。
 * @param activeKey 当前高亮路由键
 * @param onNavigate 点击导航项回调（切换页面）
 * @param collapsed 侧栏是否收起（由 App 持有，便于持久化）
 * @param onToggleCollapse 切换收起/展开
 * @param mobileOpen 窄屏浮层是否打开（820px 以下断点）
 * @param onCloseMobile 关闭窄屏浮层
 * @param status 本机 Core 实时状态（仅用于导航徽章）
 */
export function Sidebar({
  activeKey,
  onNavigate,
  collapsed,
  onToggleCollapse,
  mobileOpen,
  onCloseMobile,
  status,
}: {
  activeKey: string;
  onNavigate: (key: string) => void;
  collapsed: boolean;
  onToggleCollapse: () => void;
  mobileOpen: boolean;
  onCloseMobile: () => void;
  status: ServerStatus;
}) {
  // 渲染单个导航按钮
  const renderItem = (entry: NavEntry) => {
    const Icon = entry.icon;
    const active = entry.key === activeKey;
    const badge = navBadge(entry.key, status);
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
        <Icon className="i-18 nav-icon" />
        <span className="nav-text">{entry.label}</span>
        {badge ? <span className="nav-badge">{badge}</span> : null}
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
          <IconChevrons className="i-18 nav-icon" />
          <span className="nav-text">{collapsed ? "展开导航" : "收起导航"}</span>
        </button>
      </div>
    </aside>
  );
}
