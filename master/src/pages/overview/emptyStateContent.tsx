// 首页空态的文案与操作生成器：把四层判断从主组件里搬出来。
// 返回纯数据（含 JSX 按钮），主组件只负责渲染，不再堆叠 if 分支。
// 这里只生成纯数据与按钮节点，不引入任何状态或请求。
import type { Dispatch, SetStateAction } from "react";
import { Link } from "react-router-dom";
import { Button } from "../../components/ui/button";
import type { FilterState } from "../../lib/sessionFilter";
import { INITIAL_FILTER } from "../../lib/sessionFilter";
import { IconInbox, IconPlus, IconSliders, IconWarning } from "../../components/icons";
import type { EmptyStateView } from "./EmptyState";
import { summarizeError } from "./helpers";

// 图标尺寸统一用常量，避免四处重复写 class 字符串。
/** 空态图标统一尺寸类名。 */
const EMPTY_ICON_CLASS = "i-20";

// 入参包含数据、筛选状态和两个写操作，足以覆盖所有空态分支。
/** 生成空态所需的运行时状态。 */
export interface EmptyStateInput {
  /** 首轮数据是否仍在加载 */
  loading: boolean;
  /** 最近一次加载错误 */
  error: string | null;
  /** 会话总数（含离线） */
  sessionCount: number;
  /** 远程目标总数（SSH / RDP）；与会话合并判定真正空表（W18） */
  targetCount: number;
  /** 当前在线会话数 */
  onlineCount: number;
  /** 「仅在线」开关是否打开 */
  onlineOnly: boolean;
  /** 重新拉取会话 */
  refresh: () => Promise<void>;
  /** 写入筛选状态（用于「显示历史会话」和「清除筛选」） */
  setFilter: Dispatch<SetStateAction<FilterState>>;
  /** 打开新建会话表单；空表时它是唯一能立刻见效的动作 */
  onCreateRemote: () => void;
}

/**
 * 按优先级生成空态：加载中 → 加载失败 → 无会话 → 无在线会话 → 筛选无结果。
 * 只有真正无数据时才占用空态位置，避免筛选为空时误报连接问题。
 */
// 判定顺序固定：加载中优先于错误，错误优先于无数据，最后才看筛选。
export function buildEmptyState(input: EmptyStateInput): EmptyStateView {
  // 解构一次，后续分支只读局部变量，避免反复访问 input。
  const { loading, error, sessionCount, targetCount, onlineCount, onlineOnly, refresh, setFilter, onCreateRemote } = input;
  const totalHosts = sessionCount + targetCount;

  // 首轮加载没有旧数据可展示，空态先告诉用户正在读取。
  if (loading) {
    return {
      icon: <IconInbox className={EMPTY_ICON_CLASS} />,
      // 加载态不提供操作按钮，避免用户在数据未到时误触。
      title: "正在读取会话",
      detail: "正在读取真实会话数据，请稍候。",
      actions: [],
      foot: "加载中…",
      isError: false,
    };
  }
  // 只有确实没有任何主机数据时才把错误当空态；有旧数据时页面仍展示旧表。
  if (error && totalHosts === 0) {
    return {
      icon: <IconWarning className={EMPTY_ICON_CLASS} />,
      // 错误态使用警示图标，并保留可执行的重试按钮。
      title: "无法加载会话",
      detail: "请稍后重试：" + summarizeError(error),
      // 重试只重新拉取列表，不改变当前筛选条件。
      actions: [
        <Button key="retry" variant="soft" onClick={() => void refresh()}>
          重试
        </Button>,
      ],
      foot: "加载失败",
      isError: true,
    };
  }
  // 没有 Agent 也没有远程目标才算空表（W18）；仅有远程目标时交由下方筛选空态提示重置筛选。
  if (totalHosts === 0) {
    return {
      icon: <IconInbox className={EMPTY_ICON_CLASS} />,
      // 无会话态沿用普通收件箱图标，语气保持中性。
      title: "还没有任何会话",
      detail: "起一个监听器、生成载荷，等 agent 回连；也可以直接添加 SSH / RDP 会话。",
      // 两个出口并列：直接加会话，或先去监听管理起监听器。
      actions: [
        <Button key="create" variant="primary" onClick={onCreateRemote}>
          <IconPlus className="i-14" />
          新建会话
        </Button>,
        <Button key="listeners" variant="soft" asChild>
          <Link to="/listeners">
            <IconSliders className="i-14" />
            去监听管理
          </Link>
        </Button>,
      ],
      foot: "暂无会话",
      isError: false,
    };
  }
  // 只看在线时可能全部被过滤掉，此时提供「显示历史会话」而不是清除搜索。
  if (onlineOnly && onlineCount === 0) {
    return {
      icon: <IconInbox className={EMPTY_ICON_CLASS} />,
      // 在线筛选为空属于正常状态，不需要使用错误样式。
      title: "暂无在线会话",
      detail: "当前没有 agent 在线，历史会话 " + sessionCount + " 条已隐藏。",
      // 关闭仅在线开关即可恢复全部历史会话，不修改搜索关键词。
      actions: [
        <Button key="history" variant="soft" onClick={() => setFilter((prev) => ({ ...prev, onlineOnly: false }))}>
          显示历史会话
        </Button>,
      ],
      foot: "暂无在线会话",
      isError: false,
    };
  }
  // 走到这里说明有数据但筛选为空，提供一键清除筛选。
  // 五个分支的返回值结构一致，调用方无需按状态区分字段。
  return {
    icon: <IconInbox className={EMPTY_ICON_CLASS} />,
    // 搜索或筛选无结果同样不是错误，只提示调整条件。
    title: "没有匹配的会话",
    detail: "调整筛选条件或搜索关键词后重试。",
    // 清除筛选回到初始值，包括搜索词、在线开关与分页偏移。
    actions: [
      <Button key="clear" variant="soft" onClick={() => setFilter(INITIAL_FILTER)}>
        清除筛选
      </Button>,
    ],
    // 页脚沿用简短摘要，避免在空态里重复整段说明。
    foot: "没有匹配的会话",
    isError: false,
  };
}
