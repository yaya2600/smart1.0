// 首页面板头：会话页签 + 仅在线开关 + 搜索框 + 新建远程入口；远程页签换成刷新 / 新建。
// 只负责渲染与回调，筛选状态由页面持有。
// 只引类型：本组件不持有 state，setFilter 的写入函数由页面传入。
// Dispatch<SetStateAction<T>> 与 useState 的 setter 完全同签名，页面可直接透传。
import type { Dispatch, SetStateAction } from "react";
import { Plus, RefreshCw } from "lucide-react";
import { Button } from "../../../components/ui/button";
import { Input } from "../../../components/ui/input";
import type { RemoteProtocol } from "../../../lib/remoteApi";
import type { FilterState, OverviewTab } from "../../../lib/sessionFilter";
import { IconSearch } from "../../../components/icons";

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
  /** 按指定协议新建远程目标；页面负责切到对应页签并弹表单 */
  onCreateRemote: (protocol: RemoteProtocol) => void;
  /** 重新读取远程目标列表（仅在 SSH / RDP 页签可用） */
  onRefreshRemote: () => void;
}

/** 渲染面板头。 */
// 入参全部来自页面：筛选值、写入通道、页签数据与两个远程动作，
// 组件内部零状态，任何交互都立刻回写到页面持有的 filter。
export function OverviewHeader({
  filter,
  setFilter,
  tabs,
  onlineCount,
  switchTab,
  onCreateRemote,
  onRefreshRemote,
}: OverviewHeaderProps) {
  // 远程页签共用同一套工具区：会话的搜索 / 在线开关对目标列表没有意义，直接换掉
  const isRemoteTab = filter.tab === "ssh" || filter.tab === "rdp";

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
            <button
              key={tab.key}
              // data-tab 供 CSS 按系统 / 协议着色（Windows 蓝、Linux 橙、SSH / RDP 各自一色）
              data-tab={tab.key}
              className={filter.tab === tab.key ? "seg is-active" : "seg"}
              role="tab"
              aria-selected={filter.tab === tab.key}
              tabIndex={filter.tab === tab.key ? 0 : -1}
              onClick={() => switchTab(tab.key)}
            >
              {/* 文案与计数之间不留空格，计数由 CSS 控制间距 */}
              {tab.label}
              <span className="seg-count">{tab.count}</span>
            </button>
          ))}
        </div>
      </div>

      {/* 工具区：会话页签是「仅在线 + 搜索 + 新建 SSH / RDP」，远程页签是「刷新 + 新建连接」 */}
      <div className="tools">
        {isRemoteTab ? (
          <>
            {/* 刷新失败由页面 Toast 提示；这里只负责触发，不持有 loading 状态 */}
            <Button type="button" size="sm" variant="ghost" onClick={onRefreshRemote}>
              <RefreshCw className="size-4" />
              刷新
            </Button>
            <Button
              type="button"
              size="sm"
              variant="primary"
              onClick={() => onCreateRemote(filter.tab as RemoteProtocol)}
            >
              <Plus className="size-4" />
              新建连接
            </Button>
          </>
        ) : (
          <>
            {/* role=switch + aria-checked 让它对读屏器表现为开关而非按钮；
                点击只翻转一个布尔字段，其余筛选条件保持不变。 */}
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
                <span className="online-knob" />
              </span>
              <span>仅在线</span>
              {/* 数字与页签计数口径不同：这里始终是在线总数，不随页签裁剪 */}
              <span className="online-count">{onlineCount}</span>
            </button>
            {/* 搜索是受控输入：每次按键都写回页面 filter，
                过滤在 useMemo 里完成，不在输入框上做防抖。 */}
            <div className="search-box">
              <IconSearch className="i-14" />
              <Input
                type="search"
                // 占位文案说明可搜索的三个维度，与 sessionFilter 的匹配字段一致
                placeholder="搜索主机、用户或 IP"
                aria-label="搜索会话"
                autoComplete="off"
                value={filter.q}
                onChange={(event) => setFilter((prev) => ({ ...prev, q: event.target.value }))}
              />
            </div>
            {/* 新建入口放在搜索后面：待在会话页签也能直接建目标，
                点击会切到对应协议页签并弹表单，保存后就地看到新目标。 */}
            <Button
              type="button"
              size="sm"
              variant="ghost"
              aria-label="新建 SSH 目标"
              onClick={() => onCreateRemote("ssh")}
            >
              <Plus className="size-4" />
              SSH
            </Button>
            <Button
              type="button"
              size="sm"
              variant="ghost"
              aria-label="新建 RDP 目标"
              onClick={() => onCreateRemote("rdp")}
            >
              <Plus className="size-4" />
              RDP
            </Button>
          </>
        )}
      </div>
    </div>
  );
}
