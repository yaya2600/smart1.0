// 抓取结果表格：表头 + 数据行 + 空态。
//
// 只负责渲染与点击回调；数据加载、分页、过滤、批量状态都在 Loot 页。
// 空态与表格必须同处一个 .table-wrap 容器（.table-wrap.is-empty 的 CSS 规则如此约定）。
//
// 选区口径：行首复选框负责批量选择，行本身负责打开详情抽屉，两者互不干扰；
// Ctrl / Shift 多选规则由 useBatchSelection 提供，这里只把事件原样上交。
import { useEffect, useRef } from "react";
import { IconDownload, IconInbox, IconTrash } from "../../components/icons";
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
  /** 批量选中的条目 id 集合（字符串化的 loot 主键） */
  selectedIds: ReadonlySet<string>;
  /** 是否正在加载：空态文案区分「加载中」与「没有数据」 */
  loading: boolean;
  /** 点击行：由页面打开抽屉并拉取正文 */
  onOpen: (item: LootItem) => void;
  /** 勾选单行：ctrl 切换、shift 区间连选 */
  onToggle: (key: string, ctrl: boolean, shift: boolean) => void;
  /** 表头全选框：全选 / 全部取消当前可见行 */
  onToggleAll: () => void;
  /** 行内删除：打开确认弹窗 */
  onDelete: (item: LootItem) => void;
  /** 行内另存：落到系统下载目录 */
  onSave: (item: LootItem) => void;
}

/** 抓取结果表格。 */
export function LootTable({
  rows,
  selectedId,
  selectedIds,
  loading,
  onOpen,
  onToggle,
  onToggleAll,
  onDelete,
  onSave,
}: LootTableProps) {
  // 空态与表格互斥，沿用 .table-wrap.is-empty 的现有规则
  const isEmpty = rows.length === 0;
  // 表头复选框的 ref：原生 indeterminate 只能通过 DOM 属性设置
  const headCheckRef = useRef<HTMLInputElement | null>(null);
  // 全选态：本页非空且所有行都被选中
  const allChecked = rows.length > 0 && selectedIds.size === rows.length;
  // 半选态：选了其中一部分，表头复选框画成横杠
  const someChecked = selectedIds.size > 0 && selectedIds.size < rows.length;

  // 每次选区或行集变化后同步 indeterminate；React 没有对应 JSX 属性
  useEffect(() => {
    if (headCheckRef.current) {
      headCheckRef.current.indeterminate = someChecked;
    }
  }, [someChecked]);

  return (
    <div className={isEmpty ? "table-wrap loot-wrap is-empty" : "table-wrap loot-wrap"}>
      <table className="session-table loot-table">
        <thead>
          <tr>
            {LOOT_COLUMNS.map((column) => {
              // 首列是批量全选框，需要绑定 ref 才能画半选态
              if (column.className === "col-select") {
                return (
                  <th key={column.className} className={column.className}>
                    <input
                      ref={headCheckRef}
                      type="checkbox"
                      className="row-check"
                      aria-label="全选当前页"
                      checked={allChecked}
                      disabled={isEmpty}
                      onChange={onToggleAll}
                    />
                  </th>
                );
              }
              return (
                <th key={column.className} className={column.className}>
                  {column.label}
                </th>
              );
            })}
          </tr>
        </thead>
        <tbody>
          {rows.map((item) => {
            // 预览标记同时决定「正文」列文案，避免两处判断口径不一致
            const previewable = canPreview(item);
            // 选中状态分两种：is-open 是详情抽屉，is-picked 是批量选择
            const picked = selectedIds.has(String(item.id));
            const classes = ["loot-row"];
            if (item.id === selectedId) classes.push("is-open");
            if (picked) classes.push("is-picked");
            return (
              <tr key={item.id} className={classes.join(" ")} onClick={() => onOpen(item)}>
                <td className="col-select">
                  {/* 复选框必须 stopPropagation，否则会顺带打开详情抽屉 */}
                  <input
                    type="checkbox"
                    className="row-check"
                    aria-label={`选择抓取结果 ${item.id}`}
                    checked={picked}
                    onClick={(event) => {
                      // 复选框的 change 事件不带修饰键，Ctrl / Shift 只能在 click 上读
                      event.stopPropagation();
                      onToggle(String(item.id), event.ctrlKey || event.metaKey, event.shiftKey);
                    }}
                    onChange={() => {
                      // 选中状态由 onClick 统一处理；保留受控空回调避免 React 报缺失 onChange
                    }}
                  />
                </td>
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
                <td className="col-actions">
                  <div className="loot-actions">
                    <button
                      type="button"
                      className="row-action"
                      title="另存到下载目录"
                      onClick={(event) => {
                        event.stopPropagation();
                        onSave(item);
                      }}
                    >
                      <IconDownload className="i-12" />
                    </button>
                    <button
                      type="button"
                      className="row-action is-danger"
                      title="删除这条抓取结果"
                      onClick={(event) => {
                        event.stopPropagation();
                        onDelete(item);
                      }}
                    >
                      <IconTrash className="i-12" />
                    </button>
                  </div>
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
