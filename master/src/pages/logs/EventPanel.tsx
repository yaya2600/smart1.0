// 事件流面板：由 pages/Logs.tsx 薄壳的「事件流」页签切进来，订阅 `agent:event` 实时排表。
//
// 数据只走 Tauri 事件桥（lib/events.ts 的 onAgentEvent），页面里没有 fetch / XHR / WebSocket。
// 行为约定：
// - 事件到达即归一成表格行（lib/eventFeed.ts），无法识别的载荷直接丢弃；
// - 缓冲上限 5000 条，丢头保尾；DOM 只渲染最近 500 行；
// - 暂停时仍订阅，但只写 ref 缓冲，不 setRows；恢复时一次性补入，避免暂停期间反复重渲染；
// - 用户上滚离开底部就停止跟随，点「跳到最新」恢复。
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { Input } from "../../components/ui/input";
import { Button } from "../../components/ui/button";
import { PanelActions, PanelHeader, PanelSearch, PanelTitle, PanelTitleGroup } from "../../components/ui/panel-header";
import { ToolbarSelect } from "../../components/ui/toolbar";
import { IconSearch, IconWarning } from "../../components/icons";
import { useToast } from "../../components/ui/toast";
import { onAgentEvent, type Unlisten } from "../../lib/events";
import { MAX_EVENT_ROWS, describeEvent, trimEvents, type EventRow } from "../../lib/eventFeed";
import { EventTable } from "./EventTable";
import {
  FAMILY_LABELS,
  FAMILY_TABS,
  NEAR_BOTTOM_PX,
  errorText,
  filterEvents,
  visibleEvents,
  type FamilyFilter,
} from "./eventView";

import { Alert } from "../../components/ui/alert";
/** 暂停期间刷新「待补条数」的间隔（毫秒）：只更新页脚计数，不碰表格。 */
const PAUSED_COUNT_SYNC_MS = 1000;

