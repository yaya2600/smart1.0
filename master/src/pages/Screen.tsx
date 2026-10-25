//! 屏幕监控页：订阅 agent 的 H.264 实时桌面并上屏。
//!
//! 结构与交互终端页共用同一套 panel 语言（panel-head + 舞台 + 底栏），
//! 只有中间舞台从「滚动文本」换成「canvas 画面」。
//!
//! 数据链路：useScreenStream()（本机回环 WebSocket 代理）→ WebCodecs 解码
//! → 本组件把每一帧 drawImage 到 canvas 后立刻 close() 释放显存。
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useNavigate } from "react-router-dom";
import type { SessionRecord } from "../lib/sessionTypes";
import { useSessions } from "../lib/useSessions";
import { useScreenStream } from "../lib/useScreenStream";
import { startScreenStream } from "../lib/screenStreamCommand";
import { screenStreamStopGuard } from "../lib/screenStreamStopGuard";
import { pickScreenTarget } from "../lib/screenTarget";
import { screenStreamUnavailableReason, supportsScreenStream } from "../lib/screenCapability";
import { useToast } from "../components/ui/toast";
import type { ScreenStreamStatus } from "../lib/useScreenStream";
import { formatBytes } from "../lib/payloadFormat";
import { IconClose, IconMonitor, IconWarning } from "../components/icons";

/** 状态 → 角标文案与语义色。 */
const STATUS_LABEL: Record<ScreenStreamStatus, { text: string; tone: string }> = {
  idle: { text: "未选择会话", tone: "is-idle" },
  connecting: { text: "连接中…", tone: "is-pending" },
  streaming: { text: "实时", tone: "is-live" },
  error: { text: "异常", tone: "is-warn" },
  closed: { text: "已断开", tone: "is-idle" },
};

/**
 * 屏幕监控页。
 *
 * @param initialAgentId 从会话抽屉带入的目标 agent id；为空时自动选第一个会话
 */
