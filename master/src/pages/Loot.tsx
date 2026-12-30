// 抓取结果页：只看「文件下载 / 凭据」两类 loot，支持详情预览、单条与批量另存、删除与 CSV 导出。
//
// 数据只走 Tauri 命令：只读列表在 lib/commands.ts，写操作与排序查询在 lib/lootActions.ts；
// 取数状态机在 ./loot/useLootQuery.ts，页面里没有 fetch / XHR / WebSocket。
// 行为约定：
// - 类型页签、排序、分页走服务端，切换时 offset 归零并清空选区；
// - 名称关键字只在当前页做前端过滤（服务端不收 name 参数）；
// - 选区按「当前可见行」维护，翻页或过滤后由 useBatchSelection 剔除幽灵项；
// - 批量操作逐条执行后汇总成败，成功才清空选区，失败项留在选区里可重试。
import { useState, type ReactNode } from "react";
import { Input } from "../components/ui/input";
import { Button } from "../components/ui/button";
import { PanelActions, PanelHeader, PanelSearch, PanelTitle, PanelTitleGroup } from "../components/ui/panel-header";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "../components/ui/select";
import { ToolbarSelect } from "../components/ui/toolbar";
import { IconKey, IconSearch } from "../components/icons";
import { Pager } from "../components/Pager";
import { useToast } from "../components/ui/toast";
import { lootDelete, lootSaveManyToDownload, type LootOrderKey } from "../lib/lootActions";
import { lootFileName, type LootItem } from "../lib/lootApi";
import { useBatchSelection } from "../lib/useBatchSelection";
import { LootBulkBar } from "./loot/LootBulkBar";
import { LootDeleteDialog } from "./loot/LootDeleteDialog";
import { LootDrawer } from "./loot/LootDrawer";
import { LootTable } from "./loot/LootTable";
import { downloadLootCsv } from "./loot/lootCsv";
import { errorText, LOOT_ORDER_OPTIONS, LOOT_TABS, type LootTabKey } from "./loot/lootView";
import { useLootQuery } from "./loot/useLootQuery";

