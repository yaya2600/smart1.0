//! 输入框底栏：模型选择 pill 与停止 / 发送按钮，固定排在同一行。
//!
//! AI 面板默认只有 240px，放不下「供应商 + 模型」两个下拉，
//! 因此合并成一个 pill：显示「供应商 · 模型」，菜单里按供应商分组列模型。
//! 选择任一项会同时切换供应商与模型，减少一次点击。

import { Button } from "../../../components/ui/button";
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectLabel,
  SelectTrigger,
} from "../../../components/ui/select";
import type { AiProvider } from "../../../lib/aiRunTypes";
import { setConversationModel, setConversationProvider, stopActiveAiRun } from "../../../lib/aiChatStore";

/** 底栏入参。 */
export interface ComposerToolbarProps {
  /** 供应商目录；空数组表示 AI 设置还没配。 */
  providers: AiProvider[];
  /** 当前生效的供应商；null 表示无可用项。 */
  provider: AiProvider | null;
  /** 当前生效的模型；null 表示无可用项。 */
  model: string | null;
  /** 状态读取是否在途；读取期间禁用 pill，避免选到过期列表。 */
  statusLoading: boolean;
  /** 当前是否有 run 正在执行。 */
  running: boolean;
  /** 停止请求是否在途。 */
  stopping: boolean;
  /** 启动请求是否在途。 */
  sending: boolean;
  /** 当前是否允许发送；由 ChatBody 统一判定。 */
  canSend: boolean;
}

/** pill 触发按钮外观：胶囊、单行、字号比正文小，占满左侧剩余宽度。 */
const PILL_TRIGGER_CLASS =
  "h-6 w-full min-w-0 gap-1 rounded-full border-line bg-surface px-2.5 text-[11px] shadow-none";

/** 选项值与供应商 id 的分隔符：模型名里不会出现竖线，取第一个竖线切分即可。 */
const VALUE_SEP = "|";

/** 选项值编码：`供应商id|模型名`，供一次选择同时写入两个字段。 */
function encodeValue(providerId: string, modelName: string): string {
  return providerId + VALUE_SEP + modelName;
}

/** 输入框底栏。 */
export function ComposerToolbar(props: ComposerToolbarProps) {
  const { providers, provider, model, statusLoading, running, stopping, sending, canSend } = props;

  // 当前值：供应商或模型缺一就置空，让 Radix 回到未选中状态。
  const currentValue = provider !== null && model !== null ? encodeValue(provider.id, model) : "";

  // pill 文案：宽度不够时由 CSS 截断，但至少能看清供应商名。
  const pillLabel =
    provider === null
      ? "未配置模型"
      : `${provider.label || provider.id} · ${model ?? "未选模型"}`;

  /** 选择模型项：先切供应商，再写模型（供应商切换会重置模型，顺序不能反）。 */
  const handlePick = (next: string) => {
    const cut = next.indexOf(VALUE_SEP);
    if (cut <= 0) return;
    setConversationProvider(next.slice(0, cut));
    setConversationModel(next.slice(cut + 1));
  };

  return (
    // 三个元素固定同一行：模型 pill 吃掉左侧剩余宽度，动作按钮贴右。
    <div className="flex items-center justify-between gap-2">
      <div className="flex min-w-0 flex-1 items-center">
        <Select
          // 传空串而不是 undefined：Radix 把空串同样当作未选中显示 placeholder，
          // 但保持受控身份，避免供应商列表加载完成后从非受控切到受控的警告。
          value={currentValue}
          onValueChange={handlePick}
          disabled={providers.length === 0 || statusLoading}
        >
          <SelectTrigger className={PILL_TRIGGER_CLASS} aria-label="选择供应商与模型">
            {/* 不用 SelectValue：这里要显示「供应商 · 模型」的组合文案。 */}
            <span className="min-w-0 flex-1 truncate text-left">{pillLabel}</span>
          </SelectTrigger>
          <SelectContent>
            {providers.map((item) => (
              <SelectGroup key={item.id}>
                <SelectLabel>
                  {item.label || item.id}
                  {item.available ? "" : "（缺少密钥）"}
                </SelectLabel>
                {item.models.length === 0 ? (
                  <SelectItem value={encodeValue(item.id, "")} disabled>
                    无可用模型
                  </SelectItem>
                ) : (
                  item.models.map((name) => (
                    <SelectItem
                      key={name}
                      value={encodeValue(item.id, name)}
                      disabled={!item.available && item.id !== provider?.id}
                    >
                      {name}
                    </SelectItem>
                  ))
                )}
              </SelectGroup>
            ))}
          </SelectContent>
        </Select>
      </div>

      <div className="flex shrink-0 items-center gap-2">
        {running ? (
          <Button
            variant="soft"
            size="sm"
            type="button"
            onClick={() => void stopActiveAiRun()}
            disabled={stopping}
          >
            {/* 停止请求在途时保持禁用并换文案，给出明确反馈。 */}
            {stopping ? "停止中…" : "停止"}
          </Button>
        ) : null}
        {/* 发送按钮跟随 canSend 禁用；发送在途显示「发送中…」，
            防止重复提交产生两条并行指令。 */}
        <Button variant="primary" size="sm" type="submit" disabled={!canSend}>
          {sending ? "发送中…" : running ? "排队发送" : "发送"}
        </Button>
      </div>
    </div>
  );
}
