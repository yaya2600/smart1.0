// 运行日志面板：列出 exe 同级 logs/ 下的 tracing 日志文件，按字节偏移增量跟随。
// 本面板由 pages/Logs.tsx 薄壳切换显示；切走页签即卸载，轮询与缓冲随之中止。
//
// 数据只走 Tauri command（logs_list / logs_tail），页面里没有 fetch / XHR / WebSocket。
// 读取模型：
// - 每 2 秒从上次 offset 拉增量，不整文件重读；
// - 跨块的半行留在 pending，下一块拼接后再入缓冲；
// - 文件被 20 份环形覆盖截断（reset = true）时清屏并从 0 重读；
// - 缓冲上限 5000 行，丢头保尾；用户上滚时暂停自动跟随。
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Input } from "../../components/ui/input";
import { Button } from "../../components/ui/button";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "../../components/ui/select";
import { IconSearch } from "../../components/icons";
import { useToast } from "../../components/ui/toast";
import { logsList, logsTail } from "../../lib/commands";
import { formatClock } from "../../lib/listenerFormat";
import { LogStream } from "./LogStream";
import {
  FILE_REFRESH_MS,
  LEVEL_TABS,
  MAX_BUFFER_LINES,
  MAX_DRAIN_ROUNDS,
  NEAR_BOTTOM_PX,
  POLL_INTERVAL_MS,
  errorText,
} from "./logsView";
import {
  filterLines,
  formatBytes,
  lineLevel,
  splitChunk,
  trimToLimit,
  type LevelFilter,
  type LogFileEntry,
  type LogRow,
  type LogTailResult,
} from "../../lib/logsApi";

