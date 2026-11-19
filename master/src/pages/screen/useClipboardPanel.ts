//! 屏幕页剪切板胶水：把面板展开状态、2610 hook 与两个入口回调收在一处。
//!
//! 页面只调一次本 hook，再把 `panelProps` 直接展开给 `ScreenClipboardPanel`，
//! 避免 Screen.tsx 里堆十行同义赋值。

import { useCallback, useState } from "react";
import type { ScreenClipboardPanelProps } from "./ScreenClipboardPanel";
import type { ClipboardResult, ClipboardToast } from "./useScreenClipboard";
import { useScreenClipboard } from "./useScreenClipboard";

/** hook 入参：目标身份、能力开关与页面 toast。 */
export interface UseClipboardPanelParams {
  /** 当前目标 agent id；空串表示未选择。 */
  agentId: string;
  /** 会话列表里是否已出现当前目标。 */
  targetKnown: boolean;
  /** 目标心跳是否掉线。 */
  targetOffline: boolean;
  /** 家族是否支持 2610（Specter / Phantom）。 */
  canClipboard: boolean;
  /** 页面级 toast。 */
  toast: ClipboardToast;
}

/** hook 返回值。 */
export interface ClipboardPanelController {
  /** 面板是否展开。 */
  open: boolean;
  /** 直接改展开状态（关闭按钮用）。 */
  setOpen: (next: boolean) => void;
  /** 最近一次回执。 */
  result: ClipboardResult | null;
  /** 是否正在等待回执。 */
  busy: boolean;
  /** 最近一次本地失败原因。 */
  error: string | null;
  /** 读取按钮入口：先展开再下发。 */
  handleRead: () => void;
  /** 面板里的写入入口。 */
  handleWrite: (text: string) => void;
  /** 可直接展开给 `ScreenClipboardPanel` 的属性集合。 */
  panelProps: ScreenClipboardPanelProps;
}

/**
 * 组装屏幕页剪切板面板。
 *
 * @param params 见 {@link UseClipboardPanelParams}
 */
export function useClipboardPanel({
  agentId,
  targetKnown,
  targetOffline,
  canClipboard,
  toast,
}: UseClipboardPanelParams): ClipboardPanelController {
  const [open, setOpen] = useState(false);
  const { result, busy, error, readClipboard, writeClipboard } = useScreenClipboard({
    agentId,
    targetKnown,
    targetOffline,
    canClipboard,
    toast,
  });

  // 面板与读取按钮共用同一个入口：先展开，再下发，避免用户看不到结果。
  const handleRead = useCallback(() => {
    setOpen(true);
    void readClipboard();
  }, [readClipboard]);

  const handleWrite = useCallback(
    (text: string) => {
      void writeClipboard(text);
    },
    [writeClipboard],
  );

  const panelProps: ScreenClipboardPanelProps = {
    open,
    busy,
    canClipboard,
    targetOffline,
    result,
    error,
    onWrite: handleWrite,
    onClose: () => setOpen(false),
  };

  return { open, setOpen, result, busy, error, handleRead, handleWrite, panelProps };
}
