//! 屏幕页头部（WP-4.3 视觉对齐）：标题、状态角标与全部动作按钮，统一 shadcn/ui + Lucide 图标规格。
//!
//! 只做展示：所有可用性判断（在线、能推流、能注入、正在抓图）都由页面
//! 算好后以布尔值传入，这里不重复推导，避免两处规则漂移。

import {
  Camera,
  ClipboardCopy,
  ClipboardPaste,
  Download,
  KeyRound,
  MousePointer2,
  RotateCw,
} from "lucide-react";
import type { ScreenStreamStatus } from "../../lib/useScreenStream";
import {
  SCREEN_STREAM_FPS_PRESETS,
  SCREEN_STREAM_RESOLUTION_PRESETS,
  type ScreenResolutionHeight,
} from "../../lib/screenStreamCommand";
import { Button } from "../../components/ui/button";
import { IconMonitor } from "../../components/icons";

/** 头部入参；动作全部以回调形式注入。 */
export interface ScreenHeaderProps {
  /** 当前选中的 agent id；空串表示尚未选择。 */
  agentId: string;
  /** 状态角标文案与语义色类名。 */
  tone: { text: string; tone: string };
  /** 是否处于键鼠接管态；true 时显示「键鼠接管中」角标。 */
  controlling: boolean;
  /** 会话列表同步失败原因；非空时显示警告角标。 */
  sessionsError: string | null;
  /** 是否正在等待 2510 截图落库。 */
  capturing: boolean;
  /** 是否已有可保存的截图预览。 */
  hasSnapshot: boolean;
  /** 会话列表里是否已经出现当前目标。 */
  targetKnown: boolean;
  /** 目标是否离线。 */
  targetOffline: boolean;
  /** 目标是否同时满足「在线 + 家族支持 2600」。 */
  targetCanControl: boolean;
  /** 目标是否同时满足「在线 + 家族支持 2610」。 */
  canClipboard: boolean;
  /** 是否正在等待 2610 回执。 */
  clipboardBusy: boolean;
  /** 当前目标是否被离线/不支持/未同步任一条件拦下。 */
  targetBlocked: boolean;
  /** 屏幕流状态，用于禁用「请求关键帧」。 */
  status: ScreenStreamStatus;
  /** 当前选择的目标帧率（30 / 60 / 90 fps）。 */
  targetFps: number;
  /** 切换目标帧率档位。 */
  onTargetFpsChange: (fps: number) => void;
  /** 当前选择的分辨率上限档位（0=原画 / 1080 / 720）。 */
  maxHeight: ScreenResolutionHeight;
  /** 切换分辨率档位。 */
  onMaxHeightChange: (maxHeight: ScreenResolutionHeight) => void;
  /** 下发 2510 抓图。 */
  onCapture: () => void;
  /** 保存当前预览原图。 */
  onSave: () => void;
  /** 开启 / 停止键鼠接管。 */
  onToggleControl: () => void;
  /** 读取目标剪切板。 */
  onReadClipboard: () => void;
  /** 展开写剪切板面板。 */
  onOpenClipboard: () => void;
  /** 请求 agent 补一个关键帧。 */
  onKeyframe: () => void;
  /** 重建屏幕流。 */
  onRestart: () => void;
}

/**
 * 渲染头部。
 *
 * 按钮的 `disabled` 只表达「现在能不能点」，不能点击的原因写在 `title` 里，
 * 避免用户看到灰按钮却不知道缺什么条件。
 */
