// 图标库：只保留品牌标记与 AI 图标；通用线性图标统一基于 lucide-react。
//
// 对外仍保留 IconXxx 命名和 `.od-icon` 样式类，保证调用方与尺寸档位不变。

import type { SVGProps } from "react";
import type { LucideIcon } from "lucide-react";
import {
  ArrowUpDown,
  BarChart3,
  Check,
  ChevronDown,
  Code,
  Download,
  File,
  Folder,
  Inbox,
  Info,
  KeyRound,
  List,
  Lock,
  Menu,
  Minus,
  MonitorCheck,
  Plus,
  Radar,
  RefreshCw,
  PanelRight,
  ScrollText,
  Search,
  Settings,
  Shield,
  SlidersHorizontal,
  Square,
  Terminal,
  Trash2,
  TriangleAlert,
  Upload,
  Volume2,
  VolumeX,
  X,
} from "lucide-react";

/** 图标公共属性：只要 className/尺寸修饰类由调用方传入，此处不设默认宽高。 */
export type IconProps = SVGProps<SVGSVGElement>;

/* ── 品牌标记 ─────────────────────────────────────────────────── */

/** 品牌图形素材：品牌蓝渐变底板 + 错位双链环与中心信号桥，寓意「智能连接」。 */
export function SvgBrandDefs() {
  return (
    <svg className="svg-defs" aria-hidden="true" focusable="false">
      <defs>
        {/* 底板：品牌蓝到青蓝的清透对角渐变，贴合浅色桌面风格 */}
        <linearGradient id="brandTile" x1="2" y1="2" x2="30" y2="30" gradientUnits="userSpaceOnUse">
          <stop stopColor="#2563eb" />
          <stop offset="0.58" stopColor="#1d4ed8" />
          <stop offset="1" stopColor="#0284c7" />
        </linearGradient>
        {/* 中心信号桥：冰蓝到纯白，突出「Smart」核心节点 */}
        <linearGradient id="brandInk" x1="11" y1="16" x2="21" y2="16" gradientUnits="userSpaceOnUse">
          <stop stopColor="#ffffff" />
          <stop offset="1" stopColor="#7dd3fc" />
        </linearGradient>
        <symbol id="brandMark" viewBox="0 0 32 32">
          <rect width="32" height="32" rx="8" fill="url(#brandTile)" />
          <rect
            x="0.75"
            y="0.75"
            width="30.5"
            height="30.5"
            rx="7.25"
            fill="none"
            stroke="rgba(255,255,255,0.22)"
            strokeWidth="1.2"
          />
          <g transform="rotate(-45 16 16)">
            <path
              d="M14 11.6H10.4a4.4 4.4 0 0 0 0 8.8H14"
              fill="none"
              stroke="#ffffff"
              strokeWidth="2.6"
              strokeLinecap="round"
            />
            <path
              d="M18 11.6h3.6a4.4 4.4 0 0 1 0 8.8H18"
              fill="none"
              stroke="#dbeafe"
              strokeWidth="2.6"
              strokeLinecap="round"
            />
            <path
              d="M11.8 16h8.4"
              fill="none"
              stroke="url(#brandInk)"
              strokeWidth="2.6"
              strokeLinecap="round"
            />
          </g>
        </symbol>
      </defs>
    </svg>
  );
}

/** 品牌标记：标题栏/断线卡/最小化坞共用，尺寸由外层 CSS 控制。 */
export function IconBrandMark({ className, ...rest }: IconProps) {
  return (
    <svg
      className={className}
      viewBox="0 0 32 32"
      aria-hidden="true"
      focusable="false"
      {...rest}
    >
      <use href="#brandMark" />
    </svg>
  );
}

