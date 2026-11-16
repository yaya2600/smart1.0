// 载荷管理页：真实构建列表 + 新建构建 + 任务进度 + 下载。
// 数据来自 `payload_list`；构建走 `payload_build`，
// 进度轮询 `payload_job`，产物走 `payload_download`。
// 视觉沿用首页会话面板：同一张白色卡片、44px 表头/行高、同一套筛选与空态样式。
import { useEffect, useMemo, useState } from "react";
import { IconDownload, IconInbox, IconRadar, IconWarning } from "../components/icons";
import { DeletePayloadDialog } from "../components/DeletePayloadDialog";
import { ExportBuildScriptDialog, buildScriptFilename } from "../components/ExportBuildScriptDialog";
import { ImportPayloadDialog } from "../components/ImportPayloadDialog";
import { PayloadBuildDialog } from "../components/PayloadBuildDialog";
import { PayloadRow } from "../components/PayloadRow";
import { useToast } from "../components/ui/toast";
import {
  deletePayload,
  downloadPayload,
  getPayloadJob,
  getPhantomBuildScript,
  importPayload,
  payloadErrorMessage,
  saveBuildScript,
  submitPayloadBuild,
} from "../lib/payloadActions";
import {
  AGENT_LABELS,
  formatBytes,
  jobStatusLabel,
} from "../lib/payloadFormat";
import type {
  ApiPayloadJobStatus,
  ApiPayloadSummary,
  PayloadAgent,
  PayloadArch,
  PayloadBuildInput,
  PayloadFormat,
} from "../lib/payloadTypes";
import { formatClock } from "../lib/listenerFormat";
import { useListeners } from "../lib/useListeners";
import { usePayloadCapabilities } from "../lib/usePayloadCapabilities";
import { usePayloads } from "../lib/usePayloads";
import { useClientPager } from "../lib/useClientPager";
import { Pager } from "../components/Pager";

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
const HEADER_COLUMNS: { className: string; label: string }[] = [
  { className: "col-payload", label: "载荷" },
  { className: "col-agent", label: "Agent" },
  { className: "col-arch", label: "架构" },
  { className: "col-listener", label: "监听器" },
  { className: "col-size", label: "大小" },
  { className: "col-built", label: "构建时间" },
  { className: "col-actions", label: "操作" },
];

/** 构建任务轮询间隔，单位毫秒。编译通常要数十秒，2.5 秒足够及时又不刷屏。 */
const JOB_POLL_INTERVAL_MS = 2_500;

/** 页面内跟踪的构建任务：提交时的参数 + 最近一次轮询结果。 */
interface ActiveJob {
  /** teamserver 分配的任务 ID */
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

export function Payloads() {
  const { payloads, loading, refreshing, error, lastUpdated, refresh } = usePayloads();
  // 当前 teamserver 的构建能力：Windows 主机上 Phantom 不可构建
  const capabilities = usePayloadCapabilities();
  // 构建弹窗需要监听器列表：只读，不在这里做写操作
  const { listeners } = useListeners();
  const toast = useToast();

  // 当前格式筛选
  const [filter, setFilter] = useState<FormatFilter>("all");
  // 新建弹窗开关
  const [buildOpen, setBuildOpen] = useState(false);
  // 导入弹窗开关（在外部 Linux 构建机编译的 Phantom 产物）
  const [importOpen, setImportOpen] = useState(false);
  // 导入请求进行中：禁用弹窗提交与关闭
  const [importing, setImporting] = useState(false);
  // 导出构建脚本弹窗开关
  const [exportOpen, setExportOpen] = useState(false);
  // 导出构建脚本进行中：禁用弹窗提交与关闭
  const [exporting, setExporting] = useState(false);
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

  // 轮询构建任务：pending/running 每 2.5 秒查一次，done/error 立即停表
  useEffect(() => {
    if (job === null) return;
    const current = job.status?.status;
    if (current === "done" || current === "error") return;

    const jobId = job.id;
    let cancelled = false;
    let settled = false;
    let timer: ReturnType<typeof setInterval> | undefined;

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
          toast(`${AGENT_LABELS[job.agent]} 载荷构建完成`, "success");
          void refresh();
        } else if (next.status === "error") {
          settled = true;
          if (timer !== undefined) clearInterval(timer);
          toast(`构建失败：${next.error ?? "未知原因"}`, "error");
        }
      } catch (err) {
        if (cancelled || settled) return;
        // 轮询失败不终止任务：网络抖动后下一轮会继续
        setJob((previous) =>
          previous !== null && previous.id === jobId
            ? { ...previous, pollError: payloadErrorMessage(err) }
            : previous,
        );
      }
    };

    void tick();
    timer = setInterval(() => void tick(), JOB_POLL_INTERVAL_MS);

    return () => {
      cancelled = true;
      if (timer !== undefined) clearInterval(timer);
    };
    // job.status.status 变化时重建定时器：done/error 会命中顶部 guard 直接退出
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

