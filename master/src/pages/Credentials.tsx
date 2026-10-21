// 凭证仓库页：真实列表 + 名称/操作员筛选 + 分页 + 详情 + 外部导入。
//
// 数据全部来自 teamserver `/api/v1/credentials`；页面不生成任何假数据。
// 视觉沿用首页会话面板：同一张白色卡片、44px 表头/行高、同一套筛选与空态样式。
import { useEffect, useState } from "react";
import { CredentialDetailDialog } from "../components/CredentialDetailDialog";
import { CredentialImportDialog } from "../components/CredentialImportDialog";
import { CredentialRow } from "../components/CredentialRow";
import { Pager } from "../components/Pager";
import { IconInbox, IconKey, IconRadar, IconSearch, IconWarning } from "../components/icons";
import { useToast } from "../components/ui/toast";
import {
  credentialErrorMessage,
  importCredential,
} from "../lib/credentialActions";
import type { CredentialImportInput } from "../lib/credentialTypes";
import type { ApiCredentialSummary } from "../lib/credentialTypes";
import { formatClock } from "../lib/listenerFormat";
import { useCredentials } from "../lib/useCredentials";

/** 默认每页条数；凭证通常按主体浏览，20 条足够一屏。 */
const DEFAULT_PAGE_SIZE = 20;

/** 输入防抖时长，单位毫秒；避免每敲一个字符就发一次请求。 */
const FILTER_DEBOUNCE_MS = 320;

/** 表头列定义：顺序必须与 CredentialRow 的 <td> 顺序严格一致。 */
const HEADER_COLUMNS: { className: string; label: string }[] = [
  { className: "col-name", label: "凭证主体" },
  { className: "col-source", label: "来源" },
  { className: "col-captured", label: "捕获时间" },
  { className: "col-operator", label: "操作员" },
  { className: "col-pattern", label: "命中规则" },
  { className: "col-actions", label: "操作" },
];