/** 智能助手专属实心星簇图标：标题栏 AI 胶囊入口与 AI 面板顶栏共用。 */
export function IconAi({ className, ...rest }: IconProps) {
  return (
    <svg
      className={`od-icon ${className ?? ""}`}
      viewBox="0 0 24 24"
      fill="currentColor"
      aria-hidden="true"
      focusable="false"
      {...rest}
    >
      <path d="M10.5 4.2C11.4 8.7 13.8 11.1 18.3 12c-4.5.9-6.9 3.3-7.8 7.8-.9-4.5-3.3-6.9-7.8-7.8 4.5-.9 6.9-3.3 7.8-7.8Z" />
      <path
        opacity="0.88"
        d="M18.5 3.2c.4 1.7 1.3 2.6 3 3-1.7.4-2.6 1.3-3 3-.4-1.7-1.3-2.6-3-3 1.7-.4 2.6-1.3 3-3Z"
      />
      <path
        opacity="0.65"
        d="M17.8 15.9c.2 1 .7 1.5 1.7 1.7-1 .2-1.5.7-1.7 1.7-.2-1-.7-1.5-1.7-1.7 1-.2 1.5-.7 1.7-1.7Z"
      />
    </svg>
  );
}

/** 视图切换：列表视图（四条横线，对应 Windows 11 资源管理器列表按钮）。 */
export function IconViewList({ className, ...rest }: IconProps) {
  return (
    <svg
      className={`od-icon ${className ?? ""}`}
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.55"
      strokeLinecap="round"
      aria-hidden="true"
      focusable="false"
      {...rest}
    >
      <path d="M3.5 4h9M3.5 6.7h9M3.5 9.3h9M3.5 12h9" />
    </svg>
  );
}

/** 视图切换：主机卡片视图（显示器轮廓 + 底座横线）。 */
export function IconViewCard({ className, ...rest }: IconProps) {
  return (
    <svg
      className={`od-icon ${className ?? ""}`}
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.55"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      focusable="false"
      {...rest}
    >
      <rect x="2.5" y="3" width="11" height="8" rx="1.5" />
      <path d="M4.5 13.5h7" />
    </svg>
  );
}

/* ── 通用线性图标（lucide-react） ─────────────────────────────── */

function lucideIcon(Component: LucideIcon) {
  return function IconComponent({ className, ...rest }: IconProps) {
    return (
      <Component
        className={`od-icon ${className ?? ""}`}
        strokeWidth={1.7}
        aria-hidden="true"
        focusable="false"
        {...rest}
      />
    );
  };
}

export const IconMenu = lucideIcon(Menu);
export const IconRefresh = lucideIcon(RefreshCw);
export const IconPlus = lucideIcon(Plus);
export const IconShield = lucideIcon(Shield);
export const IconWinMin = lucideIcon(Minus);
export const IconWinMax = lucideIcon(Square);
export const IconWinClose = lucideIcon(X);
export const IconVolume = lucideIcon(Volume2);
export const IconVolumeMuted = lucideIcon(VolumeX);
export const IconRadar = lucideIcon(Radar);
export const IconDownload = lucideIcon(Download);
export const IconTrash = lucideIcon(Trash2);
export const IconUpload = lucideIcon(Upload);
export const IconKey = lucideIcon(KeyRound);
export const IconGraph = lucideIcon(BarChart3);
export const IconFile = lucideIcon(File);
export const IconCode = lucideIcon(Code);
export const IconSliders = lucideIcon(SlidersHorizontal);
export const IconInfo = lucideIcon(Info);
export const IconLockSmall = lucideIcon(Lock);
export const IconSearch = lucideIcon(Search);
export const IconChevronDown = lucideIcon(ChevronDown);
export const IconCheck = lucideIcon(Check);
export const IconSortArrow = lucideIcon(ArrowUpDown);
export const IconInbox = lucideIcon(Inbox);
export const IconClose = lucideIcon(X);
export const IconTerminal = lucideIcon(Terminal);
export const IconFolder = lucideIcon(Folder);
export const IconMonitor = lucideIcon(MonitorCheck);
export const IconLogs = lucideIcon(ScrollText);
export const IconPanelRight = lucideIcon(PanelRight);
export const IconSettingsIcon = lucideIcon(Settings);
export const IconList = lucideIcon(List);
export const IconWarning = lucideIcon(TriangleAlert);
