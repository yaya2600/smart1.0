// 脚本执行区：目标会话选择、执行按钮与一次性输出视图。
//
// 数据流向：
//   目标 <select> → onSelectAgent(id) → useScriptRun.selectAgent
//   「执行脚本」   → onRun()          → useScriptRun.run(draft) → agent_exec
//   输出数组       → outputs          → 本组件只负责渲染与贴底滚动
//
// 输出由 useScriptRun 一次取回（wait=true），组件不持有轮询定时器；
// 错误用输出区中央浮层展示，不挤在按钮后面，避免长命令把提示推走。
//
// 三种视觉状态：
// - 空输出：显示引导文案，按当前目标是否为 Windows 给出不同提示；
// - 有输出：按 kind 着色，command 行带前缀，exit 行只在非零时出现；
// - 有错误：浮层压住输出区中央，关闭后 error 输出行仍然保留。

import { useEffect, useRef } from "react";
import { Button } from "../../components/ui/button";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "../../components/ui/select";
import { IconClose, IconWarning } from "../../components/icons";
import { isWindowsSession } from "../../lib/scriptLibrary";
import type { ScriptOutputKind, ScriptOutputLine, ScriptErrorView } from "./useScriptRun";
import type { ScriptSessionTarget } from "./useAgentSessions";

/** 判定「用户仍在底部」的像素阈值；小于它才自动贴底。 */
const BOTTOM_THRESHOLD_PX = 40;

/**
 * 输出行类别 → 样式类名，与交互终端保持同一套配色。
 *
 * 四种类别：
 * - out：agent 返回的普通输出；
 * - error：下发失败或本地拒绝的错误文本；
 * - exit：非零退出码标记，只在失败任务后出现；
 * - command：本地回显的完整命令行，带「›」前缀，便于事后核对。
 */
const LINE_CLASS: Record<ScriptOutputKind, string> = {
  out: "term-line",
  error: "term-line is-error",
  exit: "term-line is-exit",
  command: "term-line is-command",
};

/**
 * 执行区组件的输入。
 *
 * 状态类字段（sessions / agentId / target / windowsTarget / running /
 * canRun / outputs / errorView）全部由 useScriptRun 与 useAgentSessions 提供；
 * 动作类字段（onSelectAgent / onRun / onCopy / onClear / onDismissError）
 * 只做转发，组件内部不直接调用 Tauri 命令。
 *
 * 这种「状态进、事件出」的写法让组件可以脱离真实后端渲染，
 * 也保证下发规则只在 useScriptRun 一处维护。
 */
export interface ScriptRunPanelProps {
  /** 可选目标会话 */
  sessions: ScriptSessionTarget[];
  /** 当前选中的会话 id；空串表示没有目标 */
  agentId: string;
  /** 当前选中的会话对象；无目标为 null */
  target: ScriptSessionTarget | null;
  /** 目标是否可执行（Windows 且在线） */
  windowsTarget: boolean;
  /** 下发请求是否在飞 */
  running: boolean;
  /** 执行按钮是否可用 */
  canRun: boolean;
  /** 输出行 */
  outputs: ScriptOutputLine[];
  /** 结构化错误；null 表示没有错误 */
  errorView: ScriptErrorView | null;
  /** 切换目标会话 */
  onSelectAgent: (id: string) => void;
  /** 执行当前编辑器内容 */
  onRun: () => void;
  /** 复制全部输出 */
  onCopy: () => void;
  /** 清空输出与错误 */
  onClear: () => void;
  /** 关闭错误浮层 */
  onDismissError: () => void;
}

/**
 * 脚本执行区。
 *
 * 布局自上而下：
 * 1. 工具条：目标下拉、执行、复制、清屏、右侧提示；
 * 2. 终端舞台：输出列表 + 可选的错误浮层。
 *
 * 组件不判断「能不能执行」，只用 canRun / windowsTarget 决定按钮与提示，
 * 真正的拦截在 useScriptRun.run 里，避免两处规则不一致。
 */