export function Credentials() {
  // 输入框草稿值；防抖后才写入真正生效的筛选条件
  const [draftName, setDraftName] = useState("");
  const [draftOperator, setDraftOperator] = useState("");
  // 已生效的筛选条件
  const [name, setName] = useState("");
  const [operator, setOperator] = useState("");
  // 分页状态
  const [limit, setLimit] = useState(DEFAULT_PAGE_SIZE);
  const [offset, setOffset] = useState(0);
  // 详情弹窗当前记录；null 表示关闭
  const [selected, setSelected] = useState<ApiCredentialSummary | null>(null);
  // 导入弹窗开关与提交状态
  const [importOpen, setImportOpen] = useState(false);
  const [importing, setImporting] = useState(false);

  const toast = useToast();
  const { page, items, total, loading, refreshing, error, lastUpdated, refresh } =
    useCredentials({ name, operator, limit, offset });

  // 输入防抖：停止输入 320ms 后再刷新列表，并回到第一页。
  useEffect(() => {
    const timer = window.setTimeout(() => {
      setName(draftName.trim());
      setOperator(draftOperator.trim());
      setOffset(0);
    }, FILTER_DEBOUNCE_MS);
    return () => window.clearTimeout(timer);
  }, [draftName, draftOperator]);

  // 轮询后总数可能变小：把越界 offset 收回最后一页，避免空表格。
  useEffect(() => {
    if (page === null || page.total === 0 || offset < page.total) return;
    const lastOffset = Math.floor((page.total - 1) / limit) * limit;
    setOffset(Math.max(0, lastOffset));
  }, [page, offset, limit]);

  // 首屏未返回 / 失败且无缓存 / 无数据，三种空态互斥。
  const errorOnly = error !== null && page === null;
  const isLoading = loading && page === null;
  const isEmpty = items.length === 0;
  const showAlert = error !== null && page !== null;

  /** 导入成功后回到第一页（新记录 id 最大，排在最前）。 */
  const handleImport = async (input: CredentialImportInput) => {
    setImporting(true);
    try {
      const created = await importCredential(input);
      setImportOpen(false);
      toast(`凭证已导入，ID ${created.id}`, "success");
      if (offset === 0) {
        void refresh();
      } else {
        setOffset(0);
      }
    } catch (err) {
      toast(credentialErrorMessage(err), "error");
    } finally {
      setImporting(false);
    }
  };

  return (
    <section className="panel credential-panel" aria-label="凭证仓库">
      {/* 面板头：标题 + 两个筛选框 + 导入/刷新按钮 */}
      <div className="panel-head">
        <div className="panel-title-group">
          <span className="panel-title">
            <IconKey className="i-14" /> 凭证仓库
          </span>
          <label className="search-box is-compact">
            <IconSearch className="i-14" />
            <input
              value={draftName}
              placeholder="搜索凭证主体"
              aria-label="按凭证主体搜索"
              onChange={(event) => setDraftName(event.target.value)}
            />
          </label>
          <label className="search-box is-compact">
            <IconSearch className="i-14" />
            <input
              value={draftOperator}
              placeholder="搜索操作员"
              aria-label="按操作员搜索"
              onChange={(event) => setDraftOperator(event.target.value)}
            />
          </label>
        </div>
        <div className="panel-actions">
          <span className="operator-sync">最后同步 {formatClock(lastUpdated)}</span>
          <button
            type="button"
            className="btn btn-primary"
            onClick={() => setImportOpen(true)}
          >
            导入凭证
          </button>
          <button
            type="button"
            className="btn btn-soft"
            onClick={() => void refresh()}
            disabled={refreshing}
          >
            {refreshing ? "刷新中…" : "刷新"}
          </button>
        </div>
      </div>

      {/* 刷新失败但仍有旧数据：顶部提示，表格继续展示上次成功结果 */}
      {showAlert ? (
        <div className="credential-alert" role="alert">
          <IconWarning className="i-14" />
          <span>刷新失败，显示上次成功数据：{error}</span>
        </div>
      ) : null}

      {/* 表格区：空态与表格互斥显示（复用首页 .table-wrap.is-empty 规则） */}
      <div className={isEmpty ? "table-wrap is-empty" : "table-wrap"}>
        <table className="session-table credential-table">
          <thead>
            <tr>
              {HEADER_COLUMNS.map((column) => (
                <th key={column.className} className={column.className}>
                  {column.label}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {items.map((credential) => (
              <CredentialRow
                key={credential.id}
                credential={credential}
                onOpen={setSelected}
              />
            ))}
          </tbody>
        </table>

        {/* 空态：加载中 / 加载失败 / 无凭证 / 筛选无结果 */}
        <div className="empty">
          <div className="empty-icon">
            {errorOnly ? (
              <IconWarning className="i-20" />
            ) : isLoading ? (
              <IconRadar className="i-20" />
            ) : (
              <IconInbox className="i-20" />
            )}
          </div>
          <h3>
            {errorOnly ? "无法加载凭证" : isLoading ? "正在加载凭证…" : "没有匹配的凭证"}
          </h3>
          <p>
            {errorOnly
              ? error
              : isLoading
                ? "正在从 teamserver 读取真实凭证记录。"
                : name || operator
                  ? "当前筛选条件下没有记录，可调整关键词或清空筛选。"
                  : "teamserver 还没有捕获到凭证，可点击「导入凭证」写入第一条记录。"}
          </p>
          <button
            type="button"
            className="btn btn-soft"
            onClick={() => void refresh()}
            disabled={refreshing}
          >
            {errorOnly ? "重试" : "刷新"}
          </button>
        </div>
      </div>

      {/* 面板脚：同步时间 + 分页 */}
      <footer className="panel-foot">
        <span>
          {loading
            ? "正在读取凭证…"
            : `显示 ${items.length} 条 · 共 ${total} 条`}
        </span>
        <Pager
          total={total}
          limit={limit}
          offset={offset}
          disabled={refreshing}
          onOffsetChange={setOffset}
          onLimitChange={setLimit}
        />
      </footer>

      {/* 详情与导入弹窗 */}
      {selected !== null ? (
        <CredentialDetailDialog
          key={selected.id}
          credential={selected}
          onClose={() => setSelected(null)}
        />
      ) : null}
      {importOpen ? (
        <CredentialImportDialog
          submitting={importing}
          onClose={() => setImportOpen(false)}
          onSubmit={(input) => void handleImport(input)}
        />
      ) : null}
    </section>
  );
}