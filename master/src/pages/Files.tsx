//! 文件传输页：本地 / 远端双栏浏览 + 真实上传下载 + 传输历史。
//!
//! 数据流全部走真实通道：
//! - 本地目录：Rust `local_list` 命令（Tauri IPC）；
//! - 远端目录：`POST /agents/{id}/task` 下发目录命令并轮询输出；
//! - 上传：读取本地文件为 base64 → `POST /agents/{id}/upload` → 等待回执；
//! - 下载：`POST /agents/{id}/download` → 等待完成 → 从 loot 取原始字节落盘。
//!
//! 设计约束：本页不注入任何演示数据；任何失败都必须显示具体原因与重试入口，
//! 不能把「agent 没响应」显示成空目录。
import { useCallback, useEffect, useMemo, useRef, useState, type FormEvent, type MouseEvent } from "react";
import { useNavigate } from "react-router-dom";
import type { SessionRecord } from "../lib/sessionTypes";
import { useSessions } from "../lib/useSessions";
import { defaultAgentGateway } from "../lib/agentApi";
import type { AgentTaskQueued } from "../lib/agentTypes";
import {
  describeAgentTaskError,
  joinRemotePath,
  latestOutputCursorWith,
  parentRemotePath,
  runFileListWith,
  type DirectoryEntry,
  type DirectoryListing,
} from "../lib/sessionActions";
import {
  apiDownloadStream,
  apiGetJson,
  apiSendJson,
  clearTransferHistory,
  localFileStat,
  localList,
  localReadChunk,
  onDownloadProgress,
  transferHistory,
  uploadCancel,
  uploadChunk,
  uploadCommit,
  uploadInit,
  uploadStatus,
  type DownloadProgress,
  type LocalEntry,
  type LocalListing,
  type TransferHistoryItem,
  type Unsubscribe,
  type UploadInitResult,
} from "../lib/apiClient";
import {
  applySelectionClick,
  pruneSelection,
  selectableKeys,
  toggleSelectAll,
  type SelectionOutput,
} from "../lib/transferSelection";
import {
  awaitTransferWith,
  defaultRemotePath,
  describeTransferError,
  remoteBasename,
  selectLootForRemote,
  type LootPage,
} from "../lib/fileTransfer";
import { formatBytes } from "../lib/payloadFormat";
import { IconDownload, IconFile, IconFolder, IconUpload, IconWarning } from "../components/icons";
import { useToast } from "../components/ui/toast";
import { Pager } from "../components/Pager";
import { useClientPager } from "../lib/useClientPager";

/** 下载完成后 loot 落库的重试次数：完成事件先于数据库提交，需要短暂重试。 */
const LOOT_RETRY_ATTEMPTS = 5;

/** loot 重试间隔，单位毫秒。 */
const LOOT_RETRY_INTERVAL_MS = 500;

/** 单次 loot 查询上限：与服务端 limit 上限 200 对齐。 */
const LOOT_QUERY_LIMIT = 200;

/** 传输历史查询上限：与服务端 limit 上限 200 对齐。 */
const TRANSFER_QUERY_LIMIT = 200;

/** 上传提交后轮询服务端状态的最大次数：40 次 × 1.5 秒 = 60 秒。 */
const UPLOAD_STATUS_POLLS = 40;

/** 上传状态轮询间隔，单位毫秒。 */
const UPLOAD_STATUS_INTERVAL_MS = 1500;

/** 传输历史表格列数，用于空表占位。 */
const TRANSFER_COLUMN_COUNT = 7;

/** 模块内自增序号：与时间戳、随机串共同组成历史记录 id。 */
let transferSequence = 0;

/** 生成一条历史记录 id；不依赖 crypto，保证 WebView 与测试环境一致。 */
function nextTransferId(): string {
  transferSequence += 1;
  const random = Math.random().toString(36).slice(2, 8);
  return `${Date.now().toString(36)}-${transferSequence}-${random}`;
}

/** 本地文件系统错误转成可读文案：Tauri 命令直接抛字符串。 */
function describeLocalError(error: unknown): string {
  if (error instanceof Error) return error.message;
  if (typeof error === "string" && error.trim()) return error;
  return "本地文件系统操作失败";
}

/** 本地修改时间格式化为 `MM-DD HH:mm`；取不到时显示占位符。 */
function formatLocalTime(ms: number | null): string {
  if (ms === null || !Number.isFinite(ms)) return "—";
  const date = new Date(ms);
  const pad = (value: number) => String(value).padStart(2, "0");
  return `${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}`;
}

/** 传输状态的中文标签；服务端状态机见 `TransferHistoryItem.status`。 */
const TRANSFER_STATUS_LABELS: Record<string, string> = {
  // 已建会话、agent 还没开始收
  pending: "等待中",
  // agent 正在收/发
  running: "进行中",
  // 正常结束
  success: "成功",
  // 出错结束
  failed: "失败",
  // 用户主动取消
  cancelled: "已取消",
};

/**
 * 历史时间格式化为 `MM-DD HH:mm:ss`，与表格其它时间列保持同一口径。
 *
 * 入参是服务端返回的 RFC3339 字符串（如 `2026-10-22T09:15:04.123+08:00`），
 * 取不到或解析失败时显示占位符，不把 `Invalid Date` 暴露给用户。
 */
