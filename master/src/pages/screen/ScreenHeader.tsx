//! 屏幕页头部（WP-4.3 视觉对齐）：标题、状态角标与全部动作按钮，统一 shadcn/ui + Lucide 图标规格。
//!
//! 只做展示：所有可用性判断（在线、能推流、能注入、正在抓图）都由页面
//! 算好后以布尔值传入，这里不重复推导，避免两处规则漂移。

import {
  Camera,
  ClipboardCopy,
  ClipboardPaste,
  Download,
  Ellipsis,
  Keyboard,
  KeyRound,
  Maximize2,
  Minimize2,
  Monitor,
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
import { PanelActions, PanelHeader, PanelTitle, PanelTitleGroup } from "../../components/ui/panel-header";
import { ActionMenu, ToolbarSelect } from "../../components/ui/toolbar";

import { Badge } from "../../components/ui/badge";
/** 快捷组合键预设（编码为 2600 键盘按下/抬起序列）。 */
export interface ScreenShortcutPreset {
  /** 唯一标识。 */
  id: string;
  /** 按钮展示名称。 */
  label: string;
  /** 组合键按键提示。 */
  keysHint: string;
  /** Windows 虚拟键码列表（按顺序按下，再逆序抬起）。 */
  vks: readonly number[];
}

/** 桌面监控顶栏提供的系统快捷组合键列表。 */
export const SCREEN_SHORTCUT_PRESETS: readonly ScreenShortcutPreset[] = [
  { id: "win", label: "开始菜单", keysHint: "Win", vks: [0x5b] },
  { id: "alt-tab", label: "切换窗口", keysHint: "Alt+Tab", vks: [0xa4, 0x09] },
  { id: "task-mgr", label: "任务管理器", keysHint: "Ctrl+Shift+Esc", vks: [0xa2, 0xa0, 0x1b] },
  { id: "ctrl-alt-del", label: "安全选项", keysHint: "Ctrl+Alt+Del", vks: [0xa2, 0xa4, 0x2e] },
];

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
  /** 目标机检测到的显示器总数（≥2 时显示多屏切换）。 */
  monitorCount: number;
  /** 当前正在采集的显示器下标（0=屏1，1=屏2...）。 */
  monitorIndex: number;
  /** 切换目标显示器。 */
  onMonitorChange: (index: number) => void;
  /** 发送快捷组合键到目标机。 */
  onSendShortcut: (preset: ScreenShortcutPreset) => void;
  /** 当前是否处于全屏模式。 */
  fullscreen: boolean;
  /** 切换全屏模式。 */
  onToggleFullscreen: () => void;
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
  monitorCount,
  monitorIndex,
  onMonitorChange,
  onSendShortcut,
  fullscreen,
  onToggleFullscreen,
  onCapture,
  onSave,
  onToggleControl,
  onReadClipboard,
  onOpenClipboard,
  onKeyframe,
  onRestart,
}: ScreenHeaderProps) {
  const shortcutItems = SCREEN_SHORTCUT_PRESETS.map((preset) => ({
    id: preset.id,
    label: preset.label,
    hint: preset.keysHint,
    onSelect: () => onSendShortcut(preset),
  }));
  const clipboardItems = [
    {
      id: "read",
      label: clipboardBusy ? "读取中…" : "读取剪切板",
      icon: <ClipboardCopy className="size-3.5" />,
      disabled: !canClipboard || clipboardBusy,
      onSelect: onReadClipboard,
    },
    {
      id: "write",
      label: "写入剪切板",
      icon: <ClipboardPaste className="size-3.5" />,
      disabled: !canClipboard || clipboardBusy,
      onSelect: onOpenClipboard,
    },
  ];
  const moreItems = [
    {
      id: "capture",
      label: capturing ? "抓取中…" : "截图",
      icon: <Camera className="size-3.5" />,
      disabled: !agentId || !targetKnown || targetOffline || capturing,
      onSelect: onCapture,
    },
    {
      id: "save",
      label: "保存图片",
      icon: <Download className="size-3.5" />,
      hidden: !hasSnapshot,
      onSelect: onSave,
    },
    {
      id: "keyframe",
      label: "关键帧",
      icon: <KeyRound className="size-3.5" />,
      disabled: targetBlocked || status !== "streaming",
      onSelect: onKeyframe,
    },
    {
      id: "fullscreen",
      label: fullscreen ? "退出全屏" : "全屏",
      icon: fullscreen ? <Minimize2 className="size-3.5" /> : <Maximize2 className="size-3.5" />,
      disabled: !agentId,
      onSelect: onToggleFullscreen,
    },
    {
      id: "restart",
      label: "重连",
      icon: <RotateCw className="size-3.5" />,
      disabled: !agentId || targetBlocked,
      onSelect: onRestart,
    },
  ];
  const fpsOptions = SCREEN_STREAM_FPS_PRESETS.map((fps) => ({
    value: String(fps),
    label: `${fps}fps`,
  }));
  const resolutionOptions = SCREEN_STREAM_RESOLUTION_PRESETS.map((preset) => ({
    value: String(preset.height),
    label: preset.label,
  }));
  const monitorOptions = Array.from({ length: monitorCount }, (_, idx) => ({
    value: String(idx),
    label: `屏 ${idx + 1}`,
  }));

  return (
    <PanelHeader className="px-4 py-3">
      <PanelTitleGroup>
        <PanelTitle>
          <Monitor className="size-3.5 text-text-2" strokeWidth={1.8} aria-hidden="true" /> 桌面监控
        </PanelTitle>
        <Badge tone={tone.tone === "is-live" ? "success" : tone.tone === "is-pending" ? "warning" : tone.tone === "is-warn" ? "danger" : "neutral"}>{tone.text}</Badge>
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
      </PanelTitleGroup>
      <PanelActions>
        <Button
          size="sm"
          variant={controlling ? "danger-soft" : "ghost"}
          className={
            controlling
              ? undefined
              : "border-line-strong bg-surface font-medium hover:border-[var(--line-hover-strong)] hover:bg-surface-2"
          }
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
        <ActionMenu
          label="快捷键"
          icon={<Keyboard className="size-3.5" />}
          items={shortcutItems}
          ariaLabel="快捷组合键菜单"
          title={
            targetCanControl
              ? "一键发送系统组合键（Win / Alt+Tab / 任务管理器 / Ctrl+Alt+Del）"
              : "仅 Specter / Phantom 支持键鼠注入，且目标必须在线"
          }
          disabled={!targetCanControl}
        />
        <ActionMenu
          label="剪切板"
          icon={<ClipboardCopy className="size-3.5" />}
          items={clipboardItems}
          ariaLabel="剪切板操作"
          title={
            canClipboard
              ? "读取 / 写入目标剪切板（2610）"
              : "仅 Specter / Phantom 支持 2610，且目标必须在线"
          }
          disabled={!canClipboard || clipboardBusy}
        />
        <ActionMenu
          label="更多"
          icon={<Ellipsis className="size-3.5" />}
          items={moreItems}
          ariaLabel="更多屏幕操作"
          title="截图、保存图片、关键帧、全屏与重连"
          align="right"
        />
        <ToolbarSelect
          value={String(targetFps)}
          options={fpsOptions}
          onChange={(value) => onTargetFpsChange(Number(value))}
          ariaLabel="目标帧率档位"
          title="切换远程桌面目标帧率（实时热生效）"
          disabled={!agentId || targetBlocked}
          className="min-w-[72px]"
        />
        <ToolbarSelect
          value={String(maxHeight)}
          options={resolutionOptions}
          onChange={(value) => onMaxHeightChange(Number(value) as ScreenResolutionHeight)}
          ariaLabel="输出分辨率档位"
          title="压低高分辨率桌面输出高度可显著降低 GPU 编码耗时与带宽（GPU 实时缩放，热生效）"
          disabled={!agentId || targetBlocked}
          className="min-w-[72px]"
        />
        {monitorCount > 1 ? (
          <ToolbarSelect
            value={String(monitorIndex)}
            options={monitorOptions}
            onChange={(value) => onMonitorChange(Number(value))}
            ariaLabel="多显示器切换"
            title="切换目标机采集的显示器（实时热生效并自动映射键鼠坐标）"
            disabled={!agentId || targetBlocked}
            className="min-w-[68px]"
          />
        ) : null}
      </PanelActions>
    </PanelHeader>
  );
}