export function LogPanel() {
  // 日志文件列表；目录不存在时后端返回空数组
  const [files, setFiles] = useState<LogFileEntry[]>([]);
  // 当前跟随的文件名；空串表示尚未选中
  const [fileName, setFileName] = useState("");
  // 已入缓冲的完整行
  const [lines, setLines] = useState<string[]>([]);
  // 当前文件字节大小（后端读取时刻）
  const [fileSize, setFileSize] = useState(0);
  // 关键词过滤
  const [query, setQuery] = useState("");
  // 级别过滤
  const [level, setLevel] = useState<LevelFilter>("ALL");
  // 手动暂停增量读取
  const [paused, setPaused] = useState(false);
  // 是否跟随到底部；用户上滚后置 false
  const [autoFollow, setAutoFollow] = useState(true);
  // 列表读取失败文案
  const [listError, setListError] = useState<string | null>(null);
  // 增量读取失败文案
  const [tailError, setTailError] = useState<string | null>(null);
  // 最近一次成功读取的时间戳
  const [lastRefresh, setLastRefresh] = useState<number | null>(null);
  // 日志流滚动容器
  const streamRef = useRef<HTMLPreElement>(null);
  // 已读字节偏移；用 ref 避免轮询闭包拿到旧值
  const offsetRef = useRef(0);
  // 尚未以换行结束的半行
  const pendingRef = useRef("");
  // 当前文件名镜像：等待异步结果时用于判断是否已切文件
  const fileNameRef = useRef("");
  // 防止同一文件并发轮询
  const inFlightRef = useRef(false);
  // 全局 Toast：成功绿 / 注意黄 / 失败红
  const toast = useToast();

  // 文件名镜像提前同步，防止切换文件后旧请求的返回覆盖新文件。
  useEffect(() => {
    fileNameRef.current = fileName;
  }, [fileName]);


  // 日志页 → AI 上下文：选中的日志文件变化时上报文件名，供右侧面板标注来源。
  // 形状照 ContextChips 接收端：{ kind: "log", label }。
  useEffect(() => {
    if (!fileName) return;
    window.dispatchEvent(
      new CustomEvent("smartlink:ai-context", { detail: { kind: "log", label: fileName } }),
    );
  }, [fileName]);

  // 切换文件（或首次选中）时清空缓冲，从文件头重新跟随。
  useEffect(() => {
    offsetRef.current = 0;
    pendingRef.current = "";
    setLines([]);
    setFileSize(0);
    setLastRefresh(null);
    setTailError(null);
    setAutoFollow(true);
  }, [fileName]);

  // 文件列表：首屏拉一次，之后每 10 秒刷新；当前文件被环形覆盖删除时自动切到最新文件。
  useEffect(() => {
    let cancelled = false;
    const load = async () => {
      try {
        const list = await logsList<LogFileEntry[]>();
        if (cancelled) return;
        setFiles(list);
        setListError(null);
        setFileName((previous) => {
          if (previous && list.some((entry) => entry.name === previous)) return previous;
          return list[0]?.name ?? "";
        });
      } catch (error) {
        if (!cancelled) setListError(errorText(error));
      }
    };
    void load();
    const timer = window.setInterval(() => void load(), FILE_REFRESH_MS);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, []);

  // 拉一轮增量；reset 时清屏重读，truncated 时最多再追 MAX_DRAIN_ROUNDS 轮。
  const readOnce = useCallback(async () => {
    if (!fileName || inFlightRef.current) return;
    inFlightRef.current = true;
    // 本轮累计的新增行，最后一次性入 state，避免多次重渲染。
    const incoming: string[] = [];
    try {
      let rounds = 0;
      // 本轮看到的文件大小；初值 0，只由本轮返回值覆盖，避免旧 state 参与判断。
      let latestSize = 0;
      while (rounds < MAX_DRAIN_ROUNDS) {
        rounds += 1;
        const result = await logsTail<LogTailResult>(fileName, offsetRef.current);
        // 等待期间用户切了文件：丢弃本次结果。
        if (fileNameRef.current !== fileName) return;
        latestSize = result.size;
        if (result.reset) {
          // 环形覆盖回卷：旧偏移越界，清屏后从 0 重读。
          offsetRef.current = 0;
          pendingRef.current = "";
          incoming.length = 0;
          setLines([]);
          continue;
        }
        const chunk = splitChunk(result.text, pendingRef.current);
        pendingRef.current = chunk.pending;
        if (chunk.lines.length > 0) incoming.push(...chunk.lines);
        offsetRef.current = result.nextOffset;
        if (!result.truncated) break;
      }
      if (incoming.length > 0) {
        setLines((previous) => trimToLimit([...previous, ...incoming], MAX_BUFFER_LINES));
      }
      setFileSize(latestSize);
      setLastRefresh(Date.now());
      setTailError(null);
    } catch (error) {
      if (fileNameRef.current === fileName) setTailError(errorText(error));
    } finally {
      inFlightRef.current = false;
    }
  }, [fileName]);

  // 轮询：文件选中且未暂停时立即拉一轮，随后按固定间隔增量读取。
  useEffect(() => {
    if (!fileName || paused) return;
    void readOnce();
    const timer = window.setInterval(() => void readOnce(), POLL_INTERVAL_MS);
    return () => window.clearInterval(timer);
  }, [fileName, paused, readOnce]);

  // 过滤后的行；级别与关键词都为空时就是整个缓冲。
  const viewLines = useMemo(() => filterLines(lines, { query, level }), [lines, query, level]);

  // 预计算每行的级别，渲染时不再重复跑正则。
  const viewRows = useMemo<LogRow[]>(
    () => viewLines.map((line) => ({ line, level: lineLevel(line) })),
    [viewLines],
  );

  // 页签计数：按完整缓冲统计，不随后续过滤变化。
  const levelCounts = useMemo(() => {
    const counts: Record<LevelFilter, number> = {
      ALL: lines.length,
      INFO: 0,
      WARN: 0,
      ERROR: 0,
      DEBUG: 0,
      TRACE: 0,
      OTHER: 0,
    };
    for (const line of lines) {
      counts[lineLevel(line)] += 1;
    }
    return counts;
  }, [lines]);

  // 跟随模式下，新行入缓冲后把滚动条压到底部。
  useEffect(() => {
    if (!autoFollow) return;
    const element = streamRef.current;
    if (element) element.scrollTop = element.scrollHeight;
  }, [autoFollow, lines]);

  /** 滚动事件：离底部超过阈值就暂停跟随，滚回底部自动恢复。 */
  const handleScroll = () => {
    const element = streamRef.current;
    if (!element) return;
    const distance = element.scrollHeight - element.scrollTop - element.clientHeight;
    setAutoFollow(distance <= NEAR_BOTTOM_PX);
  };

  /** 手动跳回底部并恢复跟随。 */
  const jumpToLatest = () => {
    setAutoFollow(true);
    const element = streamRef.current;
    if (element) element.scrollTop = element.scrollHeight;
  };

  /** 清屏只清显示缓冲，不动偏移；后续轮询继续从当前位置追加。 */
  const handleClear = () => {
    setLines([]);
    toast("已清空当前显示", "success");
  };

  /** 暂停/继续增量读取。 */
  const togglePaused = () => {
    setPaused(!paused);
    toast(!paused ? "已暂停日志刷新" : "已继续日志刷新", "success");
  };

  return (
    <div className="logs-panel-body" aria-label="日志文件">
      {/* 面板头：标题 + 级别页签 + 文件选择 + 搜索 + 暂停 / 清屏 */}
      <div className="panel-head">
        <div className="panel-title-group">
          <span className="panel-title">
            日志文件
          </span>
          <div className="segmented" role="tablist" aria-label="按日志级别筛选">
            {LEVEL_TABS.map((tab) => (
              <button
                key={tab.key}
                className={level === tab.key ? "seg is-active" : "seg"}
                role="tab"
                aria-selected={level === tab.key}
                onClick={() => setLevel(tab.key)}
              >
                {tab.label}
                <span className="seg-count">{levelCounts[tab.key]}</span>
              </button>
            ))}
          </div>
        </div>
        <div className="panel-actions">
          <Select value={fileName || undefined} onValueChange={setFileName}>
            <SelectTrigger className="h-8 w-[210px] text-[11.5px]" aria-label="选择日志文件">
              <SelectValue placeholder="暂无日志文件" />
            </SelectTrigger>
            <SelectContent>
              {files.map((entry) => (
                <SelectItem key={entry.name} value={entry.name}>
                  {entry.name}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
          <div className="search-box is-compact">
            <IconSearch className="i-14" />
            <Input
              type="search"
              placeholder="搜索日志内容"
              aria-label="搜索日志内容"
              autoComplete="off"
              value={query}
              onChange={(event) => setQuery(event.target.value)}
            />
          </div>
          <Button variant="soft" type="button" onClick={togglePaused}>
            {paused ? "继续刷新" : "暂停刷新"}
          </Button>
          <Button variant="ghost" type="button" onClick={handleClear}>
            清屏
          </Button>
        </div>
      </div>

      {/* 读取失败：保留已有缓冲，只显示一条可读错误 */}
      {(tailError ?? listError) ? (
        <div className="logs-alert" role="alert">
          <span>读取失败：{tailError ?? listError}</span>
        </div>
      ) : null}

      {/* 流视图：空态 / 等宽滚动区 / 跳到最新浮层都在子组件里 */}
      <LogStream
        rows={viewRows}
        fileCount={files.length}
        autoFollow={autoFollow}
        streamRef={streamRef}
        onScroll={handleScroll}
        onJumpLatest={jumpToLatest}
      />

      {/* 面板脚：显示行数 / 缓冲占用 / 文件大小 / 最后刷新 */}
      <footer className="panel-foot">
        <span>
          显示 {viewRows.length} 行 · 缓冲 {lines.length}/{MAX_BUFFER_LINES} 行
        </span>
        <div className="foot-meta">
          <span className="logs-foot-file" title={fileName || "未选择文件"}>
            {fileName ? `${fileName} · ${formatBytes(fileSize)}` : "未选择文件"}
          </span>
          <span className="foot-sep" aria-hidden="true" />
          <span>最后刷新 {formatClock(lastRefresh)}</span>
          <span className="foot-sep" aria-hidden="true" />
          <span>{paused ? "已暂停" : `每 ${POLL_INTERVAL_MS / 1000} 秒增量读取`}</span>
        </div>
      </footer>
    </div>
  );
}