export function EventPanel({ headerLeft }: { headerLeft?: ReactNode } = {}) {
  // 已入缓冲的事件行
  const [rows, setRows] = useState<EventRow[]>([]);
  // 关键词过滤
  const [query, setQuery] = useState("");
  // 族页签过滤
  const [family, setFamily] = useState<FamilyFilter>("all");
  // 暂停显示：事件继续进 ref 缓冲
  const [paused, setPaused] = useState(false);
  // 是否跟随最新；用户上滚后置 false
  const [autoFollow, setAutoFollow] = useState(true);
  // 订阅失败文案
  const [error, setError] = useState<string | null>(null);
  // 暂停期间待补的事件条数（仅用于页脚提示）
  const [bufferedCount, setBufferedCount] = useState(0);
  // 当前展开的行 id；null 表示全部收起
  const [expandedId, setExpandedId] = useState<string | null>(null);
  // 表格滚动容器
  const scrollRef = useRef<HTMLDivElement>(null);
  // 暂停标志镜像：订阅回调是长生命周期闭包，必须读 ref 才能拿到最新值
  const pausedRef = useRef(false);
  // 暂停期间的事件缓冲；恢复时一次性并入 rows
  const bufferRef = useRef<EventRow[]>([]);
  // 全局 Toast：成功绿 / 注意黄 / 失败红
  const toast = useToast();

  // 订阅只在挂载时建立一次；cancelled 防止卸载后才 resolve 的订阅泄漏。
  useEffect(() => {
    let cancelled = false;
    let unlisten: Unlisten | undefined;
    const setup = async () => {
      try {
        const off = await onAgentEvent<unknown>((payload) => {
          const row = describeEvent(payload);
          // 形状不认识就丢弃，一条坏事件不能打断整页
          if (row === null) return;
          if (pausedRef.current) {
            bufferRef.current = trimEvents([...bufferRef.current, row]);
            return;
          }
          setRows((previous) => trimEvents([...previous, row]));
        });
        // 卸载后才拿到的取消函数要立刻调用，不能留在闭包里
        if (cancelled) {
          off();
          return;
        }
        unlisten = off;
      } catch (cause) {
        if (!cancelled) setError(errorText(cause));
      }
    };
    void setup();
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  // 暂停期间每秒同步一次待补条数；表格本身不因新事件重渲染。
  useEffect(() => {
    if (!paused) return;
    const timer = window.setInterval(() => {
      setBufferedCount(bufferRef.current.length);
    }, PAUSED_COUNT_SYNC_MS);
    return () => window.clearInterval(timer);
  }, [paused]);

  // 跟随模式下，新行入表后把滚动条压到底部。
  // 必须等下一帧：React 提交后浏览器还没完成布局，本帧直接赋值会被新的 scrollHeight 覆盖。
  useEffect(() => {
    if (!autoFollow) return;
    const element = scrollRef.current;
    if (!element) return;
    const frame = requestAnimationFrame(() => {
      element.scrollTop = element.scrollHeight;
    });
    return () => cancelAnimationFrame(frame);
  }, [autoFollow, rows]);

  // 页签计数：始终基于完整缓冲，切换过滤时数字不跳。
  const familyCounts = useMemo(() => {
    const counts: Record<FamilyFilter, number> = {
      all: rows.length,
      session: 0,
      listener: 0,
      other: 0,
    };
    for (const row of rows) counts[row.family] += 1;
    return counts;
  }, [rows]);

  // 过滤结果：族 + 关键词；渲染前再截断到最近 500 行。
  const filtered = useMemo(() => filterEvents(rows, family, query), [rows, family, query]);
  const viewRows = useMemo(() => visibleEvents(filtered), [filtered]);

  /** 滚动事件：离底部超过阈值就停止跟随，滚回底部自动恢复。 */
  const handleScroll = () => {
    const element = scrollRef.current;
    if (!element) return;
    const distance = element.scrollHeight - element.scrollTop - element.clientHeight;
    setAutoFollow(distance <= NEAR_BOTTOM_PX);
  };

  /** 手动跳回底部并恢复跟随。 */
  const jumpToLatest = () => {
    setAutoFollow(true);
    const element = scrollRef.current;
    if (!element) return;
    // 与自动跟随同节奏：下一帧再滚，等按钮卸载和表格布局稳定后落到底部。
    requestAnimationFrame(() => {
      element.scrollTop = element.scrollHeight;
    });
  };

  /** 点击行：同一行再次点击收起，其余情况切换到该行。 */
  const toggleRow = (id: string) => {
    setExpandedId((previous) => (previous === id ? null : id));
  };

  /** 暂停 / 恢复显示；恢复时把 ref 缓冲一次并入表格。 */
  const togglePaused = () => {
    // 用 ref 判断而不是 paused state：极快双击时 state 可能还是旧值，ref 始终同步。
    if (!pausedRef.current) {
      pausedRef.current = true;
      setPaused(true);
      setBufferedCount(0);
      toast("已暂停显示，事件继续在后台缓冲", "warn");
      return;
    }
    const buffered = bufferRef.current;
    bufferRef.current = [];
    pausedRef.current = false;
    setBufferedCount(0);
    setPaused(false);
    if (buffered.length > 0) {
      setRows((previous) => trimEvents([...previous, ...buffered]));
    }
    setAutoFollow(true);
    toast(`已继续刷新，补入 ${buffered.length} 条缓冲事件`, "success");
  };

  /** 清空只动显示缓冲，订阅保持不动。 */
  const handleClear = () => {
    bufferRef.current = [];
    setBufferedCount(0);
    setRows([]);
    setExpandedId(null);
    toast("已清空事件缓冲", "success");
  };

  return (
    <div className="events-panel" aria-label="事件流">
      {/* 面板头：合并视图分段 + 模块筛选 + 搜索 + 暂停 / 清空 */}
      <PanelHeader className="gap-2 max-[1140px]:flex-wrap">
        <PanelTitleGroup className="gap-2 flex-none">
          {headerLeft ?? (
            <PanelTitle>
              <IconWarning className="i-16" /> 事件流
            </PanelTitle>
          )}
          <ToolbarSelect
            value={family}
            options={FAMILY_TABS.map((tab) => ({
              value: tab.key,
              label: `${tab.label} (${familyCounts[tab.key] ?? 0})`,
            }))}
            onChange={(value) => setFamily(value as FamilyFilter)}
            ariaLabel="按事件模块筛选"
            title="按事件模块筛选"
          />
        </PanelTitleGroup>
        <PanelActions className="gap-2 max-[1140px]:flex-[1_1_100%] max-[1140px]:flex-wrap max-[1140px]:justify-start">
          <PanelSearch className="flex-[1_1_120px] min-w-[84px] max-w-[260px] max-[1140px]:flex-[1_1_100%] max-[1140px]:w-full max-[1140px]:max-w-none">
            <IconSearch className="i-14" />
            <Input
              type="search"
              placeholder="搜索摘要 / 类型"
              aria-label="搜索事件摘要或类型"
              autoComplete="off"
              value={query}
              onChange={(event) => setQuery(event.target.value)}
            />
          </PanelSearch>
          <Button variant="soft" size="sm" type="button" onClick={togglePaused}>
            {paused ? "继续刷新" : "暂停显示"}
          </Button>
          <Button variant="ghost" size="sm" type="button" onClick={handleClear}>
            清空
          </Button>
        </PanelActions>
      </PanelHeader>

      {/* 订阅失败：提示文案保留，表格继续可用（后续可能恢复） */}
      {error ? (
        <Alert role="alert">
          <span>事件订阅失败：{error}</span>
        </Alert>
      ) : null}

      {/* 表格：空态 / 数据行 / 行内展开详情 / 跳到最新浮层都在子组件里 */}
      <EventTable
        rows={viewRows}
        paused={paused}
        expandedId={expandedId}
        autoFollow={autoFollow}
        scrollRef={scrollRef}
        onScroll={handleScroll}
        onToggleRow={toggleRow}
        onJumpLatest={jumpToLatest}
      />

      {/* 面板脚：显示行数 / 过滤后行数 / 缓冲占用 / 暂停状态 */}
      <footer className="panel-foot">
        <span>
          显示 {viewRows.length} 行 · 过滤后 {filtered.length} 行 · 缓冲 {rows.length}/{MAX_EVENT_ROWS} 条
        </span>
        <div className="foot-meta">
          <span className="events-foot-family">
            当前页签 {family === "all" ? "全部" : FAMILY_LABELS[family]}
          </span>
          <span className="foot-sep" aria-hidden="true" />
          <span>{paused ? `已暂停 · 待补 ${bufferedCount} 条` : "实时订阅 agent:event"}</span>
        </div>
      </footer>
    </div>
  );
}
