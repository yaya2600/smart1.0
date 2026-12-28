// 单个 AI 供应商的编辑块。
//
// 只负责渲染与把改动冒泡给父组件；不做校验、不发请求、不碰 Tauri。
// 已落库的行 ID 锁定（改 ID 等于换一个供应商，旧密钥会留在库里），
// 新增行可以随便起名。密钥输入框永远从空开始：库里的 key 不回传界面，
// 只显示后端给的末四位。
import { Button } from "../../components/ui/button";
import { Input } from "../../components/ui/input";
import { Textarea } from "../../components/ui/textarea";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "../../components/ui/select";
import type { SecretStatus } from "../../lib/aiSettingsApi";
import { splitList, type ProviderDraft, type VisionMode } from "./draft";

/** 协议下拉的选项；value 与后端 KINDS 常量一致。 */
const KIND_OPTIONS: Array<{ value: ProviderDraft["kind"]; label: string }> = [
  { value: "openai", label: "OpenAI 兼容" },
  { value: "anthropic", label: "Anthropic 原生" },
];

/** 视觉能力三态下拉选项。 */
const VISION_OPTIONS: Array<{ value: VisionMode; label: string }> = [
  { value: "auto", label: "跟随协议默认" },
  { value: "on", label: "开启（支持看图）" },
  { value: "off", label: "关闭（仅纯文本）" },
];

/** 默认模型占位：模型列表为空时下拉没有可选项。 */
const EMPTY_MODEL = "（先填模型列表）";

