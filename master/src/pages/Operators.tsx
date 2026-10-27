// 操作人员管理页：真实账号列表 + 创建 / 改角色 / 强制下线 / 删除。
// 数据全部来自 teamserver 的 `/api/v1/operators` 与 `/api/v1/profile`，
// 视觉沿用首页会话面板：同一张白色卡片、44px 表头/行高、同一套筛选与空态样式。
import { useEffect, useMemo, useState } from "react";
import { IconInbox, IconRadar, IconUsers, IconWarning } from "../components/icons";
import { ChangeRoleDialog } from "../components/ChangeRoleDialog";
import { DeleteOperatorDialog } from "../components/DeleteOperatorDialog";
import { OperatorDialog } from "../components/OperatorDialog";
import { OperatorRow } from "../components/OperatorRow";
import { useToast } from "../components/ui/toast";
import { formatClock } from "../lib/listenerFormat";
import {
  createOperator,
  deleteOperator,
  logoutOperator,
  operatorErrorMessage,
  updateOperatorRole,
  type OperatorActionKind,
  type OperatorCreateInput,
} from "../lib/operatorActions";
import { roleLabel } from "../lib/operatorFormat";
import type { ApiOperatorSummary, OperatorRole } from "../lib/operatorTypes";
import { useOperators } from "../lib/useOperators";
import { useClientPager } from "../lib/useClientPager";
import { Pager } from "../components/Pager";

/** 在线状态筛选：all=全部、online=在线、offline=离线。 */
type PresenceFilter = "all" | "online" | "offline";

/** 页签定义：顺序即界面按钮顺序，计数来自 teamserver 返回的 online 字段。 */
const STATUS_TABS: { key: PresenceFilter; label: string }[] = [
  { key: "all", label: "全部" },
  { key: "online", label: "在线" },
  { key: "offline", label: "离线" },
];

/** 表头列定义：顺序必须与 OperatorRow 的 <td> 顺序严格一致。 */
const HEADER_COLUMNS: { className: string; label: string }[] = [
  { className: "col-operator", label: "操作员" },
  { className: "col-role", label: "角色" },
  { className: "col-presence", label: "状态" },
  { className: "col-lastseen", label: "最后在线" },
  { className: "col-actions", label: "操作" },
];