  /** 导入外部构建的 Phantom ELF：成功后刷新列表，失败保留弹窗。 */
  const handleImport = async (input: {
    listener: string;
    name: string;
    artifactBase64: string;
  }) => {
    if (importing) return;
    setImporting(true);
    try {
      const result = await importPayload({
        listener: input.listener,
        name: input.name,
        artifact_base64: input.artifactBase64,
      });
      setImportOpen(false);
      toast(
        `已导入 ${result.name}（${formatBytes(result.size_bytes)}）`,
        "success",
      );
      await refresh();
    } catch (err) {
      // 弹窗保持打开：用户可以直接改文件名或路径后重试
      toast(payloadErrorMessage(err), "error");
    } finally {
      setImporting(false);
    }
  };

  /**
   * 导出 Phantom 构建脚本：服务端按监听器生成文本，Rust 侧落盘到下载目录。
   *
   * 脚本含初始化密钥，所以不在前端拼接或展示全文，只提示最终绝对路径；
   * 落盘失败或服务端拒绝时保留弹窗，用户可换监听器后重试。
   */
  const handleExportScript = async (listener: string) => {
    if (exporting) return;
    setExporting(true);
    try {
      const script = await getPhantomBuildScript(listener);
      if (!script.includes("cargo build --release -p phantom")) {
        throw new Error("服务端返回的内容不是 Phantom 构建脚本");
      }
      const saved = await saveBuildScript(buildScriptFilename(listener), script);
      setExportOpen(false);
      toast(`构建脚本已保存到 ${saved}`, "success");
    } catch (err) {
      toast(payloadErrorMessage(err), "error");
    } finally {
      setExporting(false);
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
  const jobStatus = job === null ? null : job.status?.status ?? "pending";
  const jobLabel = jobStatus === null ? null : jobStatusLabel(jobStatus);
  const jobElapsedSeconds =
    job === null ? 0 : Math.max(0, Math.floor((clock - job.submittedAt) / 1_000));

  return (
    <section className="panel payload-panel" aria-label="载荷管理">
      {/* 面板头：标题 + 格式页签 + 新建按钮 */}
      <div className="panel-head">
        <div className="panel-title-group">
          <span className="panel-title">
            <IconDownload className="i-14" /> 载荷管理
          </span>
          <div className="segmented" role="tablist" aria-label="按输出格式筛选">
            {FORMAT_TABS.map((tab) => (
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
          <span className="payload-sync">最后同步 {formatClock(lastUpdated)}</span>
          <button
            type="button"
            className="btn btn-soft"
            onClick={() => setExportOpen(true)}
            disabled={listeners.length === 0}
            title={listeners.length === 0 ? "请先创建监听器" : undefined}
          >
            导出构建脚本
          </button>
          <button
            type="button"
            className="btn btn-soft"
            onClick={() => setImportOpen(true)}
            disabled={listeners.length === 0}
            title={listeners.length === 0 ? "请先创建监听器" : undefined}
          >
            导入载荷
          </button>
          <button type="button" className="btn btn-primary" onClick={() => setBuildOpen(true)}>
            新建载荷
          </button>
        </div>
      </div>

      {/* 刷新失败但仍有旧数据：顶部提示，表格继续展示上次成功结果 */}
      {showAlert ? (
        <div className="payload-alert" role="alert">
          <IconWarning className="i-14" />
          <span>刷新失败，显示上次成功数据：{error}</span>
        </div>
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
              <button
                type="button"
                className="row-action is-primary"
                disabled={downloadingId !== null}
                onClick={() => void handleJobDownload()}
              >
                {downloadingId !== null ? "下载中…" : "下载产物"}
              </button>
            ) : null}
            <button type="button" className="row-action" onClick={() => setJob(null)}>
              关闭
            </button>
          </div>
        </div>
      ) : null}

      {/* 表格区：空态与表格互斥显示（复用首页 .table-wrap.is-empty 规则） */}
      <div className={isEmpty ? "table-wrap is-empty" : "table-wrap"}>
        <table className="session-table payload-table">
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
          </tbody>
        </table>

        {/* 空态：加载中 / 加载失败 / 无载荷 / 筛选无结果 */}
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
            {errorOnly ? "无法加载载荷" : loading ? "正在加载载荷…" : "没有匹配的载荷"}
          </h3>
          <p>
            {errorOnly
              ? error
              : loading
                ? "正在从 teamserver 读取构建记录。"
                : filter === "all"
                  ? "teamserver 当前没有构建成功的载荷，点击「新建载荷」开始构建。"
                  : "切换筛选条件查看其他格式的载荷。"}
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

      {/* 面板脚：汇总数 + 最后同步 */}
      <footer className="panel-foot">
        <span>
          {loading
            ? "正在读取载荷…"
            : `显示 ${visible.length} 个载荷 · 共 ${payloads.length} 个`}
        </span>
        <div className="foot-meta">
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

      {exportOpen ? (
        <ExportBuildScriptDialog
          listeners={listeners}
          exporting={exporting}
          onClose={() => {
            if (!exporting) setExportOpen(false);
          }}
          onSubmit={(listener) => void handleExportScript(listener)}
        />
      ) : null}

      {importOpen ? (
        <ImportPayloadDialog
          listeners={listeners}
          importing={importing}
          onClose={() => {
            if (!importing) setImportOpen(false);
          }}
          onSubmit={(input) => void handleImport(input)}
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