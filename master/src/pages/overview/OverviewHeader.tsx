// 首页统一列表头：五个中性分段页签 + shadcn Switch 仅在线 + Ctrl+K 搜索框 + 新建会话。
// 整行控件严格统一 30px 高、6px 圆角，消除同一行高高低低的拼凑感。
import { useEffect, useRef, type Dispatch, type SetStateAction } from "react";
import { ArrowRight, Plus, X } from "lucide-react";
import { Button } from "../../components/ui/button";
import { Input } from "../../components/ui/input";
import { Switch } from "../../components/ui/switch";
import { TabButton } from "../../components/ui/tab";
import { PanelHeader, PanelSearch, PanelTitleGroup } from "../../components/ui/panel-header";
import type { FilterState, OverviewTab } from "../../lib/sessionFilter";
import { IconSearch } from "../../components/icons";
import { cn } from "../../lib/utils";

/** 面板头入参。 */
export interface OverviewHeaderProps {
  /** 当前筛选与排序状态 */
  filter: FilterState;
  /** 筛选状态写入通道 */
  setFilter: Dispatch<SetStateAction<FilterState>>;
  /** 五个页签的键、文案与计数 */
  tabs: { key: OverviewTab; label: string; count: number }[];
  /** 当前在线会话数 */
  onlineCount: number;
  /** 切换页签 */
  switchTab: (tab: OverviewTab) => void;
  /** 新建会话：打开协议可选的表单，默认落 SSH */
  onCreateRemote: () => void;
  /** 工作台被暂隐且仍有已打开会话时传入，提供一键返回工作台入口 */
  onResumeDock?: () => void;
}

/** 渲染面板头。 */
export function OverviewHeader({
  filter,
  setFilter,
  tabs,
  onlineCount,
  switchTab,
  onCreateRemote,
  onResumeDock,
}: OverviewHeaderProps) {
  const searchRef = useRef<HTMLInputElement | null>(null);

  // 全局 Ctrl+K 快捷聚焦搜索框（专业桌面端标配）；弹窗/菜单打开时不抢焦点。
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (!(event.ctrlKey || event.metaKey) || event.key.toLowerCase() !== "k") return;
      const target = event.target as HTMLElement | null;
      if (target?.closest('[role="dialog"], [role="alertdialog"], [role="menu"]')) return;
      event.preventDefault();
      searchRef.current?.focus();
      searchRef.current?.select();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  return (
    <PanelHeader className="gap-3">
      {/* 左侧分段页签：统一中性灰白，告别四色彩虹字 */}
      <PanelTitleGroup className="gap-2.5">
        <div
          className="inline-flex items-center gap-0.5 p-0.5 h-[30px] rounded-[7px] bg-surface-3/85 border border-line"
          role="tablist"
          aria-label="会话与远程目标"
        >
          {tabs.map((tab) => {
            const active = filter.tab === tab.key;
            return (
              <TabButton
                key={tab.key}
                data-tab={tab.key}
                active={active}
                className="gap-1.5 px-2.5"
                role="tab"
                aria-selected={active}
                tabIndex={active ? 0 : -1}
                onClick={() => switchTab(tab.key)}
              >
                <span>{tab.label}</span>
                <span
                  className={cn(
                    "font-mono text-[11px] leading-none tabular-nums",
                    active ? "text-primary" : "text-text-3",
                  )}
                >
                  {tab.count}
                </span>
              </TabButton>
            );
          })}
        </div>
      </PanelTitleGroup>

      {/* 右侧工具区：仅在线 → 搜索（Ctrl+K）→ 工作台 → + 会话，全部 30px 齐平 */}
      <div className="flex items-center gap-2 flex-1 min-w-0 ml-auto justify-end flex-nowrap">
        <label
          className={cn(
            "inline-flex items-center gap-1.5 h-[30px] px-2.5 rounded-sm border text-xs cursor-pointer select-none transition-colors",
            filter.onlineOnly
              ? "border-accent-line bg-accent-soft text-text"
              : "border-input bg-surface text-text-2 hover:bg-surface-2",
          )}
          title="默认只显示在线会话；关闭后显示历史记录"
        >
          <Switch
            size="sm"
            checked={filter.onlineOnly}
            aria-label="仅显示在线会话"
            onCheckedChange={(checked) => setFilter((prev) => ({ ...prev, onlineOnly: checked }))}
          />
          <span>仅在线</span>
          <span
            className={cn(
              "font-mono text-[11px] tabular-nums",
              filter.onlineOnly ? "text-primary font-medium" : "text-text-3",
            )}
          >
            {onlineCount}
          </span>
        </label>

        <PanelSearch className="flex-none w-[196px] min-w-[150px]">
          <IconSearch className="i-14 shrink-0" />
          <Input
            ref={searchRef}
            type="text"
            placeholder="搜索主机、IP、用户…"
            title="搜索主机、用户或 IP（Ctrl+K）"
            aria-label="搜索会话或远程目标"
            autoComplete="off"
            value={filter.q}
            onChange={(event) => setFilter((prev) => ({ ...prev, q: event.target.value }))}
            onKeyDown={(event) => {
              if (event.key === "Escape") {
                if (filter.q) {
                  setFilter((prev) => ({ ...prev, q: "" }));
                } else {
                  searchRef.current?.blur();
                }
              }
            }}
          />
          {filter.q ? (
            <button
              type="button"
              className="inline-flex size-4 items-center justify-center rounded text-text-3 hover:bg-surface-3 hover:text-text"
              aria-label="清空搜索"
              onClick={() => {
                setFilter((prev) => ({ ...prev, q: "" }));
                searchRef.current?.focus();
              }}
            >
              <X className="size-3" />
            </button>
          ) : (
            <kbd className="pointer-events-none hidden sm:inline-flex items-center rounded border border-line bg-surface px-1 py-px font-mono text-[10px] leading-tight text-text-3">
              ^K
            </kbd>
          )}
        </PanelSearch>

        {onResumeDock ? (
          <Button
            type="button"
            size="sm"
            variant="soft"
            onClick={onResumeDock}
            title="回到已打开的会话工作台"
          >
            工作台
            <ArrowRight className="size-3.5" />
          </Button>
        ) : null}

        <Button type="button" size="sm" variant="primary" aria-label="新建会话" onClick={onCreateRemote}>
          <Plus className="size-3.5" />
          新建会话
        </Button>
      </div>
    </PanelHeader>
  );
}
