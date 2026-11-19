// 脚本下发与执行输出：脚本页右侧执行区的状态层。
//
// 数据通道只有一条：agent_exec（lib/commands.ts 的 agentExec）。
// 下发时带 wait=true，等任务结束一次性取回 output / exit_code，
// 因此没有轮询定时器、没有游标、也不会出现半截输出。
//
// 三条不变式：
// 1. 目标必须是 Windows 家族 agent，Phantom 走 cmd.exe 会失败，提前拦截；
// 2. 每次下发分配递增序号，切换目标后旧响应一律丢弃，避免串台；
// 3. 只在下发成功结束时置 running=false，避免按钮提前解禁导致重复提交。

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { parseHttpError } from "../../lib/apiError";
import { agentExec, withTimeout } from "../../lib/commands";
import {
  buildExecutionCommand,
  executionCommandError,
  isWindowsSession,
  type ScriptDraft,
} from "../../lib/scriptLibrary";
import {
  describeError,
  echoCommand,
  makeLine,
  outputLines,
  outputToExitCode,
  outputToText,
  type ScriptOutputLine,
} from "./scriptOutputFormat";
import type { ScriptSessionTarget } from "./useAgentSessions";

// 输出行的类型与生成函数在 scriptOutputFormat 中，这里原样转出，
// 让消费方（ScriptRunPanel）只依赖一个入口，不必知道内部拆分。
export type { ScriptOutputKind, ScriptOutputLine } from "./scriptOutputFormat";

/** 单次下发等待秒数：与 Rust 侧 DEFAULT_TASK_TIMEOUT_SECS 保持一致。 */
const EXEC_TIMEOUT_SECS = 30;

/** 前端超时余量，单位毫秒：Rust 到点返回后，IPC 与序列化还需要一点时间。 */
const EXEC_TIMEOUT_MARGIN_MS = 10_000;

/** 1 秒的毫秒数，用于把超时秒数换算成 withTimeout 需要的毫秒。 */
const MS_PER_SECOND = 1_000;

/** 结构化后的错误视图；status/code 为空时不渲染对应徽章。 */
export interface ScriptErrorView {
  /** `HTTP 500` 形态的状态码文本；网络层失败为 null */
  status: string | null;
  /** 业务错误码；解析不出为 null */
  code: string | null;
  /** 可读错误原文 */
  message: string;
}

/** agent_exec 的响应形态：字段名与 Rust 侧 json! 输出保持一致（snake_case）。 */
interface AgentExecResponse {
  /** 目标 agent 编号 */
  agent?: unknown;
  /** 实际下发的命令行 */
  command?: unknown;
  /** 任务 id，本轮不展示 */
  task_id?: unknown;
  /** 命令输出 */
  output?: unknown;
  /** 退出码；未拿到时为 null */
  exit_code?: unknown;
}

/** 脚本执行 hook 的返回值。 */
export interface ScriptRunController {
  /** 当前选中的目标会话 id；空串表示没有目标 */
  agentId: string;
  /** 用户是否手动选过目标；选过之后不再自动改 */
  agentTouched: boolean;
  /** 下发请求是否在飞 */
  running: boolean;
  /** 输出行（新的在后） */
  outputs: ScriptOutputLine[];
  /** 最近一次错误原文；null 表示没有错误 */
  runError: string | null;
  /** 结构化错误视图；runError 为空时为 null */
  errorView: ScriptErrorView | null;
  /** 当前目标会话 */
  selectedTarget: ScriptSessionTarget | null;
  /** 目标是否可执行（Windows 家族） */
  windowsTarget: boolean;
  /** 执行按钮可用条件 */
  canRun: boolean;
  /** 手动切换目标；会清空旧输出 */
  selectAgent: (id: string) => void;
  /** 下发当前草稿（含未保存修改） */
  run: (draft: ScriptDraft) => Promise<void>;
  /** 复制全部输出；没有输出时返回 false */
  copyOutput: () => Promise<boolean>;
  /** 清空输出与错误 */
  clearOutput: () => void;
  /** 关闭错误浮层 */
  dismissError: () => void;
}

