/**
 * 统一远端文件浏览器纯逻辑与数据契约（WP-3.3 / WP-4.2 共用）。
 *
 * 同时兼容 SFTP（POSIX 路径）与 Agent（Windows / Linux 路径），
 * 负责面包屑拆分、目录优先排序、名称搜索过滤与时间戳格式化。
 */

/** 统一文件条目视图；SFTP 与 Agent 适配器都映射到此结构。 */
export interface RemoteFileEntry {
  /** 列表稳定键（SFTP 用完整路径，Agent 可用路径或文件名）。 */
  id: string;
  /** 文件或目录名。 */
  name: string;
  /** 完整远端路径。 */
  path: string;
  /** 是否目录。 */
  isDir: boolean;
  /** 字节大小；目录为 0。 */
  size: number;
  /** 后端已格式化好的大小文本（例如 Agent 文件表格回显的字符串，优先于 `size` 展示）。 */
  sizeText?: string;
  /** 修改时间（Unix 毫秒）；无时间戳时传 0 或 undefined。 */
  modifiedUnixMs?: number;
  /** 后端已格式化好的时间文本（Agent 目录输出常为字符串，优先展示）。 */
  modifiedText?: string;
}

/** 路径面包屑项。 */
export interface PathCrumb {
  label: string;
  path: string;
}

/** 文件表排序列。 */
export type FileSortKey = "name" | "size" | "modified";
/** 排序方向。 */
export type FileSortDir = "asc" | "desc";

/** 空单元格统一占位符。 */
export const EXPLORER_EMPTY_CELL = "—";

/**
 * 把 POSIX 或 Windows 远端路径拆成可点击的面包屑序列。
 *
 * - POSIX: `"/var/log/nginx"` → `[("/", "/"), ("var", "/var"), ("log", "/var/log"), ("nginx", "/var/log/nginx")]`
 * - Windows: `"C:\\Users\\Admin"` → `[("C:\\", "C:\\"), ("Users", "C:\\Users"), ("Admin", "C:\\Users\\Admin")]`
 */
export function buildPathCrumbs(rawPath: string): PathCrumb[] {
  const trimmed = rawPath.trim();
  if (trimmed === "") return [];

  // Windows 盘符路径（例如 C:\ 或 C:\Users\Admin 或 C:/Users）
  const winDrive = /^([A-Za-z]:)(?:[\\/](.*))?$/.exec(trimmed);
  if (winDrive) {
    const driveRoot = `${winDrive[1].toUpperCase()}\\`;
    const rest = winDrive[2] ?? "";
    const segments = rest.split(/[\\/]+/).filter(Boolean);
    const items: PathCrumb[] = [{ label: driveRoot, path: driveRoot }];
    let acc = driveRoot;
    for (const seg of segments) {
      acc = acc.endsWith("\\") ? `${acc}${seg}` : `${acc}\\${seg}`;
      items.push({ label: seg, path: acc });
    }
    return items;
  }

  // POSIX 绝对路径
  const items: PathCrumb[] = [{ label: "/", path: "/" }];
  let acc = "";
  for (const seg of trimmed.split("/").filter(Boolean)) {
    acc += `/${seg}`;
    items.push({ label: seg, path: acc });
  }
  return items;
}

/**
 * 过滤并排序远端文件条目：始终保持「目录在前、文件在后」，组内按指定列排序。
 */
export function sortAndFilterFileEntries(
  entries: readonly RemoteFileEntry[],
  query: string,
  sortKey: FileSortKey,
  sortDir: FileSortDir,
): RemoteFileEntry[] {
  const needle = query.trim().toLowerCase();
  const filtered =
    needle.length === 0
      ? [...entries]
      : entries.filter((entry) => entry.name.toLowerCase().includes(needle));

  const dirFactor = sortDir === "asc" ? 1 : -1;
  return filtered.sort((left, right) => {
    if (left.isDir !== right.isDir) return left.isDir ? -1 : 1;
    let cmp = 0;
    if (sortKey === "size") {
      cmp = left.size - right.size;
    } else if (sortKey === "modified") {
      cmp = (left.modifiedUnixMs ?? 0) - (right.modifiedUnixMs ?? 0);
      if (cmp === 0 && left.modifiedText !== right.modifiedText) {
        cmp = (left.modifiedText ?? "").localeCompare(right.modifiedText ?? "");
      }
    }
    if (cmp === 0) {
      cmp = left.name.localeCompare(right.name);
    }
    return cmp * dirFactor;
  });
}

/** 格式化修改时间：优先使用已给文本，其次用 Unix 毫秒，缺省返回占位符。 */
export function formatExplorerModified(unixMs?: number, modifiedText?: string): string {
  const text = modifiedText?.trim();
  if (text) return text;
  if (unixMs === undefined || !Number.isFinite(unixMs) || unixMs <= 0) {
    return EXPLORER_EMPTY_CELL;
  }
  return new Date(unixMs).toLocaleString("zh-CN", { hour12: false });
}
