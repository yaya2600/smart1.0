// 侧边导航：teamserver 信息卡 + 8 个主导航 + 底部设置/关于/收起 + 操作员卡片。
// 逐段对照 pic/index.html 原型 aside.sidebar（原型 body 第 49-106 行）复刻。
// 数据来源：信息卡取当前连接配置，徽章与运行时长取 useServerStatus 的真实探测结果，
// 不再沿用原型里的演示计数。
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
import type { ServerConnection } from "../lib/apiClient";
import { formatUptime, parseEndpoint } from "../lib/connectionInfo";
import type { NavCounts } from "../lib/navCounts";
import type { ServerStatus } from "../lib/useServerStatus";

/** 路由项：icon 为 React 组件，label 为界面文案。 */
interface NavEntry {
  /** 唯一路由键，用于高亮与占位页标题 */
  key: string;
  /** 导航文案 */
  label: string;
  /** 图标组件 */
  icon: typeof IconGrid;
}

/** 8 个主导航项：顺序即原型 nav.nav 中的按钮顺序；徽章值在组件内按实时状态计算。 */
const PRIMARY_NAV: NavEntry[] = [
  { key: "overview", label: "会话总览", icon: IconGrid },
  { key: "listener", label: "监听管理", icon: IconRadar },
  { key: "payload", label: "载荷生成", icon: IconDownload },
  { key: "credential", label: "凭据管理", icon: IconKey },
  { key: "graph", label: "会话图谱", icon: IconGraph },
  { key: "operator", label: "操作人员", icon: IconUsers },
  { key: "audit", label: "审计日志", icon: IconFile },
  { key: "scripts", label: "脚本仓库", icon: IconCode },
];

/** 底部导航项：系统设置 / 关于系统 + 收起导航开关。 */
const BOTTOM_NAV: NavEntry[] = [
  { key: "settings", label: "系统设置", icon: IconSliders },
  { key: "about", label: "关于系统", icon: IconInfo },
];

/**
 * 导航键 → 徽章数字。
 *
 * 未连接时返回 undefined（不渲染徽章），避免把 0 或过期计数当成真实在线数。
 * 计数为 null 表示对应接口尚未成功返回，同样不显示，绝不把「没拿到」显示成 0。
 *
 * @param key 导航键
 * @param status teamserver 健康快照
 * @param counts 载荷/凭据/审计/图谱/脚本的合并计数
 */
function navBadge(key: string, status: ServerStatus, counts: NavCounts): string | undefined {
  if (status.connected !== true) return undefined;
  let value: number | null;
  switch (key) {
    case "overview":
      // 会话总览徽章 = teamserver 记录的 agent 总数（活跃 + 超时）
      value = status.agentsTotal;
      break;
    case "listener":
      // 监听管理徽章 = 监听器总数（运行 + 停止）
      value = status.listenersTotal;
      break;
    case "payload":
      // 载荷生成徽章 = 已构建产物数（GET /api/v1/payloads 数组长度）
      value = counts.payload;
      break;
    case "credential":
      // 凭据管理徽章 = 凭据总数（分页接口的 total）
      value = counts.credential;
      break;
    case "graph":
      // 会话图谱徽章 = agent 总数，与健康检查同源，不额外请求
      value = counts.graph;
      break;
    case "operator":
      // 操作人员徽章 = 配置的操作员总数
      value = status.operatorsTotal;
      break;
    case "audit":
      // 审计日志徽章 = 审计记录总数（分页接口的 total）
      value = counts.audit;
      break;
    case "scripts":
      // 脚本仓库徽章 = 本机 localStorage 中的脚本条数
      value = counts.scripts;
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
 * @param status teamserver 实时状态（徽章、运行状态、运行时长）
 * @param connection 当前连接配置（信息卡地址与协议）
 * @param navCounts 载荷/凭据/审计/图谱/脚本的合并计数（来自 true REST 与本机脚本库）
 */
export function Sidebar({
  activeKey,
  onNavigate,
  collapsed,
  onToggleCollapse,
  mobileOpen,
  onCloseMobile,
  status,
  connection,
  navCounts,
}: {
  activeKey: string;
  onNavigate: (key: string) => void;
  collapsed: boolean;
  onToggleCollapse: () => void;
  mobileOpen: boolean;
  onCloseMobile: () => void;
  status: ServerStatus;
  connection: ServerConnection;
  navCounts: NavCounts;
}) {
  // 连接地址解析：主机、端口、协议徽标
  const endpoint = parseEndpoint(connection.baseUrl);
  // 健康检查是否成功；null 表示首轮探测尚未返回
  const online = status.connected === true;
  const pending = status.connected === null;

  // 渲染单个导航按钮
  const renderItem = (entry: NavEntry) => {
    const Icon = entry.icon;
    const active = entry.key === activeKey;
    const badge = navBadge(entry.key, status, navCounts);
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
    <aside
      className={mobileOpen ? "sidebar is-open" : "sidebar"}
      id="sidebar"
      aria-label="主导航"
    >
      {/* teamserver 信息卡：地址与协议来自连接配置，运行状态来自健康检查 */}
      <div className="server-card">
        <div className="server-top">
          <span>团队服务器</span>
          <span
            className={
              online ? "server-tag" : pending ? "server-tag is-pending" : "server-tag is-offline"
            }
          >
            {endpoint.tag}
          </span>
        </div>
        <div className="server-host">
          {endpoint.host}
          {endpoint.port ? <span className="port">:{endpoint.port}</span> : null}
        </div>
        <div className={online ? "server-meta" : pending ? "server-meta is-pending" : "server-meta is-offline"}>
          <IconShield className="i-12" />
          <span>{pending ? "连接中…" : online ? "运行中" : "未连接"}</span>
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

      {/* 身份卡片：master 用 API 密钥认证，右侧显示 teamserver 真实运行时长 */}
      <div className="operator">
        <span className="avatar" aria-hidden="true">
          A
        </span>
        <div className="operator-text">
          <span className="operator-name">API 密钥</span>
          <span className="operator-meta">接口认证</span>
        </div>
        <span className="session-timer mono" title="teamserver 运行时长">
          {online ? formatUptime(status.uptimeSecs) : "--:--:--"}
        </span>
      </div>
    </aside>
  );
}
