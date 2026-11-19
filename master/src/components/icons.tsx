// 图标库：参考稿 pic/index.html 的内联 SVG 全部集中到此处。
// 每个图标是一个受控 React 组件；尺寸统一走 od-icon + i-* 尺寸档位，
// 颜色统一 currentColor，禁止在组件里写死颜色或像素尺寸。
//
// 命名规则：与原型用法一一对应（IconBrandMark / IconGrid / ...）。

import type { SVGProps } from "react";

/** 图标公共属性：只要 className/尺寸修饰类由调用方传入，此处不设默认宽高。 */
export type IconProps = SVGProps<SVGSVGElement>;

/** 图标骨架：统一 viewBox 24x24、线性描边风格（原型 od-icon 约定）。 */
function LineIcon({ className, ...rest }: IconProps) {
  return (
    <svg
      className={`od-icon ${className ?? ""}`}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.7}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      focusable="false"
      {...rest}
    />
  );
}

/* ── 品牌标记 ─────────────────────────────────────────────────── */

/** 品牌渐变素材：参考稿 .svg-defs 中的两个 linearGradient。 */
export function SvgBrandDefs() {
  return (
    <svg className="svg-defs" aria-hidden="true" focusable="false">
      <defs>
        <linearGradient id="brandTile" x1="4" y1="2" x2="28" y2="30" gradientUnits="userSpaceOnUse">
          <stop stopColor="#ffffff" />
          <stop offset="1" stopColor="#e9f0ff" />
        </linearGradient>
        <linearGradient id="brandInk" x1="8" y1="8" x2="25" y2="25" gradientUnits="userSpaceOnUse">
          <stop stopColor="#7289ff" />
          <stop offset="1" stopColor="#3350d2" />
        </linearGradient>
        <symbol id="brandMark" viewBox="0 0 32 32">
          <rect x=".5" y=".5" width="31" height="31" rx="9.5" fill="url(#brandTile)" stroke="#d2dff6" />
          <path
            d="M23.4 8.2H13.3C10.1 8.2 7.6 10.7 7.6 13.9v4.2c0 3.2 2.5 5.7 5.7 5.7h5.4c3.2 0 5.7-2.5 5.7-5.7v-4.7"
            fill="none"
            stroke="url(#brandInk)"
            strokeWidth="2.6"
            strokeLinecap="round"
          />
          <path
            d="M16.4 17.2 25.2 9.6"
            fill="none"
            stroke="url(#brandInk)"
            strokeWidth="2.2"
            strokeLinecap="round"
          />
          <circle cx="16.4" cy="17.2" r="1.7" fill="url(#brandInk)" />
        </symbol>
      </defs>
    </svg>
  );
}

/** 品牌标记：标题栏/断线卡/最小化坞共用，尺寸由外层 CSS 控制。 */
export function IconBrandMark(props: IconProps) {
  return (
    <svg className="brand-mark" viewBox="0 0 32 32" aria-hidden="true" focusable="false" {...props}>
      <use href="#brandMark" />
    </svg>
  );
}

/* ── 标题栏 ───────────────────────────────────────────────────── */

/** 打开导航（汉堡菜单，窄屏才显示）。 */
export function IconMenu(props: IconProps) {
  return (
    <LineIcon strokeWidth={1.8} {...props}>
      <path d="M4 7h16M4 12h16M4 17h16" />
    </LineIcon>
  );
}

/** 盾牌：TLS 指纹固定 / 危险图标复用。 */
export function IconShield(props: IconProps) {
  return (
    <LineIcon strokeWidth={1.7} {...props}>
      <path d="M12 3l7 2.6v5.2c0 4.4-2.9 7.6-7 9.2-4.1-1.6-7-4.8-7-9.2V5.6L12 3z" />
    </LineIcon>
  );
}

/** 窗口：最小化。 */
export function IconWinMin(props: IconProps) {
  return (
    <LineIcon strokeWidth={1.6} {...props}>
      <path d="M5 12h14" />
    </LineIcon>
  );
}

/** 窗口：最大化/还原。 */
export function IconWinMax(props: IconProps) {
  return (
    <LineIcon strokeWidth={1.7} {...props}>
      <rect x="5.5" y="5.5" width="13" height="13" rx="1" />
    </LineIcon>
  );
}

/** 窗口：关闭。 */
export function IconWinClose(props: IconProps) {
  return (
    <LineIcon strokeWidth={1.7} {...props}>
      <path d="M6 6l12 12M18 6L6 18" />
    </LineIcon>
  );
}

/* ── 侧边导航 ─────────────────────────────────────────────────── */

/** 会话总览（四宫格）。 */
export function IconGrid(props: IconProps) {
  return (
    <LineIcon {...props}>
      <rect x="3.5" y="3.5" width="7" height="7" rx="1.6" />
      <rect x="13.5" y="3.5" width="7" height="7" rx="1.6" />
      <rect x="3.5" y="13.5" width="7" height="7" rx="1.6" />
      <rect x="13.5" y="13.5" width="7" height="7" rx="1.6" />
    </LineIcon>
  );
}

