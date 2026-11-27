//! 屏幕页头部：标题、目标选择、状态角标与全部动作按钮。
//!
//! 只做展示：所有可用性判断（在线、能推流、能注入、正在抓图）都由页面
//! 算好后以布尔值传入，这里不重复推导，避免两处规则漂移。

import type { ScreenStreamStatus } from "../../lib/useScreenStream";
import { Button } from "../../components/ui/button";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "../../components/ui/select";
import { IconMonitor } from "../../components/icons";

/** 下拉框候选项：页面从会话列表映射而来。 */
export interface ScreenHeaderOption {
  /** agent 短 id（8 位十六进制）。 */
  id: string;
  /** 展示名，通常是主机名。 */
  label: string;
  /** 心跳是否正常；离线项仍展示但会标注。 */
  active: boolean;
  /** 是否支持 2590 实时推流；false 时标注「仅单张截图」。 */
  streamable: boolean;
  /** 是否支持 2600 键鼠注入；false 时不显示「可控制」。 */
  controllable: boolean;
  /** 是否支持 2610 剪切板；false 时不显示「可剪切板」。 */
  clipboard: boolean;
}

/** 头部入参；动作全部以回调形式注入。 */
export interface ScreenHeaderProps {
  /** 当前选中的 agent id；空串表示尚未选择。 */
  agentId: string;
  /** 可选目标列表。 */
  options: readonly ScreenHeaderOption[];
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
  /** 用户手动改选目标。 */
  onSelectAgent: (id: string) => void;
  /** 返回会话列表。 */
  onBack: () => void;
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
  /** 是否内嵌在工作台：隐藏「返回会话」按钮。 */
  embedded?: boolean;
  /** 目标是否由工作台一级标签固定：true 时隐藏目标下拉。 */
  fixed?: boolean;
}

/**
 * 渲染头部。
 *
 * 按钮的 `disabled` 只表达「现在能不能点」，不能点击的原因写在 `title` 里，
 * 避免用户看到灰按钮却不知道缺什么条件。
 */
export function ScreenHeader({
  agentId,
  options,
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
  onSelectAgent,
  onBack,
  onCapture,
  onSave,
  onToggleControl,
  onReadClipboard,
  onOpenClipboard,
  onKeyframe,
  onRestart,
  embedded = false,
  fixed = false,
}: ScreenHeaderProps) {
  return (
    <div className="panel-head">
      <div className="panel-title-group">
        <span className="panel-title">
          <IconMonitor className="i-14" /> 屏幕监控 / 截图
        </span>
        {fixed ? null : (
          <label className="term-agent-picker">
            <span className="term-agent-label">目标</span>
            <Select value={agentId} onValueChange={onSelectAgent} disabled={options.length === 0}>
              <SelectTrigger
                className="h-6 max-w-[260px] border-0 bg-transparent px-1 text-[11.5px]"
                aria-label="选择目标会话"
              >
                <SelectValue placeholder={options.length === 0 ? "无可用会话" : "请选择目标"} />
              </SelectTrigger>
              <SelectContent>
                {options.map((option) => (
                  <SelectItem key={option.id} value={option.id}>
                    {option.label} ({option.id}){option.active ? "" : " · 离线"}
                    {option.streamable ? "" : " · 仅单张截图"}
                    {option.controllable ? " · 可控制" : ""}
                    {option.clipboard ? " · 可剪切板" : ""}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </label>
        )}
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
        {embedded ? null : (
          <Button variant="ghost" type="button" onClick={onBack}>
            ← 返回会话
          </Button>
        )}
        <Button
          variant="ghost"
          type="button"
          disabled={!agentId || !targetKnown || targetOffline || capturing}
          onClick={onCapture}
          title="下发 2510 单张截图；需要目标有图形桌面（X11 / Wayland / Xvfb）"
        >
          {capturing ? "抓取中…" : "抓取截图"}
        </Button>
        <Button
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
          {clipboardBusy ? "读取中…" : "读剪切板"}
        </Button>
        <Button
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
          写剪切板
        </Button>
        {hasSnapshot ? (
          <Button variant="ghost" type="button" onClick={onSave} title="保存原图到系统下载目录">
            保存图片
          </Button>
        ) : null}
        <button
          type="button"
          className={`btn ${controlling ? "btn-danger-soft" : "btn-ghost"}`}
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
          {controlling ? "停止控制" : "开启控制"}
        </button>
        <Button
          variant="ghost"
          type="button"
          disabled={targetBlocked || status !== "streaming"}
          onClick={onKeyframe}
          title="请求 agent 立即补一个关键帧（IDR）；命令只登记请求，由屏幕 UDP 循环下一拍发出"
        >
          请求关键帧
        </Button>
        <Button variant="ghost" type="button" disabled={!agentId || targetBlocked} onClick={onRestart}>
          重连
        </Button>
      </div>
    </div>
  );
}
