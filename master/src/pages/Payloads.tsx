// 载荷管理页：真实构建列表 + 新建构建 + 任务进度 + 下载。
// 数据来自 `payload_list`；构建走 `payload_build`，
// 进度轮询 `payload_job`，产物走 `payload_download`。
// 视觉沿用首页会话面板：同一张白色卡片、44px 表头/行高、同一套筛选与空态样式。
import { useEffect, useMemo, useState } from "react";
import { Button } from "../components/ui/button";
import { PanelActions, PanelHeader, PanelTitle, PanelTitleGroup } from "../components/ui/panel-header";
import { ToolbarSelect } from "../components/ui/toolbar";
import { IconDownload, IconInbox, IconRadar, IconWarning } from "../components/icons";
import { DeletePayloadDialog } from "../components/DeletePayloadDialog";
import { PayloadBuildDialog } from "../components/PayloadBuildDialog";
import { PayloadRow } from "../components/PayloadRow";
import { useToast } from "../components/ui/toast";
import { onAgentEvent, type Unlisten } from "../lib/events";
import {
  deletePayload,
  downloadPayload,
  getPayloadJob,
  payloadErrorMessage,
  submitPayloadBuild,
} from "../lib/payloadActions";
import { parsePayloadBuildEvent } from "../lib/payloadEvent";
import { AGENT_LABELS, formatBytes, jobStatusLabel } from "../lib/payloadFormat";
import type {
  ApiPayloadJobStatus,
  ApiPayloadSummary,
  PayloadAgent,
  PayloadArch,
  PayloadBuildInput,
  PayloadFormat,
} from "../lib/payloadTypes";
import { useListeners } from "../lib/useListeners";
import { usePayloadCapabilities } from "../lib/usePayloadCapabilities";
import { usePayloads } from "../lib/usePayloads";
import { useClientPager } from "../lib/useClientPager";
import { Pager } from "../components/Pager";
import { Table, TableHeader, TableBody, TableRow, TableHead } from "../components/ui/table";

import { Alert } from "../components/ui/alert";
import { EmptyState } from "../components/ui/empty-state";
/** 格式筛选：all=全部，其余按产物格式过滤。 */
type FormatFilter = "all" | PayloadFormat;

/** 可筛选的产物格式；必须与 FORMAT_TABS 的非 all 项保持一致。 */
const FORMAT_KEYS: PayloadFormat[] = ["exe", "dll", "bin", "elf", "staged", "raw"];

/** 页签定义：顺序即界面按钮顺序。 */
const FORMAT_TABS: { key: FormatFilter; label: string }[] = [
  { key: "all", label: "全部载荷" },
  { key: "exe", label: "EXE" },
  { key: "dll", label: "DLL" },
  { key: "bin", label: "BIN" },
  { key: "elf", label: "ELF" },
  { key: "staged", label: "STAGED" },
  { key: "raw", label: "RAW" },
];

/**
 * 下载兜底文件名使用的扩展名。
 *
 * stager 产物是可执行文件（.exe），裸 shellcode 是二进制块（.bin）；
 * 服务端返回的真实文件名优先，这里只在缺名时兜底。
 */
const FORMAT_EXTENSION: Record<PayloadFormat, string> = {
  exe: "exe",
  dll: "dll",
  bin: "bin",
  elf: "elf",
  staged: "exe",
  raw: "bin",
};

/** 表头列定义：顺序必须与 PayloadRow 的 <td> 顺序严格一致。 */
const HEADER_COLUMNS: { className: string; label: string; align?: "right" }[] = [
  { className: "col-payload", label: "文件名" },
  { className: "col-agent", label: "Agent" },
  { className: "col-arch", label: "平台 · 格式" },
  { className: "col-listener", label: "监听器" },
  { className: "col-size", label: "大小", align: "right" },
  { className: "col-built", label: "构建时间", align: "right" },
  { className: "col-actions", label: "", align: "right" },
];

