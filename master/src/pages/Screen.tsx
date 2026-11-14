//! 屏幕监控页：订阅 agent 的 H.264 实时桌面并上屏。
//!
//! 结构与交互终端页共用同一套 panel 语言（panel-head + 舞台 + 底栏），
//! 只有中间舞台从「滚动文本」换成「canvas 画面」。
//!
//! 数据链路：useScreenStream()（定时拉取 screen_frame 单帧）→ WebCodecs 解码
//! → 本组件把每一帧 drawImage 到 canvas 后立刻 close() 释放显存。
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useNavigate } from "react-router-dom";
import type { SessionRecord } from "../lib/sessionTypes";
import { useSessions } from "../lib/useSessions";
import { useScreenStream } from "../lib/useScreenStream";
import { startScreenStream } from "../lib/screenStreamCommand";
import type { ScreenUdpEndpoint } from "../lib/screenStreamCommand";
import { screenStreamStopGuard } from "../lib/screenStreamStopGuard";
import { pickScreenTarget } from "../lib/screenTarget";
import { screenStreamUnavailableReason, supportsScreenStream } from "../lib/screenCapability";
import { taskAgent } from "../lib/agentApi";
import { lootGetBase64, lootList, lootSaveToDownload } from "../lib/commands";
import {
  SNAPSHOT_POLL_INTERVAL_MS,
  SNAPSHOT_TIMEOUT_MS,
  imageMimeFromBase64,
  pickNewestNewLoot,
  type LootListItem,
  type SnapshotState,
} from "../lib/screenSnapshot";
import { useToast } from "../components/ui/toast";
import type { ScreenStreamStatus } from "../lib/useScreenStream";
import { formatBytes } from "../lib/payloadFormat";
import { IconClose, IconMonitor, IconWarning } from "../components/icons";

/** 轮询等待；单独抽出来便于以后替换成可取消的定时器。 */
function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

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
 * @param screenUdpEndpoint 健康检查通告的屏幕流 UDP 端点（screen_udp_port / screen_udp_host）；缺失时 agent 回落旧行为
 */
