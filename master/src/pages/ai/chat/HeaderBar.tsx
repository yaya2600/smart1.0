//! 对话页顶栏：当前会话标题、供应商与模型选择，以及刷新/蒸馏/新建入口。
//!
//! 选择动作直接写回模块仓库，顶栏本身不持有状态，切页不会丢选择。

import { IconTerminal } from "../../../components/icons";
import { Button } from "../../../components/ui/button";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "../../../components/ui/select";
import { setConversationModel, setConversationProvider } from "../../../lib/aiChatStore";
import type { AiProvider } from "../../../lib/aiRunTypes";

/** 顶栏入参：只收展示所需的值与三个点击回调。 */
// 入参刻意只保留「展示值 + 回调」：顶栏不读模块状态，
// 因此可以在任何页面复用，也便于用静态 props 做快照测试。
export interface ChatHeaderBarProps {
  /** 当前会话标题。 */
  title: string;
  /** 供应商目录；空数组表示 profile 还没配。 */
  providers: AiProvider[];
  /** 当前生效的供应商；null 表示无可用项。 */
  provider: AiProvider | null;
  /** 当前生效的模型；null 表示无可用项。 */
  model: string | null;
  /** 状态读取是否在途，用于禁用按钮。 */
  statusLoading: boolean;
  /** 是否绑定知识库，决定「蒸馏本会话」是否可用。 */
  hasKnowledge: boolean;
  /** 当前会话是否已有消息。 */
  hasTurns: boolean;
  /** 是否有 run 正在执行；执行中不允许蒸馏。 */
  running: boolean;
  /** 刷新 AI 状态。 */
  onRefresh: () => void;
  /** 打开蒸馏弹窗。 */
  onDistill: () => void;
  /** 新建会话。 */
  onNewConversation: () => void;
}

/** 顶栏本体。 */
// 组件不持有选择状态：下拉框的值直接来自仓库快照，
// onChange 也只调用仓库动作，切页后选择自然保留。
export function ChatHeaderBar(props: ChatHeaderBarProps) {
  // 只解构渲染直接要用的字段，其余判定在下方按语义算，避免模板里堆条件。
  const { title, providers, provider, model, statusLoading } = props;

  // 蒸馏按钮的禁用原因同时写进 title，鼠标悬停即可看到。
  // 蒸馏需要同时满足：知识库已绑定、当前没有 run 在执行、会话里已有内容。
  // 三者缺一都会让蒸馏请求没有意义，所以统一在这里判定。
  // 蒸馏是只读操作，但仍要求当前没有在途 run：否则摘要会漏掉后半段输出。
  const distillDisabled = !props.hasKnowledge || props.running || !props.hasTurns;
  // 悬停提示按「未绑定知识库 → 执行中」的优先序取值，只解释第一个原因。
  // 两个条件都满足时返回 undefined，按钮可用，不需要额外提示。
  const distillTitle = !props.hasKnowledge
    ? "teamserver 未绑定知识库"
    : props.running
      ? "当前指令执行中，结束后再蒸馏"
      : undefined;

  // 顶栏只占一行：左标题、中选择器、右动作，窄屏时标题先被压缩。
  // 选择器宽度由 ai-chat-select 固定，供应商名字长短不影响整行布局。
  return (
    // 顶部结构沿用面板规范：左侧标题与选择器，右侧动作按钮。
    <div className="panel-head">
      {/* 标题为空时仍渲染占位容器，保证左侧宽度稳定，不随会话切换跳动。 */}
      {/* 标题组可能很长：标题本身用单行省略，完整内容放进 title 提示。 */}
      <div className="panel-title-group">
        <span className="panel-title">
          <IconTerminal className="i-14" /> AI 对话
        </span>
        <span className="ai-chat-current-title" title={title}>
          {title}
        </span>
        {/* 供应商下拉列出全部目录项，不可用的标记为缺少密钥但仍可见。 */}
        {/* 模型下拉只列当前供应商的模型，切换供应商时整组选项会重建。 */}
        {/* 两个下拉框紧邻展示，供应商变化会立即触发模型回落。 */}
        <div className="ai-chat-selects">
          <label className="ai-chat-select-field">
            <span>LLM</span>
            {/* 空值代表「未配置」；Radix 不接受空字符串选项，改用 placeholder 表达。 */}
            {/* 不可用的供应商仍列出但禁用，避免用户以为它消失了。 */}
            <Select
              value={provider?.id ?? undefined}
              onValueChange={setConversationProvider}
              disabled={providers.length === 0 || statusLoading}
            >
              <SelectTrigger className="h-7 w-[150px] px-2 text-[11px]" aria-label="选择 LLM 供应商">
                <SelectValue placeholder={providers.length === 0 ? "未配置" : "选择供应商"} />
              </SelectTrigger>
              <SelectContent>
                {providers.map((item) => (
                  <SelectItem
                    key={item.id}
                    value={item.id}
                    disabled={!item.available && item.id !== provider?.id}
                  >
                    {item.label || item.id}
                    {item.available ? "" : "（缺少密钥）"}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </label>
          <label className="ai-chat-select-field">
            <span>模型</span>
            {/* 模型下拉只列当前供应商声明的名字；供应商不可用时整体禁用。 */}
            <Select
              value={model ?? undefined}
              onValueChange={setConversationModel}
              disabled={provider === null || !provider.available || provider.models.length === 0}
            >
              <SelectTrigger className="h-7 w-[150px] px-2 text-[11px]" aria-label="选择模型">
                <SelectValue placeholder="无可用模型" />
              </SelectTrigger>
              <SelectContent>
                {provider?.models.map((name) => (
                  <SelectItem key={name} value={name}>
                    {name}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </label>
        </div>
      </div>
      {/* 刷新与新建在执行中也保持可用：它们不改变当前 run 的状态机。 */}
      {/* 只有蒸馏受执行状态限制，因为摘要必须读到完整的轮次内容。 */}
      {/* 三个动作都是「刷新/进入下一步」，不改变当前 run； */}
      {/* 因而执行中也不禁用刷新与新建。 */}
      <div className="panel-actions">
        <Button
          variant="soft"
          type="button"
          // 刷新只重读供应商目录与可用性，不触碰会话与 run。
          onClick={props.onRefresh}
          disabled={statusLoading}
        >
          {statusLoading ? "读取中…" : "刷新状态"}
        </Button>
        <Button
          variant="soft"
          type="button"
          onClick={props.onDistill}
          disabled={distillDisabled}
          title={distillTitle}
        >
          {/* 悬停提示只在本按钮禁用时出现，可用状态下 title 为空。 */}
          {/* 提示文案由上方的 distillTitle 计算，这里只负责挂到 DOM 上。 */}
          {/* 禁用原因写在 title 上：图标按钮没有文字时，悬停提示是唯一解释。 */}
          蒸馏本会话
        </Button>
        <Button variant="primary" type="button" onClick={props.onNewConversation}>
          新会话
        </Button>
      </div>
    </div>
  );
}