export function ScriptRunPanel({
  sessions,
  agentId,
  target,
  windowsTarget,
  running,
  canRun,
  outputs,
  errorView,
  onSelectAgent,
  onRun,
  onCopy,
  onClear,
  onDismissError,
}: ScriptRunPanelProps) {
  // 输出容器：用于新行到达时贴底
  const bodyRef = useRef<HTMLDivElement | null>(null);

  // 新输出到达时贴底，但不打断用户向上翻看。
  // 判定依据是「距底部小于阈值」，而不是「最后一行可见」：
  // 行高变化时后者不稳定，阈值法更贴近用户直觉。
  useEffect(() => {
    const node = bodyRef.current;
    if (!node) return;
    const atBottom = node.scrollHeight - node.scrollTop - node.clientHeight < BOTTOM_THRESHOLD_PX;
    if (atBottom) node.scrollTop = node.scrollHeight;
  }, [outputs]);

  // 目标下拉的渲染规则：
  // - 没有会话时给一个禁用占位项，避免 select 显示空白；
  // - Linux 会话仍然列出，但 option 禁用并标注原因，
  //   这样用户知道「为什么我的 Phantom 不能执行」，而不是以为列表漏了；
  // - 选项文案用「主机 · agent 家族」，短 ID 不展示，避免和首页混淆。
  return (
    <div className="scripts-exec">
      {/* 工具条：执行相关动作都在这一行，顺序固定为选择 → 执行 → 复制 → 清屏 */}
      <div className="scripts-exec-bar">
        <label className="term-agent-picker">
          <span className="term-agent-label">目标</span>
          <Select value={agentId || undefined} onValueChange={onSelectAgent} disabled={sessions.length === 0}>
            <SelectTrigger
              className="h-6 max-w-[260px] border-0 bg-transparent px-1 text-[11.5px]"
              aria-label="选择目标会话"
            >
              <SelectValue placeholder="无可用会话" />
            </SelectTrigger>
            <SelectContent>
              {sessions.map((session) => (
                <SelectItem key={session.id} value={session.id} disabled={!isWindowsSession(session)}>
                  {session.host} · {session.agent}
                  {isWindowsSession(session) ? "" : "（Linux，不可执行）"}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </label>
        {/* 执行：running 时文案变为「下发中…」，按钮同时被 canRun 禁用 */}
        <Button variant="primary" type="button" disabled={!canRun} onClick={onRun}>
          {running ? "下发中…" : "执行脚本"}
        </Button>
        {/* 复制：没有输出时禁用；复制成功/失败的提示由页面壳负责 */}
        <Button variant="ghost" type="button" disabled={outputs.length === 0} onClick={onCopy}>
          复制输出
        </Button>
        {/* 清屏：输出和错误浮层一起清；目标选择保持不变 */}
        <Button variant="ghost" type="button" disabled={outputs.length === 0 && !errorView} onClick={onClear}>
          清屏
        </Button>
        {/* 右侧提示：不可执行时优先说明原因，否则说明执行用的是当前编辑器内容 */}
        <span className="scripts-exec-hint">
          {target && !windowsTarget
            ? "当前目标是 Linux agent，脚本通过 cmd.exe 执行，无法下发"
            : "执行使用编辑器当前内容（含未保存修改）"}
        </span>
      </div>

      <div className="term-stage scripts-output">
        <div className="term-body" ref={bodyRef}>
          {/* 空态：按目标能力给不同引导，避免用户对着空面板猜下一步 */}
          {outputs.length === 0 ? (
            <div className="empty">
              <h3>暂无执行输出</h3>
              <p>
                {windowsTarget
                  ? "选择脚本后点击「执行脚本」，执行完成后一次性显示输出。"
                  : "先连接一个 Windows 会话，再执行脚本。"}
              </p>
            </div>
          ) : (
            outputs.map((line) => (
              <div className={LINE_CLASS[line.kind]} key={line.id}>
                <span className="term-time mono">{line.time}</span>
                <span className="term-text">{line.text}</span>
              </div>
            ))
          )}
        </div>

        {/* 错误浮层：状态码 / 业务错误码 / 原文三段，缺哪段就不渲染哪段 */}
        {errorView ? (
          <div className="term-error-pop" role="alert" aria-live="assertive">
            <span className="term-error-icon">
              <IconWarning className="i-16" />
            </span>
            <div className="term-error-copy">
              <strong>脚本执行失败</strong>
              {errorView.status || errorView.code ? (
                <div className="term-error-meta">
                  {errorView.status ? <span className="term-error-status">{errorView.status}</span> : null}
                  {errorView.code ? <span className="term-error-code">{errorView.code}</span> : null}
                </div>
              ) : null}
              <p>{errorView.message}</p>
            </div>
            <button
              type="button"
              className="term-error-close"
              aria-label="关闭错误提示"
              onClick={onDismissError}
            >
              <IconClose className="i-12" />
            </button>
          </div>
        ) : null}
      </div>
    </div>
  );
}
