// 首页批量操作的状态机：批量结束会话、批量卸载 agent 两条流程。
// 收敛到独立 hook 后，页面只负责渲染弹窗与工具条，不再携带分步进度逻辑。
import { useRef, useState } from "react";
import type { SessionRecord } from "../../lib/sessionTypes";
import {
  batchDeleteAgents,
  batchResultMessage,
  summarizeBatchResults,
  type BatchDeleteMode,
} from "../../lib/batchAgentActions";
import {
  DEFAULT_UNINSTALL_DELAY_SECONDS,
  batchUninstallAgents,
  batchUninstallMessage,
  canUninstallSession,
  summarizeBatchUninstallResults,
  type UninstallMode,
  type UninstallTarget,
} from "../../lib/uninstallAgent";
import type { ToastTone } from "../../components/ui/toast";
import { summarizeError } from "./helpers";

/** 批量进度：done 为已完成条数，total 为本次总数。 */
export interface BatchProgress {
  /** 已完成条数 */
  done: number;
  /** 本次总数 */
  total: number;
}

/** 进度初始值：0 / 总数，进入运行态时立即展示。 */
const ZERO_DONE = 0;

/** Toast 显示函数类型（与 ToastProvider 暴露的签名一致）。 */
type ShowToast = (message: string, tone?: ToastTone) => void;

/** 批量操作 hook 入参。 */
export interface UseBatchRunsOptions {
  /** 当前选中的会话记录（含离线项） */
  pickedRows: SessionRecord[];
  /** 只保留失败的 id，便于用户换模式重试 */
  retainOnly: (keys: ReadonlySet<string>) => void;
  /** 批量结束后刷新会话列表 */
  refresh: () => Promise<void>;
  /** 全局 Toast */
  showToast: ShowToast;
}

/** 批量操作 hook 返回值。 */
export interface UseBatchRunsResult {
  /** 批量结束弹窗是否打开 */
  batchOpen: boolean;
  /** 打开 / 关闭批量结束弹窗 */
  setBatchOpen: (open: boolean) => void;
  /** 批量结束请求是否进行中 */
  batchRunning: boolean;
  /** 批量结束进度；null 表示尚未开始 */
  batchProgress: BatchProgress | null;
  /** 批量卸载弹窗是否打开 */
  batchUninstallOpen: boolean;
  /** 打开 / 关闭批量卸载弹窗 */
  setBatchUninstallOpen: (open: boolean) => void;
  /** 批量卸载请求是否进行中 */
  batchUninstallRunning: boolean;
  /** 批量卸载进度；null 表示尚未开始 */
  batchUninstallProgress: BatchProgress | null;
  /** 执行批量结束 */
  runBatch: (mode: BatchDeleteMode) => Promise<void>;
  /** 执行批量卸载 */
  runBatchUninstall: (mode: UninstallMode) => Promise<void>;
}