export function Operators() {
  const {
    operators,
    profileNames,
    loading,
    refreshing,
    error,
    lastUpdated,
    refresh,
    upsertOperator,
    removeOperator,
    markOperatorOffline,
  } = useOperators();
  // 全局 Toast：创建/成功/失败/提醒四种语气
  const toast = useToast();
  // 当前在线状态筛选
  const [filter, setFilter] = useState<PresenceFilter>("all");
  // 新建弹窗开关
  const [createOpen, setCreateOpen] = useState(false);
  // 创建请求进行中：禁用弹窗提交与关闭
  const [creating, setCreating] = useState(false);
  // 按用户名记录行内写操作，防止同一行并发点击
  const [pendingActions, setPendingActions] = useState<
    Record<string, OperatorActionKind | undefined>
  >({});
  // 待改角色的操作员；null 表示弹窗关闭
  const [roleTarget, setRoleTarget] = useState<ApiOperatorSummary | null>(null);
  // 待删除的操作员；null 表示确认弹窗关闭
  const [deleteTarget, setDeleteTarget] = useState<ApiOperatorSummary | null>(null);

  // 页签计数：在线与离线互斥，全部为两者之和
  const counts = useMemo(() => {
    const online = operators.filter((operator) => operator.online).length;
    return { all: operators.length, online, offline: operators.length - online };
  }, [operators]);

  // 可见操作员：按在线状态筛选后的结果
  const visible = useMemo(() => {
    if (filter === "online") {
      return operators.filter((operator) => operator.online);
    }
    if (filter === "offline") {
      return operators.filter((operator) => !operator.online);
    }
    return operators;
  }, [filter, operators]);

  // 空态判定：筛选后没有数据，或首屏仍在加载
  // 客户端分页：分页条统一放在表格后面的面板脚里
  const pager = useClientPager(visible);
  const paged = pager.slice;
  const resetPage = pager.reset;

  // 切换在线状态页签后回到第一页
  useEffect(() => {
    resetPage();
  }, [filter, resetPage]);

  const isEmpty = visible.length === 0;
  // 只有「已有成功数据、本次刷新失败」时才显示顶部告警条
  const showAlert = error !== null && operators.length > 0;
  // 从未成功过且当前失败：空态直接展示错误原因
  const errorOnly = error !== null && operators.length === 0;

  /** 标记或清除某操作员的行内操作状态。 */
  const markPending = (username: string, action: OperatorActionKind | undefined) => {
    setPendingActions((previous) => {
      const next = { ...previous };
      if (action === undefined) {
        delete next[username];
      } else {
        next[username] = action;
      }
      return next;
    });
  };

  /** 从最新列表取同名账号；轮询可能已把它删掉，写操作前必须重新确认。 */
  const findCurrent = (username: string): ApiOperatorSummary | undefined =>
    operators.find((operator) => operator.username === username);

  /** 创建操作员：成功后才关闭弹窗，失败时保留用户输入。 */
  const handleCreate = async (input: OperatorCreateInput) => {
    setCreating(true);
    try {
      const created = await createOperator(input);
      // 创建接口只回显用户名与角色；新账号必然离线且从未登录，按真实语义补齐摘要。
      upsertOperator({
        username: created.username,
        role: created.role,
        online: false,
        last_seen: null,
      });
      setCreateOpen(false);
      toast(`操作员 ${created.username} 已创建，初始角色 ${roleLabel(created.role)}`, "info");
      void refresh();
    } catch (err) {
      toast(operatorErrorMessage(err), "error");
    } finally {
      setCreating(false);
    }
  };

  /** 打开改角色弹窗；配置文件内置账号由 profile 管理，不允许在线修改。 */
  const handleChangeRoleRequest = (operator: ApiOperatorSummary) => {
    if (profileNames.has(operator.username)) {
      toast("配置文件内置账号不可在线修改角色", "warn");
      return;
    }
    const current = findCurrent(operator.username);
    if (!current) {
      toast("操作员已不存在，请刷新列表", "warn");
      return;
    }
    setRoleTarget(current);
  };

  /** 提交新角色：成功后用服务端摘要就地更新，再异步刷新整表。 */
  const handleChangeRoleSubmit = async (role: OperatorRole) => {
    if (roleTarget === null) return;
    const username = roleTarget.username;
    if (pendingActions[username] !== undefined) return;

    const current = findCurrent(username);
    if (!current) {
      setRoleTarget(null);
      toast("操作员已不存在，请刷新列表", "warn");
      return;
    }
    // 角色未变化时不发写请求，避免无意义的审计记录
    if (current.role === role) {
      setRoleTarget(null);
      return;
    }

    markPending(username, "role");
    try {
      const updated = await updateOperatorRole(username, role);
      upsertOperator(updated);
      setRoleTarget(null);
      toast(`操作员 ${username} 的角色已改为${roleLabel(updated.role)}`, "success");
    } catch (err) {
      toast(operatorErrorMessage(err), "error");
    } finally {
      markPending(username, undefined);
      void refresh();
    }
  };

  /** 强制下线：撤销该操作员的全部在线会话，并立即把行内状态置为离线。 */
  const handleLogout = async (operator: ApiOperatorSummary) => {
    const username = operator.username;
    if (pendingActions[username] !== undefined) return;

    const current = findCurrent(username);
    if (!current) {
      toast("操作员已不存在，请刷新列表", "warn");
      return;
    }
    if (!current.online) {
      toast(`操作员 ${username} 当前不在线`, "warn");
      return;
    }

    markPending(username, "logout");
    try {
      const result = await logoutOperator(username);
      markOperatorOffline(username);
      if (result.revoked_sessions > 0) {
        toast(
          `操作员 ${username} 已强制下线，撤销 ${result.revoked_sessions} 个在线会话`,
          "success",
        );
      } else {
        toast(`操作员 ${username} 已无在线会话，无需撤销`, "warn");
      }
    } catch (err) {
      toast(operatorErrorMessage(err), "error");
    } finally {
      markPending(username, undefined);
      void refresh();
    }
  };

  /** 打开删除确认；配置文件内置账号不可删除。 */
  const handleDeleteRequest = (operator: ApiOperatorSummary) => {
    if (profileNames.has(operator.username)) {
      toast("配置文件内置账号不可删除", "warn");
      return;
    }
    const current = findCurrent(operator.username);
    if (!current) {
      toast("操作员已不存在，请刷新列表", "warn");
      return;
    }
    setDeleteTarget(current);
  };

  /** 确认删除：teamserver 会同时撤销该账号的全部在线会话。 */
  const handleDeleteConfirm = async () => {
    if (deleteTarget === null) return;
    const username = deleteTarget.username;
    if (pendingActions[username] !== undefined) return;

    if (!findCurrent(username)) {
      setDeleteTarget(null);
      toast("操作员已不存在，请刷新列表", "warn");
      return;
    }

    markPending(username, "delete");
    try {
      await deleteOperator(username);
      removeOperator(username);
      setDeleteTarget(null);
      toast(`操作员 ${username} 已删除`, "success");
    } catch (err) {
      toast(operatorErrorMessage(err), "error");
    } finally {
      markPending(username, undefined);
      void refresh();
    }
  };

  return (
    <section className="panel operator-panel" aria-label="操作员管理">
      {/* 面板头：标题 + 在线状态页签 + 新建按钮 */}
      <div className="panel-head">
        <div className="panel-title-group">
          <span className="panel-title">
            <IconUsers className="i-14" /> 操作员管理
          </span>
          <div className="segmented" role="tablist" aria-label="按在线状态筛选">
            {STATUS_TABS.map((tab) => (
              <button
                key={tab.key}
                className={filter === tab.key ? "seg is-active" : "seg"}
                role="tab"
                aria-selected={filter === tab.key}
                onClick={() => setFilter(tab.key)}
              >
                {tab.label}<span className="seg-count">{counts[tab.key]}</span>
              </button>
            ))}
          </div>
        </div>
        <div className="panel-actions">
          <span className="operator-sync">最后同步 {formatClock(lastUpdated)}</span>
          <button type="button" className="btn btn-primary" onClick={() => setCreateOpen(true)}>
            新建操作员
          </button>
        </div>
      </div>

      {/* 刷新失败但仍有旧数据：顶部提示，表格继续展示上次成功结果 */}
      {showAlert ? (
        <div className="operator-alert" role="alert">
          <IconWarning className="i-14" />
          <span>刷新失败，显示上次成功数据：{error}</span>
        </div>
      ) : null}

      {/* 表格区：空态与表格互斥显示（复用首页 .table-wrap.is-empty 规则） */}
      <div className={isEmpty ? "table-wrap is-empty" : "table-wrap"}>
        <table className="session-table operator-table">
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
            {paged.map((operator) => (
              <OperatorRow
                key={operator.username}
                operator={operator}
                profileConfigured={profileNames.has(operator.username)}
                pending={pendingActions[operator.username]}
                onChangeRole={handleChangeRoleRequest}
                onLogout={(target) => void handleLogout(target)}
                onDelete={handleDeleteRequest}
              />
            ))}
          </tbody>
        </table>

        {/* 空态：加载中 / 加载失败 / 无账号 / 筛选无结果 */}
        <div className="empty">
          <div className="empty-icon">
            {errorOnly ? (
              <IconWarning className="i-20" />
            ) : loading ? (
              <IconRadar className="i-20" />
            ) : (
              <IconInbox className="i-20" />
            )}
          </div>
          <h3>
            {errorOnly ? "无法加载操作员" : loading ? "正在加载操作员…" : "没有匹配的操作员"}
          </h3>
          <p>
            {errorOnly
              ? error
              : loading
                ? "正在从 teamserver 读取真实账号与在线状态。"
                : filter === "all"
                  ? "teamserver 当前没有操作员账号，可点击「新建操作员」创建第一个账号。"
                  : "切换筛选条件查看其他操作员。"}
          </p>
          {/* 只在首次加载失败时给重试入口；正常空态靠轮询自动恢复 */}
          {errorOnly ? (
            <button
              type="button"
              className="btn btn-soft"
              onClick={() => void refresh()}
              disabled={refreshing}
            >
              重试
            </button>
          ) : null}
        </div>
      </div>

      {/* 面板脚：汇总数 + 在线状态图例 + 最后同步 */}
      <footer className="panel-foot">
        <span>
          {loading
            ? "正在读取操作员…"
            : `显示 ${visible.length} 个操作员 · 共 ${operators.length} 个`}
        </span>
        <div className="foot-meta">
          <span className="legend-item is-active">
            <i className="legend-dot" aria-hidden="true" />
            在线 {counts.online}
          </span>
          <span className="legend-item is-offline">
            <i className="legend-dot is-offline" aria-hidden="true" />
            离线 {counts.offline}
          </span>
          <span className="foot-sep" aria-hidden="true" />
          <span>最后同步 {formatClock(lastUpdated)}</span>
          <Pager
            total={visible.length}
            limit={pager.limit}
            offset={pager.offset}
            disabled={refreshing}
            onOffsetChange={pager.setOffset}
            onLimitChange={pager.setLimit}
          />
        </div>
      </footer>

      {/* 写操作弹窗：新建 / 改角色 / 删除确认由各自状态控制 */}
      {createOpen ? (
        <OperatorDialog
          submitting={creating}
          onClose={() => setCreateOpen(false)}
          onSubmit={(input) => void handleCreate(input)}
        />
      ) : null}
      {roleTarget !== null ? (
        <ChangeRoleDialog
          operator={roleTarget}
          submitting={pendingActions[roleTarget.username] === "role"}
          onClose={() => setRoleTarget(null)}
          onSubmit={(role) => void handleChangeRoleSubmit(role)}
        />
      ) : null}
      {deleteTarget !== null ? (
        <DeleteOperatorDialog
          operator={deleteTarget}
          deleting={pendingActions[deleteTarget.username] === "delete"}
          onClose={() => setDeleteTarget(null)}
          onConfirm={() => void handleDeleteConfirm()}
        />
      ) : null}
    </section>
  );
}