function formatHistoryTime(iso: string | null): string {
  if (!iso) return "—";
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return "—";
  const pad = (value: number) => String(value).padStart(2, "0");
  return `${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

/** 状态徽标的中文文案；未知状态原样返回，避免新状态上线后界面显示空白。 */
function transferStatusLabel(status: string): string {
  return TRANSFER_STATUS_LABELS[status] ?? status;
}

/** 等待指定毫秒；仅用于 loot 落库重试。 */
function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/** 上传 / 下载共用的当前目标信息。 */
interface TransferTarget {
  /** agent 短 id。 */
  agentId: string;
  /** 本地目录绝对路径。 */
  localDir: string;
  /** 远端目录绝对路径。 */
  remoteDir: string;
}

/**
 * 文件传输页。
 *
 * @param initialAgentId 从会话抽屉带入的目标 agent；为空时自动选第一个会话
 */
export function Files({ initialAgentId }: { initialAgentId?: string }) {
  const navigate = useNavigate();
  const toast = useToast();
  const { sessions, error: sessionsError } = useSessions();

  // ── 目标 agent 选择：与交互终端同一套自动补齐规则 ──────────────
  const [agentId, setAgentId] = useState(initialAgentId ?? "");
  const [agentTouched, setAgentTouched] = useState(false);
  const options = useMemo(
    () => sessions.map((row: SessionRecord) => ({ id: row.id, label: row.host, os: row.os })),
    [sessions],
  );
  const remoteOs = useMemo(
    () => sessions.find((row) => row.id === agentId)?.os ?? "",
    [agentId, sessions],
  );

  useEffect(() => {
    if (agentTouched) return;
    if (initialAgentId) {
      if (agentId !== initialAgentId) setAgentId(initialAgentId);
      return;
    }
    if (options.length === 0) return;
    if (agentId && options.some((option) => option.id === agentId)) return;
    setAgentId(options[0].id);
  }, [agentId, agentTouched, initialAgentId, options]);

  // ── 本地栏：Rust 本地文件系统 ────────────────────────────────
  const [localListing, setLocalListing] = useState<LocalListing | null>(null);
  const [localPathInput, setLocalPathInput] = useState("");
  const [localRequestedPath, setLocalRequestedPath] = useState<string | null>(null);
  const [localSeq, setLocalSeq] = useState(0);
  const [localLoading, setLocalLoading] = useState(true);
  const [localError, setLocalError] = useState<string | null>(null);

  /** 请求本地目录；path 省略时由 Rust 回落到用户主目录。 */
  const loadLocal = useCallback((path?: string) => {
    setLocalRequestedPath(path ?? null);
    setLocalSeq((value) => value + 1);
  }, []);

  useEffect(() => {
    let cancelled = false;
    setLocalLoading(true);
    setLocalError(null);
    void localList(localRequestedPath ?? undefined)
      .then((listing) => {
        if (cancelled) return;
        setLocalListing(listing);
        setLocalPathInput(listing.path);
      })
      .catch((reason: unknown) => {
        if (!cancelled) setLocalError(describeLocalError(reason));
      })
      .finally(() => {
        if (!cancelled) setLocalLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [localRequestedPath, localSeq]);

  // ── 远端栏：agent 目录命令 ──────────────────────────────────
  const [remoteListing, setRemoteListing] = useState<DirectoryListing | null>(null);
  const [remotePathInput, setRemotePathInput] = useState("");
  const [remoteRequestedPath, setRemoteRequestedPath] = useState("");
  const [remoteSeq, setRemoteSeq] = useState(0);
  const [remoteLoading, setRemoteLoading] = useState(false);
  const [remoteError, setRemoteError] = useState<string | null>(null);

  // ── 表格数据源：放在两个 listing state 之后，所有 useMemo / useCallback 之前 ──
  const localEntries = localListing?.entries ?? [];
  const remoteEntries = remoteListing?.entries ?? [];

  // 双栏各自分页：文件目录通常一次几百项，前端切片即可，不再额外请求。
  const localPager = useClientPager(localEntries);
  const remotePager = useClientPager(remoteEntries);
  const localPageEntries = localPager.slice;
  const remotePageEntries = remotePager.slice;

  // agent 变化（或首次拿到会话信息）时，把远端路径重置为该系统的根目录。
  useEffect(() => {
    if (!agentId) {
      setRemoteListing(null);
      setRemoteError(null);
      setRemoteLoading(false);
      setRemotePathInput("");
      setRemoteRequestedPath("");
      return;
    }
    const initial = defaultRemotePath(remoteOs);
    // 切换会话时必须先清空上一台主机的列表，否则加载窗口内会展示
    // 别的会话的目录内容，用户可能据此对错误的路径发起传输。
    setRemoteListing(null);
    setRemotePathInput(initial);
    setRemoteRequestedPath(initial);
    setRemoteSeq((value) => value + 1);
  }, [agentId, remoteOs]);

  /** 请求远端目录；空路径回落到当前系统根目录。 */
  const loadRemote = useCallback(
    (path?: string) => {
      const next = (path ?? "").trim() || defaultRemotePath(remoteOs);
      setRemotePathInput(next);
      setRemoteRequestedPath(next);
      setRemoteSeq((value) => value + 1);
    },
    [remoteOs],
  );

  useEffect(() => {
    if (!agentId || !remoteRequestedPath) return;
    let cancelled = false;
    setRemoteLoading(true);
    setRemoteError(null);
    void runFileListWith(defaultAgentGateway, agentId, remoteRequestedPath)
      .then((listing) => {
        if (cancelled) return;
        setRemoteListing(listing);
        // 服务端回报的绝对路径优先；解析不到时保留用户输入。
        const resolved = listing.path?.trim();
        if (resolved) setRemotePathInput(resolved);
      })
      .catch((reason: unknown) => {
        if (!cancelled) setRemoteError(describeAgentTaskError(reason));
      })
      .finally(() => {
        if (!cancelled) setRemoteLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [agentId, remoteRequestedPath, remoteSeq]);

  // ── 多选：本地栏与远端栏各自维护一套选区 ───────────────────
  // key 用「路径」而不是数组下标：目录刷新后下标会错位，路径才是稳定标识。
  const [localSelected, setLocalSelected] = useState<Set<string>>(new Set());
  const [localAnchor, setLocalAnchor] = useState<string | null>(null);
  const [remoteSelected, setRemoteSelected] = useState<Set<string>>(new Set());
  const [remoteAnchor, setRemoteAnchor] = useState<string | null>(null);

  // 切换目录后回到第一页：避免停留在旧目录的第 N 页看到空表。
  useEffect(() => {
    localPager.reset();
  }, [localListing?.path, localPager.reset]);

  useEffect(() => {
    remotePager.reset();
  }, [remoteListing?.path, remotePager.reset]);

  // 分页后“可见行”只指当前页：翻页时剔除上一页的勾选，避免误传看不见的文件。
  useEffect(() => {
    setLocalSelected((previous) =>
      pruneSelection(previous, localPageEntries.map((entry) => entry.path)),
    );
    setLocalAnchor(null);
  }, [localPageEntries]);

  useEffect(() => {
    setRemoteSelected((previous) =>
      pruneSelection(previous, remotePageEntries.map((entry) => entry.name)),
    );
    setRemoteAnchor(null);
  }, [remotePageEntries]);

  /** 本地栏点击：把按键上下文交给纯函数状态机，避免规则散落在 JSX 里。 */
  const onLocalRowClick = useCallback(
    (entry: LocalEntry, event: MouseEvent<HTMLTableRowElement>) => {
      const result: SelectionOutput = applySelectionClick({
        selected: localSelected,
        visibleKeys: localPageEntries.map((item) => item.path),
        anchorKey: localAnchor,
        click: {
          key: entry.path,
          ctrl: event.ctrlKey || event.metaKey,
          shift: event.shiftKey,
        },
      });
      setLocalSelected(result.selected);
      setLocalAnchor(result.anchorKey);
    },
    [localAnchor, localPageEntries, localSelected],
  );

  /** 远端栏点击：与本地栏同一套规则。 */
  const onRemoteRowClick = useCallback(
    (entry: DirectoryEntry, event: MouseEvent<HTMLTableRowElement>) => {
      const result: SelectionOutput = applySelectionClick({
        selected: remoteSelected,
        visibleKeys: remotePageEntries.map((item) => item.name),
        anchorKey: remoteAnchor,
        click: {
          key: entry.name,
          ctrl: event.ctrlKey || event.metaKey,
          shift: event.shiftKey,
        },
      });
      setRemoteSelected(result.selected);
      setRemoteAnchor(result.anchorKey);
    },
    [remoteAnchor, remotePageEntries, remoteSelected],
  );

  // ── 传输历史：服务端为真，localStorage 兜底 ────────────────────
  const [history, setHistory] = useState<TransferHistoryItem[]>([]);
  const [historyLoading, setHistoryLoading] = useState(true);
  // 传输历史同样分页；服务端已按倒序返回，客户端只负责切片。
  const historyPager = useClientPager(history);

  /** 从服务端拉取传输历史；服务端不可用时保持空表而不是抛错打断界面。 */
  const loadHistory = useCallback(async () => {
    setHistoryLoading(true);
    try {
      const page = await transferHistory(TRANSFER_QUERY_LIMIT);
      // 按 id 去重：同一任务在「刚入队」和「已完成」两次查询里可能出现两条，
      // 保留 id 最大（最新）的那条。
      const byId = new Map<number, TransferHistoryItem>();
      for (const item of page.items) {
        const existing = byId.get(item.id);
        if (!existing || item.id > existing.id) byId.set(item.id, item);
      }
      setHistory([...byId.values()].sort((left, right) => right.id - left.id));
    } catch {
      // 服务端历史不可用（旧版本 teamserver）时不清空已有数据，
      // 也不弹错误 toast——传输本身仍可继续，只是历史看不到。
      setHistory([]);
    } finally {
      setHistoryLoading(false);
    }
  }, []);

  useEffect(() => {
    void loadHistory();
  }, [loadHistory]);

  // ── 传输进度：流式事件驱动 ────────────────────────────────────
  const [progress, setProgress] = useState<DownloadProgress | null>(null);
  const [uploadPercent, setUploadPercent] = useState<number | null>(null);
  const [uploadLabel, setUploadLabel] = useState<string>("");
  // 上传取消：ref 给读盘循环用（同步判断，不用等一次 setState 生效），
  // state 给按钮的禁用态用（需要触发重渲染）。
  const cancelUploadRef = useRef(false);
  const [uploadSession, setUploadSession] = useState<{ agentId: string; uploadId: string } | null>(null);

  /** 用户点「取消」：通知服务端删临时分块，并让读盘循环停下。 */
  const handleCancelUpload = useCallback(async () => {
    cancelUploadRef.current = true;
    const session = uploadSession;
    setUploadSession(null);
    if (!session) return;
    try {
      await uploadCancel(session.agentId, session.uploadId);
      toast("已取消上传，服务端临时文件已清理", "success");
    } catch (error) {
      // 取消失败不能吞：服务端可能仍在落盘，必须让用户知道要去手动清理。
      toast(`取消失败：${describeTransferError(error)}`, "error");
    } finally {
      void loadHistory();
    }
  }, [loadHistory, toast, uploadSession]);

  // 订阅 Rust 侧广播的下载进度事件；组件卸载时退订，避免向已销毁界面发事件。
  useEffect(() => {
    let unsubscribe: Unsubscribe | null = null;
    let cancelled = false;
    void onDownloadProgress((event) => {
      if (cancelled) return;
      setProgress(event);
    }).then((off) => {
      if (cancelled) {
        off();
        return;
      }
      unsubscribe = off;
    });
    return () => {
      cancelled = true;
      unsubscribe?.();
    };
  }, []);

  // ── 传输动作 ────────────────────────────────────────────────
  const [busy, setBusy] = useState<"upload" | "download" | null>(null);

  /** 当前可用的传输目标；任一目录未就绪时返回 null。 */
  const target = useMemo<TransferTarget | null>(() => {
    if (!agentId) return null;
    const localDir = localListing?.path?.trim();
    const remoteDir = remoteListing?.path?.trim() || remoteRequestedPath.trim();
    if (!localDir || !remoteDir) return null;
    return { agentId, localDir, remoteDir };
  }, [agentId, localListing, remoteListing, remoteRequestedPath]);

  /** 本地栏当前页选中的文件（目录自动剔除，因为不能作为传输对象）。 */
  const pickedLocalFiles = useMemo(() => {
    const picked = selectableKeys(
      localSelected,
      localPageEntries.map((entry) => ({ key: entry.path, isDir: entry.isDir })),
    );
    return localPageEntries.filter((entry) => picked.includes(entry.path) && !entry.isDir);
  }, [localPageEntries, localSelected]);

  /** 本地栏当前页可勾选的文件（目录不参与多选，因为不能作为传输对象）。 */
  const localFiles = useMemo(
    () => localPageEntries.filter((entry) => !entry.isDir),
    [localPageEntries],
  );

  /** 远端栏当前页可勾选的文件。 */
  const remoteFiles = useMemo(
    () => remotePageEntries.filter((entry) => !entry.isDir),
    [remotePageEntries],
  );

  /** 远端栏当前页选中的文件。 */
  const pickedRemoteFiles = useMemo(() => {
    const picked = selectableKeys(
      remoteSelected,
      remotePageEntries.map((entry) => ({ key: entry.name, isDir: entry.isDir })),
    );
    return remotePageEntries.filter((entry) => picked.includes(entry.name) && !entry.isDir);
  }, [remotePageEntries, remoteSelected]);

  const canUpload = Boolean(
    target && pickedLocalFiles.length > 0 && busy === null && !remoteLoading,
  );
  const canDownload = Boolean(
    target && pickedRemoteFiles.length > 0 && busy === null && !remoteLoading,
  );

  /**
   * 流式上传单个文件：本地分块读 → teamserver 分块暂存 → commit 入队 → 轮询回执。
   *
   * 与旧实现的差异：旧实现 `localReadBase64` 把整份文件读进内存再塞进一个 JSON，
   * 受 32 MiB 上限与 10 秒超时双重约束；这里单块 4 MiB 串行发送，内存占用恒定。
   * 进度由「已发送块 / 总块数」推算，服务端 status 只用于确认终态。
   */
  const uploadOneFile = useCallback(
    async (localPath: string): Promise<void> => {
      if (!target) return;
      const stat = await localFileStat(localPath);
      const remotePath = joinRemotePath(target.remoteDir, stat.name);

      const session: UploadInitResult = await uploadInit(target.agentId, {
        remotePath,
        sizeBytes: stat.size,
        localPath,
      });
      // 记住当前会话：取消按钮要靠它通知服务端清理临时分块文件。
      cancelUploadRef.current = false;
      setUploadSession({ agentId: target.agentId, uploadId: session.uploadId });

      let offset = 0;
      let eof = false;
      while (!eof) {
        // 用户点了取消：立刻停止读盘与发送，收尾交给服务端。
        if (cancelUploadRef.current) throw new Error("上传已被用户取消");
        const chunk = await localReadChunk(localPath, offset, session.chunkSize);
        if (chunk.data.length === 0) break;
        await uploadChunk(target.agentId, session.uploadId, offset, chunk.data);
        offset += chunk.data.length === 0 ? 0 : chunk.data.length;
        eof = chunk.eof;
        // 总量以本地 stat 为准：init 响应只回 chunkSize，不回文件总长。
        setUploadPercent(
          stat.size > 0 ? Math.min(100, Math.round((offset / stat.size) * 100)) : 0,
        );
        setUploadLabel(`${stat.name} ${formatBytes(offset)} / ${formatBytes(stat.size)}`);
      }

      const commit = await uploadCommit(target.agentId, session.uploadId);
      const since = await latestOutputCursorWith(defaultAgentGateway, target.agentId);
      await awaitTransferWith(defaultAgentGateway, target.agentId, commit.taskId, "upload", {
        since,
      });

      // 后台泵把分块逐条派给 agent，commit 只代表「已开始」；
      // 轮询 status 直到服务端确认终态，避免把排队中显示成成功。
      for (let attempt = 0; attempt < UPLOAD_STATUS_POLLS; attempt += 1) {
        const status = await uploadStatus(target.agentId, session.uploadId);
        if (status.state === "completed") return;
        if (status.state === "failed" || status.state === "cancelled") {
          throw new Error(status.error ?? "上传在服务端失败");
        }
        await sleep(UPLOAD_STATUS_INTERVAL_MS);
      }
      // 轮询超时说明服务端迟迟不给终态：按失败处理，
      // 不能把「还在排队」显示成上传成功。
      throw new Error("上传等待服务端确认超时，请刷新传输历史查看实际结果");
    },
    [target],
  );

  /** 上传：把本地栏选中的文件逐个送到远端当前目录（串行，保证顺序可预期）。 */
  const handleUpload = useCallback(async () => {
    if (!target || pickedLocalFiles.length === 0) return;
    setBusy("upload");
    setUploadPercent(0);
    setUploadLabel(`0 / ${pickedLocalFiles.length} 个文件`);
    try {
      for (let index = 0; index < pickedLocalFiles.length; index += 1) {
        const entry = pickedLocalFiles[index];
        setUploadLabel(`(${index + 1}/${pickedLocalFiles.length}) ${entry.name}`);
        await uploadOneFile(entry.path);
      }
      toast(`已上传 ${pickedLocalFiles.length} 个文件`, "success");
      // 上传完成后刷新远端目录，让新文件立即出现。
      loadRemote(target.remoteDir);
      void loadHistory();
    } catch (error) {
      toast(`上传失败：${describeTransferError(error)}`, "error");
      void loadHistory();
    } finally {
      setBusy(null);
      setUploadSession(null);
      setUploadPercent(null);
      setUploadLabel("");
    }
  }, [loadHistory, loadRemote, pickedLocalFiles, target, toast, uploadOneFile]);

  /** 下载：把远端栏选中的文件逐个取回本地当前目录。 */
  const handleDownload = useCallback(async () => {
    if (!target || pickedRemoteFiles.length === 0) return;
    setBusy("download");
    setProgress(null);
    try {
      for (let index = 0; index < pickedRemoteFiles.length; index += 1) {
        const entry = pickedRemoteFiles[index];
        const remotePath = joinRemotePath(target.remoteDir, entry.name);
        setProgress({
          taskId: "",
          receivedBytes: 0,
          // `DirectoryEntry.size` 是服务端格式化后的文本（如 "12.4 MB"），
          // 不是字节数；这里只在拿得到时展示成文本，字节数由 loot 记录补。
          totalBytes: 0,
          percent: 0,
          savedPath: null,
          error: null,
          done: false,
          failed: false,
        });

        const since = await latestOutputCursorWith(defaultAgentGateway, target.agentId);
        const queued = await apiSendJson<AgentTaskQueued>(
          "POST",
          `/api/v1/agents/${encodeURIComponent(target.agentId)}/download`,
          { remote_path: remotePath },
        );
        await awaitTransferWith(defaultAgentGateway, target.agentId, queued.task_id, "download", {
          since,
        });

        // 完成事件广播时 loot 可能尚未提交，短暂重试后仍找不到就明确失败。
        let loot = null;
        for (let attempt = 0; attempt < LOOT_RETRY_ATTEMPTS; attempt += 1) {
          const page = await apiGetJson<LootPage>(
            `/api/v1/loot?kind=download&agent_id=${encodeURIComponent(target.agentId)}&limit=${LOOT_QUERY_LIMIT}`,
          );
          loot = selectLootForRemote(page.items, remotePath);
          if (loot) break;
          if (attempt < LOOT_RETRY_ATTEMPTS - 1) await sleep(LOOT_RETRY_INTERVAL_MS);
        }
        if (!loot) {
          throw new Error(`下载 ${entry.name} 已完成，但未在 loot 记录中找到该文件，未落盘。`);
        }

        const taskId = nextTransferId();
        const savedPath = await apiDownloadStream(
          taskId,
          `/api/v1/loot/${loot.id}`,
          target.localDir,
          loot.name || remoteBasename(remotePath),
        );
        setProgress({
          taskId,
          receivedBytes: loot.size_bytes ?? 0,
          totalBytes: loot.size_bytes ?? 0,
          percent: 100,
          savedPath,
          error: null,
          done: true,
          failed: false,
        });
      }
      toast(`已下载 ${pickedRemoteFiles.length} 个文件到 ${target.localDir}`, "success");
      // 下载完成后刷新本地目录，让新文件立即出现。
      loadLocal(target.localDir);
      void loadHistory();
    } catch (error) {
      toast(`下载失败：${describeTransferError(error)}`, "error");
      void loadHistory();
    } finally {
      setBusy(null);
    }
  }, [loadHistory, loadLocal, pickedRemoteFiles, target, toast]);

  /** 清空服务端传输历史。 */
  const handleClearHistory = useCallback(async () => {
    try {
      const deleted = await clearTransferHistory();
      setHistory([]);
      toast(`已清空 ${deleted} 条传输历史`, "success");
    } catch (error) {
      toast(`清空失败：${describeTransferError(error)}`, "error");
    }
  }, [toast]);


  // ── 渲染 ────────────────────────────────────────────────────
  return (
    <section className="panel files-panel" aria-label="文件传输">
      <div className="panel-head">
        <div className="panel-title-group">
          <span className="panel-title">
            <IconFolder className="i-14" /> 文件传输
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
              disabled={options.length === 0 || busy !== null}
            >
              {options.length === 0 ? <option value="">无可用会话</option> : null}
              {options.map((option) => (
                <option key={option.id} value={option.id}>
                  {option.label} ({option.id})
                </option>
              ))}
            </select>
          </label>
          {sessionsError ? (
            <span className="term-badge is-warn" title={sessionsError}>
              会话同步失败
            </span>
          ) : null}
        </div>
        <div className="panel-actions">
          <button type="button" className="btn btn-soft" onClick={() => navigate("/")}>
            ← 返回会话
          </button>
        </div>
      </div>

      <div className="files-split">
        {/* 左栏：本地 */}
        <section className="files-card" aria-label="本地文件">
          <header className="files-card-head">
            <span className="files-card-title">
              <IconFile className="i-13" /> 本地
            </span>
            <span className="files-card-path mono" title={localListing?.path ?? ""}>
              {localListing?.path ?? "读取中…"}
            </span>
          </header>
          <div className="files-toolbar">
            <button
              type="button"
              className="btn btn-soft"
              onClick={() => {
                if (localListing?.parent) loadLocal(localListing.parent);
              }}
              disabled={!localListing?.parent || localLoading}
            >
              上级
            </button>
            <form
              className="files-path-form"
              onSubmit={(event: FormEvent<HTMLFormElement>) => {
                event.preventDefault();
                loadLocal(localPathInput.trim() || undefined);
              }}
            >
              <input
                className="files-path-input mono"
                value={localPathInput}
                onChange={(event) => setLocalPathInput(event.target.value)}
                aria-label="本地目录路径"
                spellCheck={false}
              />
              <button type="submit" className="btn btn-soft" disabled={localLoading}>
                前往
              </button>
            </form>
          </div>

          {localError ? (
            <div className="files-alert" role="alert">
              <IconWarning className="i-13" />
              <span>{localError}</span>
              <button
                type="button"
                className="btn btn-soft"
                onClick={() => loadLocal(localListing?.path ?? (localPathInput.trim() || undefined))}
              >
                重试
              </button>
            </div>
          ) : null}

          <div className="files-list">
            {localLoading && !localListing ? (
              <div className="files-state" role="status">
                <span className="task-spinner" aria-hidden="true" />
                <span>正在读取本地目录…</span>
              </div>
            ) : localEntries.length === 0 ? (
              <div className="files-state">{localError ? "目录读取失败" : "此目录为空"}</div>
            ) : (
              <table className="files-table">
                <thead>
                  <tr>
                    <th className="col-check">
                      <input
                        type="checkbox"
                        className="files-check"
                        aria-label="全选本地文件"
                        checked={
                          localFiles.length > 0 &&
                          localFiles.every((entry) => localSelected.has(entry.path))
                        }
                        ref={(node) => {
                          if (!node) return;
                          const selectedOnPage = localFiles.filter((entry) =>
                            localSelected.has(entry.path),
                          ).length;
                          node.indeterminate =
                            selectedOnPage > 0 && selectedOnPage < localFiles.length;
                        }}
                        onChange={() => {
                          const result = toggleSelectAll(localSelected, localFiles.map((item) => item.path));
                          setLocalSelected(result.selected);
                          setLocalAnchor(result.anchorKey);
                        }}
                      />
                    </th>
                    <th className="col-name">名称</th>
                    <th className="col-size">大小</th>
                    <th className="col-time">修改时间</th>
                  </tr>
                </thead>
                <tbody>
                  {localPageEntries.map((entry) => (
                    <tr
                      key={entry.path}
                      className={[
                        "files-row",
                        entry.isDir ? "is-dir" : "",
                        localSelected.has(entry.path) ? "is-selected" : "",
                      ]
                        .filter(Boolean)
                        .join(" ")}
                      onClick={(event) => onLocalRowClick(entry, event)}
                      onDoubleClick={() => {
                        if (entry.isDir) loadLocal(entry.path);
                      }}
                      title={entry.path}
                    >
                      <td className="col-check">
                        <input
                          type="checkbox"
                          className="files-check"
                          aria-label={`选择 ${entry.name}`}
                          checked={localSelected.has(entry.path)}
                          onClick={(event) => event.stopPropagation()}
                          onChange={() =>
                            onLocalRowClick(
                              entry,
                              { ctrlKey: true, shiftKey: false } as MouseEvent<HTMLTableRowElement>,
                            )
                          }
                        />
                      </td>
                      <td className="col-name">
                        <span className="files-name">
                          {entry.isDir ? (
                            <IconFolder className="i-13" />
                          ) : (
                            <IconFile className="i-13" />
                          )}
                          <span className="files-name-text">{entry.name}</span>
                        </span>
                      </td>
                      <td className="col-size mono">
                        {entry.isDir ? "—" : formatBytes(entry.size)}
                      </td>
                      <td className="col-time mono">{formatLocalTime(entry.modifiedMs)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            )}
          </div>
          <div className="files-card-foot">
            <Pager
              total={localEntries.length}
              limit={localPager.limit}
              offset={localPager.offset}
              disabled={localLoading}
              onOffsetChange={localPager.setOffset}
              onLimitChange={localPager.setLimit}
            />
          </div>
        </section>

        {/* 右栏：远端 */}
        <section className="files-card" aria-label="远端文件">
          <header className="files-card-head">
            <span className="files-card-title">
              <IconFolder className="i-13" /> 远端
            </span>
            <span className="files-card-path mono" title={remoteListing?.path ?? remotePathInput}>
              {remoteListing?.path ?? (remotePathInput || "未选择会话")}
            </span>
          </header>
          <div className="files-toolbar">
            <button
              type="button"
              className="btn btn-soft"
              onClick={() => loadRemote(parentRemotePath(remoteListing?.path ?? remoteRequestedPath))}
              disabled={!agentId || remoteLoading}
            >
              上级
            </button>
            <form
              className="files-path-form"
              onSubmit={(event: FormEvent<HTMLFormElement>) => {
                event.preventDefault();
                loadRemote(remotePathInput);
              }}
            >
              <input
                className="files-path-input mono"
                value={remotePathInput}
                onChange={(event) => setRemotePathInput(event.target.value)}
                aria-label="远端目录路径"
                spellCheck={false}
                disabled={!agentId}
              />
              <button type="submit" className="btn btn-soft" disabled={!agentId || remoteLoading}>
                前往
              </button>
            </form>
          </div>

          {remoteError ? (
            <div className="files-alert" role="alert">
              <IconWarning className="i-13" />
              <span>{remoteError}</span>
              <button
                type="button"
                className="btn btn-soft"
                onClick={() => setRemoteSeq((value) => value + 1)}
              >
                重试
              </button>
            </div>
          ) : null}

          <div className="files-list">
            {!agentId ? (
              <div className="files-state">请选择目标会话</div>
            ) : remoteLoading && !remoteListing ? (
              <div className="files-state" role="status">
                <span className="task-spinner" aria-hidden="true" />
                <span>正在读取远端目录…</span>
              </div>
            ) : remoteEntries.length === 0 ? (
              <div className="files-state">{remoteError ? "目录读取失败" : "此目录为空"}</div>
            ) : (
              <table className="files-table">
                <thead>
                  <tr>
                    <th className="col-check">
                      <input
                        type="checkbox"
                        className="files-check"
                        aria-label="全选远端文件"
                        checked={
                          remoteFiles.length > 0 &&
                          remoteFiles.every((entry) => remoteSelected.has(entry.name))
                        }
                        ref={(node) => {
                          if (!node) return;
                          const selectedOnPage = remoteFiles.filter((entry) =>
                            remoteSelected.has(entry.name),
                          ).length;
                          node.indeterminate =
                            selectedOnPage > 0 && selectedOnPage < remoteFiles.length;
                        }}
                        onChange={() => {
                          const result = toggleSelectAll(remoteSelected, remoteFiles.map((item) => item.name));
                          setRemoteSelected(result.selected);
                          setRemoteAnchor(result.anchorKey);
                        }}
                      />
                    </th>
                    <th className="col-name">名称</th>
                    <th className="col-size">大小</th>
                    <th className="col-time">修改时间</th>
                  </tr>
                </thead>
                <tbody>
                  {remotePageEntries.map((entry) => (
                    <tr
                      key={entry.name}
                      className={[
                        "files-row",
                        entry.isDir ? "is-dir" : "",
                        remoteSelected.has(entry.name) ? "is-selected" : "",
                      ]
                        .filter(Boolean)
                        .join(" ")}
                      onClick={(event) => onRemoteRowClick(entry, event)}
                      onDoubleClick={() => {
                        if (entry.isDir) {
                          loadRemote(joinRemotePath(remoteListing?.path ?? remoteRequestedPath, entry.name));
                        }
                      }}
                      title={entry.name}
                    >
                      <td className="col-check">
                        <input
                          type="checkbox"
                          className="files-check"
                          aria-label={`选择 ${entry.name}`}
                          checked={remoteSelected.has(entry.name)}
                          onClick={(event) => event.stopPropagation()}
                          onChange={() =>
                            onRemoteRowClick(
                              entry,
                              { ctrlKey: true, shiftKey: false } as MouseEvent<HTMLTableRowElement>,
                            )
                          }
                        />
                      </td>
                      <td className="col-name">
                        <span className="files-name">
                          {entry.isDir ? (
                            <IconFolder className="i-13" />
                          ) : (
                            <IconFile className="i-13" />
                          )}
                          <span className="files-name-text">{entry.name}</span>
                        </span>
                      </td>
                      <td className="col-size mono">{entry.isDir ? "—" : entry.size || "—"}</td>
                      <td className="col-time mono">{entry.modified || "—"}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            )}
          </div>
          <div className="files-card-foot">
            <Pager
              total={remoteEntries.length}
              limit={remotePager.limit}
              offset={remotePager.offset}
              disabled={!agentId || remoteLoading}
              onOffsetChange={remotePager.setOffset}
              onLimitChange={remotePager.setLimit}
            />
          </div>
        </section>
      </div>

      {/* 传输动作条：位于双栏与历史之间 */}
      <div className="files-actions">
        <button type="button" className="btn btn-primary" onClick={() => void handleUpload()} disabled={!canUpload}>
          <IconUpload className="i-14" />
          {busy === "upload" ? "上传中…" : "上传 →"}
        </button>
        {busy === "upload" ? (
          <button type="button" className="btn btn-soft" onClick={() => void handleCancelUpload()}>
            取消上传
          </button>
        ) : null}
        <button type="button" className="btn btn-soft" onClick={() => void handleDownload()} disabled={!canDownload}>
          <IconDownload className="i-14" />
          {busy === "download" ? "下载中…" : "← 下载"}
        </button>

        {/* 上传进度：百分比 + 已传/总量 + 当前文件名 */}
        {busy === "upload" && uploadPercent !== null ? (
          <div className="files-progress" role="status" aria-label="上传进度">
            <div className="files-progress-track">
              <div className="files-progress-fill" style={{ width: `${uploadPercent}%` }} />
            </div>
            <span className="files-progress-text mono">
              {uploadPercent}%{uploadLabel ? ` · ${uploadLabel}` : ""}
            </span>
          </div>
        ) : null}

        {/* 下载进度：由 Rust 逐块写盘事件驱动，总大小未知时只显示已下载字节 */}
        {busy === "download" && progress ? (
          <div className="files-progress" role="status" aria-label="下载进度">
            <div className="files-progress-track">
              <div
                className={`files-progress-fill${progress.failed ? " is-failed" : ""}`}
                style={{ width: `${progress.totalBytes > 0 ? progress.percent : 100}%` }}
              />
            </div>
            <span className="files-progress-text mono">
              {progress.totalBytes > 0
                ? `${progress.percent}% · ${formatBytes(progress.receivedBytes)} / ${formatBytes(progress.totalBytes)}`
                : `已接收 ${formatBytes(progress.receivedBytes)}`}
            </span>
          </div>
        ) : null}

        <span className="files-action-note">
          单击选中文件，Ctrl/⌘ 多选，Shift 连续选，双击进入目录；上传落到右侧当前目录，下载落到左侧当前目录。
        </span>
      </div>

      {/* 历史传输数据：独立区块，新记录在最前 */}
      <section className="transfer-history" aria-label="传输历史">
        <header className="transfer-history-head">
          <h3>传输历史</h3>
          <span className="transfer-history-count">
            {historyLoading ? "读取中…" : `共 ${history.length} 条`}
          </span>
          <button
            type="button"
            className="btn btn-ghost"
            onClick={handleClearHistory}
            disabled={history.length === 0}
          >
            清空
          </button>
        </header>
        <div className="transfer-table-wrap">
          <table className="transfer-table">
            <thead>
              <tr>
                <th className="col-at">时间</th>
                <th className="col-direction">方向</th>
                <th className="col-local">本地路径</th>
                <th className="col-remote">远端路径</th>
                <th className="col-size">已传 / 总量</th>
                <th className="col-status">状态</th>
                <th className="col-note">说明</th>
              </tr>
            </thead>
            <tbody>
              {historyLoading && history.length === 0 ? (
                <tr className="transfer-empty-row">
                  <td colSpan={TRANSFER_COLUMN_COUNT}>
                    <span className="task-spinner" aria-hidden="true" /> 正在读取传输历史…
                  </td>
                </tr>
              ) : history.length === 0 ? (
                <tr className="transfer-empty-row">
                  <td colSpan={TRANSFER_COLUMN_COUNT}>暂无传输记录</td>
                </tr>
              ) : (
                historyPager.slice.map((record) => (
                  <tr
                    key={record.id}
                    className={[
                      record.status === "failed" ? "is-failed" : "",
                      record.status === "success" ? "is-success" : "",
                      record.status === "running" || record.status === "pending" ? "is-running" : "",
                    ]
                      .filter(Boolean)
                      .join(" ")}
                  >
                    <td className="col-at mono">{formatHistoryTime(record.createdAt)}</td>
                    <td className="col-direction">
                      <span className={`transfer-direction is-${record.direction}`}>
                        {record.direction === "upload" ? "上传" : "下载"}
                      </span>
                    </td>
                    <td className="col-local mono" title={record.localPath}>
                      {record.localPath || "—"}
                    </td>
                    <td className="col-remote mono" title={record.remotePath}>
                      {record.remotePath || "—"}
                    </td>
                    <td className="col-size mono">
                      {/* 已传 / 总量：服务端只在终态才回填 transferredBytes，缺省时只显示总量 */}
                      {record.transferredBytes != null && record.sizeBytes != null
                        ? `${formatBytes(record.transferredBytes)} / ${formatBytes(record.sizeBytes)}`
                        : formatBytes(record.sizeBytes)}
                    </td>
                    <td className="col-status">
                      <span className={`transfer-status is-${record.status}`}>
                        {transferStatusLabel(record.status)}
                      </span>
                    </td>
                    <td className="col-note" title={record.error ?? ""}>
                      {record.error ?? "—"}
                    </td>
                  </tr>
                ))
              )}
            </tbody>
          </table>
        </div>
        <div className="transfer-history-foot">
          <Pager
            total={history.length}
            limit={historyPager.limit}
            offset={historyPager.offset}
            disabled={historyLoading}
            onOffsetChange={historyPager.setOffset}
            onLimitChange={historyPager.setLimit}
          />
        </div>
      </section>
    </section>
  );
}