export function ProviderEditor({
  draft,
  status,
  canRemove,
  onChange,
  onRemove,
}: {
  /** 当前编辑中的草稿 */
  draft: ProviderDraft;
  /** 该供应商的密钥状态；新行或未配置时为 undefined */
  status?: SecretStatus;
  /** 是否允许删除（至少保留一个供应商） */
  canRemove: boolean;
  /** 单字段改动：浅合并回草稿 */
  onChange: (patch: Partial<ProviderDraft>) => void;
  /** 删除本条供应商 */
  onRemove: () => void;
}) {
  // 模型候选：跟着模型列表输入实时变化，默认模型下拉不会出现“悬空值”
  const models = splitList(draft.modelsText);
  const defaultModel = models.includes(draft.defaultModel) ? draft.defaultModel : (models[0] ?? "");

  return (
    <section className="system-group" aria-label={`供应商 ${draft.id || "未命名"}`}>
      {/* 标题行：ID + 密钥状态 + 删除 */}
      <div className="flex flex-wrap items-center justify-between gap-3">
        <h3 className="system-heading">{draft.isNew ? "新增供应商" : `供应商 · ${draft.id || "未命名"}`}</h3>
        <div className="flex items-center gap-3">
          <span className="form-hint">
            {status?.hasKey === true
              ? `已存密钥 ••••${status.tail4 ?? ""}（明文）`
              : "未存密钥，将回落到环境变量或密钥文件"}
          </span>
          <Button variant="danger-soft" size="sm" type="button" disabled={!canRemove} onClick={onRemove}>
            删除
          </Button>
        </div>
      </div>

      {/* 第一行：ID 与显示名 */}
      <div className="field-row is-even">
        <label className="field">
          <span className="field-label">供应商 ID</span>
          <Input
            value={draft.id}
            disabled={!draft.isNew}
            spellCheck={false}
            placeholder="例如 deepseek"
            onChange={(event) => onChange({ id: event.target.value })}
          />
          <p className="form-hint">
            {draft.isNew ? "保存后作为密钥条目的后缀，建议用英文与短横线" : "已落库，不能改名"}
          </p>
        </label>
        <label className="field">
          <span className="field-label">显示名称</span>
          <Input
            value={draft.label}
            placeholder="留空则用 ID"
            onChange={(event) => onChange({ label: event.target.value })}
          />
          <p className="form-hint">只影响界面上看到的名字</p>
        </label>
      </div>

      {/* 第二行：协议、默认模型与视觉能力 */}
      <div className="field-row is-three">
        <div className="field">
          <span className="field-label">协议</span>
          <Select
            value={draft.kind}
            onValueChange={(value) => onChange({ kind: value === "anthropic" ? "anthropic" : "openai" })}
          >
            <SelectTrigger>
              <SelectValue placeholder="选择协议" />
            </SelectTrigger>
            <SelectContent>
              {KIND_OPTIONS.map((option) => (
                <SelectItem key={option.value} value={option.value}>
                  {option.label}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
          <p className="form-hint">OpenAI 兼容走 /chat/completions，Anthropic 走原生消息接口</p>
        </div>
        <div className="field">
          <span className="field-label">默认模型</span>
          <Select
            value={defaultModel}
            disabled={models.length === 0}
            onValueChange={(value) => onChange({ defaultModel: value })}
          >
            <SelectTrigger>
              <SelectValue placeholder={EMPTY_MODEL} />
            </SelectTrigger>
            <SelectContent>
              {models.map((model) => (
                <SelectItem key={model} value={model}>
                  {model}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
          <p className="form-hint">新会话默认用这个模型</p>
        </div>
        <div className="field">
          <span className="field-label">视觉能力</span>
          <Select
            value={draft.vision}
            onValueChange={(value) =>
              onChange({ vision: value === "on" || value === "off" ? value : "auto" })
            }
          >
            <SelectTrigger>
              <SelectValue placeholder="跟随协议默认" />
            </SelectTrigger>
            <SelectContent>
              {VISION_OPTIONS.map((option) => (
                <SelectItem key={option.value} value={option.value}>
                  {option.label}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
          <p className="form-hint">
            {draft.kind === "anthropic"
              ? "默认开启；不支持图片的兼容代理可选关闭"
              : "默认关闭；GPT-4o / Gemini / Qwen-VL 等多模态模型可选开启"}
          </p>
        </div>
      </div>

      {/* 接口基址 */}
      <label className="field">
        <span className="field-label">接口基址 BaseUrl</span>
        <Input
          value={draft.baseUrl}
          spellCheck={false}
          placeholder="https://api.deepseek.com/v1"
          onChange={(event) => onChange({ baseUrl: event.target.value })}
        />
        <p className="form-hint">填到 /v1 为止，末尾不要带斜杠</p>
      </label>

      {/* 模型列表 */}
      <label className="field">
        <span className="field-label">模型列表</span>
        <Textarea
          value={draft.modelsText}
          spellCheck={false}
          placeholder={"deepseek-chat\ndeepseek-reasoner"}
          onChange={(event) => onChange({ modelsText: event.target.value })}
        />
        <p className="form-hint">每行一个，也可以用逗号或顿号分隔</p>
      </label>

      {/* token 预算：单次上限必填，其余留空表示走供应商默认 */}
      <div className="field-row is-three">
        <label className="field">
          <span className="field-label">单次回复上限</span>
          <Input
            value={draft.maxTokens}
            inputMode="numeric"
            onChange={(event) => onChange({ maxTokens: event.target.value })}
          />
        </label>
        <label className="field">
          <span className="field-label">上下文窗口</span>
          <Input
            value={draft.contextWindowTokens}
            inputMode="numeric"
            placeholder="留空=默认"
            onChange={(event) => onChange({ contextWindowTokens: event.target.value })}
          />
        </label>
        <label className="field">
          <span className="field-label">输出预留</span>
          <Input
            value={draft.outputReserveTokens}
            inputMode="numeric"
            placeholder="留空=默认"
            onChange={(event) => onChange({ outputReserveTokens: event.target.value })}
          />
        </label>
      </div>

      {/* 价格：只用于费用预估，留空则不参与计算 */}
      <div className="field-row is-three">
        <label className="field">
          <span className="field-label">输入价 / 百万 token</span>
          <Input
            value={draft.inputPricePerMillion}
            inputMode="decimal"
            placeholder="留空=不计价"
            onChange={(event) => onChange({ inputPricePerMillion: event.target.value })}
          />
        </label>
        <label className="field">
          <span className="field-label">输出价 / 百万 token</span>
          <Input
            value={draft.outputPricePerMillion}
            inputMode="decimal"
            placeholder="留空=不计价"
            onChange={(event) => onChange({ outputPricePerMillion: event.target.value })}
          />
        </label>
        <label className="field">
          <span className="field-label">缓存输入价 / 百万 token</span>
          <Input
            value={draft.cachedInputPricePerMillion}
            inputMode="decimal"
            placeholder="留空=不计价"
            onChange={(event) => onChange({ cachedInputPricePerMillion: event.target.value })}
          />
        </label>
      </div>

      {/* 密钥：只写不读 */}
      <label className="field">
        <span className="field-label">API 密钥</span>
        <Input
          type="password"
          autoComplete="off"
          value={draft.key}
          placeholder={status?.hasKey === true ? "留空=保持已存密钥" : "粘贴新密钥"}
          onChange={(event) => onChange({ key: event.target.value })}
        />
        <p className="form-hint">
          明文写入本地 .sqlite 文件；留空不改动已存密钥。环境变量 {draft.apiKeyEnv || "未设置"}
          {draft.apiKeyFile !== "" ? `，密钥文件 ${draft.apiKeyFile}` : ""} 仍作为回落来源。
        </p>
      </label>
    </section>
  );
}
