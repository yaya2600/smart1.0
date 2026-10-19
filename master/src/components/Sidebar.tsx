// 侧边导航：teamserver 信息卡 + 8 个主导航 + 底部设置/关于/收起 + 操作员卡片。
// 逐段对照 pic/index.html 原型 aside.sidebar（原型 body 第 49-106 行）复刻。
// M1 阶段主导航点击只做高亮占位（Placeholder 页），不发起网络请求。
import { useEffect, useState } from "react";
import {
  IconChevrons,
  IconCode,
  IconDownload,
  IconFile,
  IconGraph,
  IconGrid,
  IconInfo,
  IconKey,
  IconRadar,
  IconShield,
  IconSliders,
  IconUsers,
} from "./icons";

/** teamserver 信息卡：M1 演示写死值，M2 由启动参数/REST 状态替换。 */
const SERVER = {
  /** 团队服务器地址 */
  host: "192.168.50.48",
  /** 服务端口 */
  port: "40056",
  /** 连接方式徽标 */
  tag: "HTTPS",
} as const;

/** 路由项：icon 为 React 组件，label 为界面文案，badge 为可选计数徽章。 */
interface NavEntry {
  /** 唯一路由键，用于高亮与占位页标题 */
  key: string;
  /** 导航文案 */
  label: string;
  /** 图标组件 */
  icon: typeof IconGrid;
  /** 计数徽章；不传则该项无徽章 */
  badge?: string;
}

/** 8 个主导航项：顺序即原型 nav.nav 中的按钮顺序。 */
const PRIMARY_NAV: NavEntry[] = [
  { key: "overview", label: "会话总览", icon: IconGrid, badge: "6" },
  { key: "listener", label: "监听管理", icon: IconRadar, badge: "3" },
  { key: "payload", label: "载荷生成", icon: IconDownload },
  { key: "credential", label: "凭据管理", icon: IconKey, badge: "12" },
  { key: "graph", label: "会话图谱", icon: IconGraph },
  { key: "operator", label: "操作人员", icon: IconUsers, badge: "4" },
  { key: "audit", label: "审计日志", icon: IconFile },
  { key: "scripts", label: "脚本仓库", icon: IconCode },
];

/** 底部导航项：系统设置 / 关于系统 + 收起导航开关。 */
const BOTTOM_NAV: NavEntry[] = [
  { key: "settings", label: "系统设置", icon: IconSliders },
  { key: "about", label: "关于系统", icon: IconInfo },
];

/** 操作员卡片：头像取用户首字母，附带会话时长倒计时。 */
const OPERATOR = {
  /** 操作员登录名 */
  name: "operator",
  /** 角色说明，原型为 meta 行 */
  role: "管理员",
} as const;

/**
 * 会话时长倒计时：从页面加载起按 HH:MM:SS 累加，每秒刷新一次。
 * 原型 JS 每 1s 重算一次文本，此处用 state 触发重渲染。
 */
function useSessionTimer(): string {
  const [seconds, setSeconds] = useState(0);
  useEffect(() => {
    const timer = window.setInterval(() => {
      setSeconds((prev) => prev + 1);
    }, 1000);
    return () => window.clearInterval(timer);
  }, []);
  // 零填充到两位
  const pad = (n: number) => String(n).padStart(2, "0");
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  return pad(hours) + ":" + pad(minutes) + ":" + pad(seconds % 60);
}

/**
 * 侧边导航组件。
 * @param activeKey 当前高亮路由键
 * @param onNavigate 点击导航项回调（切换占位页）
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
  const timer = useSessionTimer();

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
        <Icon className="i-18 nav-icon" />
        <span className="nav-text">{entry.label}</span>
        {entry.badge ? <span className="nav-badge">{entry.badge}</span> : null}
      </button>
    );
  };

  return (
    <aside
      className={mobileOpen ? "sidebar is-open" : "sidebar"}
      id="sidebar"
      aria-label="主导航"
    >
      {/* teamserver 信息卡 */}
      <div className="server-card">
        <div className="server-top">
          <span>团队服务器</span>
          <span className="server-tag">{SERVER.tag}</span>
        </div>
        <div className="server-host">
          {SERVER.host}
          <span className="port">:{SERVER.port}</span>
        </div>
        <div className="server-meta">
          <IconShield className="i-12" />
          <span>运行中</span>
        </div>
      </div>

      {/* 主导航 */}
      <nav className="nav">{PRIMARY_NAV.map(renderItem)}</nav>

      {/* 底部：设置/关于/收起 */}
      <div className="sidebar-bottom">
        {BOTTOM_NAV.map(renderItem)}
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

      {/* 操作员卡片 */}
      <div className="operator">
        <span className="avatar" aria-hidden="true">
          {OPERATOR.name.slice(0, 1).toUpperCase()}
        </span>
        <div className="operator-text">
          <span className="operator-name">{OPERATOR.name}</span>
          <span className="operator-meta">{OPERATOR.role}</span>
        </div>
        <span className="session-timer mono">{timer}</span>
      </div>
    </aside>
  );
}
