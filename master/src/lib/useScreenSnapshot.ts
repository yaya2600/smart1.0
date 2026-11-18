//! 2510 单张截图：状态、轮询与保存。
//!
//! 为什么单独抽 hook：屏幕页同时背着 2590 推流和 2600 键鼠注入两条链路，
//! 截图属于第三条独立链路（命令下发 → loot 轮询 → blob 预览 → 另存）。
//! 把它整块搬出来，页面只负责「点按钮」和「摆位置」。
//!
//! 轮询语义：先读当前最大 loot id 作为基线，只接受比基线更新的记录。
//! 这样上一次的截图不会被当成本次结果，也不会因为列表排序变化而误判。

import { useCallback, useEffect, useRef, useState } from "react";
import { taskAgent } from "./agentApi";
import { lootGetBase64, lootList, lootSaveToDownload } from "./commands";
import {
  SNAPSHOT_POLL_INTERVAL_MS,
  SNAPSHOT_TIMEOUT_MS,
  imageMimeFromBase64,
  pickNewestNewLoot,
  type LootListItem,
  type SnapshotState,
} from "./screenSnapshot";

/** 截图链路只用到成功与失败两种语气，收窄类型避免把 tone 拼错。 */
export type SnapshotToast = (message: string, tone: "success" | "error") => void;

/** 轮询等待；单独抽出来便于以后替换成可取消的定时器。 */
function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/** hook 入参：目标身份 + 调用方注入的两个副作用。 */
export interface UseScreenSnapshotParams {
  /** 当前目标 agent id；空串表示尚未选择，此时抓图直接返回。 */
  agentId: string;
  /** 会话列表里是否已经出现当前目标；未同步时不发 2510，避免打错机器。 */
  targetKnown: boolean;
  /** 目标心跳是否已掉线；离线时不发 2510。 */
  targetOffline: boolean;
  /**
   * 抓图前的回调。
   *
   * 截图叠层会盖住 canvas，页面需要在这里先退出键鼠接管态，
   * 否则鼠标落在图片上，2600 事件永远到不了画布。
   */
  onCaptureStart: () => void;
  /** 页面级 toast；由调用方传入，hook 不直接依赖 Provider。 */
  toast: SnapshotToast;
}

/** hook 返回值：预览状态 + 两个动作。 */
export interface ScreenSnapshotController {
  /** 当前预览中的截图；null 表示没有。 */
  snapshot: SnapshotState | null;
  /** 是否正在等待新截图落库。 */
  capturing: boolean;
  /** 最近一次抓图失败原因；成功后清空。 */
  captureError: string | null;
  /** 清空预览与错误（切换目标、开启控制、重新抓图时调用）。 */
  resetSnapshot: () => void;
  /** 下发 2510 并轮询 loot，拿到新截图后设置预览。 */
  captureSnapshot: () => Promise<void>;
  /** 把预览对应的原图另存到系统下载目录。 */
  saveSnapshot: (shot: SnapshotState) => Promise<void>;
}

/**
 * 管理 2510 单张截图的完整生命周期。
 *
 * 预览用 blob URL，切换或卸载时必须显式释放，否则每次抓图都会把整张
 * 位图留在内存里。
 */
export function useScreenSnapshot({
  agentId,
  targetKnown,
  targetOffline,
  onCaptureStart,
  toast,
}: UseScreenSnapshotParams): ScreenSnapshotController {
  // 预览地址、抓取中状态、失败原因。
  const [snapshot, setSnapshot] = useState<SnapshotState | null>(null);
  const [capturing, setCapturing] = useState(false);
  const [captureError, setCaptureError] = useState<string | null>(null);
  // state 更新是异步的，连点两次会并发下发两条 2510；用 ref 做同步互斥。
  const captureBusyRef = useRef(false);

  // 旧 blob URL 必须显式释放：每次抓图都是一张新位图，不释放就一直占内存。
  useEffect(() => {
    const current = snapshot;
    return () => {
      if (current) URL.revokeObjectURL(current.url);
    };
  }, [snapshot]);

  /** 清空预览与错误；blob URL 由上面的 effect 统一回收。 */
  const resetSnapshot = useCallback(() => {
    setSnapshot(null);
    setCaptureError(null);
  }, []);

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
    // 截图会盖住 canvas，控制态必须先收手，否则鼠标落在图片上发不出去。
    onCaptureStart();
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
  }, [agentId, targetKnown, targetOffline, onCaptureStart, toast]);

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

  return {
    snapshot,
    capturing,
    captureError,
    resetSnapshot,
    captureSnapshot,
    saveSnapshot,
  };
}