//! 远端栏的数据与交互状态：下发目录命令、订阅回执、分页与多选。
//!
//! 为什么单独成 hook：远端目录不是本地文件系统，读一次要先下发 agent 命令、
//! 再用事件流等文本表格回执；把这条异步链路从视图里抽走，视图只画当前状态。

import { useCallback, useEffect, useState } from "react";

import { agentExec } from "../../lib/commands.ts";
import { describeTransferError, defaultRemotePath, TRANSFER_TIMEOUT_MS } from "../../lib/fileTransfer.ts";
import { applySelectionClick, pruneSelection, toggleSelectAll } from "../../lib/transferSelection.ts";
import { useClientPager } from "../../lib/useClientPager.ts";
import { awaitFileListWith, buildFileListTask } from "./remoteListing.ts";
import { agentEventSource, extractTaskId } from "./transferTransport.ts";
import type { RemoteEntry, RemoteListing } from "./types.ts";

/** 空目录常量：列表尚未读取成功时复用同一引用（原因见 useLocalPane 同名常量）。 */
const EMPTY_REMOTE_ENTRIES: RemoteEntry[] = [];
import type { RowClickModifiers } from "./useLocalPane.ts";

/** 目录命令在 Rust 侧的等待上限（秒）；与事件等待的 2 分钟保持同量级。 */
const FILE_LIST_TIMEOUT_SECS = Math.ceil(TRANSFER_TIMEOUT_MS / 1000);

/** 远端栏对外暴露的状态与动作。 */
export interface RemotePaneState {
  /** 最近一次成功读取的目录；切换会话或首次加载时为 null。 */
  listing: RemoteListing | null;
  /** 是否正在等待 agent 回执。 */
  loading: boolean;
  /** 最近一次读取失败的原因；成功后清空。 */
  error: string | null;
  /** 路径输入框的当前文本。 */
  pathInput: string;
  /** 修改路径输入框文本。 */
  setPathInput: (value: string) => void;
  /** 全量目录项。 */
  entries: RemoteEntry[];
  /** 当前页目录项。 */
  pageEntries: RemoteEntry[];
  /** 分页状态与操作。 */
  pager: ReturnType<typeof useClientPager<RemoteEntry>>;
  /** 当前页已选中的目录项名称集合（远端没有绝对路径字段，用名称做 key）。 */
  selected: ReadonlySet<string>;
  /** 当前页的文件（目录不可下载，已剔除）。 */
  files: RemoteEntry[];
  /** 读取指定目录；省略参数时回到当前系统根目录。 */
  load: (path?: string) => void;
  /** 按当前目录或输入框重试。 */
  reload: () => void;
  /** 行点击：普通 / Ctrl / Shift 三态选择。 */
  onRowClick: (entry: RemoteEntry, modifiers: RowClickModifiers) => void;
  /** 复选框点击：等价于 Ctrl 单击，不移动锚点。 */
  toggleRow: (entry: RemoteEntry) => void;
  /** 全选 / 取消全选当前页。 */
  toggleAll: () => void;
}

/** 远端栏 hook 的入参。 */
export interface RemotePaneOptions {
  /** 目标会话 id；空串表示未选择会话。 */
  agentId: string;
  /** 目标系统描述（来自会话记录），决定默认根目录。 */
  remoteOs: string;
}

/**
 * 把目录任务映射成 `agent_exec` 的参数。
 *
 * 键名统一 camelCase；`wait` 置 true 让 Rust 侧把命令登记为可等待任务，
 * 真正的输出仍由 `agent:event` 推送，前端不轮询。
 */
function toExecParams(agentId: string, path: string): Record<string, unknown> {
  const task = buildFileListTask(agentId, path);
  return {
    agentId,
    command: task.Command,
    commandId: task.CommandID,
    commandLine: task.CommandLine,
    subCommand: task.SubCommand,
    arguments: task.Arguments,
    wait: true,
    timeoutSecs: FILE_LIST_TIMEOUT_SECS,
  };
}

