//! 屏幕舞台：常驻 canvas + 2510 截图叠层 + 空态/错误提示。
//!
//! 为什么 canvas 不能条件渲染：控制态把鼠标事件绑在 canvas 元素上，如果切到
//! 2510 截图时把 canvas 从 DOM 里换掉，重新开启控制后 hook 还拿着旧引用，
//! 事件永远绑不到新节点。所以 canvas 始终渲染，截图用绝对定位盖在上面，
//! 进入截图态只做 `visibility: hidden`，不卸载。

import type { RefObject } from "react";
import { RotateCw } from "lucide-react";
import { Button } from "../../components/ui/button";
import type { ScreenStreamStatus } from "../../lib/useScreenStream";
import type { SnapshotState } from "../../lib/screenSnapshot";
import { IconWarning } from "../../components/icons";

/** 舞台组件的全部入参；只做展示，不持有业务状态。 */
export interface ScreenStageProps {
  /** 画面 canvas 的引用；由页面创建并交给输入 hook 复用。 */
  canvasRef: RefObject<HTMLCanvasElement>;
  /** 是否处于键鼠接管态；为 true 时给 canvas 加准星光标与描边。 */
  controlling: boolean;
  /** 2510 单张截图的预览状态；非空时覆盖在 canvas 之上。 */
  snapshot: SnapshotState | null;
  /** 最近一次截图失败原因；有截图预览时不再显示。 */
  captureError: string | null;
  /** 是否应显示空态文案（目标不可用或尚未出帧）。 */
  empty: boolean;
  /** 目标心跳是否已掉线。 */
  targetOffline: boolean;
  /** 目标家族是否不支持 2590 实时流。 */
  targetUnsupported: boolean;
  /** 会话列表里是否已经出现当前目标。 */
  targetKnown: boolean;
  /** 当前目标 agent id；空串表示尚未选择。 */
  agentId: string;
  /** 屏幕流连接状态，用于区分「连接中」与「请选择会话」。 */
  status: ScreenStreamStatus;
  /** 不支持实时流时的中文原因，直接展示。 */
  unsupportedHint: string;
  /** 屏幕流错误原文；目标被能力判定拦下时不展示。 */
  error: string | null;
  /** 当前目标是否被离线/不支持/未同步任一条件拦下。 */
  targetBlocked: boolean;
  /** 错误浮层的重连回调。 */
  onRestart: () => void;
}

/**
 * 渲染画面区域。
 *
 * 层级从下到上固定为：canvas → 截图 → 截图角标 → 截图失败提示 → 空态提示
 * → 屏幕流错误浮层。顺序不能换：错误浮层必须压住空态，否则两者会叠字。
 */
export function ScreenStage({
  canvasRef,
  controlling,
  snapshot,
  captureError,
  empty,
  targetOffline,
  targetUnsupported,
  targetKnown,
  agentId,
  status,
  unsupportedHint,
  error,
  targetBlocked,
  onRestart,
}: ScreenStageProps) {
  return (
    <div className={snapshot ? "screen-stage is-snapshot" : "screen-stage"}>
      <canvas
        ref={canvasRef}
        className={controlling ? "screen-canvas is-controlling" : "screen-canvas"}
        width={1280}
        height={720}
      />
      {snapshot ? (
        <img className="screen-snapshot" src={snapshot.url} alt={`${snapshot.name} 目标桌面截图`} />
      ) : null}
      {snapshot ? <div className="screen-snapshot-meta">2510 · {snapshot.name}</div> : null}
      {captureError && !snapshot ? (
        <div className="screen-capture-error" role="alert">
          {captureError}
        </div>
      ) : null}
      {empty && !snapshot ? (
        <div className="screen-hint" role="status">
          {targetOffline
            ? "目标已离线，暂无实时画面"
            : targetUnsupported
              ? unsupportedHint
              : !targetKnown && agentId
                ? "正在同步会话信息…"
                : status === "connecting"
                  ? "正在连接屏幕流…"
                  : "请选择目标会话"}
        </div>
      ) : null}
      {error && !targetBlocked ? (
        <div className="term-error-pop" role="alert" aria-live="assertive">
          <span className="term-error-icon">
            <IconWarning className="i-16" />
          </span>
          <div className="term-error-copy">
            <strong>屏幕流中断</strong>
            <p>{error}</p>
          </div>
          <Button
            type="button"
            variant="soft"
            size="sm"
            className="h-7 gap-1 px-2 text-xs"
            aria-label="重新连接屏幕流"
            onClick={onRestart}
            title="重新连接"
          >
            <RotateCw className="size-3.5" />
            重连
          </Button>
        </div>
      ) : null}
    </div>
  );
}
