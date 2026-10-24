// 脚本仓库页：本机脚本管理 + 下发到真实 Windows agent 执行。
//
// 数据边界（重要）：
// - 脚本正文保存在本机 localStorage，页面必须明确标注「不同步到 teamserver」；
// - 执行走真实链路 taskAgent → teamserver → agent，输出按游标轮询；
// - 报错集中在输出区中央浮层展示，不挤在按钮后面。
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  IconCheck,
  IconClose,
  IconCode,
  IconInbox,
  IconSearch,
  IconTerminal,
  IconWarning,
} from "../components/icons";
import { useToast } from "../components/ui/toast";
import { fetchAgentOutput, taskAgent } from "../lib/agentApi";
import type { AgentOutputEntry } from "../lib/agentTypes";
import { parseHttpError } from "../lib/apiError";
import { withTimeout } from "../lib/apiClient";
import { mergeOutputEntries, nextCursor } from "../lib/outputCursor";
import {
  buildExecutionCommand,
  createScript,
  executionCommandError,
  isWindowsSession,
  loadScripts,
  saveScripts,
  SCRIPT_CHANGED_EVENT,
  type ScriptDraft,
  type ScriptLanguage,
  type ScriptRecord,
} from "../lib/scriptLibrary";
import { formatDateTime } from "../lib/timeFormat";
import { useSessions } from "../lib/useSessions";

/** 输出轮询间隔，单位毫秒。与交互终端保持一致，命令通常几秒内回。 */
const POLL_INTERVAL_MS = 1_500;

/** 单次请求超时，单位毫秒。与 Rust 侧 10 秒上限对齐。 */
const REQUEST_TIMEOUT_MS = 10_000;

/** 语言展示名：只影响界面文案，不参与命令拼装。 */
const LANGUAGE_LABEL: Record<ScriptLanguage, string> = {
  powershell: "PowerShell",
  cmd: "CMD",
};

/** 新建草稿的初始值；每次新建都返回新对象，避免复用引用。 */
function emptyDraft(): ScriptDraft {
  return { name: "", description: "", language: "powershell", content: "" };
}

/** 记录 → 编辑器草稿。 */
function draftFromRecord(record: ScriptRecord): ScriptDraft {
  return {
    name: record.name,
    description: record.description,
    language: record.language,
    content: record.content,
  };
}

/**
 * 一条输出条目的展示形态。
 *
 * 规则与交互终端一致：ERROR 红、EXIT 绿、纯命令回显蓝，
 * 非零退出码在正文前加标记。
 */
function entryLine(entry: AgentOutputEntry): { className: string; text: string } {
  const body = entry.output.trimEnd();
  const type = entry.response_type.toUpperCase();
  let className = "term-line";
  if (type.includes("ERROR")) {
    className = "term-line is-error";
  } else if (type.includes("EXIT")) {
    className = "term-line is-exit";
  } else if (entry.command_line && !body) {
    className = "term-line is-command";
  }
  let text = body;
  if (!text) {
    text = entry.command_line ? `› ${entry.command_line}` : "";
  } else if (entry.exit_code !== null && entry.exit_code !== 0) {
    text = `[exit ${entry.exit_code}] ${text}`;
  }
  return { className, text };
}

