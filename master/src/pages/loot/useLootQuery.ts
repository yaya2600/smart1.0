// 抓取结果列表的取数状态机：筛选 / 排序 / 分页 / 防抖 / 旧响应丢弃 / 空白页回退。
//
// 单独成件的原因：页面还要承载选区、批量操作与两个确认弹窗，取数与交互混在一起
// 会越过仓库「单模块 ≤300 非空行」的硬线。返回值只读：页面负责调 setter 与 refresh。
//
// 关键不变量：
// - kind / 排序变化由页面配合把 offset 归零，这里只负责按当前值发请求；
// - requestSeq 镜像请求序号，旧响应晚到时直接丢弃；
// - 当前页为空但 total 仍大于 0（删条目 / 换过滤器）时自动回退到最后一页。
import { useEffect, useMemo, useRef, useState } from "react";
import { DEFAULT_LOOT_ORDER, lootListOrdered, type LootOrderKey } from "../../lib/lootActions";
import { parseLootPage, type LootItem } from "../../lib/lootApi";
import { DEFAULT_PAGE_SIZE, errorText, filterLootByName, type LootTabKey } from "./lootView";

/** Agent 输入的防抖间隔（毫秒）：与知识库搜索保持一致的手感。 */
const FILTER_DEBOUNCE_MS = 320;

/** 取数 hook 的完整返回值：筛选输入 + 分页结果 + 派生视图 + 操作函数。 */
export interface LootQueryState {
  /** 当前页原始条目（未做名称过滤） */
  rows: LootItem[];
  /** 服务端符合筛选条件的总条数 */
  total: number;
  /** 每页条数 */
  limit: number;
  /** 当前跳过的条数 */
  offset: number;
  /** 类型页签 */
  kind: LootTabKey;
  /** 排序口径 */
  order: LootOrderKey;
  /** Agent 输入框原始值（防抖前） */
  agentInput: string;
  /** 名称关键字：只过滤当前页 */
  query: string;
  /** 请求进行中 */
  loading: boolean;
  /** 列表请求失败文案；null 表示无错误 */
  error: string | null;
  /** 名称过滤后的当前页条数 */
  viewRows: LootItem[];
  /** 可见行主键顺序，供 Shift 连选与选区收缩使用 */
  visibleKeys: string[];
  /** 改每页条数 */
  setLimit: (value: number) => void;
  /** 改分页偏移 */
  setOffset: (value: number) => void;
  /** 改类型页签 */
  setKind: (value: LootTabKey) => void;
  /** 改排序口径 */
  setOrder: (value: LootOrderKey) => void;
  /** 改 Agent 输入（防抖后生效） */
  setAgentInput: (value: string) => void;
  /** 改名称关键字（立即生效，仅前端） */
  setQuery: (value: string) => void;
  /** 手动刷新：计数 +1 触发重新取数 */
  refresh: () => void;
}

/** 抓取结果列表取数 hook。 */
export function useLootQuery(): LootQueryState {
  const [rows, setRows] = useState<LootItem[]>([]);
  const [total, setTotal] = useState(0);
  const [limit, setLimit] = useState(DEFAULT_PAGE_SIZE);
  const [offset, setOffset] = useState(0);
  // 默认落在「文件下载」：抓取结果只保留文件与凭据两档，进门先看文件。
  const [kind, setKind] = useState<LootTabKey>("download");
  const [order, setOrder] = useState<LootOrderKey>(DEFAULT_LOOT_ORDER);
  const [agentInput, setAgentInput] = useState("");
  const [agentFilter, setAgentFilter] = useState("");
  const [query, setQuery] = useState("");
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  // 手动刷新计数：只作为 effect 依赖，值本身不参与渲染
  const [refreshToken, setRefreshToken] = useState(0);
  // 请求序号镜像：只有最后一次请求允许写状态
  const requestSeq = useRef(0);

  // Agent 输入防抖：停止输入 320ms 后才真正发请求，并把 offset 归零。
  useEffect(() => {
    const next = agentInput.trim();
    if (next === agentFilter) return;
    const timer = window.setTimeout(() => {
      setAgentFilter(next);
      setOffset(0);
    }, FILTER_DEBOUNCE_MS);
    return () => window.clearTimeout(timer);
  }, [agentInput, agentFilter]);

  // 列表加载：kind / agentFilter / limit / offset / order / 刷新计数任一变化即重发。
  useEffect(() => {
    const seq = requestSeq.current + 1;
    requestSeq.current = seq;
    setLoading(true);
    setError(null);

    const run = async () => {
      try {
        const raw = await lootListOrdered({
          kind,
          agentId: agentFilter === "" ? undefined : agentFilter,
          limit,
          offset,
          order,
        });
        // 旧请求晚到：直接丢弃，不覆盖新页数据
        if (seq !== requestSeq.current) return;
        const page = parseLootPage(raw);
        setRows(page.items);
        setTotal(page.total);
        // 当前页被删空但总数还在：回退到最后一页，避免停在空白页
        if (page.items.length === 0 && offset > 0 && page.total > 0) {
          setOffset(Math.max(0, Math.floor((page.total - 1) / limit) * limit));
        }
      } catch (cause) {
        if (seq !== requestSeq.current) return;
        setError(errorText(cause));
        setRows([]);
        setTotal(0);
      } finally {
        if (seq === requestSeq.current) setLoading(false);
      }
    };

    void run();
  }, [kind, agentFilter, limit, offset, order, refreshToken]);

  // 本页名称过滤：不发请求，纯前端
  const viewRows = useMemo(() => filterLootByName(rows, query), [rows, query]);
  // 可见行主键：Shift 连选与幽灵项剔除都以它为基准
  const visibleKeys = useMemo(() => viewRows.map((item) => String(item.id)), [viewRows]);

  return {
    rows,
    total,
    limit,
    offset,
    kind,
    order,
    agentInput,
    query,
    loading,
    error,
    viewRows,
    visibleKeys,
    setLimit,
    setOffset,
    setKind,
    setOrder,
    setAgentInput,
    setQuery,
    refresh: () => setRefreshToken((value) => value + 1),
  };
}