import { Alert } from "../components/ui/alert";
export function Loot({ embedded = false, headerLeft }: { embedded?: boolean; headerLeft?: ReactNode }) {
  // 取数状态机：筛选 / 排序 / 分页 / 加载态 / 错误文案 / 派生视图
  const list = useLootQuery();
  // 当前打开详情的条目；null 表示抽屉关闭
  const [selected, setSelected] = useState<LootItem | null>(null);
  // 单条删除目标；null 表示弹窗关闭
  const [deleteTarget, setDeleteTarget] = useState<LootItem | null>(null);
  // 批量删除弹窗是否打开
  const [bulkDeleteOpen, setBulkDeleteOpen] = useState(false);
  // 批量另存或删除进行中：禁用工具条与弹窗按钮
  const [busy, setBusy] = useState(false);
  // CSV 导出进行中
  const [exporting, setExporting] = useState(false);
  // 批量选区：翻页 / 过滤 / 刷新后自动收缩到当前可见行
  const selection = useBatchSelection(list.visibleKeys);
  // 全局 Toast：成功绿 / 警告黄 / 失败红
  const toast = useToast();

  /** 当前选中的条目，按表格顺序排列，供批量另存与批量删除共用。 */
  const pickedItems = list.viewRows.filter((item) => selection.selected.has(String(item.id)));

  /** 切换类型页签：回到第一页并清空选区，避免旧 offset 在新筛选下越界。 */
  const handleKindChange = (next: LootTabKey) => {
    list.setKind(next);
    list.setOffset(0);
    selection.clear();
  };

  /** 切换排序口径：同样回到第一页，旧选区在新顺序下没有意义。 */
  const handleOrderChange = (next: LootOrderKey) => {
    list.setOrder(next);
    list.setOffset(0);
    selection.clear();
  };

  /** 手动刷新：先提示再重新取数，避免按钮点击后长时间无反馈。 */
  const handleRefresh = () => {
    list.refresh();
    toast("正在刷新抓取结果", "success");
  };

  /** 单条另存：落盘成功给绿条，失败把首个原因给红条。 */
  const handleSaveOne = async (item: LootItem) => {
    try {
      const result = await lootSaveManyToDownload([item.id], [lootFileName(item)]);
      const path = result.saved[0]?.path;
      if (path !== undefined) {
        toast(`已保存到 ${path}`, "success");
      } else {
        toast(`另存失败：${result.failed[0]?.error ?? "未知原因"}`, "error");
      }
    } catch (cause) {
      toast(`另存失败：${errorText(cause)}`, "error");
    }
  };

  /** 批量另存：文件名按选区顺序对齐，全部成功才清空选区。 */
  const handleSaveSelected = async () => {
    if (pickedItems.length === 0) return;
    setBusy(true);
    try {
      const result = await lootSaveManyToDownload(
        pickedItems.map((item) => item.id),
        pickedItems.map((item) => lootFileName(item)),
      );
      if (result.saved.length > 0) {
        toast(`已另存 ${result.saved.length} 条到下载目录`, "success");
      }
      if (result.failed.length > 0) {
        toast(`有 ${result.failed.length} 条另存失败：${result.failed[0].error}`, "warn");
      } else {
        selection.clear();
      }
    } catch (cause) {
      toast(`批量另存失败：${errorText(cause)}`, "error");
    } finally {
      setBusy(false);
    }
  };

  /** 单条删除：确认弹窗点「确认删除」后执行。 */
  const handleDeleteOne = async () => {
    if (deleteTarget === null) return;
    setBusy(true);
    try {
      await lootDelete(deleteTarget.id);
      toast(`已删除抓取结果 #${deleteTarget.id}`, "success");
      setDeleteTarget(null);
      list.refresh();
    } catch (cause) {
      toast(`删除失败：${errorText(cause)}`, "error");
    } finally {
      setBusy(false);
    }
  };

  /** 批量删除：逐条执行后汇总成败，成功条目与失败条目分别入 Toast。 */
  const handleDeleteSelected = async () => {
    const ids = pickedItems.map((item) => item.id);
    if (ids.length === 0) {
      setBulkDeleteOpen(false);
      return;
    }
    setBusy(true);
    try {
      const settled = await Promise.allSettled(ids.map((id) => lootDelete(id)));
      const failures = settled.filter((entry): entry is PromiseRejectedResult => entry.status === "rejected");
      const okCount = ids.length - failures.length;
      if (failures.length === 0) {
        toast(`已删除 ${ids.length} 条抓取结果`, "success");
      } else {
        toast(`已删除 ${okCount} 条，${failures.length} 条失败：${errorText(failures[0].reason)}`, "warn");
      }
      selection.clear();
      setBulkDeleteOpen(false);
      list.refresh();
    } finally {
      setBusy(false);
    }
  };

  /** 导出当前页为 CSV：挑行、提示、下载都在下面两行里完成。 */
  const handleExport = () => {
    if (list.viewRows.length === 0) {
      toast("当前页没有可导出的抓取结果", "warn");
      return;
    }
    setExporting(true);
    try {
      downloadLootCsv(list.viewRows, `loot-${Date.now()}.csv`);
      toast(`已导出 ${list.viewRows.length} 条抓取结果`, "success");
    } catch (cause) {
      toast(`导出失败：${errorText(cause)}`, "error");
    } finally {
      setExporting(false);
    }
  };

  return (
    <section className={embedded ? "embedded-panel loot-panel" : "panel loot-panel"} aria-label="抓取结果">
      {/* 面板头：合并视图分段 + 类型筛选 + 排序 + Agent / 名称输入 + 刷新 */}
      <PanelHeader className="gap-2 max-[1140px]:flex-wrap">
        <PanelTitleGroup className="gap-2 flex-none">
          {headerLeft ? (
            headerLeft
          ) : embedded ? null : (
            <PanelTitle>
              <IconKey className="i-16" /> 抓取结果
            </PanelTitle>
          )}
          <ToolbarSelect
            value={list.kind}
            options={LOOT_TABS.map((tab) => ({ value: tab.key, label: tab.label }))}
            onChange={(value) => handleKindChange(value as LootTabKey)}
            ariaLabel="按抓取类型筛选"
            title="按抓取类型筛选"
          />
        </PanelTitleGroup>
        <PanelActions className="gap-2 max-[1140px]:flex-[1_1_100%] max-[1140px]:flex-wrap max-[1140px]:justify-start">
          <Select value={list.order} onValueChange={(value) => handleOrderChange(value as LootOrderKey)}>
            <SelectTrigger className="h-[30px] w-[112px] shrink-0 text-xs" aria-label="选择排序口径">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {LOOT_ORDER_OPTIONS.map((option) => (
                <SelectItem key={option.key} value={option.key}>
                  {option.label}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
          <PanelSearch className="flex-[1_1_110px] min-w-[84px] max-w-[180px] max-[1140px]:flex-[1_1_100%] max-[1140px]:w-full max-[1140px]:max-w-none">
            <IconSearch className="i-14" />
            <Input
              type="search"
              placeholder="Agent ID"
              aria-label="按 Agent ID 过滤"
              autoComplete="off"
              value={list.agentInput}
              onChange={(event) => list.setAgentInput(event.target.value)}
            />
          </PanelSearch>
          <PanelSearch className="flex-[1_1_110px] min-w-[84px] max-w-[200px] max-[1140px]:flex-[1_1_100%] max-[1140px]:w-full max-[1140px]:max-w-none">
            <IconSearch className="i-14" />
            <Input
              type="search"
              placeholder="名称 / 路径"
              aria-label="按名称或路径过滤本页"
              autoComplete="off"
              value={list.query}
              onChange={(event) => list.setQuery(event.target.value)}
            />
          </PanelSearch>
          <Button variant="soft" size="sm" type="button" onClick={handleRefresh} disabled={list.loading}>
            {list.loading ? "加载中…" : "刷新"}
          </Button>
          <Button
            variant="ghost"
            size="sm"
            type="button"
            onClick={handleExport}
            disabled={exporting}
            title="把当前页导出为 CSV（含中文表头）"
          >
            {exporting ? "导出中…" : "导出 CSV"}
          </Button>
        </PanelActions>
      </PanelHeader>

      {/* 批量工具条：有选中项才出现，避免常态占位 */}
      {selection.selected.size > 0 ? (
        <LootBulkBar
          count={selection.selected.size}
          busy={busy}
          onSaveAll={() => void handleSaveSelected()}
          onDeleteAll={() => setBulkDeleteOpen(true)}
          onClear={selection.clear}
        />
      ) : null}

      {/* 列表失败：表格继续保留空态，错误条单独提示 */}
      {list.error !== null ? (
        <Alert role="alert">
          <span>抓取结果读取失败：{list.error}</span>
        </Alert>
      ) : null}

      {/* 表格：空态 / 数据行 / 勾选 / 行内另存与删除都在子组件里 */}
      <LootTable
        rows={list.viewRows}
        selectedId={selected?.id ?? null}
        selectedIds={selection.selected}
        loading={list.loading}
        onOpen={(item) => setSelected(item)}
        onToggle={selection.toggleRow}
        onToggleAll={selection.toggleAll}
        onDelete={(item) => setDeleteTarget(item)}
        onSave={(item) => void handleSaveOne(item)}
        onRefresh={handleRefresh}
      />

      {/* 面板脚：总数 / 本页条数 / 分页 */}
      <footer className="panel-foot">
        <span>
          共 {list.total} 条 · 本页 {list.rows.length} 条
          {list.query.trim() !== "" ? ` · 命中 ${list.viewRows.length} 条` : ""}
        </span>
        <div className="foot-meta">
          {/* 0 条时不渲染分页器，避免「第 1 / 1 页 · 共 0 页」。 */}
          {list.total > 0 ? (
            <Pager
              total={list.total}
              limit={list.limit}
              offset={list.offset}
              disabled={list.loading}
              onOffsetChange={list.setOffset}
              onLimitChange={list.setLimit}
            />
          ) : null}
        </div>
      </footer>

      {/* 详情抽屉：打开后才挂载，关闭即卸载并释放 object URL */}
      {selected !== null ? <LootDrawer item={selected} onClose={() => setSelected(null)} /> : null}

      {/* 单条删除确认 */}
      <LootDeleteDialog
        target={deleteTarget}
        bulkCount={0}
        saving={busy}
        onCancel={() => setDeleteTarget(null)}
        onConfirm={() => void handleDeleteOne()}
      />

      {/* 批量删除确认：同一组件，靠 bulkCount 切文案 */}
      <LootDeleteDialog
        target={null}
        bulkCount={bulkDeleteOpen ? selection.selected.size : 0}
        saving={busy}
        onCancel={() => setBulkDeleteOpen(false)}
        onConfirm={() => void handleDeleteSelected()}
      />
    </section>
  );
}
