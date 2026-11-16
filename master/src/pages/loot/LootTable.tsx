// 抓取结果表格：表头 + 数据行 + 空态。
//
// 只负责渲染与点击回调；数据加载、分页、过滤都在 Loot 页。
// 空态与表格必须同处一个 .table-wrap 容器（.table-wrap.is-empty 的 CSS 规则如此约定）。
import { IconInbox } from "../../components/icons";
import { formatBytes } from "../../lib/payloadFormat";
import { formatDateTime } from "../../lib/timeFormat";
import { kindLabel, type LootItem } from "../../lib/lootApi";
import { LOOT_COLUMNS, canPreview, kindClass } from "./lootView";

/** 组件入参：全部来自 Loot 页的 state 与回调。 */
export interface LootTableProps {
  /** 当前页待渲染的条目（已经过名称过滤） */
  rows: LootItem[];
  /** 正在展示详情的条目 id；null 表示抽屉关闭 */
  selectedId: number | null;
  /** 是否正在加载：空态文案区分「加载中」与「没有数据」 */
  loading: boolean;
  /** 点击行：由页面打开抽屉并拉取正文 */
  onSelect: (item: LootItem) => void;
}

/** 抓取结果表格。 */
export function LootTable({ rows, selectedId, loading, onSelect }: LootTableProps) {
  // 空态与表格互斥，沿用 .table-wrap.is-empty 的现有规则
  const isEmpty = rows.length === 0;

  return (
    <div className={isEmpty ? "table-wrap loot-wrap is-empty" : "table-wrap loot-wrap"}>
      <table className="session-table loot-table">
        <thead>
          <tr>
            {LOOT_COLUMNS.map((column) => (
              <th key={column.className} className={column.className}>
                {column.label}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {rows.map((item) => {
            // 预览标记同时决定「正文」列文案，避免两处判断口径不一致
            const previewable = canPreview(item);
            return (
              <tr
                key={item.id}
                className={item.id === selectedId ? "loot-row is-open" : "loot-row"}
                onClick={() => onSelect(item)}
              >
                <td className="mono col-id">{item.id}</td>
                <td className="mono col-agent" title={item.agentId}>
                  {item.agentId}
                </td>
                <td className="col-kind">
                  <span className={`loot-kind is-${kindClass(item.kind)}`}>
                    {kindLabel(item.kind)}
                  </span>
                </td>
                <td className="col-name" title={item.filePath || item.name}>
                  {item.name}
                </td>
                <td className="mono col-size">{formatBytes(item.sizeBytes)}</td>
                <td className="mono col-time">{formatDateTime(item.capturedAt)}</td>
                <td className="col-data">
                  {previewable ? (
                    <span className="loot-data-flag">可预览</span>
                  ) : (
                    <span className="loot-data-flag is-none">—</span>
                  )}
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>

      {/* 空态：加载中与请求完成后的文案分开，避免首屏误报「暂无」 */}
      <div className="empty loot-empty">
        <div className="empty-icon">
          <IconInbox className="i-20" />
        </div>
        <h3>{loading ? "正在加载抓取结果" : "暂无抓取结果"}</h3>
        <p>
          {loading
            ? "正在向 core 读取 loot 索引，稍候即可浏览。"
            : "Agent 回传的截图、下载文件与凭据会按抓取时间列在这里。"}
        </p>
      </div>
    </div>
  );
}