/** 脚本仓库页。 */
export function Scripts() {
  const toast = useToast();
  // 会话列表：执行目标只能从真实 agent 里选
  const { sessions, error: sessionsError } = useSessions();

  // 本机脚本库；首次渲染直接读 localStorage，避免闪一下空态
  const [scripts, setScripts] = useState<ScriptRecord[]>(() => loadScripts());
  // 当前编辑的记录 id；null 表示未选中已有记录
  const [selectedId, setSelectedId] = useState<string | null>(null);
  // 是否处于「新建脚本」模式
  const [creating, setCreating] = useState(false);
  // 编辑器内容
  const [draft, setDraft] = useState<ScriptDraft>(emptyDraft);
  // 是否存在未保存修改
  const [dirty, setDirty] = useState(false);
  // 表单级校验错误
  const [formError, setFormError] = useState<string | null>(null);
  // 搜索关键字：匹配名称与说明
  const [query, setQuery] = useState("");
  // 待删除脚本；null 表示确认弹窗关闭
  const [deleteTarget, setDeleteTarget] = useState<ScriptRecord | null>(null);

  // 执行目标 agent
  const [agentId, setAgentId] = useState("");
  // 用户是否手动选过目标：选过之后不再自动改
  const [agentTouched, setAgentTouched] = useState(false);
  // 下发请求是否在飞
  const [running, setRunning] = useState(false);
  // 输出条目
  const [outputs, setOutputs] = useState<AgentOutputEntry[]>([]);
  // 最近一次错误原文
  const [runError, setRunError] = useState<string | null>(null);
  // 错误浮层是否被手动关闭
  const [runErrorDismissed, setRunErrorDismissed] = useState(false);

  // 轮询游标：ref 保存，避免每轮重建定时器
  const cursorRef = useRef<number | undefined>(undefined);
  // 防重入：上一轮请求未回时不并发再发
  const pollingRef = useRef(false);
  // 组件卸载标记
  const disposedRef = useRef(false);
  // 当前生效的 agent：切换目标后丢弃旧请求的迟到响应
  const activeAgentRef = useRef(agentId);
  // 输出滚动容器
  const outputRef = useRef<HTMLDivElement>(null);
  // 首次进入是否已自动选中第一条脚本
  const initializedRef = useRef(false);

  /** 把一条已有记录载入编辑器。 */
  const applyRecord = useCallback((record: ScriptRecord) => {
    setSelectedId(record.id);
    setCreating(false);
    setDraft(draftFromRecord(record));
    setDirty(false);
    setFormError(null);
  }, []);

  // 本机脚本库变化：同窗口事件 + 多窗口 storage 事件都刷新列表
  useEffect(() => {
    const sync = () => setScripts(loadScripts());
    window.addEventListener(SCRIPT_CHANGED_EVENT, sync);
    window.addEventListener("storage", sync);
    return () => {
      window.removeEventListener(SCRIPT_CHANGED_EVENT, sync);
      window.removeEventListener("storage", sync);
    };
  }, []);

  // 首次进入自动选中第一条，减少一次点击；只执行一次，不覆盖后续选择
  useEffect(() => {
    if (initializedRef.current) return;
    initializedRef.current = true;
    if (scripts.length > 0) {
      applyRecord(scripts[0]);
    }
  }, [applyRecord, scripts]);

  // 目标候选项：优先 Windows 会话，Linux 会话保留但不允许执行
  useEffect(() => {
    if (agentTouched) return;
    if (sessions.length === 0) {
      if (agentId) setAgentId("");
      return;
    }
    if (agentId && sessions.some((session) => session.id === agentId)) return;
    const preferred = sessions.find(isWindowsSession) ?? sessions[0];
    setAgentId(preferred.id);
  }, [agentId, agentTouched, sessions]);

  // 切换目标：游标与旧输出都作废，避免把上一个 agent 的结果画到新目标下
  useEffect(() => {
    activeAgentRef.current = agentId;
    disposedRef.current = false;
    cursorRef.current = undefined;
    setOutputs([]);
    setRunError(null);
    setRunErrorDismissed(false);
    return () => {
      disposedRef.current = true;
    };
  }, [agentId]);

  // 拉取一轮增量输出
  const pollOnce = useCallback(async () => {
    if (!agentId || pollingRef.current || disposedRef.current) return;
    pollingRef.current = true;
    try {
      const page = await withTimeout(
        fetchAgentOutput(agentId, cursorRef.current),
        REQUEST_TIMEOUT_MS,
      );
      // 组件已卸载或目标已切走：这批数据属于旧 agent，直接丢弃
      if (disposedRef.current || activeAgentRef.current !== agentId) return;
      cursorRef.current = nextCursor(cursorRef.current, page.entries);
      setOutputs((previous) => mergeOutputEntries(previous, page.entries));
      setRunError(null);
    } catch (err) {
      if (disposedRef.current || activeAgentRef.current !== agentId) return;
      // 轮询失败不中断定时器：agent 可能正掉线，下轮继续尝试
      setRunError(err instanceof Error ? err.message : String(err));
    } finally {
      pollingRef.current = false;
    }
  }, [agentId]);

  // 自动轮询 + 页面可见性联动
  useEffect(() => {
    if (!agentId) return;
    let timer: ReturnType<typeof setInterval> | undefined;

    const startPolling = () => {
      if (timer !== undefined) return;
      timer = setInterval(() => {
        void pollOnce();
      }, POLL_INTERVAL_MS);
    };
    const stopPolling = () => {
      if (timer === undefined) return;
      clearInterval(timer);
      timer = undefined;
    };
    const onVisibilityChange = () => {
      if (document.visibilityState === "visible") {
        void pollOnce();
        startPolling();
      } else {
        stopPolling();
      }
    };

    void pollOnce();
    startPolling();
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () => {
      stopPolling();
      document.removeEventListener("visibilitychange", onVisibilityChange);
    };
  }, [agentId, pollOnce]);

  // 新输出到达时贴底，但不打断用户向上翻看
  useEffect(() => {
    const node = outputRef.current;
    if (!node) return;
    const atBottom = node.scrollHeight - node.scrollTop - node.clientHeight < 40;
    if (atBottom) node.scrollTop = node.scrollHeight;
  }, [outputs]);

  // 错误内容变化时重新展开浮层，避免新错误被旧关闭状态吞掉
  useEffect(() => {
    setRunErrorDismissed(false);
  }, [runError]);

  // 错误结构化展示：状态码与业务错误码分开，原文只作为兜底
  const errorView = useMemo(() => {
    if (!runError) return null;
    const detail = parseHttpError(runError);
    return {
      status: detail.status === null ? null : `HTTP ${detail.status}`,
      code: detail.code,
      message: detail.message,
    };
  }, [runError]);

  /** 当前编辑的记录对应的已保存版本；新建模式为 null。 */
  const currentRecord = useMemo(
    () => scripts.find((record) => record.id === selectedId) ?? null,
    [scripts, selectedId],
  );

  // 左侧列表：按名称/说明过滤
  const visible = useMemo(() => {
    const keyword = query.trim().toLowerCase();
    if (!keyword) return scripts;
    return scripts.filter((record) =>
      `${record.name}\n${record.description}`.toLowerCase().includes(keyword),
    );
  }, [query, scripts]);

  // 当前目标会话与可执行性
  const selectedSession = useMemo(
    () => sessions.find((session) => session.id === agentId) ?? null,
    [agentId, sessions],
  );
  const windowsTarget = selectedSession !== null && isWindowsSession(selectedSession);
  // 执行条件：有真实 Windows 目标、有正文、没有正在下发的请求
  const canRun = windowsTarget && !running && draft.content.trim() !== "";
  // 保存条件：有改动、名称与正文非空
  const canSave = dirty && draft.name.trim() !== "" && draft.content.trim() !== "";
  const editorOpen = creating || selectedId !== null;

  /** 修改草稿任一字段：统一置脏并清除上一次校验错误。 */
  const updateDraft = (patch: Partial<ScriptDraft>) => {
    setDraft((previous) => ({ ...previous, ...patch }));
    setDirty(true);
    setFormError(null);
  };

  /** 新建：清空编辑器并进入新建模式。 */
  const startCreate = () => {
    setCreating(true);
    setSelectedId(null);
    setDraft(emptyDraft());
    setDirty(false);
    setFormError(null);
  };

  /** 保存：新建走 createScript，编辑保留 id 与创建时间。 */
  const handleSave = () => {
    const name = draft.name.trim();
    if (!name) {
      setFormError("请填写脚本名称");
      return;
    }
    if (!draft.content.trim()) {
      setFormError("脚本正文不能为空");
      return;
    }
    const now = new Date();
    let next: ScriptRecord[];
    let savedId: string;
    if (currentRecord) {
      savedId = currentRecord.id;
      next = scripts.map((record) =>
        record.id === currentRecord.id
          ? {
              ...record,
              name,
              description: draft.description.trim(),
              language: draft.language,
              content: draft.content.replace(/\r\n/g, "\n"),
              updatedAt: now.toISOString(),
            }
          : record,
      );
    } else {
      const record = createScript({ ...draft, name }, now);
      savedId = record.id;
      next = [record, ...scripts];
    }
    if (!saveScripts(next)) {
      toast("保存失败：本机存储不可用或空间不足", "error");
      return;
    }
    setScripts(next);
    setSelectedId(savedId);
    setCreating(false);
    setDirty(false);
    setFormError(null);
    toast(currentRecord ? "脚本已更新（仍只保存在本机）" : "脚本已保存到本机", "success");
  };

  /** 删除确认：写入失败时保留弹窗，让用户看到失败原因。 */
  const handleDelete = () => {
    if (!deleteTarget) return;
    const next = scripts.filter((record) => record.id !== deleteTarget.id);
    if (!saveScripts(next)) {
      toast("删除失败：本机存储不可用", "error");
      return;
    }
    setScripts(next);
    if (selectedId === deleteTarget.id) {
      setSelectedId(null);
      setCreating(false);
      setDraft(emptyDraft());
      setDirty(false);
      setFormError(null);
    }
    setDeleteTarget(null);
    toast("脚本已从本机删除", "success");
  };

  /** 下发当前编辑器内容（含未保存修改）到选中 agent。 */
  const runScript = async () => {
    if (!selectedSession) {
      setRunError("请先选择一个在线会话");
      return;
    }
    if (!isWindowsSession(selectedSession)) {
      setRunError("该会话是 Linux agent，当前脚本通过 cmd.exe 执行，无法下发到 Phantom");
      return;
    }
    if (!draft.content.trim()) {
      setRunError("脚本正文为空，没有可执行的命令");
      return;
    }
    const command = buildExecutionCommand({ language: draft.language, content: draft.content });
    // 先拦命令行长度：超限时 agent 侧会截断，必须在下发前说明
    const limitError = executionCommandError(command);
    if (limitError) {
      setRunError(limitError);
      return;
    }
    setRunning(true);
    setRunError(null);
    setRunErrorDismissed(false);
    try {
      await withTimeout(taskAgent(selectedSession.id, command), REQUEST_TIMEOUT_MS);
      // 立即拉一次，让回显尽快出现（不等下一个 1.5 秒周期）
      await pollOnce();
      toast(`已下发到 ${selectedSession.host}`, "success");
    } catch (err) {
      setRunError(err instanceof Error ? err.message : String(err));
    } finally {
      setRunning(false);
    }
  };

  /** 复制当前输出视野；不包含被清掉的历史。 */
  const copyOutput = async () => {
    const text = outputs
      .map((entry) => entryLine(entry).text)
      .filter(Boolean)
      .join("\n");
    if (!text) return;
    try {
      await navigator.clipboard.writeText(text);
      toast("输出已复制", "success");
    } catch {
      toast("复制失败：浏览器拒绝访问剪贴板", "error");
    }
  };

  return (
    <section className="panel scripts-panel" aria-label="脚本仓库">
      <div className="panel-head">
        <div className="panel-title-group">
          <span className="panel-title">
            <IconCode className="i-16" />
            脚本仓库
          </span>
          <span className="term-badge is-warn">仅保存在本机，不同步到 teamserver</span>
          {sessionsError ? (
            <span className="term-badge is-warn" title={sessionsError}>
              会话同步失败
            </span>
          ) : null}
        </div>
        <div className="panel-actions">
          <div className="search-box is-compact">
            <IconSearch className="i-14" />
            <input
              type="search"
              placeholder="搜索脚本名称或说明"
              aria-label="搜索脚本"
              autoComplete="off"
              value={query}
              onChange={(event) => setQuery(event.target.value)}
            />
          </div>
          <button type="button" className="btn btn-primary" onClick={startCreate}>
            新建脚本
          </button>
        </div>
      </div>

      <div className="scripts-body">
        {/* 左栏：本机脚本列表 */}
        <aside className="scripts-list" aria-label="脚本列表">
          <div className="scripts-list-scroll">
            {visible.length === 0 ? (
              <div className="scripts-list-empty">
                <IconInbox className="i-20" />
                <strong>{scripts.length === 0 ? "还没有脚本" : "没有匹配的脚本"}</strong>
                <p>
                  {scripts.length === 0
                    ? "点击右上角「新建脚本」开始，内容只写入本机。"
                    : "换一个关键字，或清空搜索框。"}
                </p>
              </div>
            ) : (
              visible.map((record) => (
                <button
                  key={record.id}
                  type="button"
                  className={
                    !creating && record.id === selectedId ? "scripts-item is-active" : "scripts-item"
                  }
                  onClick={() => applyRecord(record)}
                >
                  <span className="scripts-item-name" title={record.name}>
                    {record.name}
                  </span>
                  <span className="scripts-item-meta">
                    {LANGUAGE_LABEL[record.language]} · {formatDateTime(record.updatedAt)}
                  </span>
                  {record.description ? (
                    <span className="scripts-item-desc">{record.description}</span>
                  ) : null}
                </button>
              ))
            )}
          </div>
        </aside>

        {/* 右栏：编辑器 + 执行区 */}
        <div className="scripts-editor">
          {!editorOpen ? (
            <div className="scripts-placeholder">
              <div className="empty">
                <div className="empty-icon">
                  <IconCode className="i-20" />
                </div>
                <h3>选择左侧脚本或新建一条</h3>
                <p>脚本正文只保存在本机浏览器存储中，不会同步到 teamserver。</p>
                <button type="button" className="btn btn-soft" onClick={startCreate}>
                  新建脚本
                </button>
              </div>
            </div>
          ) : (
            <>
              <div className="scripts-fields">
                <div className="scripts-field-row">
                  <div className="field">
                    <label htmlFor="scriptName">
                      脚本名称<span className="req">必填</span>
                    </label>
                    <input
                      id="scriptName"
                      value={draft.name}
                      placeholder="例如：主机信息采集"
                      autoComplete="off"
                      onChange={(event) => updateDraft({ name: event.target.value })}
                    />
                  </div>
                  <div className="field">
                    <label htmlFor="scriptLanguage">语言</label>
                    <select
                      id="scriptLanguage"
                      className="scripts-select"
                      value={draft.language}
                      onChange={(event) =>
                        updateDraft({ language: event.target.value as ScriptLanguage })
                      }
                    >
                      <option value="powershell">PowerShell</option>
                      <option value="cmd">CMD</option>
                    </select>
                  </div>
                </div>
                <div className="field">
                  <label htmlFor="scriptDescription">说明</label>
                  <input
                    id="scriptDescription"
                    value={draft.description}
                    placeholder="一句话说明用途，可留空"
                    autoComplete="off"
                    onChange={(event) => updateDraft({ description: event.target.value })}
                  />
                </div>
                <div className="field">
                  <label htmlFor="scriptContent">
                    正文<span className="req">必填</span>
                  </label>
                  <textarea
                    id="scriptContent"
                    className="scripts-content"
                    spellCheck={false}
                    placeholder={"# 在这里编写脚本\nGet-Process | Select-Object -First 5"}
                    value={draft.content}
                    onChange={(event) => updateDraft({ content: event.target.value })}
                  />
                  <p className="scripts-note">
                    PowerShell 会用 -EncodedCommand 下发；CMD 会按行用 &amp; 连接。
                    单条命令行上限 8000 字符，超限会在下发前拦截。
                  </p>
                </div>
              </div>

              <div className="scripts-exec">
                <div className="scripts-exec-bar">
                  <label className="term-agent-picker">
                    <span className="term-agent-label">目标</span>
                    <select
                      className="term-select"
                      value={agentId}
                      onChange={(event) => {
                        setAgentTouched(true);
                        setAgentId(event.target.value);
                      }}
                      disabled={sessions.length === 0}
                    >
                      {sessions.length === 0 ? <option value="">无可用会话</option> : null}
                      {sessions.map((session) => (
                        <option
                          key={session.id}
                          value={session.id}
                          disabled={!isWindowsSession(session)}
                        >
                          {session.host} · {session.agent}
                          {isWindowsSession(session) ? "" : "（Linux，不可执行）"}
                        </option>
                      ))}
                    </select>
                  </label>
                  <button
                    type="button"
                    className="btn btn-primary"
                    disabled={!canRun}
                    onClick={() => void runScript()}
                  >
                    {running ? "下发中…" : "执行脚本"}
                  </button>
                  <button
                    type="button"
                    className="btn btn-ghost"
                    disabled={outputs.length === 0}
                    onClick={() => void copyOutput()}
                  >
                    复制输出
                  </button>
                  <button
                    type="button"
                    className="btn btn-ghost"
                    disabled={outputs.length === 0 && !runError}
                    onClick={() => {
                      setOutputs([]);
                      setRunError(null);
                    }}
                  >
                    清屏
                  </button>
                  <span className="scripts-exec-hint">
                    {selectedSession && !windowsTarget
                      ? "当前目标是 Linux agent，脚本通过 cmd.exe 执行，无法下发"
                      : "执行使用编辑器当前内容（含未保存修改）"}
                  </span>
                </div>

                <div className="term-stage scripts-output">
                  <div className="term-body" ref={outputRef}>
                    {outputs.length === 0 ? (
                      <div className="empty">
                        <h3>暂无执行输出</h3>
                        <p>
                          {windowsTarget
                            ? "选择脚本后点击「执行脚本」，输出会按游标增量刷新。"
                            : "先连接一个 Windows 会话，再执行脚本。"}
                        </p>
                      </div>
                    ) : (
                      outputs.map((entry) => {
                        const line = entryLine(entry);
                        if (!line.text) return null;
                        return (
                          <div className={line.className} key={entry.id}>
                            <span className="term-time mono">{entry.received_at}</span>
                            <span className="term-text">{line.text}</span>
                          </div>
                        );
                      })
                    )}
                  </div>

                  {errorView && !runErrorDismissed ? (
                    <div className="term-error-pop" role="alert" aria-live="assertive">
                      <span className="term-error-icon">
                        <IconWarning className="i-16" />
                      </span>
                      <div className="term-error-copy">
                        <strong>脚本执行失败</strong>
                        {errorView.status || errorView.code ? (
                          <div className="term-error-meta">
                            {errorView.status ? (
                              <span className="term-error-status">{errorView.status}</span>
                            ) : null}
                            {errorView.code ? (
                              <span className="term-error-code">{errorView.code}</span>
                            ) : null}
                          </div>
                        ) : null}
                        <p>{errorView.message}</p>
                      </div>
                      <button
                        type="button"
                        className="term-error-close"
                        aria-label="关闭错误提示"
                        onClick={() => setRunErrorDismissed(true)}
                      >
                        <IconClose className="i-12" />
                      </button>
                    </div>
                  ) : null}
                </div>
              </div>

              <div className="scripts-editor-foot">
                {formError ? (
                  <span className="scripts-error" role="alert">
                    {formError}
                  </span>
                ) : dirty ? (
                  <span className="scripts-dirty">有未保存修改</span>
                ) : (
                  <span className="scripts-saved">
                    <IconCheck className="i-12" />
                    {currentRecord ? "已保存到本机" : "新脚本尚未保存"}
                  </span>
                )}
                <button
                  type="button"
                  className="btn btn-ghost"
                  disabled={!dirty}
                  onClick={() => {
                    if (currentRecord) {
                      applyRecord(currentRecord);
                    } else {
                      setDraft(emptyDraft());
                      setDirty(false);
                      setFormError(null);
                    }
                  }}
                >
                  放弃修改
                </button>
                {currentRecord ? (
                  <button
                    type="button"
                    className="btn btn-danger-soft"
                    onClick={() => setDeleteTarget(currentRecord)}
                  >
                    删除
                  </button>
                ) : null}
                <button
                  type="button"
                  className="btn btn-primary"
                  disabled={!canSave}
                  onClick={handleSave}
                >
                  保存到本机
                </button>
              </div>
            </>
          )}
        </div>
      </div>

      <footer className="panel-foot">
        <span>
          共 {scripts.length} 个脚本 · 显示 {visible.length} 个 · 内容保存在本机 localStorage
        </span>
        <span className="foot-meta">
          <span className="legend-item is-active">
            <i className="legend-dot" aria-hidden="true" />
            可下发 {sessions.filter(isWindowsSession).length}
          </span>
          <span className="legend-item is-sleep">
            <i className="legend-dot is-sleep" aria-hidden="true" />
            不可下发 {sessions.filter((session) => !isWindowsSession(session)).length}
          </span>
          <span className="foot-sep" aria-hidden="true" />
          <span>不同步到 teamserver</span>
        </span>
      </footer>

      {deleteTarget ? (
        <div
          className="overlay modal-overlay is-open"
          aria-hidden="false"
          onMouseDown={(event) => {
            if (event.target === event.currentTarget) setDeleteTarget(null);
          }}
        >
          <div className="dialog dialog-sm" role="dialog" aria-modal="true">
            <div className="dialog-head">
              <div className="dialog-heading">
                <span className="dialog-icon danger" aria-hidden="true">
                  <IconTerminal className="i-16" />
                </span>
                <div>
                  <h2>删除脚本</h2>
                  <p>只从本机删除，不影响 teamserver 与已下发的命令。</p>
                </div>
              </div>
            </div>
            <div className="kill-target">
              <span className="cell-secondary">脚本</span>
              <span className="mono">{deleteTarget.name}</span>
            </div>
            <p className="kill-warning">删除后无法恢复；如需保留，请先复制正文另存。</p>
            <div className="dialog-foot on-border">
              <button type="button" className="btn btn-ghost" onClick={() => setDeleteTarget(null)}>
                取消
              </button>
              <button type="button" className="btn btn-danger" onClick={handleDelete}>
                确认删除
              </button>
            </div>
          </div>
        </div>
      ) : null}
    </section>
  );
}