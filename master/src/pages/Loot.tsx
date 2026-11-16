// 抓取结果页：按类型 / Agent 分页浏览 loot，点行打开详情抽屉预览正文。
//
// 数据只走 Tauri 命令 `loot_list`（lib/commands.ts），页面里没有 fetch / XHR / WebSocket。
// 行为约定：
// - 类型页签与 Agent 过滤走服务端，切换时 offset 归零；
// - 名称关键字只在当前页做前端过滤（服务端不支持 name 参数）；
// - requestSeq 镜像请求序号，旧响应晚到时直接丢弃，避免翻页闪回；
// - 当前页为空但 total 仍大于 0 时（删条目 / 换过滤器），自动回退到最后一页。
import { useEffect, useMemo, useRef, useState } from "react";
import { IconKey, IconSearch } from "../components/icons";
import { Pager } from "../components/Pager";
import { useToast } from "../components/ui/toast";
import { lootList } from "../lib/commands";
import { parseLootPage, type LootItem } from "../lib/lootApi";
import { LootDrawer } from "./loot/LootDrawer";
import { LootTable } from "./loot/LootTable";
import {
  DEFAULT_PAGE_SIZE,
  LOOT_TABS,
  buildListParams,
  errorText,
  filterLootByName,
  type LootTabKey,
} from "./loot/lootView";

/** Agent 输入的防抖间隔（毫秒）：与知识库搜索保持一致的手感。 */
const FILTER_DEBOUNCE_MS = 320;

export function Loot() {
  // 当前页条目
  const [rows, setRows] = useState<LootItem[]>([]);
  // 服务端符合筛选条件的总条数
  const [total, setTotal] = useState(0);
  // 每页条数
  const [limit, setLimit] = useState(DEFAULT_PAGE_SIZE);
  // 当前跳过的条数
  const [offset, setOffset] = useState(0);
  // 类型页签
  const [kind, setKind] = useState<LootTabKey>("");
  // Agent 输入框原始值（防抖前）
  const [agentInput, setAgentInput] = useState("");
  // 已生效的 Agent 过滤值（防抖后）
  const [agentFilter, setAgentFilter] = useState("");
  // 名称关键字：只过滤当前页
  const [query, setQuery] = useState("");
  // 请求进行中：禁用翻页并切换空态文案
  const [loading, setLoading] = useState(true);
  // 列表请求失败文案
  const [error, setError] = useState<string | null>(null);
  // 当前打开详情的条目；null 表示抽屉关闭
  const [selected, setSelected] = useState<LootItem | null>(null);
  // 手动刷新计数：只作为 effect 依赖，值本身不参与渲染
  const [refreshToken, setRefreshToken] = useState(0);
  // 请求序号镜像：只有最后一次请求允许写状态
  const requestSeq = useRef(0);
  // 全局 Toast：成功绿 / 失败红
  const toast = useToast();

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

  // 列表加载：kind / agentFilter / limit / offset / 刷新计数任一变化即重发。
  useEffect(() => {
    const seq = requestSeq.current + 1;
    requestSeq.current = seq;
    setLoading(true);
    setError(null);

    const run = async () => {
      try {
        const raw = await lootList<unknown>(buildListParams(kind, agentFilter, limit, offset));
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
  }, [kind, agentFilter, limit, offset, refreshToken]);

  /** 切换类型页签：回到第一页，避免旧 offset 在新筛选下越界。 */
  const handleKindChange = (next: LootTabKey) => {
    setKind(next);
    setOffset(0);
  };

  /** 手动刷新：计数 +1 触发同一个加载 effect。 */
  const handleRefresh = () => {
    setRefreshToken((value) => value + 1);
    toast("正在刷新抓取结果", "success");
  };

  // 本页名称过滤：不发请求，纯前端
  const viewRows = useMemo(() => filterLootByName(rows, query), [rows, query]);

  return (
    <section className="panel loot-panel" aria-label="抓取结果">
      {/* 面板头：标题 + 类型页签 + Agent / 名称输入 + 刷新 */}
      <div className="panel-head">
        <div className="panel-title-group">
          <span className="panel-title">
            <IconKey className="i-16" /> 抓取结果
          </span>
          <div className="segmented" role="tablist" aria-label="按抓取类型筛选">
            {LOOT_TABS.map((tab) => (
              <button
                key={tab.key}
                className={kind === tab.key ? "seg is-active" : "seg"}
                role="tab"
                aria-selected={kind === tab.key}
                onClick={() => handleKindChange(tab.key)}
              >
                {tab.label}
              </button>
            ))}
          </div>
        </div>
        <div className="panel-actions">
          <div className="search-box is-compact">
            <IconSearch className="i-14" />
            <input
              type="search"
              placeholder="Agent ID"
              aria-label="按 Agent ID 过滤"
              autoComplete="off"
              value={agentInput}
              onChange={(event) => setAgentInput(event.target.value)}
            />
          </div>
          <div className="search-box is-compact">
            <IconSearch className="i-14" />
            <input
              type="search"
              placeholder="名称 / 路径"
              aria-label="按名称或路径过滤本页"
              autoComplete="off"
              value={query}
              onChange={(event) => setQuery(event.target.value)}
            />
          </div>
          <button type="button" className="btn btn-soft" onClick={handleRefresh} disabled={loading}>
            {loading ? "加载中…" : "刷新"}
          </button>
        </div>
      </div>

      {/* 列表失败：表格继续保留空态，错误条单独提示 */}
      {error !== null ? (
        <div className="events-alert" role="alert">
          <span>抓取结果读取失败：{error}</span>
        </div>
      ) : null}

      {/* 表格：空态 / 数据行 / 点击行打开详情都在子组件里 */}
      <LootTable
        rows={viewRows}
        selectedId={selected?.id ?? null}
        loading={loading}
        onSelect={(item) => setSelected(item)}
      />

      {/* 面板脚：总数 / 本页条数 / 分页 */}
      <footer className="panel-foot">
        <span>
          共 {total} 条 · 本页 {rows.length} 条
          {query.trim() !== "" ? ` · 命中 ${viewRows.length} 条` : ""}
        </span>
        <div className="foot-meta">
          <Pager
            total={total}
            limit={limit}
            offset={offset}
            disabled={loading}
            onOffsetChange={setOffset}
            onLimitChange={setLimit}
          />
        </div>
      </footer>

      {/* 详情抽屉：打开后才挂载，关闭即卸载并释放 object URL */}
      {selected !== null ? (
        <LootDrawer item={selected} onClose={() => setSelected(null)} />
      ) : null}
    </section>
  );
}