/** 构建任务兜底对账间隔（毫秒）；常规跃迁由后端事件即时推送，此定时器仅防漏推。 */
const JOB_RECONCILE_INTERVAL_MS = 15_000;

/** 页面内跟踪的构建任务：提交时的参数 + 最近一次轮询结果。 */
interface ActiveJob {
  /** 本机 Core 分配的任务 ID */
  id: string;
  /** 提交时选择的 agent 类型（用于文案，不依赖轮询结果） */
  agent: PayloadAgent;
  /** 提交时选择的目标架构 */
  arch: PayloadArch;
  /** 提交时选择的输出格式 */
  format: PayloadFormat;
  /** 提交时刻（毫秒时间戳），用于计算已等待时长 */
  submittedAt: number;
  /** 最近一次轮询结果；null 表示还没拿到 */
  status: ApiPayloadJobStatus | null;
  /** 最近一次轮询失败的原因；成功后清空 */
  pollError: string | null;
}

export function Payloads({ embedded = false }: { embedded?: boolean }) {
  const { payloads, loading, refreshing, error, refresh } = usePayloads();
  // 当前主机的构建能力：Windows 主机上 Phantom 不可构建；打开弹窗时重查一次
  const { capabilities, refresh: refreshCapabilities } = usePayloadCapabilities();
  // 构建弹窗需要监听器列表：只读，不在这里做写操作
  const { listeners } = useListeners();
  const toast = useToast();

  // 当前格式筛选
  const [filter, setFilter] = useState<FormatFilter>("all");
  // 新建弹窗开关
  const [buildOpen, setBuildOpen] = useState(false);
  // 提交请求进行中：禁用弹窗提交与关闭
  const [submitting, setSubmitting] = useState(false);
  // 当前跟踪的构建任务；null 表示没有进行中/待查看的任务
  const [job, setJob] = useState<ActiveJob | null>(null);
  // 正在下载的载荷 ID；null 表示空闲
  const [downloadingId, setDownloadingId] = useState<string | null>(null);
  // 正在删除的载荷 ID；null 表示空闲
  const [deletingId, setDeletingId] = useState<string | null>(null);
  // 待确认删除的载荷；null 表示删除弹窗关闭
  const [deleteTarget, setDeleteTarget] = useState<ApiPayloadSummary | null>(null);
  // 每秒刷新一次的时钟，仅用于任务卡片的等待时长
  const [clock, setClock] = useState(() => Date.now());

  // 页签计数：先按格式铺零，再归并实际数据；未知/历史长名不计入任何页签
  const counts = useMemo<Record<FormatFilter, number>>(() => {
    const result = { all: payloads.length } as Record<FormatFilter, number>;
    for (const key of FORMAT_KEYS) result[key] = 0;
    for (const item of payloads) {
      const key = FORMAT_KEYS.find((candidate) => candidate === item.format);
      if (key !== undefined) result[key] += 1;
    }
    return result;
  }, [payloads]);

  // 可见载荷：按格式筛选后的结果
  const visible = useMemo(() => {
    if (filter === "all") return payloads;
    return payloads.filter((item) => item.format === filter);
  }, [filter, payloads]);

  // 客户端分页：分页条统一放在表格后面的面板脚里
  const pager = useClientPager(visible);
  const paged = pager.slice;
  const resetPage = pager.reset;

  // 切换格式页签后回到第一页
  useEffect(() => {
    resetPage();
  }, [filter, resetPage]);

  const isEmpty = visible.length === 0;
  // 只有「已有成功数据、本次刷新失败」时才显示顶部告警条
  const showAlert = error !== null && payloads.length > 0;
  // 从未成功过且当前失败：空态直接展示错误原因
  const errorOnly = error !== null && payloads.length === 0;

  // 任务未结束时每秒推进时钟，结束后停表避免无意义重渲染
  useEffect(() => {
    if (job === null) return;
    const status = job.status?.status;
    if (status === "done" || status === "error") return;
    const timer = setInterval(() => setClock(Date.now()), 1_000);
    return () => clearInterval(timer);
  }, [job]);

  // 监听构建任务状态：后端事件到达即刻拉取，15 秒低频对账兜底，done/error 立即停止
  useEffect(() => {
    if (job === null) return;
    const current = job.status?.status;
    if (current === "done" || current === "error") return;

    const jobId = job.id;
    let cancelled = false;
    let settled = false;
    let timer: ReturnType<typeof setInterval> | undefined;
    let unlisten: Unlisten | undefined;

    const tick = async () => {
      if (settled) return;
      try {
        const next = await getPayloadJob(jobId);
        if (cancelled) return;
        setJob((previous) =>
          previous !== null && previous.id === jobId
            ? { ...previous, status: next, pollError: null }
            : previous,
        );
        if (next.status === "done") {
          settled = true;
          if (timer !== undefined) clearInterval(timer);
          unlisten?.();
          toast(`${AGENT_LABELS[job.agent]} 载荷构建完成`, "success");
          void refresh();
        } else if (next.status === "error") {
          settled = true;
          if (timer !== undefined) clearInterval(timer);
          unlisten?.();
          toast(`构建失败：${next.error ?? "未知原因"}`, "error");
        }
      } catch (err) {
        if (cancelled || settled) return;
        // 查询失败不终止任务：收到下条事件或兜底对账时继续
        setJob((previous) =>
          previous !== null && previous.id === jobId
            ? { ...previous, pollError: payloadErrorMessage(err) }
            : previous,
        );
      }
    };

    void tick();
    void onAgentEvent((payload) => {
      const event = parsePayloadBuildEvent(payload);
      if (event !== null && event.jobId === jobId) {
        void tick();
      }
    })
      .then((fn) => {
        if (cancelled || settled) {
          fn();
        } else {
          unlisten = fn;
        }
      })
      .catch(() => {
        // 非 Tauri 环境回退到低频对账
      });
    timer = setInterval(() => void tick(), JOB_RECONCILE_INTERVAL_MS);

    return () => {
      cancelled = true;
      unlisten?.();
      if (timer !== undefined) clearInterval(timer);
    };
    // job.status.status 变化时重建监听：done/error 会命中顶部 guard 直接退出
  }, [job?.id, job?.status?.status, refresh, toast]);

  /** 提交构建：成功后才关闭弹窗，失败时保留用户输入。 */
  const handleBuild = async (input: PayloadBuildInput) => {
    setSubmitting(true);
    try {
      const jobId = await submitPayloadBuild(input);
      setBuildOpen(false);
      setJob({
        id: jobId,
        agent: input.agent,
        arch: input.arch,
        format: input.format,
        submittedAt: Date.now(),
        status: null,
        pollError: null,
      });
      toast(`构建任务已提交：${AGENT_LABELS[input.agent]} · ${input.arch}`, "info");
    } catch (err) {
      toast(payloadErrorMessage(err), "error");
    } finally {
      setSubmitting(false);
    }
  };

  /** 下载产物：Rust 侧落盘到系统下载目录并返回绝对路径。 */
  const handleDownload = async (payload: { id: string; name: string }) => {
    if (downloadingId !== null) return;
    setDownloadingId(payload.id);
    try {
      const saved = await downloadPayload(payload);
      toast(`已保存到 ${saved}`, "success");
    } catch (err) {
      toast(payloadErrorMessage(err), "error");
    } finally {
      setDownloadingId(null);
    }
  };

  /** 确认删除：成功后关闭弹窗并刷新列表，失败时保留弹窗显示原因。 */
  const handleDeleteConfirm = async () => {
    const target = deleteTarget;
    if (target === null || deletingId !== null) return;
    setDeletingId(target.id);
    try {
      await deletePayload(target.id);
      setDeleteTarget(null);
      toast(`已删除载荷 ${target.name || target.id.slice(0, 8)}`, "success");
      await refresh();
    } catch (err) {
      toast(payloadErrorMessage(err), "error");
    } finally {
      setDeletingId(null);
    }
  };

  /** 构建完成后从任务卡片直接下载，文件名按构建参数拼。 */
  const handleJobDownload = async () => {
    const payloadId = job?.status?.payload_id;
    if (!job || !payloadId) return;
    await handleDownload({
      id: payloadId,
      name: `${job.agent}.${job.arch}.${FORMAT_EXTENSION[job.format]}`,
    });
  };

  // 任务卡片文案与配色
  const jobStatus = job === null ? null : (job.status?.status ?? "pending");
  const jobLabel = jobStatus === null ? null : jobStatusLabel(jobStatus);
  const jobElapsedSeconds = job === null ? 0 : Math.max(0, Math.floor((clock - job.submittedAt) / 1_000));

  return (
    <section className={embedded ? "embedded-panel payload-panel" : "panel payload-panel"} aria-label="载荷生成">
      {/* 面板头：标题 + 格式页签 + 新建按钮 */}
      <PanelHeader>
        <PanelTitleGroup>
          {embedded ? null : (
            <PanelTitle>
              <IconDownload className="i-14" /> 载荷生成
            </PanelTitle>
          )}
          <ToolbarSelect
            value={filter}
            options={FORMAT_TABS.map((tab) => ({
              value: tab.key,
              label: `${tab.label} (${counts[tab.key] ?? 0})`,
            }))}
            onChange={(value) => setFilter(value as FormatFilter)}
            ariaLabel="按输出格式筛选"
            title="按输出格式筛选载荷"
          />
        </PanelTitleGroup>
        <PanelActions className="gap-2.5">
          <Button
            variant="primary"
            type="button"
            onClick={() => {
              // 重查一次能力：用户可能刚装好 zig，不必重启程序
              refreshCapabilities();
              setBuildOpen(true);
            }}
          >
            新建载荷
          </Button>
        </PanelActions>
      </PanelHeader>

      {/* 刷新失败但仍有旧数据：顶部提示，表格继续展示上次成功结果 */}
      {showAlert ? (
        <Alert role="alert">
          <IconWarning className="i-14" />
          <span>刷新失败，显示上次成功数据：{error}</span>
        </Alert>
      ) : null}

      {/* 构建任务卡片：提交后常驻，完成后可在此直接下载 */}
      {job !== null && jobLabel !== null ? (
        <div className={`payload-job is-${jobLabel.tone}`} role="status">
          <div className="payload-job-main">
            <span className="payload-job-title">
              {AGENT_LABELS[job.agent]} · {job.arch} · {job.format.toUpperCase()}
              <span className={`payload-job-status is-${jobLabel.tone}`}>{jobLabel.label}</span>
            </span>
            <span className="payload-job-meta">
              {jobStatus === "error"
                ? (job.status?.error ?? "构建失败，原因未知")
                : jobStatus === "done"
                  ? `产物 ${formatBytes(job.status?.size_bytes ?? null)}`
                  : `已等待 ${jobElapsedSeconds} 秒${
                      job.pollError === null ? "" : ` · 状态查询失败，重试中：${job.pollError}`
                    }`}
            </span>
          </div>
          <div className="payload-job-bar" data-tone={jobLabel.tone} aria-hidden="true">
            <i />
          </div>
          <div className="payload-job-actions">
            {jobStatus === "done" && job.status?.payload_id ? (
              <Button
                type="button"
                size="sm"
                variant="primary"
                disabled={downloadingId !== null}
                onClick={() => void handleJobDownload()}
              >
                {downloadingId !== null ? "下载中…" : "下载产物"}
              </Button>
            ) : null}
            <Button type="button" size="sm" variant="ghost" onClick={() => setJob(null)}>
              关闭
            </Button>
          </div>
        </div>
      ) : null}

      {/* 表格区：空态与表格互斥显示（复用首页 .table-wrap.is-empty 规则） */}
      <div className={isEmpty ? "table-wrap is-empty" : "table-wrap"}>
        <Table className="session-table payload-table">
          <TableHeader>
            <TableRow>
              {HEADER_COLUMNS.map((column) => (
                <TableHead
                  key={column.className}
                  className={column.align === "right" ? `${column.className} text-right` : column.className}
                >
                  {column.label}
                </TableHead>
              ))}
            </TableRow>
          </TableHeader>
          <TableBody>
            {paged.map((payload) => (
              <PayloadRow
                key={payload.id}
                payload={payload}
                downloading={downloadingId === payload.id}
                deleting={deletingId === payload.id}
                onDownload={(item: ApiPayloadSummary) => void handleDownload(item)}
                onDelete={(item: ApiPayloadSummary) => setDeleteTarget(item)}
              />
            ))}
          </TableBody>
        </Table>

        {/* 空态：加载中 / 加载失败 / 无载荷 / 筛选无结果 */}
        <EmptyState
          table
          isError={errorOnly}
          icon={
            errorOnly ? (
              <IconWarning className="i-20" />
            ) : loading ? (
              <IconRadar className="i-20" />
            ) : (
              <IconInbox className="i-20" />
            )
          }
          title={
            errorOnly
              ? "无法加载载荷"
              : loading
                ? "正在加载载荷…"
                : filter === "all"
                  ? "还没有载荷"
                  : "没有匹配的载荷"
          }
          description={
            errorOnly
              ? error
              : loading
                ? "正在从本机 Core 读取构建记录。"
                : filter === "all"
                  ? "本机 Core 当前没有构建成功的载荷，点击「新建载荷」开始构建。"
                  : "切换筛选条件查看其他格式的载荷。"
          }
          actions={
            <>
              {errorOnly ? (
                <Button variant="soft" type="button" onClick={() => void refresh()} disabled={refreshing}>
                  重试
                </Button>
              ) : null}
              {!errorOnly && !loading && filter === "all" ? (
                <Button
                  variant="primary"
                  type="button"
                  onClick={() => {
                    // 重查一次能力：用户可能刚装好 zig，不必重启程序
                    refreshCapabilities();
                    setBuildOpen(true);
                  }}
                >
                  新建载荷
                </Button>
              ) : null}
              {!errorOnly && !loading && filter !== "all" ? (
                <Button variant="soft" type="button" onClick={() => setFilter("all")}>
                  查看全部
                </Button>
              ) : null}
            </>
          }
        />
      </div>

      {/* 面板脚：汇总数 + 分页 */}
      <footer className="panel-foot">
        <span>{loading ? "正在读取载荷…" : `显示 ${visible.length} 个载荷 · 共 ${payloads.length} 个`}</span>
        <div className="foot-meta">
          {/* 0 行时不渲染分页器，避免「第 1 / 1 页 · 共 0 页」。 */}
          {visible.length > 0 ? (
            <Pager
              total={visible.length}
              limit={pager.limit}
              offset={pager.offset}
              disabled={refreshing}
              onOffsetChange={pager.setOffset}
              onLimitChange={pager.setLimit}
            />
          ) : null}
        </div>
      </footer>

      {deleteTarget !== null ? (
        <DeletePayloadDialog
          payload={deleteTarget}
          deleting={deletingId !== null}
          onClose={() => {
            if (deletingId === null) setDeleteTarget(null);
          }}
          onConfirm={() => void handleDeleteConfirm()}
        />
      ) : null}

      {buildOpen ? (
        <PayloadBuildDialog
          listeners={listeners}
          submitting={submitting}
          phantomBuildable={capabilities?.phantom_buildable ?? true}
          onClose={() => setBuildOpen(false)}
          onSubmit={(input) => void handleBuild(input)}
        />
      ) : null}
    </section>
  );
}
