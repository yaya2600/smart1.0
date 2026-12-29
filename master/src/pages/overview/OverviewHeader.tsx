// 首页统一列表头：五个页签 + 仅在线开关 + 搜索框 + 新建会话。
// 页签只切换筛选口径，工具区固定三件，不随页签换布局。
// 只引类型：本组件不持有 state，setFilter 的写入函数由页面传入。
// Dispatch<SetStateAction<T>> 与 useState 的 setter 完全同签名，页面可直接透传。
import type { Dispatch, SetStateAction } from "react";
import { ArrowRight, Plus } from "lucide-react";
import { Button } from "../../components/ui/button";
import { Input } from "../../components/ui/input";
import type { FilterState, OverviewTab } from "../../lib/sessionFilter";
import { IconSearch } from "../../components/icons";

import { TabButton } from "../../components/ui/tab";
import { cn } from "../../lib/utils";
/** 面板头入参。 */
export interface OverviewHeaderProps {
  /** 当前筛选与排序状态 */
  filter: FilterState;
  /** 筛选状态写入通道 */
  setFilter: Dispatch<SetStateAction<FilterState>>;
  /** 五个页签的键、文案与计数（会话计数 + 远程目标计数由页面拼好） */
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
// 入参全部来自页面：筛选值、写入通道、页签数据与新建动作，
// 组件内部零状态，任何交互都立刻回写到页面持有的 filter。
export function OverviewHeader({
  filter,
  setFilter,
  tabs,
  onlineCount,
  switchTab,
  onCreateRemote,
  onResumeDock,
}: OverviewHeaderProps) {
  // 根节点是单个 div，避免出现 Fragment 让上层布局伪类失效。
  return (
    // 根节点分左右两栏：左侧页签组，右侧工具区，窄屏由 CSS 折行。
    <div className="panel-head">
      {/* 页签组包一层容器，便于后续加前置按钮；
          语义上用 tablist / tab 组合，键盘左右键由浏览器按角色处理。 */}
      <div className="panel-title-group">
        <div className="segmented" role="tablist" aria-label="会话与远程目标">
          {/* 按钮的 tabIndex 与 aria-selected 保持同步，
              未选中的页签不参与 Tab 键循环，符合单选页签惯例。 */}
          {tabs.map((tab) => (
            <TabButton
              key={tab.key}
              // data-tab 供 CSS 按系统 / 协议着色（Windows 蓝、Linux 橙、SSH / RDP 各自一色）
              data-tab={tab.key}
              active={filter.tab === tab.key}
              className="seg"
              role="tab"
              aria-selected={filter.tab === tab.key}
              tabIndex={filter.tab === tab.key ? 0 : -1}
              onClick={() => switchTab(tab.key)}
            >
              {/* 文案与计数之间不留空格，计数由 CSS 控制间距 */}
              {tab.label}
              <span className="seg-count">{tab.count}</span>
            </TabButton>
          ))}
        </div>
      </div>

      {/* 工具区固定三件：仅在线 → 搜索 → 新建会话；页签切换不改结构，避免工具栏跳动 */}
      <div className="tools">
        {/* role=switch + aria-checked 让它对读屏器表现为开关而非按钮；
            点击只翻转一个布尔字段，其余筛选条件保持不变。 */}
        <button
          type="button"
          role="switch"
          aria-checked={filter.onlineOnly}
          className={cn(
            "inline-flex items-center gap-1.5 h-8 px-2 bg-surface border border-input rounded-sm text-xs text-text-2 cursor-pointer transition-colors",
            filter.onlineOnly
              ? "border-accent-line bg-[var(--switch-on-soft)] text-accent-strong"
              : "hover:border-[var(--line-hover-strong)] hover:bg-surface-2",
          )}
          onClick={() => setFilter((prev) => ({ ...prev, onlineOnly: !prev.onlineOnly }))}
          title="默认只显示在线会话；关闭后显示历史记录"
        >
          {/* 轨道与滑块纯装饰，对辅助技术隐藏，状态由外层 aria-checked 表达 */}
          <span
            className={cn(
              "relative flex-none w-[26px] h-[15px] rounded-full transition-colors duration-[160ms]",
              filter.onlineOnly ? "bg-primary" : "bg-[var(--track-off)]",
            )}
            aria-hidden="true"
          >
            <span
              className={cn(
                "absolute top-0.5 left-0.5 w-[11px] h-[11px] rounded-full bg-surface shadow-[0_1px_2px_var(--knob-shadow)] transition-transform duration-[160ms]",
                filter.onlineOnly && "translate-x-[11px]",
              )}
            />
          </span>
          <span>仅在线</span>
          {/* 数字与页签计数口径不同：这里始终是在线总数，不随页签裁剪 */}
          <span
            className={cn(
              "inline-flex items-center leading-none font-mono text-xs tabular-nums",
              filter.onlineOnly ? "text-primary" : "text-text-3",
            )}
          >
            {onlineCount}
          </span>
        </button>
        {/* 搜索是受控输入：每次按键都写回页面 filter，
            过滤在 useMemo 里完成，不在输入框上做防抖。 */}
        <div className="search-box">
          <IconSearch className="i-14" />
          <Input
            type="search"
            // 占位文案说明可搜索的维度，与 sessionFilter / overviewRows 的匹配字段一致
            placeholder="搜索"
            title="搜索主机、用户或 IP"
            aria-label="搜索会话或远程目标"
            autoComplete="off"
            value={filter.q}
            onChange={(event) => setFilter((prev) => ({ ...prev, q: event.target.value }))}
          />
        </div>
        {/* SSH / RDP / Agent 会话共用列表，新建统一走一个入口，协议在弹窗里选 */}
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
          <Plus className="size-4" />
          会话
        </Button>
      </div>
    </div>
  );
}
