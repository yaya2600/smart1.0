//! 2610 剪切板读写：下发、轮询、结果归一。
//!
//! 链路与 2510 截图同构：先读一次输出分页拿到当前最大行号当基线，
//! 再下发命令，然后按 1 秒节奏轮询 `agent_output`，只认 id 大于基线的
//! 2610 回执。这样上一轮的旧回执不会被当成本次结果。
//!
//! 为什么不解析原始字节：core 的 `handle_clipboard_callback` 已把状态翻成
//! `response_type`（Good / Info / Error）和中文 `message`，正文放在 `output`。
//! 前端直接读这两个字段即可，`decodeClipboardResponse` 只留给单测与排查。

import { useCallback, useEffect, useRef, useState } from "react";
import { fetchAgentOutput, sendClipboard } from "../../lib/agentApi";
import { pickClipboardResponse } from "../../lib/clipboardCodec";
import { onAgentEvent } from "../../lib/events";

/** 兜底轮询间隔，单位毫秒。主路径由 `onAgentEvent` 即时唤醒，此间隔仅在事件丢失时兜底。 */
export const CLIPBOARD_POLL_INTERVAL_MS = 1000;

/** 等待回执的总时限，单位毫秒。X11 Set 需要等 selection 交接，15 秒足够。 */
export const CLIPBOARD_TIMEOUT_MS = 15_000;

/** 页面 toast 的窄接口：四色语气与全局 ToastTone 对齐。 */
export type ClipboardToast = (message: string, tone: "success" | "info" | "warn" | "error") => void;

/** 归一化后的回执结果。 */
export interface ClipboardResult {
  /** 本次是读还是写。 */
  op: "get" | "set";
  /** `ok` 成功；`unsupported` 平台不支持；`too-large` 超限；`failed` 平台调用失败。 */
  status: "ok" | "unsupported" | "too-large" | "failed";
  /** 读取成功时的正文；失败时为 agent 给出的中文原因。 */
  text: string;
  /** core 侧的固定文案，可直接展示。 */
  message: string;
  /** 回执入库时间，仅用于界面标注。 */
  receivedAt: string;
}

/** hook 入参。 */
export interface UseScreenClipboardParams {
  /** 当前目标 agent id；空串表示未选择。 */
  agentId: string;
  /** 会话列表里是否已出现当前目标；未同步时不发命令。 */
  targetKnown: boolean;
  /** 目标心跳是否掉线。 */
  targetOffline: boolean;
  /** 家族是否支持 2610（Specter / Phantom）。 */
  canClipboard: boolean;
  /** 页面级 toast。 */
  toast: ClipboardToast;
}

/** hook 返回值。 */
export interface ScreenClipboardController {
  /** 最近一次回执；null 表示还没操作过。 */
  result: ClipboardResult | null;
  /** 是否正在等待回执；按钮据此置灰。 */
  busy: boolean;
  /** 最近一次失败原因（网络、超时或本地校验）；成功后清空。 */
  error: string | null;
  /** 读取目标剪切板。 */
  readClipboard: () => Promise<void>;
  /** 写入目标剪切板。 */
  writeClipboard: (text: string) => Promise<void>;
  /** 清空结果与错误（切换目标时调用）。 */
  reset: () => void;
}

/**
 * 把 `response_type` 翻成页面状态。
 *
 * core 的映射：Ok→Good、UnsupportedPlatform→Info、TooLarge/Failed→Error。
 * Error 无法再区分「超限」和「平台失败」，因此统一落到 `failed`，
 * 具体原因看 `message`（中文文案由 core 给出）。
 */
function statusFromResponseType(responseType: string): ClipboardResult["status"] {
  if (responseType === "Good") return "ok";
  if (responseType === "Info") return "unsupported";
  return "failed";
}

/** 状态 → toast 语气。 */
function toneFromStatus(status: ClipboardResult["status"]): "success" | "warn" | "error" {
  if (status === "ok") return "success";
  if (status === "unsupported") return "warn";
  return "error";
}

/**
 * 管理 2610 剪切板读写的完整生命周期。
 *
 * @param params 目标身份、能力开关与 toast 注入
 */
