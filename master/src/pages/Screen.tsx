//! 屏幕监控页：订阅 agent 的 H.264 实时桌面并上屏，可选接管键鼠。
//!
//! 结构与交互终端页共用同一套 panel 语言（panel-head + 舞台 + 底栏），
//! 只有中间舞台从「滚动文本」换成「canvas 画面」。
//!
//! 数据链路：useScreenStream()（经 Tauri Channel 实时推送屏幕帧）→ WebCodecs 解码
//! → 把每一帧 drawImage 到 canvas 后立刻 close() 释放显存。
//! 输入链路：useScreenInput() 把画布上的鼠标与整页键盘编码成 2600 批次下发。
//! 截图链路：useScreenSnapshot() 下发 2510 并轮询 loot 取回单张原图。
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { SessionRecord } from "../lib/sessionTypes";
import { useSessions } from "../lib/useSessions";
import { useScreenStream } from "../lib/useScreenStream";
import {
  SCREEN_STREAM_DEFAULT_FPS,
  SCREEN_STREAM_DEFAULT_MAX_HEIGHT,
  SCREEN_STREAM_FPS_PRESETS,
  SCREEN_STREAM_RESOLUTION_PRESETS,
  startScreenStream,
} from "../lib/screenStreamCommand";
import type { ScreenResolutionHeight, ScreenUdpEndpoint } from "../lib/screenStreamCommand";
import {
  createScreenCanvasRenderer,
  type ScreenCanvasRenderer,
} from "../lib/screenWebglRenderer";
import { screenStreamStopGuard } from "../lib/screenStreamStopGuard";
import {
  screenStreamUnavailableReason,
  supportsClipboard,
  supportsScreenInput,
  supportsScreenStream,
} from "../lib/screenCapability";
import { useToast } from "../components/ui/toast";
import { sendScreenInput } from "../lib/agentApi";
import { encodeInputBatch, type InputEvent } from "../lib/screenInput";
import { useScreenInput } from "../lib/useScreenInput";
import { useScreenSnapshot } from "../lib/useScreenSnapshot";
import { ScreenHeader, type ScreenShortcutPreset } from "./screen/ScreenHeader";
import { ScreenClipboardPanel } from "./screen/ScreenClipboardPanel";
import { useClipboardPanel } from "./screen/useClipboardPanel";
import { ScreenStage } from "./screen/ScreenStage";
import { ScreenFooter, type ScreenFooterProps } from "./screen/ScreenFooter";
import { STATUS_LABEL } from "./screen/screenStatus";

/** localStorage 键名：记住用户偏好的桌面流目标帧率档位。 */
const SCREEN_TARGET_FPS_STORAGE_KEY = "smartlink:screen-target-fps";

/** localStorage 键名：记住用户偏好的桌面流输出分辨率档位（0=原画 / 1080 / 720）。 */
const SCREEN_MAX_HEIGHT_STORAGE_KEY = "smartlink:screen-max-height";

/** 读取已保存的目标帧率档位，非法值回落默认 60 fps。 */
function loadPreferredTargetFps(): number {
  try {
    const raw = window.localStorage.getItem(SCREEN_TARGET_FPS_STORAGE_KEY);
    const parsed = raw ? Number.parseInt(raw, 10) : Number.NaN;
    if ((SCREEN_STREAM_FPS_PRESETS as readonly number[]).includes(parsed)) {
      return parsed;
    }
  } catch {
    // localStorage 不可用时静默回落默认 60 fps。
  }
  return SCREEN_STREAM_DEFAULT_FPS;
}

/** 读取已保存的分辨率上限档位，非法值回落默认原画。 */
function loadPreferredMaxHeight(): ScreenResolutionHeight {
  try {
    const raw = window.localStorage.getItem(SCREEN_MAX_HEIGHT_STORAGE_KEY);
    const parsed = raw ? Number.parseInt(raw, 10) : Number.NaN;
    const match = SCREEN_STREAM_RESOLUTION_PRESETS.find((preset) => preset.height === parsed);
    if (match) {
      return match.height;
    }
  } catch {
    // localStorage 不可用时静默回落原画。
  }
  return SCREEN_STREAM_DEFAULT_MAX_HEIGHT;
}

