// 首页面板头：系统页签 + 仅在线开关 + 监听器/权限筛选 + 搜索框。
// 只负责渲染与回调，筛选状态由页面持有。
// 只引类型：本组件不持有 state，setFilter 的写入函数由页面传入。
// Dispatch<SetStateAction<T>> 与 useState 的 setter 完全同签名，页面可直接透传。
import type { Dispatch, RefObject, SetStateAction } from "react";
import { Input } from "../../../components/ui/input";
import type { FilterState, OsTab } from "../../../lib/sessionFilter";
import { IconSearch } from "../../../components/icons";
import { FilterMenu } from "../../../components/SessionPanel";
// 页签顺序与下拉候选集中放在 constants，渲染层只负责遍历。
import { LISTENER_LABELS, OS_TABS, PERM_LABELS, PERM_OPTIONS } from "./constants";

/** 面板头入参。 */
export interface OverviewHeaderProps {
  /** 当前筛选与排序状态 */
  filter: FilterState;
  /** 筛选状态写入通道 */
  setFilter: Dispatch<SetStateAction<FilterState>>;
  /** 页签计数（跟随仅在线开关裁剪） */
  counts: Record<OsTab, number>;
  /** 当前在线会话数 */
  onlineCount: number;
  /** 监听器下拉选项（从真实数据去重） */
  listenerOptions: string[];
  /** 切换系统页签；同时复位监听器与权限筛选 */
  switchTab: (tab: OsTab) => void;
  /** 搜索框引用，Ctrl+K 聚焦用 */
  searchRef: RefObject<HTMLInputElement>;
}

/** 渲染面板头。 */
// 入参全部来自页面：筛选值、写入通道、计数、选项与搜索框引用，
// 组件内部零状态，任何交互都立刻回写到页面持有的 filter。
export function OverviewHeader({
  filter,
  setFilter,
  counts,
  onlineCount,
  // 监听器候选是运行时动态列表，长度随环境变化，下拉需要支持滚动。
  listenerOptions,
  switchTab,
  // 引用由页面创建并传下来，这里只负责挂到 input 上；
  // 不能在本组件新建引用，否则页面的 Ctrl+K 会聚焦到另一个节点。
  searchRef,
  // 解构顺序与接口声明保持一致，便于对照阅读；
  // 这里不做默认值兜底，缺参由调用方类型检查拦截。
}: OverviewHeaderProps) {
  // 根节点是单个 div，避免出现 Fragment 让上层布局伪类失效。
  return (
    // 根节点分左右两栏：左侧页签组，右侧工具区，窄屏由 CSS 折行。
    <div className="panel-head">
      {/* 页签组包一层容器，便于后续加「全部会话」之类的前置按钮，
          目前只有系统页签，不额外渲染占位元素。
          语义上用 tablist / tab 组合，键盘左右键由浏览器按角色处理。 */}
      <div className="panel-title-group">
        {/* 页签键与 counts 的键同源，缺项时显示 0 而不是空白 */}
        <div className="segmented" role="tablist" aria-label="按操作系统筛选">
          {/* 按钮的 tabIndex 与 aria-selected 保持同步，
              未选中的页签不参与 Tab 键循环，符合单选页签惯例。 */}
          {OS_TABS.map((tab) => (
            <button
              key={tab.key}
              className={filter.tab === tab.key ? "seg is-active" : "seg"}
              role="tab"
              aria-selected={filter.tab === tab.key}
              tabIndex={filter.tab === tab.key ? 0 : -1}
              // 切页签交给页面统一处理，那里会连同监听器与权限一起复位
              onClick={() => switchTab(tab.key)}
            >
              {/* 文案与计数之间不留空格，计数由 CSS 控制间距 */}
              {tab.label}
              <span className="seg-count">{counts[tab.key]}</span>
            </button>
          ))}
        </div>
      </div>

      {/* 工具区顺序固定：仅在线 → 监听器 → 权限 → 搜索，
          前三项改变筛选结果，搜索只影响匹配，全部即时生效无需确认。 */}
      <div className="tools">
        {/* role=switch + aria-checked 让它对读屏器表现为开关而非按钮；
            点击只翻转一个布尔字段，其余筛选条件保持不变。 */}
        {/* 仅在线开关：默认打开；关闭后把历史会话一并列出 */}
        <button
          type="button"
          role="switch"
          aria-checked={filter.onlineOnly}
          className={filter.onlineOnly ? "online-switch is-on" : "online-switch"}
          onClick={() => setFilter((prev) => ({ ...prev, onlineOnly: !prev.onlineOnly }))}
          title="默认只显示在线会话；关闭后显示历史记录"
        >
          {/* 轨道与滑块纯装饰，对辅助技术隐藏，状态由外层 aria-checked 表达 */}
          <span className="online-track" aria-hidden="true">
            {/* 滑块位置完全由外层 class 决定，不在 JSX 里写位移值；
                这样主题换色或改尺寸只动 CSS 即可。 */}
            <span className="online-knob" />
          </span>
          {/* 标签文字固定，不随状态改写，避免开关文案跳动 */}
          {/* 开关右侧数字与页签计数颜色不同，用来区分「全局在线」与「当前视图」 */}
          <span>仅在线</span>
          {/* 数字与页签计数口径不同：这里始终是在线总数，不随页签裁剪 */}
          <span className="online-count">{onlineCount}</span>
        </button>
        <FilterMenu
          title="监听器"
          options={listenerOptions}
          labels={LISTENER_LABELS}
          value={filter.listener}
          onChange={(next) => setFilter((prev) => ({ ...prev, listener: next }))}
        />
        <FilterMenu
          title="权限"
          options={PERM_OPTIONS}
          labels={PERM_LABELS}
          value={filter.perm}
          onChange={(next) => setFilter((prev) => ({ ...prev, perm: next }))}
        />
        {/* 搜索是受控输入：每次按键都写回页面 filter，
            过滤在 useMemo 里完成，不在输入框上做防抖。 */}
        <div className="search-box">
          {/* 图标仅作视觉提示，不承担点击聚焦功能 */}
          <IconSearch className="i-14" />
          <Input
            ref={searchRef}
            type="search"
            // 占位文案说明可搜索的三个维度，与 sessionFilter 的匹配字段一致
            placeholder="搜索主机、用户或 IP"
            aria-label="搜索会话"
            autoComplete="off"
            value={filter.q}
            onChange={(event) => setFilter((prev) => ({ ...prev, q: event.target.value }))}
          />
          {/* 快捷键提示只是说明，真正的监听在页面级 useEffect 里 */}
          {/* kbd 元素自带语义，读屏器会播报为按键提示；
              与全局快捷键监听互不依赖，改文案不会影响功能。 */}
          <kbd>Ctrl K</kbd>
        </div>
      </div>
    </div>
  );
}