/** 远端栏 hook：所有目录读取都走 `agent_exec` + `agent:event`。 */
export function useRemotePane({ agentId, remoteOs }: RemotePaneOptions): RemotePaneState {
  const [listing, setListing] = useState<RemoteListing | null>(null);
  const [pathInput, setPathInput] = useState("");
  const [requestedPath, setRequestedPath] = useState("");
  const [sequence, setSequence] = useState(0);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // 会话变化时重置：先清空旧列表，避免加载窗口里展示上一台主机的目录。
  useEffect(() => {
    if (!agentId) {
      setListing(null);
      setError(null);
      setLoading(false);
      setPathInput("");
      setRequestedPath("");
      return;
    }
    const initial = defaultRemotePath(remoteOs);
    setListing(null);
    setError(null);
    setPathInput(initial);
    setRequestedPath(initial);
    setSequence((value) => value + 1);
  }, [agentId, remoteOs]);

  /** 发起一次目录读取；空路径回落到当前系统根目录。 */
  const load = useCallback(
    (path?: string) => {
      const next = (path ?? "").trim() || defaultRemotePath(remoteOs);
      setPathInput(next);
      setRequestedPath(next);
      setSequence((value) => value + 1);
    },
    [remoteOs],
  );

  useEffect(() => {
    if (!agentId || !requestedPath) return;
    let cancelled = false;
    setLoading(true);
    setError(null);
    void (async () => {
      // 步骤 1：下发命令。路径含分号时 `buildFileListTask` 会直接抛错，
      // 这里不吞掉，交给统一的错误文案展示。
      const result = await agentExec<unknown>(toExecParams(agentId, requestedPath));
      const taskId = extractTaskId(result);
      if (taskId === null) throw new Error("目录命令没有返回任务 id，无法等待回执");
      // 步骤 2：订阅事件直到表格输出结束或超时。
      return awaitFileListWith(agentEventSource, taskId);
    })()
      .then((next) => {
        if (cancelled) return;
        setListing(next);
        // agent 回显的绝对路径优先；解析不到时保留用户输入。
        const resolved = next.path?.trim();
        if (resolved) setPathInput(resolved);
      })
      .catch((reason: unknown) => {
        if (!cancelled) setError(describeTransferError(reason));
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [agentId, requestedPath, sequence]);

  // 同 useLocalPane：未加载完成时复用同一个空数组，避免 `slice` 引用漂移
  // 把依赖它的 effect 变成每次渲染都执行（PLAN §11.27）。
  const entries = listing?.entries ?? EMPTY_REMOTE_ENTRIES;
  const pager = useClientPager(entries);
  const pageEntries = pager.slice;
  const [selected, setSelected] = useState<ReadonlySet<string>>(new Set());
  const [anchorKey, setAnchorKey] = useState<string | null>(null);

  // 切换目录后回到第一页，避免停留在旧目录第 N 页看到空表。
  useEffect(() => {
    pager.reset();
  }, [listing?.path, pager.reset]);

  // 翻页时剔除上一页的勾选：下载只认看得见的选中项。
  useEffect(() => {
    setSelected((previous) =>
      pruneSelection(
        previous,
        pageEntries.map((entry) => entry.name),
      ),
    );
    setAnchorKey(null);
  }, [pageEntries]);

  const onRowClick = useCallback(
    (entry: RemoteEntry, modifiers: RowClickModifiers) => {
      const result = applySelectionClick({
        selected,
        visibleKeys: pageEntries.map((item) => item.name),
        anchorKey,
        click: {
          key: entry.name,
          ctrl: modifiers.ctrlKey || modifiers.metaKey,
          shift: modifiers.shiftKey,
        },
      });
      setSelected(result.selected);
      setAnchorKey(result.anchorKey);
    },
    [anchorKey, pageEntries, selected],
  );

  const toggleRow = useCallback(
    (entry: RemoteEntry) => {
      const result = applySelectionClick({
        selected,
        visibleKeys: pageEntries.map((item) => item.name),
        anchorKey,
        click: { key: entry.name, ctrl: true, shift: false },
      });
      setSelected(result.selected);
      setAnchorKey(result.anchorKey);
    },
    [anchorKey, pageEntries, selected],
  );

  const toggleAll = useCallback(() => {
    const result = toggleSelectAll(
      selected,
      pageEntries.map((entry) => entry.name),
    );
    setSelected(result.selected);
    setAnchorKey(result.anchorKey);
  }, [pageEntries, selected]);

  const reload = useCallback(() => {
    if (listing?.path) {
      load(listing.path);
      return;
    }
    // 没有成功列表时（例如首次失败），直接重放输入框里的路径。
    setSequence((value) => value + 1);
  }, [listing?.path, load]);

  const files = pageEntries.filter((entry) => !entry.isDir);

  return {
    listing,
    loading,
    error,
    pathInput,
    setPathInput,
    entries,
    pageEntries,
    pager,
    selected,
    files,
    load,
    reload,
    onRowClick,
    toggleRow,
    toggleAll,
  };
}
