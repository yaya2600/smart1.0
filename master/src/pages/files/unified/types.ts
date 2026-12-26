//! 统一双栏文件浏览器（Agent FS / SFTP）的共享类型与适配器契约。
//!
//! 为什么抽这一层：两个文件页的布局、排序筛选、多选、右键菜单、状态栏完全同构，
//! 差异只在「远端数据从哪来、动作怎么下发、弹窗长什么样」。视图组件只认这里的
//! 模型；Agent FS 与 SFTP 各自实现一份适配器，行为差异全部显式落在模型字段上。

import type { ReactNode } from "react";
import type { LocalEntry, LocalListing, TransferDirection } from "../types.ts";
import type { FileTransferHistoryState } from "../useTransferHistory.ts";

/** 排序字段。 */
export type SortKey = "name" | "size" | "modified";

/** 排序方向。 */
export type SortDir = "asc" | "desc";

/** 单栏排序状态。 */
export interface SortState {
  /** 当前排序字段。 */
  key: SortKey;
  /** 当前排序方向。 */
  dir: SortDir;
}

/** 文件列表条目的最小公共形状：统一视图排序与渲染只依赖名称与目录标记。 */
export interface BrowserEntry {
  /** 文件或目录名（不含路径）。 */
  name: string;
  /** true=目录，false=文件。 */
  isDir: boolean;
}

/** 列表条目视图访问器：把不同后端的条目映射成同一套排序值与展示文本。 */
export interface EntryView<T> {
  /** 选区键：本地为绝对路径，Agent 远端为名称，SFTP 远端为绝对路径。 */
  key: (entry: T) => string;
  /** 条目的完整路径：用于行 title、复制路径、进入目录与 AI 上下文。 */
  path: (entry: T) => string;
  /** 排序用字节数；目录通常为 0。 */
  size: (entry: T) => number;
  /** 大小列展示文本（目录已处理为占位符）。 */
  sizeText: (entry: T) => string;
  /** 排序用修改时间戳（毫秒）；无法解析时为 0。 */
  modified: (entry: T) => number;
  /** 修改时间列展示文本。 */
  modifiedText: (entry: T) => string;
}

/** 底部状态条进度展示模型。 */
export interface ActiveProgress {
  /** 进度条旁的状态文案。 */
  label: string;
  /** 进度百分比（0..100）。 */
  percent: number;
  /** true=进度条显示失败色。 */
  failed: boolean;
}

/** 统一视图支持的弹窗模式：两端模式并集。 */
export type FileDialogMode =
  /** 新建目录。 */
  | "mkdir"
  /** 新建空文件（仅 SFTP）。 */
  | "mkfile"
  /** 重命名。 */
  | "rename"
  /** 删除确认（支持批量）。 */
  | "delete"
  /** 通过 Agent `cat` 只读查看文件内容（仅 Agent FS）。 */
  | "view"
  /** 在线编辑远端文本文件（仅 SFTP）。 */
  | "edit";

/** 当前打开的弹窗请求；null 表示全部关闭。 */
export interface DialogRequest<TEntry> {
  /** 打开哪个弹窗。 */
  mode: FileDialogMode;
  /** 主操作对象（重命名 / 删除 / 查看 / 编辑）。 */
  primary: TEntry | null;
  /** 批量删除目标列表。 */
  targets: TEntry[];
}

/** 本地栏模型：由适配器把 useLocalPane 裁剪成视图需要的字段。 */
export interface LocalPaneModel {
  /** 全量目录项。 */
  entries: readonly LocalEntry[];
  /** 最近一次成功读取的目录；首次加载完成前为 null。 */
  listing: LocalListing | null;
  /** 是否正在读取目录。 */
  loading: boolean;
  /** 最近一次读取失败的原因；成功后清空。 */
  error: string | null;
  /** 路径输入框文本。 */
  pathInput: string;
  /** 修改路径输入框文本。 */
  setPathInput: (value: string) => void;
  /** 读取指定目录；省略参数时由后端回落到默认目录。 */
  load: (path?: string) => void;
  /** 错误横幅上的「重试」。 */
  retry: () => void;
}

/** 右键菜单各动作的禁用态与能力差异（由适配器按原有口径计算）。 */
export interface RemoteMenuModel {
  /** 是否提供「新建文件」项（仅 SFTP）。 */
  canCreateFile: boolean;
  /** 「新建目录」是否禁用。 */
  createDirDisabled: boolean;
  /** 「重命名」是否禁用。 */
  renameDisabled: boolean;
  /** 「删除」是否禁用。 */
  deleteDisabled: boolean;
  /** 「刷新远端目录」是否禁用。 */
  refreshDisabled: boolean;
  /** 「下载」在 busy/无本地目录之外是否额外禁用。 */
  downloadBlocked: boolean;
  /** 「上传」在 busy/远端加载中之外是否额外禁用。 */
  uploadBlocked: boolean;
}

