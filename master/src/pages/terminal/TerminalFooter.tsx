// 终端输入行：提示符 + 输入框 + 执行按钮。
// 单独拆出来是为了让独立页面与工作台内嵌共享同一套行为，主组件只留状态与副作用。
import type { KeyboardEvent, RefObject } from "react";
import { Input } from "../../components/ui/input";
import { Button } from "../../components/ui/button";

/** 输入行入参。 */
export interface TerminalFooterProps {
  /** 受控输入值 */
  input: string;
  /** 输入框引用：页面挂载时聚焦、清屏后回焦 */
  inputRef: RefObject<HTMLInputElement>;
  /** 是否已有可用目标 */
  hasTarget: boolean;
  /** 是否有一条命令正在执行 */
  pending: boolean;
  /** 输入变化 */
  onChange: (value: string) => void;
  /** 回车 / 上下键翻历史 */
  onKeyDown: (event: KeyboardEvent<HTMLInputElement>) => void;
  /** 下发当前输入 */
  onSubmit: () => void;
}

/** 渲染终端输入行。 */
export function TerminalFooter({
  input,
  inputRef,
  hasTarget,
  pending,
  onChange,
  onKeyDown,
  onSubmit,
}: TerminalFooterProps) {
  return (
    <div className="term-foot">
      <span className="term-prompt mono">›</span>
      <Input
        ref={inputRef}
        className="term-input"
        value={input}
        placeholder={hasTarget ? "输入命令后回车，例如 whoami" : "请先选择会话"}
        disabled={!hasTarget}
        onChange={(event) => onChange(event.target.value)}
        onKeyDown={onKeyDown}
        spellCheck={false}
        autoComplete="off"
      />
      <Button
        variant="primary"
        type="button"
        disabled={!hasTarget || pending || !input.trim()}
        onClick={onSubmit}
      >
        {pending ? "执行中…" : "执行"}
      </Button>
    </div>
  );
}