export function useScreenClipboard({
  agentId,
  targetKnown,
  targetOffline,
  canClipboard,
  toast,
}: UseScreenClipboardParams): ScreenClipboardController {
  const [result, setResult] = useState<ClipboardResult | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // state 更新是异步的；连点两次会并发下发两条 2610，用 ref 做同步互斥。
  const busyRef = useRef(false);
  // 目标切换 / 卸载时递增；旧轮询代数发现变化后静默退出，不再回写结果和 toast。
  const generationRef = useRef(0);

  /** 清空结果与错误（不取消正在进行的轮询）。 */
  const reset = useCallback(() => {
    setResult(null);
    setError(null);
  }, []);

  // 切换目标必须清空并取消旧目标的剪切板等待：否则旧结果会串到新目标页面，
  // 且 busyRef 会一直锁住新目标的按钮直到旧任务超时。
  useEffect(() => {
    generationRef.current += 1;
    busyRef.current = false;
    setBusy(false);
    reset();
    return () => {
      generationRef.current += 1;
    };
  }, [agentId, reset]);

  /**
   * 下发一次 2610 并等待回执。
   *
   * @param op `get` / `set`
   * @param text `set` 的正文；`get` 传空串
   */
  const run = useCallback(
    async (op: "get" | "set", text: string) => {
      if (!agentId || !targetKnown || targetOffline || !canClipboard) return;
      if (busyRef.current) return;
      const runId = generationRef.current;
      const isActive = () => generationRef.current === runId;
      busyRef.current = true;
      setBusy(true);
      setError(null);
      try {
        // 基线：先拉一次全量分页，用最后一行 id 当新旧分界；
        // 没有任何历史时基线为 0，此时任何回执都算新的。
        const baselinePage = await fetchAgentOutput(agentId);
        if (!isActive()) return;
        const lastEntry = baselinePage.entries[baselinePage.entries.length - 1];
        const baselineId = lastEntry?.id ?? 0;

        await sendClipboard(agentId, op, text);
        if (!isActive()) return;

        // 优先走 `agent:event` 事件即时唤醒（配合 KCP 2610 实测 ~10~30ms），
        // 每 1000ms 兜底检查一次以防事件丢失。
        let wakeup: (() => void) | null = null;
        let off: (() => void) | null = null;
        const waitNext = () =>
          new Promise<void>((resolve) => {
            const timer = window.setTimeout(() => {
              wakeup = null;
              resolve();
            }, CLIPBOARD_POLL_INTERVAL_MS);
            wakeup = () => {
              window.clearTimeout(timer);
              wakeup = null;
              resolve();
            };
          });
        try {
          off = await onAgentEvent<unknown>(() => {
            wakeup?.();
          });
          if (!isActive()) return;
          const deadline = Date.now() + CLIPBOARD_TIMEOUT_MS;
          while (Date.now() < deadline) {
            await waitNext();
            if (!isActive()) return;
            const page = await fetchAgentOutput(agentId);
            if (!isActive()) return;
            const hit = pickClipboardResponse(page.entries, baselineId);
            if (!hit) continue;
            const status = statusFromResponseType(hit.response_type);
            const next: ClipboardResult = {
              op,
              status,
              text: hit.output,
              message: hit.message,
              receivedAt: hit.received_at,
            };
            setResult(next);
            toast(hit.message, toneFromStatus(status));
            return;
          }
          if (!isActive()) return;
          throw new Error("15 秒内没有收到剪切板回执；目标可能已离线或忽略了 2610");
        } finally {
          off?.();
        }
      } catch (cause) {
        if (!isActive()) return;
        // 本地 RangeError（超限 / Get 带文本）与网络错误走同一出口，
        // 页面只需要一句可读的原因。
        const message = cause instanceof Error ? cause.message : String(cause);
        setError(message);
        toast(`剪切板操作失败：${message}`, "error");
      } finally {
        // 仅当前代数负责收尾；旧任务退出时不能清掉新目标正在使用的 busy 状态。
        if (isActive()) {
          busyRef.current = false;
          setBusy(false);
        }
      }
    },
    [agentId, targetKnown, targetOffline, canClipboard, toast],
  );

  /** 读取目标剪切板。 */
  const readClipboard = useCallback(() => run("get", ""), [run]);

  /** 写入目标剪切板。 */
  const writeClipboard = useCallback((text: string) => run("set", text), [run]);

  return { result, busy, error, readClipboard, writeClipboard, reset };
}