/**
 * 屏幕监控视图（工作台 Agent 二级页签）。
 *
 * @param agentId 目标 agent id（由工作台一级标签固定）
 * @param screenUdpEndpoint 健康检查通告的屏幕流 UDP 端点（screen_udp_port / screen_udp_host）；缺失时 agent 回落旧行为
 */
export function Screen({
  agentId,
  screenUdpEndpoint,
  active = true,
  onMetricsChange,
}: {
  /** 固定目标 agent id */
  agentId: string;
  screenUdpEndpoint?: ScreenUdpEndpoint;
  /** 工作台内是否当前可见：隐藏时停流并退出键鼠接管，避免后台空烧 GPU */
  active?: boolean;
  /** 嵌入统一工作台时把底栏指标上抛给工作台单行状态条，避免底部叠两行 */
  onMetricsChange?: (metrics: ScreenFooterProps | null) => void;
}) {
  const { sessions, error: sessionsError } = useSessions();
  // 2600 控制态：开启后画布鼠标与整页键盘都转发给目标机。
  const [controlling, setControlling] = useState(false);
  // 推流目标帧率档位（30 / 60 / 90 fps，默认 60 fps），持久化到本地存储。
  const [targetFps, setTargetFps] = useState<number>(loadPreferredTargetFps);
  // 推流分辨率上限档位（0=原画 / 1080p / 720p），持久化到本地存储。
  const [maxHeight, setMaxHeight] = useState<ScreenResolutionHeight>(loadPreferredMaxHeight);
  // 当前目标显示器下标（0=屏1，1=屏2...），切换目标会话时回到主屏 0。
  const [monitorIndex, setMonitorIndex] = useState<number>(0);
  // 全屏沉浸控制状态。
  const [fullscreen, setFullscreen] = useState(false);
  const panelRef = useRef<HTMLElement>(null);
  const shortcutSeqRef = useRef(0x7000_0000);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  // 复用同一个画布渲染器（WebGL2/WebGL 纹理直绘优先，不可用自动回退 2D）。
  const rendererRef = useRef<ScreenCanvasRenderer | null>(null);
  // 跟踪渲染器绑定的画布实例：切换/重建 canvas 时自动重建渲染器。
  const rendererCanvasRef = useRef<HTMLCanvasElement | null>(null);

  // 组件卸载时释放 GL 纹理与着色器，防止切页反复开关泄漏显存。
  useEffect(() => {
    return () => {
      rendererRef.current?.dispose();
      rendererRef.current = null;
      rendererCanvasRef.current = null;
    };
  }, []);

  /**
   * 解码出的一帧画到 canvas。
   *
   * 优先走 WebGL2/WebGL 显存纹理直绘，减少 2D 合成拷贝；绘制结束立刻 close() 释放解码器显存。
   */
  const onFrame = useCallback((frame: VideoFrame) => {
    try {
      const canvas = canvasRef.current;
      if (!canvas) return;
      if (!rendererRef.current || rendererCanvasRef.current !== canvas) {
        rendererRef.current?.dispose();
        rendererRef.current = createScreenCanvasRenderer(canvas);
        rendererCanvasRef.current = canvas;
      }
      rendererRef.current?.draw(frame);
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
        // 2600 只有 Specter / Phantom 实现了注入；与推流能力分开判定
        controllable: supportsScreenInput(row.agent),
        // 2610 同样只有 Specter / Phantom 实现；Demon / Archon 会丢弃该命令
        clipboard: supportsClipboard(row.agent),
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
  // 控制态不要求能出实时画面（Phantom 目前只有 2510），只要求家族实现了 2600。
  const targetCanControl = Boolean(selectedOption && selectedOption.active && selectedOption.controllable);
  // 剪切板与键鼠注入同门槛：家族支持 + 目标在线；不需要目标能出实时画面。
  const targetCanClipboard = Boolean(selectedOption && selectedOption.active && selectedOption.clipboard);

  // 不可见时传空串：useScreenStream 只在 agentId 非空时拉帧，隐藏标签不会继续吃 GPU。
  const {
    status,
    error,
    codec,
    encoderMode,
    decodeAcceleration,
    stats,
    udpMetrics,
    restart,
    requestKeyframe,
  } = useScreenStream(active ? streamAgentId : "", onFrame);

  const monitorCount = udpMetrics?.monitorCount ?? 1;
  // 监听浏览器原生全屏状态变化（例如按 ESC 或系统快捷键退出全屏时同步按钮文案）。
  useEffect(() => {
    const onFullscreenChange = () => {
      setFullscreen(document.fullscreenElement === panelRef.current);
    };
    document.addEventListener("fullscreenchange", onFullscreenChange);
    return () => document.removeEventListener("fullscreenchange", onFullscreenChange);
  }, []);

  const toast = useToast();

  // 截图会盖住 canvas，抓图前必须先退出控制态，否则鼠标落在图片上发不出去。
  const handleCaptureStart = useCallback(() => setControlling(false), []);
  const { snapshot, capturing, captureError, resetSnapshot, captureSnapshot, saveSnapshot } =
    useScreenSnapshot({
      agentId,
      targetKnown,
      targetOffline,
      onCaptureStart: handleCaptureStart,
      toast,
    });

  // 剪切板面板：展开状态、下发 hook 与两个入口回调都收在 useClipboardPanel 里。
  const clipboard = useClipboardPanel({
    agentId,
    targetKnown,
    targetOffline,
    canClipboard: targetCanClipboard,
    toast,
  });

  // 页面打开即让 agent 开始推流：agent 只在收到 2590 后才创建采集管道。
  // 这里不等首帧到达——推流请求与拉帧定时器各自独立；
  // 拉帧端错过前几帧也没关系，编码器每 5 秒会补一个关键帧。
  useEffect(() => {
    // 工作台里被切走的标签不推流：回到该标签时再重新下发 2590。
    if (!active || !agentId) return;
    // 目标未同步、离线或不支持推流：不发 2590，也不注册 stop 清理。
    if (!targetKnown || targetOffline || targetUnsupported) return;
    let cancelled = false;
    // StrictMode 会先 setup → cleanup → setup。第二轮 setup 先撤销上一轮
    // 清理排队的 stop，否则 agent 会收到「start、start、stop」而刚出画面就断流。
    screenStreamStopGuard.cancel(agentId);
    // 端点来自健康检查（screen_udp_port / screen_udp_host），同时携带目标帧率与分辨率档位；
    // 老版本 agent 自动忽略未识别尾字节，新版本按所选档位启动或热切换。
    startScreenStream(agentId, screenUdpEndpoint, targetFps, maxHeight, monitorIndex).catch(
      (reason: unknown) => {
        if (cancelled) return;
        const message = reason instanceof Error ? reason.message : String(reason);
        toast(`屏幕流启动失败：${message}`, "error");
      },
    );
    return () => {
      cancelled = true;
      // 离开页面必须停流：否则 agent 会一直采集/编码，白烧 GPU 和带宽。
      // 延迟 500 ms 再发 stop，给 StrictMode 的重新挂载留出取消窗口；
      // 真正卸载时定时器仍会触发，不会漏停。
      screenStreamStopGuard.schedule(agentId);
    };
  }, [agentId, active, targetKnown, targetOffline, targetUnsupported, screenUdpEndpoint, toast]);

  const handleTargetFpsChange = useCallback(
    (nextFps: number) => {
      if (nextFps === targetFps) return;
      setTargetFps(nextFps);
      try {
        window.localStorage.setItem(SCREEN_TARGET_FPS_STORAGE_KEY, String(nextFps));
      } catch {
        // 存储受限时忽略持久化失败。
      }
      if (!active || !agentId || targetBlocked) return;
      startScreenStream(agentId, screenUdpEndpoint, nextFps, maxHeight, monitorIndex)
        .then(() => {
          toast(`已下发目标帧率 ${nextFps} fps`, "info");
        })
        .catch((reason: unknown) => {
          const message = reason instanceof Error ? reason.message : String(reason);
          toast(`切换帧率失败：${message}`, "error");
        });
    },
    [active, agentId, maxHeight, monitorIndex, screenUdpEndpoint, targetBlocked, targetFps, toast],
  );

  const handleMaxHeightChange = useCallback(
    (nextMaxHeight: ScreenResolutionHeight) => {
      if (nextMaxHeight === maxHeight) return;
      setMaxHeight(nextMaxHeight);
      try {
        window.localStorage.setItem(SCREEN_MAX_HEIGHT_STORAGE_KEY, String(nextMaxHeight));
      } catch {
        // 存储受限时忽略持久化失败。
      }
      if (!active || !agentId || targetBlocked) return;
      const label = nextMaxHeight === 0 ? "原画" : `${nextMaxHeight}p`;
      startScreenStream(agentId, screenUdpEndpoint, targetFps, nextMaxHeight, monitorIndex)
        .then(() => {
          toast(`已切换输出分辨率为 ${label}`, "info");
        })
        .catch((reason: unknown) => {
          const message = reason instanceof Error ? reason.message : String(reason);
          toast(`切换分辨率失败：${message}`, "error");
        });
    },
    [active, agentId, maxHeight, monitorIndex, screenUdpEndpoint, targetBlocked, targetFps, toast],
  );

  const handleMonitorChange = useCallback(
    (nextMonitor: number) => {
      if (nextMonitor === monitorIndex) return;
      setMonitorIndex(nextMonitor);
      if (!active || !agentId || targetBlocked) return;
      startScreenStream(agentId, screenUdpEndpoint, targetFps, maxHeight, nextMonitor)
        .then(() => {
          toast(`已切换至显示器 屏 ${nextMonitor + 1}`, "info");
        })
        .catch((reason: unknown) => {
          const message = reason instanceof Error ? reason.message : String(reason);
          toast(`切换显示器失败：${message}`, "error");
        });
    },
    [active, agentId, maxHeight, monitorIndex, screenUdpEndpoint, targetBlocked, targetFps, toast],
  );

  const handleSendShortcut = useCallback(
    (preset: ScreenShortcutPreset) => {
      if (!agentId || !targetCanControl) return;
      const events: InputEvent[] = [];
      for (const vk of preset.vks) {
        events.push({ kind: "key", vk, down: true });
      }
      for (let idx = preset.vks.length - 1; idx >= 0; idx -= 1) {
        const vk = preset.vks[idx];
        if (vk !== undefined) events.push({ kind: "key", vk, down: false });
      }
      const seq = shortcutSeqRef.current;
      shortcutSeqRef.current = (seq + 1) >>> 0;
      const payload = encodeInputBatch(seq, events);
      void sendScreenInput(agentId, payload)
        .then(() => {
          toast(`已发送组合键：${preset.keysHint}`, "info");
        })
        .catch((reason: unknown) => {
          const message = reason instanceof Error ? reason.message : String(reason);
          toast(`发送组合键失败：${message}`, "error");
        });
    },
    [agentId, targetCanControl, toast],
  );

  const handleToggleFullscreen = useCallback(() => {
    const panel = panelRef.current;
    if (!panel) return;
    if (document.fullscreenElement === panel) {
      void document.exitFullscreen().catch(() => {});
      return;
    }
    void panel.requestFullscreen().catch((reason: unknown) => {
      const message = reason instanceof Error ? reason.message : String(reason);
      toast(`进入全屏失败：${message}`, "warn");
    });
  }, [toast]);

  // 切换目标或目标转离线时清空画布：旧帧不能留着冒充实时画面。
  useEffect(() => {
    rendererRef.current?.clear();
  }, [agentId, targetOffline, targetUnsupported]);

  // 切换目标时清掉上一台机器的截图，避免把旧画面当成新目标的画面。
  // 同时强制退出控制态并切回主屏 0：换会话必须重新确认，不能一换机器就自动接管键鼠。
  useEffect(() => {
    resetSnapshot();
    setControlling(false);
    setMonitorIndex(0);
  }, [agentId, resetSnapshot]);

  // 目标掉线、家族不支持输入或工作台切到别的标签时自动收手：否则 window 上的键盘监听还在，
  // 用户会在本地页面里「打字到空气」，且无法用 ESC 之外的方式退出。
  useEffect(() => {
    if (controlling && (!targetCanControl || !active)) setControlling(false);
  }, [controlling, targetCanControl, active]);

  // 控制态才接管事件；agentId 始终传入，关闭控制时 hook 的 cleanup 才能
  // 把还按着的键在真实目标上抬起，而不是对着空字符串清账。
  useScreenInput({
    agentId,
    enabled: controlling,
    canvasRef,
    onError: (message) => toast(message, "error"),
    onEscape: () => setControlling(false),
  });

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

  // 嵌入工作台时将实时指标上抛给底部单行状态条，失活或卸载时清空，避免串台。
  useEffect(() => {
    if (!onMetricsChange) return;
    if (!active) {
      onMetricsChange(null);
      return;
    }
    onMetricsChange({ codec, encoderMode, decodeText, stats, firstFrameText, udpMetrics });
  }, [active, codec, decodeText, encoderMode, firstFrameText, onMetricsChange, stats, udpMetrics]);

  useEffect(() => {
    if (!onMetricsChange) return;
    return () => onMetricsChange(null);
  }, [onMetricsChange]);
  const empty = targetBlocked || status === "idle" || status === "connecting";
  const unsupportedHint = selectedOption
    ? `${screenStreamUnavailableReason(selectedOption.agent) ?? "该会话不支持实时屏幕流"}；点击「抓取截图」获取 2510 单张画面`
    : "请选择目标会话";

  /** 开关键鼠接管；开启时清掉 2510 叠层，保证鼠标事件能落到 canvas 上。 */
  const toggleControl = useCallback(() => {
    if (controlling) {
      setControlling(false);
      return;
    }
    if (!targetCanControl) return;
    resetSnapshot();
    toast("将接管目标键鼠，按 ESC 可随时释放", "warn");
    setControlling(true);
  }, [controlling, targetCanControl, resetSnapshot, toast]);

  return (
    <section
      ref={panelRef}
      className={fullscreen ? "panel screen-panel is-embedded bg-[var(--bg)]" : "panel screen-panel is-embedded"}
      aria-label="屏幕监控"
    >
      <ScreenHeader
        agentId={agentId}
        tone={tone}
        controlling={controlling}
        sessionsError={sessionsError}
        capturing={capturing}
        hasSnapshot={snapshot !== null}
        targetKnown={targetKnown}
        targetOffline={targetOffline}
        targetCanControl={targetCanControl}
        canClipboard={targetCanClipboard}
        clipboardBusy={clipboard.busy}
        onReadClipboard={clipboard.handleRead}
        onOpenClipboard={() => clipboard.setOpen(true)}
        targetBlocked={targetBlocked}
        status={status}
        targetFps={targetFps}
        onTargetFpsChange={handleTargetFpsChange}
        maxHeight={maxHeight}
        onMaxHeightChange={handleMaxHeightChange}
        monitorCount={monitorCount}
        monitorIndex={monitorIndex}
        onMonitorChange={handleMonitorChange}
        onSendShortcut={handleSendShortcut}
        fullscreen={fullscreen}
        onToggleFullscreen={handleToggleFullscreen}
        onCapture={() => void captureSnapshot()}
        onSave={() => {
          if (snapshot) void saveSnapshot(snapshot);
        }}
        onToggleControl={toggleControl}
        onKeyframe={requestKeyframe}
        onRestart={restart}
      />

      <ScreenClipboardPanel {...clipboard.panelProps} />

      <ScreenStage
        canvasRef={canvasRef}
        controlling={controlling}
        snapshot={snapshot}
        captureError={captureError}
        empty={empty}
        targetOffline={targetOffline}
        targetUnsupported={targetUnsupported}
        targetKnown={targetKnown}
        agentId={agentId}
        status={status}
        unsupportedHint={unsupportedHint}
        error={error}
        targetBlocked={targetBlocked}
        onRestart={restart}
      />

      {onMetricsChange && !fullscreen ? null : (
        <ScreenFooter
          codec={codec}
          encoderMode={encoderMode}
          decodeText={decodeText}
          stats={stats}
          firstFrameText={firstFrameText}
          udpMetrics={udpMetrics}
        />
      )}
    </section>
  );
}