export function Screen({
  initialAgentId,
  screenUdpEndpoint,
}: {
  initialAgentId?: string;
  screenUdpEndpoint?: ScreenUdpEndpoint;
}) {
  const navigate = useNavigate();
  const { sessions, error: sessionsError } = useSessions();
  // 目标 agent：优先用外部带入值；用户手动改过之后以本地选择为准
  const [agentId, setAgentId] = useState<string>(initialAgentId ?? "");
  const [agentTouched, setAgentTouched] = useState(false);
  // 2510 单张截图：预览地址、抓取中状态、失败原因。
  const [snapshot, setSnapshot] = useState<SnapshotState | null>(null);
  const [capturing, setCapturing] = useState(false);
  const [captureError, setCaptureError] = useState<string | null>(null);
  // state 更新是异步的，连点两次会并发下发两条 2510；用 ref 做同步互斥。
  const captureBusyRef = useRef(false);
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
  // 拉帧定时器，20 秒后再弹一条「没有收到任何屏幕帧」，
  // 而 canvas 上仍留着旧画面。
  const selectedOption = options.find((option) => option.id === agentId);
  // 会话列表尚未拉到时不能假设目标支持推流，否则打开 Archon 会话的瞬间
  // 就会先发一条 2590，等列表到位才发现发错了。
  const targetKnown = Boolean(selectedOption);
  const targetOffline = Boolean(selectedOption && !selectedOption.active);
  const targetUnsupported = Boolean(selectedOption && !selectedOption.streamable);
  const targetBlocked = !targetKnown || targetOffline || targetUnsupported;
  const streamAgentId = targetBlocked ? "" : agentId;

  const { status, error, codec, decodeAcceleration, stats, restart, requestKeyframe } =
    useScreenStream(streamAgentId, onFrame);

  // 页面打开即让 agent 开始推流：agent 只在收到 2590 后才创建采集管道。
  // 这里不等首帧到达——推流请求与拉帧定时器各自独立；
  // 拉帧端错过前几帧也没关系，编码器每 5 秒会补一个关键帧。
  const toast = useToast();
  useEffect(() => {
    if (!agentId) return;
    // 目标未同步、离线或不支持推流：不发 2590，也不注册 stop 清理。
    if (!targetKnown || targetOffline || targetUnsupported) return;
    let cancelled = false;
    // StrictMode 会先 setup → cleanup → setup。第二轮 setup 先撤销上一轮
    // 清理排队的 stop，否则 agent 会收到「start、start、stop」而刚出画面就断流。
    screenStreamStopGuard.cancel(agentId);
    // 端点来自健康检查（screen_udp_port / screen_udp_host）；
    // 取不到时传 undefined，保持单字节旧载荷，绝不因缺端点阻断推流。
    startScreenStream(agentId, screenUdpEndpoint).catch((reason: unknown) => {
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
  }, [agentId, targetKnown, targetOffline, targetUnsupported, screenUdpEndpoint, toast]);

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

  // 切换目标时清掉上一台机器的截图，避免把旧画面当成新目标的画面。
  useEffect(() => {
    setSnapshot(null);
    setCaptureError(null);
  }, [agentId]);

  // blob URL 必须显式释放，否则每次抓图都会把整张位图留在内存里。
  useEffect(() => {
    const current = snapshot;
    return () => {
      if (current) URL.revokeObjectURL(current.url);
    };
  }, [snapshot]);

  // 能力提示优先于连接状态：Archon 从来不会出帧，显示「连接中」会误导。
  const tone =
    !targetKnown && agentId
      ? { text: "同步中", tone: "is-pending" }
      : targetOffline
        ? { text: "目标离线", tone: "is-idle" }
        : targetUnsupported
          ? { text: "单张截图", tone: "is-idle" }
          : STATUS_LABEL[status];
  const firstFrameText = stats.firstFrameMs === null ? "--" : `${stats.firstFrameMs} ms`;
  // 解码路径只显示解码器自己的选择：hardware=已要求硬解，auto=硬解不可用后自动降级
  const decodeText =
    decodeAcceleration === "hardware" ? "硬件" : decodeAcceleration === "auto" ? "自动" : "--";
  const empty = targetBlocked || status === "idle" || status === "connecting";
  const unsupportedHint = selectedOption
    ? `${screenStreamUnavailableReason(selectedOption.agent) ?? "该会话不支持实时屏幕流"}；点击「抓取截图」获取 2510 单张画面`
    : "请选择目标会话";

  /**
   * 下发 2510 并等待 loot 里出现新记录。
   *
   * 基线 id 在任务下发前读取，只接受比基线更新的记录，避免把上一次截图
   * 当成这次的结果。列表按 id 倒序返回，这里仍取最大值，不依赖排序。
   */
  const captureSnapshot = useCallback(async () => {
    if (!agentId || !targetKnown || targetOffline || captureBusyRef.current) return;
    captureBusyRef.current = true;
    setCapturing(true);
    setCaptureError(null);
    try {
      // 基线列表：只取一条，用当前最大 id 作为新旧分界。
      const baselinePage = await lootList<{ items?: LootListItem[] }>({
        kind: "screenshot",
        agentId,
        limit: 1,
      });
      const baselineId = baselinePage.items?.[0]?.id ?? 0;
      await taskAgent(agentId, "screenshot", "screenshot");

      const deadline = Date.now() + SNAPSHOT_TIMEOUT_MS;
      while (Date.now() < deadline) {
        await sleep(SNAPSHOT_POLL_INTERVAL_MS);
        const page = await lootList<{ items?: LootListItem[] }>({
          kind: "screenshot",
          agentId,
          limit: 1,
        });
        const fresh = pickNewestNewLoot(page.items ?? [], baselineId);
        if (!fresh) continue;
        const base64 = await lootGetBase64(fresh.id);
        const bytes = Uint8Array.from(atob(base64), (char) => char.charCodeAt(0));
        const url = URL.createObjectURL(
          new Blob([bytes], { type: imageMimeFromBase64(base64) }),
        );
        setSnapshot({ id: fresh.id, name: fresh.name, url });
        toast(`已获取截图 ${fresh.name}`, "success");
        return;
      }
      throw new Error("等待截图超时（60 秒）；目标可能没有图形桌面");
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      setCaptureError(message);
      toast(`截图失败：${message}`, "error");
    } finally {
      captureBusyRef.current = false;
      setCapturing(false);
    }
  }, [agentId, targetKnown, targetOffline, toast]);

  /** 把当前截图原图保存到系统下载目录。 */
  const saveSnapshot = useCallback(
    async (shot: SnapshotState) => {
      try {
        const path = await lootSaveToDownload(shot.id, shot.name);
        toast(`截图已保存：${path}`, "success");
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        toast(`保存失败：${message}`, "error");
      }
    },
    [toast],
  );

  return (
    <section className="panel screen-panel" aria-label="屏幕监控">
      <div className="panel-head">
        <div className="panel-title-group">
          <span className="panel-title">
            <IconMonitor className="i-14" /> 屏幕监控 / 截图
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
                <option value="">{options.length === 0 ? "无可用会话" : "请选择目标"}</option>
              ) : null}
              {options.map((option) => (
                <option key={option.id} value={option.id}>
                  {option.label} ({option.id}){option.active ? "" : " · 离线"}
                  {option.streamable ? "" : " · 仅单张截图"}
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
            disabled={!agentId || !targetKnown || targetOffline || capturing}
            onClick={() => void captureSnapshot()}
            title="下发 2510 单张截图；需要目标有图形桌面（X11 / Wayland / Xvfb）"
          >
            {capturing ? "抓取中…" : "抓取截图"}
          </button>
          {snapshot ? (
            <button
              type="button"
              className="btn btn-ghost"
              onClick={() => void saveSnapshot(snapshot)}
              title="保存原图到系统下载目录"
            >
              保存图片
            </button>
          ) : null}
          <button
            type="button"
            className="btn btn-ghost"
            disabled={targetBlocked || status !== "streaming"}
            onClick={() => requestKeyframe()}
            title="请求 agent 立即补一个关键帧（IDR）；命令只登记请求，由屏幕 UDP 循环下一拍发出"
          >
            请求关键帧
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
        {snapshot ? (
          <img
            className="screen-snapshot"
            src={snapshot.url}
            alt={`${snapshot.name} 目标桌面截图`}
          />
        ) : (
          <canvas ref={canvasRef} className="screen-canvas" width={1280} height={720} />
        )}
        {snapshot ? (
          <div className="screen-snapshot-meta">2510 · {snapshot.name}</div>
        ) : null}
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
          丢帧 <span className="mono">{stats.droppedFrames}</span>
          <span className="screen-foot-weak"> / 冻结 {stats.frozenEpisodes} 次</span>
        </span>
        <span className="status-sep" aria-hidden="true" />
        <span>
          首帧 <span className="mono">{firstFrameText}</span>
        </span>
      </div>
    </section>
  );
}