export function ScreenHeader({
  agentId,
  tone,
  controlling,
  sessionsError,
  capturing,
  hasSnapshot,
  targetKnown,
  targetOffline,
  targetCanControl,
  canClipboard,
  clipboardBusy,
  targetBlocked,
  status,
  targetFps,
  onTargetFpsChange,
  maxHeight,
  onMaxHeightChange,
  onCapture,
  onSave,
  onToggleControl,
  onReadClipboard,
  onOpenClipboard,
  onKeyframe,
  onRestart,
}: ScreenHeaderProps) {
  return (
    <div className="panel-head">
      <div className="panel-title-group">
        <span className="panel-title">
          <IconMonitor className="i-14" /> 桌面监控
        </span>
        <span className={`screen-status ${tone.tone}`}>{tone.text}</span>
        {controlling ? (
          <span className="term-badge is-warn" title="按 ESC 可随时释放键鼠">
            键鼠接管中
          </span>
        ) : null}
        {sessionsError ? (
          <span className="term-badge is-warn" title={sessionsError}>
            会话同步失败
          </span>
        ) : null}
      </div>
      <div className="panel-actions">
        <Button
          size="sm"
          variant={controlling ? "danger-soft" : "soft"}
          type="button"
          disabled={!targetCanControl}
          onClick={onToggleControl}
          title={
            targetCanControl
              ? controlling
                ? "释放目标键鼠，恢复本地操作（ESC 同样有效）"
                : "接管目标键鼠；画布内鼠标实时转发，键盘整页捕获"
              : "仅 Specter / Phantom 支持键鼠注入，且目标必须在线"
          }
        >
          <MousePointer2 className="size-3.5" />
          {controlling ? "停止控制" : "开启控制"}
        </Button>
        <Button
          size="sm"
          variant="ghost"
          type="button"
          disabled={!agentId || !targetKnown || targetOffline || capturing}
          onClick={onCapture}
          title="下发 2510 单张截图；需要目标有图形桌面（X11 / Wayland / Xvfb）"
        >
          <Camera className="size-3.5" />
          {capturing ? "抓取中…" : "截图"}
        </Button>
        {hasSnapshot ? (
          <Button size="sm" variant="soft" type="button" onClick={onSave} title="保存原图到系统下载目录">
            <Download className="size-3.5" />
            保存图片
          </Button>
        ) : null}
        <Button
          size="sm"
          variant="ghost"
          type="button"
          disabled={!canClipboard || clipboardBusy}
          onClick={onReadClipboard}
          title={
            canClipboard
              ? "下发 2610 Get，读取目标当前纯文本剪切板"
              : "仅 Specter / Phantom 支持 2610，且目标必须在线"
          }
        >
          <ClipboardCopy className="size-3.5" />
          {clipboardBusy ? "读取中…" : "读剪切板"}
        </Button>
        <Button
          size="sm"
          variant="ghost"
          type="button"
          disabled={!canClipboard || clipboardBusy}
          onClick={onOpenClipboard}
          title={
            canClipboard
              ? "下发 2610 Set；Linux 仅 X11 会话可写，且只保持 30 秒"
              : "仅 Specter / Phantom 支持 2610，且目标必须在线"
          }
        >
          <ClipboardPaste className="size-3.5" />
          写剪切板
        </Button>
        <Button
          size="sm"
          variant="ghost"
          type="button"
          disabled={targetBlocked || status !== "streaming"}
          onClick={onKeyframe}
          title="请求 agent 立即补一个关键帧（IDR）；命令只登记请求，由屏幕 UDP 循环下一拍发出"
        >
          <KeyRound className="size-3.5" />
          关键帧
        </Button>
        <div
          className="flex items-center gap-0.5 rounded-md border border-[var(--border)] p-0.5"
          role="group"
          aria-label="目标帧率档位"
          title="切换远程桌面目标帧率（需要 Specter 支持，实时热生效）"
        >
          {SCREEN_STREAM_FPS_PRESETS.map((fps) => (
            <Button
              key={fps}
              type="button"
              size="sm"
              variant={targetFps === fps ? "soft" : "ghost"}
              className="h-6 px-2 text-[11px] font-mono"
              disabled={!agentId || targetBlocked}
              onClick={() => onTargetFpsChange(fps)}
            >
              {fps}fps
            </Button>
          ))}
        </div>
        <div
          className="flex items-center gap-0.5 rounded-md border border-[var(--border)] p-0.5"
          role="group"
          aria-label="输出分辨率档位"
          title="压低高分辨率桌面输出高度可显著降低 GPU 编码耗时与带宽（GPU 实时缩放，热生效）"
        >
          {SCREEN_STREAM_RESOLUTION_PRESETS.map((preset) => (
            <Button
              key={preset.height}
              type="button"
              size="sm"
              variant={maxHeight === preset.height ? "soft" : "ghost"}
              className="h-6 px-2 text-[11px]"
              disabled={!agentId || targetBlocked}
              onClick={() => onMaxHeightChange(preset.height)}
            >
              {preset.label}
            </Button>
          ))}
        </div>
        <Button
          size="sm"
          variant="ghost"
          type="button"
          disabled={!agentId || targetBlocked}
          onClick={onRestart}
          title="重新挂接屏幕推送通道"
        >
          <RotateCw className="size-3.5" />
          重连
        </Button>
      </div>
    </div>
  );
}