/** 批量操作状态机。 */
// 两条批量流程共用「选中行 + 只留失败项 + 刷新」这套骨架，
// 因此合并在一个 hook 里：页面只需要拿状态与执行函数。
// 单条请求的并发与重试策略在各自的 lib 模块内，hook 不重复实现。
export function useBatchRuns({
  pickedRows,
  retainOnly,
  refresh,
  showToast,
}: UseBatchRunsOptions): UseBatchRunsResult {
  // 两个弹窗各自维护开关，互不干扰
  // 两组开关与进度完全独立：一个流程进行中不妨碍打开另一个弹窗，
  // 但执行函数自身会做防重入。
  const [batchOpen, setBatchOpen] = useState(false);
  const [batchRunning, setBatchRunning] = useState(false);
  const [batchProgress, setBatchProgress] = useState<BatchProgress | null>(null);
  const [batchUninstallOpen, setBatchUninstallOpen] = useState(false);
  const [batchUninstallRunning, setBatchUninstallRunning] = useState(false);
  const [batchUninstallProgress, setBatchUninstallProgress] = useState<BatchProgress | null>(null);
  // 同步 ref 防重入：状态更新是异步的，快速双击确认按钮时仅靠 state 判断会重复下发。
  const batchRunningRef = useRef(false);
  const batchUninstallRunningRef = useRef(false);

  /** 批量结束：逐条调用单会话接口，最多 4 路并发。 */
  // 结束会话是幂等操作，允许对同一批重复执行；
  // 空选中直接返回，不产生一次无意义的进度动画。
  const runBatch = async (mode: BatchDeleteMode) => {
    if (batchRunningRef.current) return;
    const ids = pickedRows.map((row) => row.id);
    if (ids.length === 0) return;

    batchRunningRef.current = true;
    setBatchRunning(true);
    setBatchProgress({ done: ZERO_DONE, total: ids.length });
    try {
      // 进度回调按「已完成 / 总数」推进，界面不关心内部并发度。
      const results = await batchDeleteAgents(ids, mode, (done, total) => {
        setBatchProgress({ done, total });
      });
      const summary = summarizeBatchResults(results);
      showToast(batchResultMessage(mode, summary), summary.tone);
      // 只保留失败项：用户可以换个模式直接重试，不用重新勾选
      retainOnly(new Set(summary.failedIds));
      // 成功路径才关弹窗：失败时保留现场，方便用户换模式重试。
      setBatchOpen(false);
      await refresh();
    } catch (error) {
      // 逐条请求已在 batchDeleteAgents 内捕获；这里兜底整体异常（如 Tauri 通道不可用）
      showToast("批量处理失败：" + summarizeError(String(error)), "error");
    } finally {
      batchRunningRef.current = false;
      setBatchRunning(false);
      setBatchProgress(null);
    }
  };

  /**
   * 批量卸载：对每条在线会话按家族分派。
   * Specter / Phantom / Archon 下发 3010；Demon 先结束后移除记录。
   * 休眠会话一律跳过，并在 Toast 里报告跳过数量。
   */
  // 卸载前先按家族能力过滤：不可卸载项在界面里已标注跳过，
  // 这里再剔除一次，保证实际请求数与提示一致。
  // 全部不可卸载时直接返回，不打开进度条。
  const runBatchUninstall = async (mode: UninstallMode) => {
    if (batchUninstallRunningRef.current) return;
    const targets: UninstallTarget[] = pickedRows.map((row) => ({
      id: row.id,
      agent: row.agent,
      status: row.status,
    }));
    // 与页面展示口径一致：不可卸载项在弹窗里已标为跳过，这里直接剔除
    // skipped 只用于 Toast 文案，不参与请求。
    const ready = targets.filter((target) => canUninstallSession(target));
    if (ready.length === 0) return;
    const skipped = targets.length - ready.length;

    batchUninstallRunningRef.current = true;
    setBatchUninstallRunning(true);
    setBatchUninstallProgress({ done: ZERO_DONE, total: ready.length });
    try {
      // 家族分派、延迟与 3010 下发都在 batchUninstallAgents 内部完成。
      const results = await batchUninstallAgents(
        ready,
        mode,
        DEFAULT_UNINSTALL_DELAY_SECONDS,
        (done, total) => setBatchUninstallProgress({ done, total }),
      );
      const summary = summarizeBatchUninstallResults(results);
      showToast(batchUninstallMessage(summary, skipped), summary.tone);
      // 只保留失败项；成功的会话会随 Agent 退出在下一轮刷新里变为离线
      retainOnly(new Set(summary.failedIds));
      setBatchUninstallOpen(false);
      await refresh();
    } catch (error) {
      // 逐条请求已在 batchUninstallAgents 内捕获；这里兜底整体异常
      showToast("批量卸载失败：" + summarizeError(String(error)), "error");
    } finally {
      batchUninstallRunningRef.current = false;
      setBatchUninstallRunning(false);
      setBatchUninstallProgress(null);
    }
  };

  // 原样暴露状态与执行函数，调用方无需再包一层。
  // 两个流程的状态彼此独立：打开一个弹窗不会影响另一个的进度。
  // 执行函数直接返回 Promise，调用方自行决定是否 await。
  return {
    batchOpen,
    setBatchOpen,
    batchRunning,
    batchProgress,
    batchUninstallOpen,
    setBatchUninstallOpen,
    batchUninstallRunning,
    batchUninstallProgress,
    runBatch,
    runBatchUninstall,
  };
}