/** 远端栏模型：数据、导航与两端交互差异的统一描述。 */
export interface RemotePaneModel<TEntry> {
  /** 全量目录项。 */
  entries: readonly TEntry[];
  /** 是否正在读取目录。 */
  loading: boolean;
  /** 最近一次读取失败的原因（Agent 含会话列表错误，用于错误横幅）。 */
  error: string | null;
  /** 远端目录本身是否读取失败（用于空列表时的「目录读取失败」判定）。 */
  loadFailed: boolean;
  /** 当前远端目录绝对路径；未就绪时为空串。 */
  dir: string;
  /** 是否有可用目标会话；无会话时输入框与远端动作禁用。 */
  ready: boolean;
  /** 无可用目标会话时的整栏占位文案；null 表示正常。 */
  unavailableText: string | null;
  /** 路径输入框文本。 */
  pathInput: string;
  /** 修改路径输入框文本。 */
  setPathInput: (value: string) => void;
  /** 提交路径输入框（回车或跳转）。 */
  submitPath: () => void;
  /** 刷新当前目录。 */
  refresh: () => void;
  /** 错误横幅上的「重试」。 */
  retry: () => void;
  /** 是否能返回上级目录。 */
  canGoUp: boolean;
  /** 返回上级目录。 */
  goUp: () => void;
  /** 进入指定目录（远端右键「进入目录」与双击目录共用）。 */
  enter: (entry: TEntry) => void;
  /** 远端主目录路径。 */
  homeDir: string;
  /** 回到主目录。 */
  goHome: () => void;
  /** 主目录按钮的无障碍标签。 */
  homeAriaLabel: string;
  /** 主目录按钮的 title 提示。 */
  homeButtonTitle: string;
  /** 右键菜单「回到主目录」项文案。 */
  homeMenuLabel: string;
  /** 无筛选、无错误时的空目录文案。 */
  emptyText: string;
  /** 加载失败且列表为空时的文案；null 表示沿用 emptyText。 */
  errorEmptyText: string | null;
  /** 筛选无结果时的文案。 */
  filterEmptyText: string;
  /** 行点击后同步给后端的附加动作（SFTP 用于记录 controller.select）。 */
  onEntrySelected?: (entry: TEntry) => void;
  /** 远端条目视图访问器。 */
  view: EntryView<TEntry>;
  /** 右键菜单与双击文件的「查看内容 / 在线编辑」配置。 */
  fileAction: {
    /** view=Agent 只读查看；edit=SFTP 在线编辑。 */
    mode: "view" | "edit";
    /** 菜单项是否禁用。 */
    disabled: boolean;
  };
  /** 右键菜单各动作的禁用态与能力差异。 */
  menu: RemoteMenuModel;
  /** 右键单个文件上传时展示的远端目录文案。 */
  uploadTargetLabel: string;
  /** 每栏底部提示文案。 */
  footerHint: string;
  /** 底部状态条空闲时的操作提示。 */
  statusHint: string;
  /** 会话或目录切换时清空远端选区的作用域键。 */
  selectionScopeKey: string;
}

/** 传输编排模型：把两套传输 hook 收敛成视图所需的最小接口。 */
export interface TransferModel<TEntry> {
  /** 当前传输方向；空闲为 null。 */
  busy: TransferDirection | null;
  /** 底部状态条进度；null 表示无进行中任务。 */
  progress: ActiveProgress | null;
  /** 是否展示取消按钮（仅 Agent FS）。 */
  canCancel: boolean;
  /** 取消当前传输。 */
  cancel: () => void;
  /** 上传指定本地文件（目录已剔除）。 */
  upload: (entries: readonly LocalEntry[]) => void;
  /** 下载指定远端文件（目录已剔除）。 */
  download: (entries: readonly TEntry[]) => void;
  /** 传输历史状态。 */
  history: FileTransferHistoryState;
}

/** 统一双栏视图适配器：视图所需的一切数据、动作与弹窗渲染。 */
export interface UnifiedBrowserAdapter<TEntry> {
  /** 根节点无障碍标签（Agent 文件管理 / SSH 文件管理）。 */
  rootLabel: string;
  /** 本地栏模型。 */
  local: LocalPaneModel;
  /** 远端栏模型。 */
  remote: RemotePaneModel<TEntry>;
  /** 传输模型。 */
  transfer: TransferModel<TEntry>;
  /** 渲染适配器自己的弹窗组；request 为 null 表示全部关闭。 */
  renderDialogs: (request: DialogRequest<TEntry> | null, onClose: () => void) => ReactNode;
}
