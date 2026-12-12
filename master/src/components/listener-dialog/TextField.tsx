// 监听器表单的通用文本字段：统一 label、必填标记、错误提示与无障碍属性。
// 从原 ListenerDialog.tsx 抽出，供新建弹窗复用；后续若加编辑模式也直接复用。
import type { ChangeEvent, ReactNode } from "react";
import { Input } from "../ui/input";

/** 文本字段入参。 */
export interface TextFieldProps {
  /** input 的 id，同时作为 label 的 htmlFor 与错误文本 id 前缀 */
  id: string;
  /** 中文标签 */
  label: string;
  /** 当前值（受控） */
  value: string;
  /** 值变化回调 */
  onChange: (next: string) => void;
  /** 字段级错误；存在时输入框标红并展示 */
  error?: string;
  /** 是否必填，决定是否渲染「必填」角标 */
  required?: boolean;
  /** 占位提示 */
  placeholder?: string;
  /** 是否使用等宽字体（地址、端口、路径类字段） */
  mono?: boolean;
  /** 移动端键盘类型提示 */
  inputMode?: "numeric";
  /** 字段下方的灰色说明；有错误时不显示，避免两条提示打架 */
  hint?: string;
  /** 是否自动聚焦 */
  autoFocus?: boolean;
  /** 是否只读 */
  readOnly?: boolean;
  /** 输入框右侧可选操作按钮（例如文件浏览按钮） */
  action?: ReactNode;
}

export function TextField({
  id,
  label,
  value,
  onChange,
  error,
  required = false,
  placeholder,
  mono = false,
  inputMode,
  hint,
  autoFocus = false,
  readOnly = false,
  action,
}: TextFieldProps) {
  const errorId = `${id}Error`;
  const className = [mono ? "mono" : "", error ? "is-invalid" : ""].filter(Boolean).join(" ");

  /** 输入事件：只把字符串交给父级，父级负责清空该字段旧错误。 */
  const handleChange = (event: ChangeEvent<HTMLInputElement>) => {
    onChange(event.target.value);
  };

  return (
    <div className="field">
      <label htmlFor={id}>
        {label}
        {required ? <span className="req">必填</span> : null}
      </label>
      <div className={action ? "flex items-center gap-1.5" : undefined}>
        <Input
          id={id}
          className={className}
          value={value}
          placeholder={placeholder}
          autoComplete="off"
          spellCheck={false}
          autoFocus={autoFocus}
          inputMode={inputMode}
          readOnly={readOnly}
          aria-readonly={readOnly ? "true" : undefined}
          aria-describedby={error ? errorId : undefined}
          aria-invalid={error ? "true" : undefined}
          onChange={handleChange}
        />
        {action}
      </div>
      {hint && !error ? <p className="form-hint">{hint}</p> : null}
      <p className={error ? "field-error is-visible" : "field-error"} id={errorId}>
        {error ?? ""}
      </p>
    </div>
  );
}
