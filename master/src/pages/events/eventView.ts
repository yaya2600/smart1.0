// 事件流页的常量与纯函数：页签顺序、可见行上限、族名、过滤与错误文案。
//
// 数据层（形状识别 / 级别归类 / 摘要）在 lib/eventFeed.ts；
// 这里只放「界面怎么筛、怎么显示」的规则，方便单测与页面组件解耦。

import type { EventFamily, EventRow } from "../../lib/eventFeed";

/** 表格最多渲染的行数：缓冲仍保留 5000 条，只把最近的这一段交给 DOM。 */
export const MAX_VISIBLE_ROWS = 500;

/** 距底部多少像素内仍视为「跟随最新」。 */
export const NEAR_BOTTOM_PX = 24;

/** 页签键：all 表示不按族过滤。 */
export type FamilyFilter = "all" | EventFamily;

/** 页签顺序即按钮顺序；数量徽章由页面实时统计。 */
export const FAMILY_TABS: { key: FamilyFilter; label: string }[] = [
  { key: "all", label: "全部" },
  { key: "session", label: "会话" },
  { key: "listener", label: "监听器" },
  { key: "teamserver", label: "服务端" },
  { key: "other", label: "其他" },
];

/** 族名映射：表格「族」列与页签共用同一套中文。 */
export const FAMILY_LABELS: Record<EventFamily, string> = {
  /** 会话域：上线、下线、任务、回执 */
  session: "会话",
  /** 监听器域：增删改、标记、错误 */
  listener: "监听器",
  /** 服务端域：日志、profile、数据库状态 */
  teamserver: "服务端",
  /** 其余家族 */
  other: "其他",
};

/**
 * 按族与关键词筛选。
 *
 * 关键词空串表示不过滤；比较前统一去空白并转小写。
 * 命中范围是摘要、类型名与族的中文名，够用且不会把 detail 里的长 JSON 拉进来。
 */
export function filterEvents(
  rows: EventRow[],
  family: FamilyFilter,
  query: string,
): EventRow[] {
  const needle = query.trim().toLowerCase();
  return rows.filter((row) => {
    if (family !== "all" && row.family !== family) return false;
    if (needle === "") return true;
    const haystack = `${row.summary} ${row.kind} ${FAMILY_LABELS[row.family]}`.toLowerCase();
    return haystack.includes(needle);
  });
}

/** 只保留最近的一段行，避免一次渲染 5000 行拖慢滚动。 */
export function visibleEvents(rows: EventRow[]): EventRow[] {
  return rows.length <= MAX_VISIBLE_ROWS ? rows : rows.slice(rows.length - MAX_VISIBLE_ROWS);
}

/** 把错误对象转成可展示文案。 */
export function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}