/**
 * 脚本执行 hook。
 *
 * @param sessions 可用目标会话（来自 useAgentSessions）
 * @param draft 编辑器草稿；只读，用于判断能否执行
 * @returns 目标选择、下发与输出状态
 */
export function useScriptRun(sessions: ScriptSessionTarget[], draft: ScriptDraft): ScriptRunController {
  // 目标会话 id；空串表示还没选或目标已离线
  const [agentId, setAgentId] = useState("");
  // 用户是否手动选过目标：选过之后自动选择逻辑不再覆盖
  const [agentTouched, setAgentTouched] = useState(false);
  // 是否有下发请求在飞
  const [running, setRunning] = useState(false);
  // 输出行，追加式增长；清屏时整体替换为空数组
  const [outputs, setOutputs] = useState<ScriptOutputLine[]>([]);
  // 最近一次错误原文；结构化视图由它派生
  const [runError, setRunError] = useState<string | null>(null);
  // 请求序号：每次切换目标或下发自增，旧请求的迟到响应据此作废
  const requestSeqRef = useRef(0);
  // 序号只增不减：切换目标、重新下发都会推进它。任何 await 之后先比对序号，
  // 不一致说明用户已经换了目标或又发了一次，当前这批结果必须整批丢弃；
  // 否则两次输出会交错追加到同一块面板上，读起来无法对应到具体哪次下发。

  /** 手动切换目标：标记用户已选择，作废旧请求并清空该目标的旧输出。 */
  const selectAgent = useCallback((id: string) => {
    setAgentTouched(true);
    setAgentId(id);
    requestSeqRef.current += 1;
    setRunning(false);
    setOutputs([]);
    setRunError(null);
  }, []);

  // 自动选目标：优先第一个可执行的 Windows 会话，否则退回第一条。
  // 列表每 15 秒刷新一次，这里只做「目标不存在时才改」，不动用户的选择。
  useEffect(() => {
    if (agentTouched) return;
    if (sessions.length === 0) {
      if (agentId) setAgentId("");
      return;
    }
    if (agentId && sessions.some((session) => session.id === agentId)) return;
    const preferred = sessions.find(isWindowsSession) ?? sessions[0];
    setAgentId(preferred.id);
  }, [agentId, agentTouched, sessions]);

  // 会话刷新导致目标消失时，清空选择，避免把命令下发到不存在的会话。
  // 同时解禁按钮：否则 running 会一直停在 true。
  useEffect(() => {
    if (!agentId) return;
    if (sessions.some((session) => session.id === agentId)) return;
    setAgentId("");
    setRunning(false);
    setOutputs([]);
    setRunError(null);
  }, [agentId, sessions]);

  /** 当前目标会话对象；列表里找不到时为 null。 */
  const selectedTarget = useMemo(
    () => sessions.find((session) => session.id === agentId) ?? null,
    [agentId, sessions],
  );
  /** 目标是否可执行：Phantom 等非 Windows 家族一律拒绝。 */
  const windowsTarget = selectedTarget !== null && isWindowsSession(selectedTarget);
  /** 执行条件：可执行目标、没有在飞请求、正文非空。 */
  const canRun = windowsTarget && !running && draft.content.trim() !== "";

  /** 结构化错误：状态码与业务错误码分开，原文只作为兜底。 */
  const errorView = useMemo<ScriptErrorView | null>(() => {
    if (!runError) return null;
    const detail = parseHttpError(runError);
    return {
      status: detail.status === null ? null : `HTTP ${detail.status}`,
      code: detail.code,
      message: detail.message,
    };
  }, [runError]);

  /** 下发当前草稿到选中会话，等待任务完成后一次性写入输出。 */
  const run = useCallback(
    async (current: ScriptDraft) => {
      // 前置校验全部同步完成，避免发出必然失败的请求
      const target = sessions.find((session) => session.id === agentId) ?? null;
      if (!target) {
        setRunError("请先选择一个在线会话");
        return;
      }
      if (!isWindowsSession(target)) {
        setRunError("该会话是 Linux agent，当前脚本通过 cmd.exe 执行，无法下发到 Phantom");
        return;
      }
      if (!current.content.trim()) {
        setRunError("脚本正文为空，没有可执行的命令");
        return;
      }
      const command = buildExecutionCommand({
        language: current.language,
        content: current.content,
      });
      // 先拦命令行长度：超限时 agent 侧会截断，必须在下发前说明
      const limitError = executionCommandError(command);
      if (limitError) {
        setRunError(limitError);
        return;
      }
      requestSeqRef.current += 1;
      const sequence = requestSeqRef.current;
      setRunning(true);
      setRunError(null);
      try {
        const response = await withTimeout(
          agentExec<AgentExecResponse>({
            // Rust 侧按 agent_id 匹配会话；短 ID 展示用小写，下发统一转大写
            agentId: target.id.toUpperCase(),
            command,
            // wait=true 表示同步等待任务结束，响应里直接带 output
            wait: true,
            timeoutSecs: EXEC_TIMEOUT_SECS,
          }),
          // 前端比后端多等一会儿，避免后端刚返回就被前端提前判定超时
          EXEC_TIMEOUT_SECS * MS_PER_SECOND + EXEC_TIMEOUT_MARGIN_MS,
        );
        // 目标已切换：这批结果属于旧会话，丢弃
        if (sequence !== requestSeqRef.current) return;
        // 响应字段是 Rust 侧 json! 直出的 snake_case，这里统一交给
        // outputToExitCode / outputToText 做降级，脏值一律按缺失处理。
        const exitCode = outputToExitCode(response.exit_code);
        const next: ScriptOutputLine[] = [makeLine("command", `› ${echoCommand(command)}`)];
        next.push(...outputLines(outputToText(response.output)));
        // 退出码 0 不额外提示；非零单独成行，方便一眼看到失败
        if (exitCode !== null && exitCode !== 0) {
          next.push(makeLine("exit", `[exit ${exitCode}]`));
        }
        setOutputs((previous) => [...previous, ...next]);
      } catch (error) {
        if (sequence !== requestSeqRef.current) return;
        const message = describeError(error);
        setRunError(message);
        setOutputs((previous) => [...previous, makeLine("error", message)]);
      } finally {
        // 只有仍然是当前请求时才解禁，防止旧请求把新请求的按钮点亮
        if (sequence === requestSeqRef.current) setRunning(false);
      }
    },
    [agentId, sessions],
  );

  // 复制的口径与面板显示保持一致：只拼接可读文本，命令行的 `›` 前缀与
  // `[exit N]` 结束标记都保留，方便直接粘到工单或聊天里复现。
  /** 复制全部输出；失败返回 false 交给组件提示。 */
  const copyOutput = useCallback(async () => {
    const text = outputs
      .map((line) => line.text)
      .filter(Boolean)
      .join("\n");
    if (!text) return false;
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch {
      return false;
    }
  }, [outputs]);

  /** 清空输出与错误，不动目标选择。 */
  const clearOutput = useCallback(() => {
    setOutputs([]);
    setRunError(null);
  }, []);

  // 关闭浮层只清 runError，已追加到输出区的 ERROR 行保留：
  // 浮层是「当前这条错误」的提醒，输出区则是这次下发的完整记录。
  /** 关闭错误浮层；输出区里的 ERROR 行保留作记录。 */
  const dismissError = useCallback(() => setRunError(null), []);

  // 对外暴露的字段按「状态 → 派生值 → 动作」排列，便于阅读
  return {
    agentId,
    agentTouched,
    running,
    outputs,
    runError,
    errorView,
    selectedTarget,
    windowsTarget,
    canRun,
    selectAgent,
    run,
    copyOutput,
    clearOutput,
    dismissError,
  };
}