/** 监听管理（同心波纹）。 */
export function IconRadar(props: IconProps) {
  return (
    <LineIcon {...props}>
      <circle cx="12" cy="12" r="2.3" />
      <path d="M7.9 7.9a5.8 5.8 0 0 0 0 8.2M16.1 7.9a5.8 5.8 0 0 1 0 8.2M5.4 5.4a9.4 9.4 0 0 0 0 13.2M18.6 5.4a9.4 9.4 0 0 1 0 13.2" />
    </LineIcon>
  );
}

/** 载荷生成（下载箭头）。 */
export function IconDownload(props: IconProps) {
  return (
    <LineIcon {...props}>
      <path d="M12 4v10M8 10.5l4 4 4-4" />
      <path d="M5 18.5h14" />
    </LineIcon>
  );
}

/** 删除载荷（垃圾桶）。 */
export function IconTrash(props: IconProps) {
  return (
    <LineIcon {...props}>
      <path d="M4.5 7h15M9.5 7V4.5h5V7M7 7l.8 12h8.4L17 7M10 10.5v5M14 10.5v5" />
    </LineIcon>
  );
}

/** 文件上传（托盘 + 向上箭头），文件传输页使用。 */
export function IconUpload(props: IconProps) {
  return (
    <LineIcon strokeWidth={1.8} {...props}>
      <path d="M12 16V4.5M8 8l4-3.5L16 8" />
      <path d="M4.5 14.5v3A1.5 1.5 0 0 0 6 19h12a1.5 1.5 0 0 0 1.5-1.5v-3" />
    </LineIcon>
  );
}
/** 凭据管理（钥匙）。 */
export function IconKey(props: IconProps) {
  return (
    <LineIcon {...props}>
      <circle cx="8" cy="12" r="3.4" />
      <path d="M11.4 12H21M18 12v3M14.8 12v2.2" />
    </LineIcon>
  );
}

/** 会话图谱（节点连线）。 */
export function IconGraph(props: IconProps) {
  return (
    <LineIcon strokeWidth={1.6} {...props}>
      <circle cx="6" cy="6" r="2.2" />
      <circle cx="18" cy="8" r="2.2" />
      <circle cx="10" cy="18" r="2.2" />
      <path d="M8.1 6.7l7.7.8M7.3 8l2 7.8M16.5 10l-5 6.3" />
    </LineIcon>
  );
}

/** 操作人员（双人头）。 */
export function IconUsers(props: IconProps) {
  return (
    <LineIcon {...props}>
      <circle cx="9" cy="8" r="3" />
      <path d="M3.5 19c.6-3 2.8-4.6 5.5-4.6s4.9 1.6 5.5 4.6" />
      <path d="M15.5 8.2a3 3 0 0 1 0 5.6M17 14.8c1.9.4 3.1 1.8 3.5 4.2" />
    </LineIcon>
  );
}

/** 审计日志（文件）。 */
export function IconFile(props: IconProps) {
  return (
    <LineIcon strokeWidth={1.6} {...props}>
      <path d="M7 3.5h7l4 4V20a1.5 1.5 0 0 1-1.5 1.5h-9A1.5 1.5 0 0 1 6 20V4.5a1 1 0 0 1 1-1z" />
      <path d="M14 3.5V8h4.5M9 12h6M9 15.5h6M9 19h3.5" />
    </LineIcon>
  );
}

/** 脚本仓库（尖括号）。 */
export function IconCode(props: IconProps) {
  return (
    <LineIcon {...props}>
      <path d="M8.5 8L4.5 12l4 4M15.5 8l4 4-4 4M13.5 5.5l-3 13" />
    </LineIcon>
  );
}

/** 系统设置（滑杆）。 */
export function IconSliders(props: IconProps) {
  return (
    <LineIcon {...props}>
      <path d="M4 7h9M17 7h3M4 17h3M11 17h9" />
      <circle cx="15" cy="7" r="2" />
      <circle cx="8" cy="17" r="2" />
    </LineIcon>
  );
}

/** 关于系统（圆形 i）。 */
export function IconInfo(props: IconProps) {
  return (
    <LineIcon {...props}>
      <circle cx="12" cy="12" r="8.5" />
      <path d="M12 11v5M12 8h.01" />
    </LineIcon>
  );
}

/** 收起导航：左右双箭头（chev-left / chev-right 两个 path 独立控制显隐）。 */
export function IconChevrons(props: IconProps) {
  return (
    <LineIcon {...props}>
      <path className="chev-left" d="M13.5 8L9.5 12l4 4" />
      <path className="chev-left" d="M18 8l-4 4 4 4" />
      <path className="chev-right" d="M10.5 8l4 4-4 4" />
      <path className="chev-right" d="M15.5 8l4 4-4 4" />
    </LineIcon>
  );
}

/** 服务器卡片：锁（TLS）。 */
export function IconLockSmall(props: IconProps) {
  return (
    <LineIcon strokeWidth={1.7} {...props}>
      <rect x="5" y="10.5" width="14" height="9" rx="2" />
      <path d="M8.5 10.5V8a3.5 3.5 0 0 1 7 0v2.5" />
    </LineIcon>
  );
}

