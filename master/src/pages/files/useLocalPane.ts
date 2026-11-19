//! 本地栏的数据与交互状态：目录读取、分页、多选。
//!
//! 为什么单独成 hook：`LocalPane` 只负责画表，所有「读哪个目录、当前页、
//! 哪些行被选中」都在这里收敛，便于后续接上传流程时直接取选区结果。

import { useCallback, useEffect, useState } from "react";

import { localFsList } from "../../lib/commands.ts";
import { applySelectionClick, pruneSelection, toggleSelectAll } from "../../lib/transferSelection.ts";
import { useClientPager } from "../../lib/useClientPager.ts";
import { describeLocalError } from "./format.ts";
import type { LocalEntry, LocalListing } from "./types.ts";

/**
 * 空目录常量：列表尚未读取成功时复用同一引用。
 * 每次渲染新建 `[]` 会让下游 `useClientPager` 的切片失去记忆，
 * 依赖切片的 effect 随之每次渲染都执行（PLAN §11.27）。
 */
const EMPTY_LOCAL_ENTRIES: LocalEntry[] = [];

/** 行点击需要的最小按键上下文；React 事件对象可直接传入。 */
export interface RowClickModifiers {
  /** 是否按住 Ctrl（Windows / Linux 多选）。 */
  ctrlKey: boolean;
  /** 是否按住 Cmd（macOS 多选）。 */
  metaKey: boolean;
  /** 是否按住 Shift（连续区间选择）。 */
  shiftKey: boolean;
}

/** 本地栏对外暴露的状态与动作。 */
export interface LocalPaneState {
  /** 最近一次成功读取的目录；首次加载完成前为 null。 */
  listing: LocalListing | null;
  /** 是否正在读取目录。 */
  loading: boolean;
  /** 最近一次读取失败的原因；成功后清空。 */
  error: string | null;
  /** 路径输入框的当前文本。 */
  pathInput: string;
  /** 修改路径输入框文本。 */
  setPathInput: (value: string) => void;
  /** 全量目录项。 */
  entries: LocalEntry[];
  /** 当前页目录项。 */
  pageEntries: LocalEntry[];
  /** 分页状态与操作。 */
  pager: ReturnType<typeof useClientPager<LocalEntry>>;
  /** 当前页已选中的路径集合。 */
  selected: ReadonlySet<string>;
  /** 当前页的文件（目录不可传输，已剔除）。 */
  files: LocalEntry[];
  /** 已选中的文件绝对路径，顺序与表格一致。 */
  selectedFilePaths: string[];
  /** 读取指定目录；省略参数时由 Rust 回落到默认目录。 */
  load: (path?: string) => void;
  /** 按当前目录或输入框重试。 */
  reload: () => void;
  /** 行点击：普通 / Ctrl / Shift 三态选择。 */
  onRowClick: (entry: LocalEntry, modifiers: RowClickModifiers) => void;
  /** 复选框点击：等价于 Ctrl 单击，不移动锚点。 */
  toggleRow: (entry: LocalEntry) => void;
  /** 全选 / 取消全选当前页。 */
  toggleAll: () => void;
}

/** 本地栏 hook：所有读写都走 `local_fs_list`，不触碰网络。 */
export function useLocalPane(): LocalPaneState {
  const [listing, setListing] = useState<LocalListing | null>(null);
  const [pathInput, setPathInput] = useState("");
  const [requestedPath, setRequestedPath] = useState<string | null>(null);
  const [sequence, setSequence] = useState(0);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  /** 发起一次目录读取；空字符串按「未指定」处理。 */
  const load = useCallback((path?: string) => {
    const trimmed = path?.trim() ?? "";
    setRequestedPath(trimmed || null);
    setSequence((value) => value + 1);
  }, []);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setError(null);
    void localFsList<LocalListing>(requestedPath ?? undefined)
      .then((next) => {
        if (cancelled) return;
        setListing(next);
        // 以 Rust 规范化后的绝对路径回填输入框，避免展示用户输入的相对路径。
        setPathInput(next.path);
      })
      .catch((reason: unknown) => {
        if (!cancelled) setError(describeLocalError(reason));
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [requestedPath, sequence]);

  // 未加载完成时必须复用同一个空数组：若每次渲染都新建 `[]`，分页 hook 的
  // `slice` 每次都换引用，下面依赖 `pageEntries` 的 effect 就会每次渲染都跑，
  // 再配合 state 回写形成无限重渲染（PLAN §11.27）。
  const entries = listing?.entries ?? EMPTY_LOCAL_ENTRIES;
  const pager = useClientPager(entries);
  const pageEntries = pager.slice;
  const [selected, setSelected] = useState<ReadonlySet<string>>(new Set());
  const [anchorKey, setAnchorKey] = useState<string | null>(null);

  // 切换目录后回到第一页，避免停留在旧目录的第 N 页看到空表。
  useEffect(() => {
    pager.reset();
  }, [listing?.path, pager.reset]);

  // 分页后「可见行」只指当前页：翻页时剔除上一页的勾选，避免误传看不见的文件。
  useEffect(() => {
    setSelected((previous) =>
      pruneSelection(
        previous,
        pageEntries.map((entry) => entry.path),
      ),
    );
    setAnchorKey(null);
  }, [pageEntries]);

  const onRowClick = useCallback(
    (entry: LocalEntry, modifiers: RowClickModifiers) => {
      const result = applySelectionClick({
        selected,
        visibleKeys: pageEntries.map((item) => item.path),
        anchorKey,
        click: {
          key: entry.path,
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
    (entry: LocalEntry) => {
      const result = applySelectionClick({
        selected,
        visibleKeys: pageEntries.map((item) => item.path),
        anchorKey,
        click: { key: entry.path, ctrl: true, shift: false },
      });
      setSelected(result.selected);
      setAnchorKey(result.anchorKey);
    },
    [anchorKey, pageEntries, selected],
  );

  const toggleAll = useCallback(() => {
    const result = toggleSelectAll(
      selected,
      pageEntries.map((entry) => entry.path),
    );
    setSelected(result.selected);
    setAnchorKey(result.anchorKey);
  }, [pageEntries, selected]);

  const reload = useCallback(() => {
    load(listing?.path ?? pathInput);
  }, [listing?.path, pathInput, load]);

  const files = pageEntries.filter((entry) => !entry.isDir);
  const selectedFilePaths = files.filter((entry) => selected.has(entry.path)).map((entry) => entry.path);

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
    selectedFilePaths,
    load,
    reload,
    onRowClick,
    toggleRow,
    toggleAll,
  };
}