export function Screen({ initialAgentId }: { initialAgentId?: string }) {
  const navigate = useNavigate();
  const { sessions, error: sessionsError } = useSessions();
  // 目标 agent：优先用外部带入值；用户手动改过之后以本地选择为准
  const [agentId, setAgentId] = useState<string>(initialAgentId ?? "");
  const [agentTouched, setAgentTouched] = useState(false);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  // 复用同一个 2D 上下文：每帧重新 getContext 会多一次查找
  const contextRef = useRef<CanvasRenderingContext2D | null>(null);

  /**
   * 解码出的一帧画到 canvas。
   *
   * 尺寸只在分辨率变化时改 canvas 属性；直接每帧写 width/height 会清空画布
   * 并触发重排，表现为闪烁。
   */
  const onFrame = useCallback((frame: VideoFrame) => {
    try {
      const canvas = canvasRef.current;
      if (!canvas) return;
      if (canvas.width !== frame.displayWidth || canvas.height !== frame.displayHeight) {
        canvas.width = frame.displayWidth;
        canvas.height = frame.displayHeight;
      }
      if (!contextRef.current) {
        contextRef.current = canvas.getContext("2d");
      }
      // VideoFrame 不在 lib.dom 的 CanvasImageSource 联合里（见 types/webcodecs.d.ts）
      contextRef.current?.drawImage(frame as unknown as CanvasImageSource, 0, 0);
    } finally {
      // 不 close 会持续占用解码器显存，几秒内就能把解码队列撑爆
      frame.close();
    }
  }, []);

  // 目标候选项：与首页、交互终端同源。
  const options = useMemo(
    () =>
      sessions.map((row: SessionRecord) => ({
        id: row.id,
        label: row.host,
        // 心跳正常的会话才可能真的出画面；历史会话排在最前面但不能直接选中
        active: row.status === "active",
        // 2590 只有 Specter 认识；Archon/Demon/Phantom 走了也会被丢弃
        streamable: supportsScreenStream(row.agent),
        // 保留家族用于提示文案（例如「Archon 仅支持 2510 截图」）
        agent: row.agent,
      })),
    [sessions],
  );

  // 当前选中项的在线状态与推流能力。离线/不支持的目标都不建流：否则会白开
  // 本机代理和 WebSocket，20 秒后再弹一条「没有收到任何屏幕帧」，
  // 而 canvas 上仍留着旧画面。
  const selectedOption = options.find((option) => option.id === agentId);
  // 会话列表尚未拉到时不能假设目标支持推流，否则打开 Archon 会话的瞬间
  // 就会先发一条 2590，等列表到位才发现发错了。
  const targetKnown = Boolean(selectedOption);
  const targetOffline = Boolean(selectedOption && !selectedOption.active);
  const targetUnsupported = Boolean(selectedOption && !selectedOption.streamable);
  const targetBlocked = !targetKnown || targetOffline || targetUnsupported;
  const streamAgentId = targetBlocked ? "" : agentId;

  const { status, error, codec, decodeAcceleration, stats, restart } = useScreenStream(streamAgentId, onFrame);

  // 页面打开即让 agent 开始推流：agent 只在收到 2590 后才创建采集管道。
  // 这里不等待 WebSocket 握手完成——两者独立，谁先成功都不影响最终出帧；
  // 订阅端错过前几帧也没关系，编码器每 5 秒会补一个关键帧。
  const toast = useToast();
  useEffect(() => {
    if (!agentId) return;
    // 目标未同步、离线或不支持推流：不发 2590，也不注册 stop 清理。
    if (!targetKnown || targetOffline || targetUnsupported) return;
    let cancelled = false;
    // StrictMode 会先 setup → cleanup → setup。第二轮 setup 先撤销上一轮
    // 清理排队的 stop，否则 agent 会收到「start、start、stop」而刚出画面就断流。
    screenStreamStopGuard.cancel(agentId);
    startScreenStream(agentId).catch((reason: unknown) => {
      if (cancelled) return;
      const message = reason instanceof Error ? reason.message : String(reason);
      toast(`屏幕流启动失败：${message}`, "error");
    });
    return () => {
      cancelled = true;
      // 离开页面必须停流：否则 agent 会一直采集/编码，白烧 GPU 和带宽。
      // 延迟 500 ms 再发 stop，给 StrictMode 的重新挂载留出取消窗口；
      // 真正卸载时定时器仍会触发，不会漏停。
      screenStreamStopGuard.schedule(agentId);
    };
  }, [agentId, targetKnown, targetOffline, targetUnsupported, toast]);

  useEffect(() => {
    // 规则细节见 screenTarget.ts；抽成纯函数便于单测覆盖轮询时序。
    const next = pickScreenTarget(options, {
      currentId: agentId,
      initialAgentId,
      touched: agentTouched,
    });
    if (next !== null) setAgentId(next);
  }, [agentId, agentTouched, initialAgentId, options]);

  // 切换目标或目标转离线时清空画布：旧帧不能留着冒充实时画面。
  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    contextRef.current?.clearRect(0, 0, canvas.width, canvas.height);
  }, [agentId, targetOffline, targetUnsupported]);

  // 能力提示优先于连接状态：Archon 从来不会出帧，显示「连接中」会误导。
  const tone =
    !targetKnown && agentId
      ? { text: "同步中", tone: "is-pending" }
      : targetOffline
        ? { text: "目标离线", tone: "is-idle" }
        : targetUnsupported
          ? { text: "不支持实时流", tone: "is-warn" }
          : STATUS_LABEL[status];
  const firstFrameText = stats.firstFrameMs === null ? "--" : `${stats.firstFrameMs} ms`;
  // 解码路径只显示解码器自己的选择：hardware=已要求硬解，auto=硬解不可用后自动降级
  const decodeText =
    decodeAcceleration === "hardware" ? "硬件" : decodeAcceleration === "auto" ? "自动" : "--";
  const empty = targetBlocked || status === "idle" || status === "connecting";
  const unsupportedHint = selectedOption
    ? `${screenStreamUnavailableReason(selectedOption.agent) ?? "该会话不支持实时屏幕流"}；请改用 2510 单张截图`
    : "请选择目标会话";

  return (
    <section className="panel screen-panel" aria-label="屏幕监控">
      <div className="panel-head">
        <div className="panel-title-group">
          <span className="panel-title">
            <IconMonitor className="i-14" /> 屏幕监控
          </span>
          <label className="term-agent-picker">
            <span className="term-agent-label">目标</span>
            <select
              className="term-select"
              value={agentId}
              onChange={(event) => {
                setAgentTouched(true);
                setAgentId(event.target.value);
              }}
              disabled={options.length === 0}
            >
              {agentId === "" ? (
                <option value="">{options.length === 0 ? "无可用会话" : "无支持实时流的会话"}</option>
              ) : null}
              {options.map((option) => (
                <option key={option.id} value={option.id} disabled={!option.streamable}>
                  {option.label} ({option.id}){option.active ? "" : " · 离线"}
                  {option.streamable ? "" : " · 不支持实时流"}
                </option>
              ))}
            </select>
          </label>
          <span className={`screen-status ${tone.tone}`}>{tone.text}</span>
          {sessionsError ? (
            <span className="term-badge is-warn" title={sessionsError}>
              会话同步失败
            </span>
          ) : null}
        </div>
        <div className="panel-actions">
          <button type="button" className="btn btn-ghost" onClick={() => navigate("/")}>
            ← 返回会话
          </button>
          <button
            type="button"
            className="btn btn-ghost"
            disabled={!agentId || targetBlocked}
            onClick={restart}
          >
            重连
          </button>
        </div>
      </div>

      <div className="screen-stage">
        <canvas ref={canvasRef} className="screen-canvas" width={1280} height={720} />
        {empty ? (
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
            <button
              type="button"
              className="term-error-close"
              aria-label="关闭错误提示"
              onClick={restart}
              title="重新连接"
            >
              <IconClose className="i-12" />
            </button>
          </div>
        ) : null}
      </div>

      <div className="screen-foot">
        <span>
          编码 <span className="mono">{codec ?? "--"}</span>
          <span className="screen-foot-weak"> / 解码 {decodeText}</span>
        </span>
        <span className="status-sep" aria-hidden="true" />
        <span>
          帧率 <span className="mono">{stats.fps} fps</span>
        </span>
        <span className="status-sep" aria-hidden="true" />
        <span>
          码率 <span className="mono">{stats.bitrateKbps} kbit/s</span>
        </span>
        <span className="status-sep" aria-hidden="true" />
        <span>
          累计 <span className="mono">{formatBytes(stats.bytes)}</span>
          <span className="screen-foot-weak"> / {stats.frames} 帧</span>
        </span>
        <span className="status-sep" aria-hidden="true" />
        <span>
          首帧 <span className="mono">{firstFrameText}</span>
        </span>
      </div>
    </section>
  );
}