/* ── 面板 / 表格 / 抽屉通用 ───────────────────────────────────── */

/** 搜索放大镜。 */
export function IconSearch(props: IconProps) {
  return (
    <LineIcon strokeWidth={1.8} {...props}>
      <circle cx="10.5" cy="10.5" r="6.5" />
      <path d="M15.5 15.5L20 20" />
    </LineIcon>
  );
}

/** 筛选项下拉箭头。 */
export function IconChevronDown(props: IconProps) {
  return (
    <LineIcon strokeWidth={2} {...props}>
      <path d="M7 9.5l5 5 5-5" />
    </LineIcon>
  );
}

/** 菜单项勾选。 */
export function IconCheck(props: IconProps) {
  return (
    <LineIcon strokeWidth={2} {...props}>
      <path d="M5 12.5l4.2 4L19 6.5" />
    </LineIcon>
  );
}

/** 表头排序箭头。 */
export function IconSortArrow(props: IconProps) {
  return (
    <LineIcon strokeWidth={2} {...props}>
      <path d="M7 14l5-5 5 5" />
    </LineIcon>
  );
}

/** 空态：托盘。 */
export function IconInbox(props: IconProps) {
  return (
    <LineIcon strokeWidth={1.6} {...props}>
      <path d="M4 13.5V18a1.5 1.5 0 0 0 1.5 1.5h13A1.5 1.5 0 0 0 20 18v-4.5" />
      <path d="M4 13.5l2.4-7A1.5 1.5 0 0 1 7.8 5.5h8.4a1.5 1.5 0 0 1 1.4 1L20 13.5" />
      <path d="M4 13.5h4l1.2 2h5.6l1.2-2H20" />
    </LineIcon>
  );
}

/** 关闭：抽屉头部 / 对话框头部 / Toast 关闭。 */
export function IconClose(props: IconProps) {
  return (
    <LineIcon strokeWidth={1.8} {...props}>
      <path d="M6 6l12 12M18 6L6 18" />
    </LineIcon>
  );
}

/** 控制台（终端 + 提示符）。 */
export function IconTerminal(props: IconProps) {
  return (
    <LineIcon strokeWidth={1.8} {...props}>
      <rect x="3" y="4.5" width="18" height="15" rx="2.5" />
      <path d="M7 9.5l3 2.5-3 2.5M12.5 15h4.5" />
    </LineIcon>
  );
}

/** 文件浏览（文件夹）。 */
export function IconFolder(props: IconProps) {
  return (
    <LineIcon strokeWidth={1.7} {...props}>
      <path d="M3.5 6.5A1.5 1.5 0 0 1 5 5h4l2 2.5h8A1.5 1.5 0 0 1 20.5 9v8.5A1.5 1.5 0 0 1 19 19H5a1.5 1.5 0 0 1-1.5-1.5v-11z" />
    </LineIcon>
  );
}

/** 屏幕监控（显示器 + 底座 + 电源点）。 */
export function IconMonitor(props: IconProps) {
  return (
    <LineIcon strokeWidth={1.7} {...props}>
      <rect x="3" y="4.5" width="18" height="12" rx="2" />
      <path d="M8.5 20h7M12 16.5V20" />
      <path d="M9.5 10.5l2 2 4-4" />
    </LineIcon>
  );
}
/** 进程列表（列表 + 圆点）。 */
export function IconList(props: IconProps) {
  return (
    <LineIcon strokeWidth={1.9} {...props}>
      <path d="M9 6h11M9 12h11M9 18h11" />
      <circle cx="4.5" cy="6" r="1" />
      <circle cx="4.5" cy="12" r="1" />
      <circle cx="4.5" cy="18" r="1" />
    </LineIcon>
  );
}

/** 危险：结束会话 / 退出确认。 */
export function IconWarning(props: IconProps) {
  return (
    <LineIcon strokeWidth={1.8} {...props}>
      <path d="M12 4.5L21 20H3L12 4.5z" />
      <path d="M12 9.5v4.5M12 17h.01" />
    </LineIcon>
  );
}

/** 开机自启（电源符号）。 */
export function IconPower(props: IconProps) {
  return (
    <LineIcon strokeWidth={1.8} {...props}>
      <path d="M12 3v8" />
      <path d="M6.2 6.2a8 8 0 1 0 11.6 0" />
    </LineIcon>
  );
}

/** 退出（门 + 箭头）。 */
export function IconExit(props: IconProps) {
  return (
    <LineIcon strokeWidth={1.7} {...props}>
      <path d="M14.5 8V6.5A1.5 1.5 0 0 0 13 5H5.5A1.5 1.5 0 0 0 4 6.5v11A1.5 1.5 0 0 0 5.5 19H13a1.5 1.5 0 0 0 1.5-1.5V16" />
      <path d="M9 12h11M17 8.5l3.5 3.5-3.5 3.5" />
    </LineIcon>
  );
}
