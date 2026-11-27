// 首页统一会话表格：表头（含全选）、Agent 行、SSH / RDP 目标行、空态四块。
// 一张表同时渲染两类行：Agent 会话按页分页，远程目标固定排在会话之后、不参与分页。
// 表格只负责把筛选结果排成 DOM，不读全局状态也不发请求。
import type { SessionRecord } from "../../../lib/sessionTypes";
import type { RemoteTarget } from "../../../lib/remoteApi";
import type { FilterState, SortKey } from "../../../lib/sessionFilter";
import type { BatchSelection } from "../../../lib/useBatchSelection";
import { IconSortArrow } from "../../../components/icons";
import { SessionRow } from "../../../components/SessionPanel";
import { HEADER_COLUMNS } from "./constants";
import { RemoteTargetRow } from "./RemoteTargetRow";
import { ariaSort } from "./helpers";
import { EmptyStateBlock, type EmptyStateView } from "./EmptyState";
import { Table, TableHeader, TableBody, TableRow, TableHead } from "../../../components/ui/table";
import { Checkbox } from "../../../components/ui/checkbox";

// 入参把排序、选择、分页和空态全部显式传入，便于独立测试。
/** 表格组件入参。 */
export interface OverviewTableProps {
  /** 当前筛选与排序状态（表头高亮用） */
  filter: FilterState;
  /** 点击可排序列表头 */
  toggleSort: (key: SortKey) => void;
  /** 当前页是否已全部勾选 */
  allVisibleSelected: boolean;
  /** 当前页是否只勾选了一部分（表头画半选态） */
  someVisibleSelected: boolean;
  /** 批量选择状态与操作 */
  selection: BatchSelection;
  /** 当前页的 Agent 行 */
  paged: SessionRecord[];
  /** 命中筛选的远程目标（不参与分页，固定排在 Agent 行之后） */
  targets: RemoteTarget[];
  /** 详情抽屉当前打开的会话 id */
  selectedId: string | null;
  /** 打开某行详情 */
  openRow: (row: SessionRecord) => void;
  /** 就地连接某个远程目标 */
  onConnectRemote: (target: RemoteTarget) => void;
  /** 打开目标编辑弹窗 */
  onEditRemote: (target: RemoteTarget) => void;
  /** 打开目标删除确认 */
  onDeleteRemote: (target: RemoteTarget) => void;
  /** 正在发起连接的目标 id */
  connectingId: number | null;
  /** 会话加载错误原文（空态 title 提示用） */
  error: string | null;
  /** 空态内容 */
  emptyState: EmptyStateView;
  /** 是否显示空态（整张表没有任何行时） */
  isEmpty: boolean;
}

// 排序箭头尺寸与原型保持一致，集中成一个常量便于主题调整。
/** 排序图标尺寸类名：与原型表头箭头一致。 */
const SORT_ICON_CLASS = "i-12 sort-ico";

// 所有交互都通过 props 回调上抛，表格本身保持无状态。
/** 渲染会话表格与空态。 */
export function OverviewTable({
  filter,
  toggleSort,
  allVisibleSelected,
  someVisibleSelected,
  selection,
  paged,
  targets,
  selectedId,
  openRow,
  onConnectRemote,
  onEditRemote,
  onDeleteRemote,
  connectingId,
  error,
  emptyState,
  isEmpty,
}: OverviewTableProps) {
  // 空态判定由父级完成：本组件不读加载状态，也不自己判断数据是否为空。
  // 空态与表格共用外层容器，切换时滚动位置与边框样式保持一致。
  // 表格外层容器固定为 table-wrap，is-empty 只是样式开关，不改变 DOM 结构。
  // 这样空态与有数据时滚动条宽度一致，避免切换时表头轻微抖动。
  return (
    <div className={isEmpty ? "table-wrap is-empty" : "table-wrap"} id="tableWrap">
      <Table className="session-table" id="sessionTable">
        {/* 列定义与排序键同源：新增列只改 constants.ts 一处。 */}
        {/* 静态列与可排序列在同一个循环里分支，列顺序完全由常量数组决定。 */}
        {/* 表头按 HEADER_COLUMNS 渲染：静态列只显示标题，可排序列带箭头。 */}
        <TableHeader>
          <TableRow>
            {/* 列 key 取列定义里的唯一标识，顺序调整时不会复用错 DOM 节点。 */}
            {HEADER_COLUMNS.map((col) => {
              // 静态列不绑排序事件，避免出现点击无反应的箭头。
              if (col.kind === "static") {
                return (
                  <TableHead key={col.cssClass} className={col.cssClass}>
                    {col.label}
                  </TableHead>
                );
              }
              // 排序按钮抽成局部变量，第一列可以复用它而不重复写标记。
              const sortButton = (
                <button
                  className={filter.sortKey === col.key ? "th-sort is-sorted" : "th-sort"}
                  onClick={() => toggleSort(col.key)}
                >
                  {col.label}
                  <IconSortArrow className={SORT_ICON_CLASS} />
                </button>
              );
              // 第一列需要同时容纳全选框与排序按钮，单独包一层 flex。
              // 第一列内嵌全选框：不新增表格列，避免固定列宽整体重算
              if (col.key === "id") {
                return (
                  <TableHead key={col.key} className={col.cssClass} aria-sort={ariaSort(col.key, filter)}>
                    <div className="th-id-wrap">
                      {/* 全选框只影响当前页，跨页选择由 selection 集合维护。 */}
                      <Checkbox
                        checked={allVisibleSelected ? true : someVisibleSelected ? "indeterminate" : false}
                        aria-label="全选当前列表"
                        onCheckedChange={() => selection.toggleAll()}
                      />
                      {sortButton}
                    </div>
                  </TableHead>
                );
              }
              // 其余可排序列只渲染按钮，列宽由 cssClass 控制。
              return (
                <TableHead key={col.key} className={col.cssClass} aria-sort={ariaSort(col.key, filter)}>
                  {sortButton}
                </TableHead>
              );
            })}
          </TableRow>
        </TableHeader>
        {/* 行组件负责勾选与打开详情，表格本身不直接绑定业务动作。 */}
        <TableBody>
          {/* 行 key 使用会话 id；分页切换时 React 能复用相同行的 DOM。 */}
          {paged.map((row) => (
            <SessionRow
              key={row.id}
              row={row}
              selected={row.id === selectedId}
              checked={selection.selected.has(row.id)}
              onOpen={openRow}
              onSelect={selection.toggleRow}
            />
          ))}
          {/* 远程目标排在会话之后：没有在线 / 睡眠概念，单击行就地开终端 / 桌面。 */}
          {targets.map((target) => (
            <RemoteTargetRow
              key={`remote-${target.id}`}
              target={target}
              connectingId={connectingId}
              onConnect={onConnectRemote}
              onEdit={onEditRemote}
              onDelete={onDeleteRemote}
            />
          ))}
        </TableBody>
      </Table>

      {/* 空态块内部按四种状态各自渲染标题与说明，不在这里拼文案。 */}
      {/* 空态：加载中 / 连接失败 / 暂无会话 / 筛选无结果 */}
      <EmptyStateBlock state={emptyState} error={error} />
      {/* 表格容器保持固定 id，页面滚动定位与样式选择器都依赖它。 */}
    </div>
  );
}