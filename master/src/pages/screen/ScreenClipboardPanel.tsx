//! 剪切板面板：写文本框 + 最近一次回执。
//!
//! 只做展示与本地校验（UTF-8 字节数上限），真正下发由页面通过 `onWrite`
//! 交给 `useScreenClipboard`。读取结果也在这里回显：读取动作会自动展开面板，
//! 操作员不用再去别处找正文。

import { useEffect, useState } from "react";
import { Textarea } from "../../components/ui/textarea";
import { Button } from "../../components/ui/button";
import { CLIPBOARD_MAX_BYTES } from "../../lib/clipboardCodec";
import type { ClipboardResult } from "./useScreenClipboard";

/** 面板入参。 */
export interface ScreenClipboardPanelProps {
  /** 是否展开。 */
  open: boolean;
  /** 是否正在等待回执；true 时两个按钮都置灰。 */
  busy: boolean;
  /** 家族是否支持 2610；false 时整个面板只读并给出原因。 */
  canClipboard: boolean;
  /** 目标是否离线。 */
  targetOffline: boolean;
  /** 最近一次回执；null 表示还没操作过。 */
  result: ClipboardResult | null;
  /** 本地失败原因（网络、超时、超限）。 */
  error: string | null;
  /** 点击「写入」；页面负责下发。 */
  onWrite: (text: string) => void;
  /** 收起面板。 */
  onClose: () => void;
}

/**
 * 渲染剪切板面板。
 *
 * @param props 见 {@link ScreenClipboardPanelProps}
 */
export function ScreenClipboardPanel({
  open,
  busy,
  canClipboard,
  targetOffline,
  result,
  error,
  onWrite,
  onClose,
}: ScreenClipboardPanelProps) {
  // 草稿留在组件内：页面不需要知道用户正在输入什么。
  const [draft, setDraft] = useState("");

  // 每次展开都从空白开始，避免把上一次的正文误写到新目标。
  useEffect(() => {
    if (open) setDraft("");
  }, [open]);

  if (!open) return null;

  // 字节数而不是字符数：协议的上限按 UTF-8 字节算，中文一个字占 3 字节。
  const bytes = new TextEncoder().encode(draft).length;
  const overLimit = bytes > CLIPBOARD_MAX_BYTES;
  const blockedReason = !canClipboard
    ? "仅 Specter / Phantom 支持 2610 剪切板"
    : targetOffline
      ? "目标离线，无法写入"
      : null;
  const canWrite = blockedReason === null && !busy && !overLimit && draft.length > 0;

  return (
    <div className="screen-clipboard">
      <div className="screen-clipboard-head">
        <span className="screen-clipboard-title">写入目标剪切板</span>
        <span className={`screen-clipboard-count${overLimit ? " is-over" : ""}`}>
          {bytes} / {CLIPBOARD_MAX_BYTES} 字节
        </span>
      </div>
      <Textarea
        className="screen-clipboard-input"
        value={draft}
        onChange={(event) => setDraft(event.target.value)}
        placeholder="纯文本，单次不超过 256 KiB；Linux 仅 X11 会话可写，且只保持 30 秒"
        rows={3}
        disabled={blockedReason !== null || busy}
      />
      <div className="screen-clipboard-actions">
        <span className="screen-clipboard-hint">
          {blockedReason ??
            (overLimit ? "超过 256 KiB 上限，请删减后再写入" : "写入后立即下发 2610；回车不会换行提交")}
        </span>
        <Button
          variant="ghost"
          type="button"
          disabled={!canWrite}
          onClick={() => onWrite(draft)}
          title={blockedReason ?? (overLimit ? "超过 256 KiB 上限" : "下发 2610 Set 请求")}
        >
          {busy ? "写入中…" : "写入"}
        </Button>
        <Button variant="ghost" type="button" onClick={onClose}>
          收起
        </Button>
      </div>
      {error ? <div className="screen-clipboard-error">{error}</div> : null}
      {result ? (
        <div className="screen-clipboard-result">
          <div className="screen-clipboard-result-meta">
            {result.op === "get" ? "读取" : "写入"} · {result.status} · {result.receivedAt}
          </div>
          <div className="screen-clipboard-result-message">{result.message}</div>
          {result.text ? <pre className="screen-clipboard-result-text">{result.text}</pre> : null}
        </div>
      ) : null}
    </div>
  );
}
