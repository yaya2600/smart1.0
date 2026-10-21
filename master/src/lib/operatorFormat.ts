// 操作员字段 → 界面文案。所有取值都来自 teamserver 的真实响应，
// 不在前端编造账号、角色或在线状态。
import type { OperatorRole } from "./operatorTypes";

/** 一秒钟的毫秒数，用于把时间差换算成人类可读文案。 */
const SECOND_MS = 1_000;
/** 一分钟的毫秒数。 */
const MINUTE_MS = 60 * SECOND_MS;
/** 一小时的毫秒数。 */
const HOUR_MS = 60 * MINUTE_MS;
/** 一天的毫秒数。 */
const DAY_MS = 24 * HOUR_MS;
/** 超过这个天数就显示绝对日期，避免出现“35 天前”这类难读文案。 */
const RELATIVE_DAYS = 7;

/** 角色选项：顺序即弹窗按钮顺序，文案与 RBAC 权限保持一致。 */
export const ROLE_OPTIONS: {
  /** 提交给 teamserver 的角色原值 */
  value: OperatorRole;
  /** 界面展示的中文名 */
  label: string;
  /** 一句话说明该角色能做什么 */
  description: string;
}[] = [
  {
    value: "Admin",
    label: "管理员",
    description: "完整权限：可管理操作员、监听器，并向任意会话下发指令。",
  },
  {
    value: "Operator",
    label: "操作员",
    description: "可管理监听器、下发指令，但不能创建或删除操作员。",
  },
  {
    value: "Analyst",
    label: "分析员",
    description: "只读权限：可查看会话、输出与战利品，不能执行写操作。",
  },
];

/** 角色 → 中文标签；未知值原样返回，避免把服务端新增角色显示成空白。 */
export function roleLabel(role: OperatorRole | string): string {
  const matched = ROLE_OPTIONS.find((option) => option.value === role);
  return matched ? matched.label : role || "未知角色";
}

/** 角色 → 胶囊样式类：管理员蓝、操作员绿、分析员紫。 */
export function roleClass(role: OperatorRole | string): string {
  switch (role) {
    case "Admin":
      return "is-admin";
    case "Operator":
      return "is-operator";
    case "Analyst":
      return "is-analyst";
    default:
      return "is-unknown";
  }
}

/** 在线状态 → 中文标签。 */
export function presenceLabel(online: boolean): string {
  return online ? "在线" : "离线";
}

/** 在线状态 → 胶囊样式类。 */
export function presenceClass(online: boolean): string {
  return online ? "is-online" : "is-offline";
}

/** 在线状态 → 辅助说明，解释“离线”并不等于账号不可用。 */
export function presenceDetail(online: boolean): string {
  return online ? "当前有活动会话" : "当前无活动会话";
}

/** 账号来源 → 中文说明。 */
export function accountSourceLabel(profileConfigured: boolean): string {
  return profileConfigured ? "配置文件内置" : "运行时创建";
}

/** 账号来源 → 辅助说明，说明内置账号为何不能改角色或删除。 */
export function accountSourceDetail(profileConfigured: boolean): string {
  return profileConfigured ? "随 profile 加载，不可在线修改" : "可通过本页管理";
}

/** 两位补零：仅用于日期时间拼接。 */
function pad(value: number): string {
  return String(value).padStart(2, "0");
}

/**
 * 把 RFC3339 时间解析为毫秒时间戳。
 *
 * teamserver 返回的时间带 7 位小数（例如 2026-10-19T08:11:48.8206428Z），
 * 部分浏览器只接受 3 位毫秒，因此先截断多余小数位再解析。
 */
function parseTimestamp(value: string): number | null {
  const normalized = value.replace(/(\.\d{3})\d+/, "$1");
  const millis = Date.parse(normalized);
  return Number.isNaN(millis) ? null : millis;
}

/**
 * 最后在线时间 → 相对时间文案。
 *
 * @param lastSeen teamserver 返回的 RFC3339 时间；null 表示从未登录
 * @param now 当前时间戳，默认取系统时间；测试可注入固定值
 */
export function formatLastSeen(lastSeen: string | null, now: number = Date.now()): string {
  if (lastSeen === null || !lastSeen.trim()) {
    return "从未登录";
  }
  const millis = parseTimestamp(lastSeen);
  if (millis === null) {
    return "时间未知";
  }
  const diff = now - millis;
  // 服务端与客户端时钟可能有几秒偏差；负数按“刚刚”处理，不显示“-1 分钟前”。
  if (diff < MINUTE_MS) {
    return "刚刚";
  }
  if (diff < HOUR_MS) {
    return `${Math.floor(diff / MINUTE_MS)} 分钟前`;
  }
  if (diff < DAY_MS) {
    return `${Math.floor(diff / HOUR_MS)} 小时前`;
  }
  if (diff < RELATIVE_DAYS * DAY_MS) {
    return `${Math.floor(diff / DAY_MS)} 天前`;
  }
  const date = new Date(millis);
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(
    date.getHours(),
  )}:${pad(date.getMinutes())}`;
}
