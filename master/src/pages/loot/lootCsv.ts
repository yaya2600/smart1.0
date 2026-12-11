// 抓取结果导出为 CSV 的纯函数：中文表头、字段转义、空值归一。
//
// 导出的是离线可读的中文表格：表头顺序与 LootTable 的可见信息一致，
// 额外带上原始路径 / 存储路径 / 任务三列，方便事后排查来源。
// 文件开头写 UTF-8 BOM，Excel / WPS 才会按 UTF-8 解码，否则中文表头乱码。

import type { LootItem } from "../../lib/lootApi";

/** CSV 列定义：key 决定取值，label 是导出表头。 */
const CSV_COLUMNS: { key: string; label: string }[] = [
  { key: "id", label: "ID" },
  { key: "agent_id", label: "Agent" },
  { key: "kind", label: "类型" },
  { key: "name", label: "名称" },
  { key: "size_bytes", label: "大小(字节)" },
  { key: "captured_at", label: "抓取时间" },
  { key: "file_path", label: "原始路径" },
  { key: "storage_path", label: "存储路径" },
  { key: "task_id", label: "任务" },
];

/** 行尾符：Excel / WPS 在 Windows 下都优先按 CRLF 处理。 */
const CSV_NEWLINE = "\r\n";

/** UTF-8 BOM：告诉表格软件按 UTF-8 解码。 */
const UTF8_BOM = "\uFEFF";

/** 需要整体加引号的字符集合：逗号、双引号、换行。 */
const NEEDS_QUOTE = /[",\r\n]/;

/** 单字段转义：命中特殊字符时整体加引号，内部双引号双写。 */
export function escapeCsvField(value: string): string {
  return NEEDS_QUOTE.test(value) ? `"${value.replaceAll('"', '""')}"` : value;
}

/** 取一行的原始字符串值；null / undefined 归一成空串。 */
function cellValue(item: LootItem, key: string): string {
  switch (key) {
    case "id":
      return String(item.id);
    case "agent_id":
      return item.agentId;
    case "kind":
      return item.kind;
    case "name":
      return item.name;
    case "size_bytes":
      return item.sizeBytes === null ? "" : String(item.sizeBytes);
    case "captured_at":
      return item.capturedAt;
    case "file_path":
      return item.filePath;
    case "storage_path":
      return item.storagePath ?? "";
    case "task_id":
      return item.taskId ?? "";
    default:
      return "";
  }
}

/** 把一页抓取结果导出成 CSV 文本（含 BOM，行尾 CRLF）。 */
export function toLootCsv(items: LootItem[]): string {
  const header = CSV_COLUMNS.map((column) => escapeCsvField(column.label)).join(",");
  const rows = items.map((item) =>
    CSV_COLUMNS.map((column) => escapeCsvField(cellValue(item, column.key))).join(","),
  );
  return `${UTF8_BOM}${[header, ...rows].join(CSV_NEWLINE)}${CSV_NEWLINE}`;
}

/**
 * 触发一次本地下载：把 CSV 文本包成 Blob，用临时链接触发保存后立即释放。
 * 放在这里而不是页面里，页面只负责挑行与提示 Toast，保持无 DOM 细节。
 */
export function downloadLootCsv(items: LootItem[], fileName: string): void {
  const blob = new Blob([toLootCsv(items)], { type: "text/csv;charset=utf-8" });
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download = fileName;
  document.body.appendChild(anchor);
  anchor.click();
  anchor.remove();
  // WebView2 对 Blob 下载采用异步消费，同步 revoke 可能导致下载被取消，延迟 1 秒释放。
  window.setTimeout(() => URL.revokeObjectURL(url), 1000);
}
