//! 输入框底栏：供应商 / 模型 pill 与停止 / 发送按钮，固定排在同一行。
//!
//! 从 Composer 拆出来，让 Composer 只保留「草稿 + 斜杠命令 + 提交」，
//! 两份文件都留在可读行数内；这里不读仓库状态，全部字段由父级传入。

import { Button } from "../../../components/ui/button";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "../../../components/ui/select";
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
  /** 状态读取是否在途；读取期间禁用两个 pill，避免选到过期列表。 */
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

/** pill 触发按钮的公共外观：圆角胶囊、单行、比正文更小的字号。 */
// 用 tailwind-merge 覆盖 SelectTrigger 默认的 h-9 / w-full / 直角，
// 视觉上像 Codex 输入框底部的模型标签，而不是表单下拉框。
const PILL_TRIGGER_CLASS =
  "h-6 w-auto max-w-[150px] min-w-0 gap-1 rounded-full border-line bg-surface px-2.5 text-[11px] shadow-none";

/** 输入框底栏。 */
export function ComposerToolbar(props: ComposerToolbarProps) {
  const { providers, provider, model, statusLoading, running, stopping, sending, canSend } = props;

  return (
    // 三个元素固定同一行：两个 pill 在左、动作按钮在右。
    // 宽度不够时由 pill 截断，不允许把发送按钮挤到下一行。
    <div className="flex items-center justify-between gap-2">
      <div className="flex min-w-0 items-center gap-2">
        {/* 供应商 pill：不可用项仍列出但禁用，避免用户以为它消失了。 */}
        <Select
          // 传空串而不是 undefined：Radix 把空串同样当作未选中显示 placeholder，
          // 但保持受控身份，避免供应商列表加载完成后从非受控切到受控的警告。
          value={provider?.id ?? ""}
          onValueChange={setConversationProvider}
          disabled={providers.length === 0 || statusLoading}
        >
          <SelectTrigger className={PILL_TRIGGER_CLASS} aria-label="选择 LLM 供应商">
            <SelectValue placeholder={providers.length === 0 ? "未配置供应商" : "选择供应商"} />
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

        {/* 模型 pill：只列当前供应商声明的名字；供应商不可用时整体禁用。 */}
        <Select
          value={model ?? ""}
          onValueChange={setConversationModel}
          disabled={provider === null || !provider.available || provider.models.length === 0}
        >
          <SelectTrigger className={PILL_TRIGGER_CLASS} aria-label="选择模型">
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
