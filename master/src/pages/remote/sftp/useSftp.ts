// SFTP 面板状态机：目录导航（自动落到远端主目录）、选中、新建/重命名/批量删除与 256 KiB 分块读写。
// 页面铁律：只经 sftpApi（内部走 CMD + call）通信，不出现 fetch / XHR / WebSocket。
import { useCallback, useRef, useState } from "react";
import { useToast } from "../../../components/ui/toast";
import { sftpApi, type SftpEntry } from "../../../lib/sftpApi";

/** 单次传输分块（字节）：256 KiB 在往返次数与进度粒度之间取平衡。 */
export const TRANSFER_CHUNK_BYTES = 262144;

/** 在线编辑上限（字节）：超过就不把全文塞进 textarea，避免 WebView 卡死。 */
const MAX_EDIT_BYTES = 4 * 1024 * 1024;

/** 二进制嗅探窗口（字节）：前 8 KiB 出现 NUL 即按二进制处理。 */
const BINARY_SNIFF_BYTES = 8192;

/** 传输进度：done 已传字节，total 总字节；total 为 0 时按 100% 处理。 */
export interface TransferProgress {
  done: number;
  total: number;
}

/** 读取结果：成功给文本，失败给一句可展示的原因（Toast 已弹过）。 */
export type ReadResult = { ok: true; text: string } | { ok: false; reason: string };

/** 远端 POSIX 路径拼接：base 为 "/" 时不要产生双斜杠。 */
export function joinPath(base: string, name: string): string {
  if (base === "" || base === "/") return `/${name}`;
  return `${base.replace(/\/+$/, "")}/${name}`;
}

/** 上级目录；根目录的上级仍是根目录。 */
export function parentPath(path: string): string {
  if (path === "" || path === "/") return "/";
  const trimmed = path.replace(/\/+$/, "");
  const cut = trimmed.lastIndexOf("/");
  return cut <= 0 ? "/" : trimmed.slice(0, cut);
}

/** 错误对象 → 一句可读中文；Tauri 抛出的通常是字符串。 */
export function sftpErrorText(cause: unknown): string {
  if (typeof cause === "string") return cause;
  if (cause instanceof Error) return cause.message;
  return String(cause);
}

/** SFTP 面板控制器：由 `useSftp` 返回，供 Browser 与弹窗共用。 */
export type SftpController = ReturnType<typeof useSftp>;

/**
 * 绑定一条 SSH 会话的 SFTP 状态。
 * @param sessionId 后端会话 id；变化时调用方应重建组件（本 hook 不做会话切换）
 */
export function useSftp(sessionId: number) {
  const toast = useToast();
  const [path, setPath] = useState("/");
  const [homeDir, setHomeDir] = useState("/");
  const [entries, setEntries] = useState<SftpEntry[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [selectedPath, setSelectedPath] = useState<string | null>(null);
  const [progress, setProgress] = useState<TransferProgress | null>(null);
  /** 请求序号：旧目录的迟到响应不能覆盖新目录列表。 */
  const requestSeq = useRef(0);

  const fail = useCallback(
    (cause: unknown): string => {
      const text = sftpErrorText(cause);
      toast(text, "error");
      return text;
    },
    [toast],
  );

  /** 列目录并替换当前视图；target 省略时刷新当前目录。 */
  const refresh = useCallback(
    async (target?: string) => {
      const dest = (target ?? path).trim() || "/";
      const seq = requestSeq.current + 1;
      requestSeq.current = seq;
      setLoading(true);
      setError(null);
      try {
        const list = await sftpApi.list(sessionId, dest);
        if (seq !== requestSeq.current) return;
        const sorted = [...list].sort((left, right) => {
          if (left.isDir !== right.isDir) return left.isDir ? -1 : 1;
          return left.name.localeCompare(right.name);
        });
        setPath(dest);
        setEntries(sorted);
        setSelectedPath(null);
      } catch (cause) {
        if (seq === requestSeq.current) {
          const message = fail(cause);
          setError(message);
        }
      } finally {
        if (seq === requestSeq.current) setLoading(false);
      }
    },
    [fail, path, sessionId],
  );

  /** 首次打开 SFTP：解析远端用户主目录（如 `/home/kali`），避免默认落在无写权限的 `/`。 */
  const init = useCallback(async () => {
    setLoading(true);
    setError(null);
    let initial = "/";
    try {
      const resolved = await sftpApi.pwd(sessionId);
      if (resolved.trim().startsWith("/")) {
        initial = resolved.trim();
      }
    } catch {
      initial = "/";
    }
    setHomeDir(initial);
    await refresh(initial);
  }, [refresh, sessionId]);

  /** 双击目录进入；双击文件只选中。 */
  const enter = useCallback(
    (entry: SftpEntry) => {
      if (entry.isDir) void refresh(joinPath(path, entry.name));
      else setSelectedPath(entry.path);
    },
    [path, refresh],
  );

  const goUp = useCallback(() => void refresh(parentPath(path)), [path, refresh]);
  const goHome = useCallback(() => void refresh(homeDir), [homeDir, refresh]);
  const select = useCallback((entry: SftpEntry) => setSelectedPath(entry.path), []);

  const createDir = useCallback(
    async (name: string) => {
      const trimmed = name.trim();
      if (trimmed === "") return "目录名不能为空";
      if (trimmed.includes("/")) return "目录名不能包含斜杠";
      try {
        await sftpApi.mkdir(sessionId, joinPath(path, trimmed));
        toast(`已新建目录：${trimmed}`, "info");
        await refresh(path);
        return null;
      } catch (cause) {
        return fail(cause);
      }
    },
    [fail, path, refresh, sessionId, toast],
  );

  const createFile = useCallback(
    async (name: string) => {
      const trimmed = name.trim();
      if (trimmed === "") return "文件名不能为空";
      if (trimmed.includes("/")) return "文件名不能包含斜杠";
      try {
        await sftpApi.write(sessionId, joinPath(path, trimmed), 0, new Uint8Array(0), true);
        toast(`已新建文件：${trimmed}`, "info");
        await refresh(path);
        return null;
      } catch (cause) {
        return fail(cause);
      }
    },
    [fail, path, refresh, sessionId, toast],
  );

  const removeEntries = useCallback(
    async (targets: readonly SftpEntry[]) => {
      if (targets.length === 0) return null;
      try {
        for (const entry of targets) {
          await sftpApi.remove(sessionId, entry.path, entry.isDir);
        }
        toast(
          targets.length === 1 ? `已删除：${targets[0].name}` : `已删除 ${targets.length} 项`,
          "info",
        );
        await refresh(path);
        return null;
      } catch (cause) {
        return fail(cause);
      }
    },
    [fail, path, refresh, sessionId, toast],
  );

  const renameEntry = useCallback(
    async (entry: SftpEntry, nextName: string) => {
      const trimmed = nextName.trim();
      if (trimmed === "") return "名称不能为空";
      if (trimmed.includes("/")) return "名称不能包含斜杠";
      try {
        await sftpApi.rename(sessionId, entry.path, joinPath(parentPath(entry.path), trimmed));
        toast(`已重命名为：${trimmed}`, "info");
        await refresh(path);
        return null;
      } catch (cause) {
        return fail(cause);
      }
    },
    [fail, path, refresh, sessionId, toast],
  );

  /** 分块读全文（最多 4 MiB）；二进制与超大文件直接拒绝，不做半截预览。 */
  const readText = useCallback(
    async (entry: SftpEntry): Promise<ReadResult> => {
      if (entry.size > MAX_EDIT_BYTES) {
        const message = "超过 4 MiB 的文件暂不支持在线编辑，请右键下载后本地编辑";
        toast(message, "warn");
        return { ok: false, reason: message };
      }
      const total = entry.size;
      const parts: Uint8Array[] = [];
      let done = 0;
      setProgress({ done: 0, total });
      try {
        while (done < total) {
          const len = Math.min(TRANSFER_CHUNK_BYTES, total - done);
          const chunk = await sftpApi.read(sessionId, entry.path, done, len);
          if (chunk.length === 0) {
            toast("远端文件已变化，读取中止，请刷新后重试", "warn");
            return { ok: false, reason: "远端文件已变化，读取中止" };
          }
          if (done === 0) {
            const sniff = chunk.subarray(0, Math.min(BINARY_SNIFF_BYTES, chunk.length));
            if (sniff.includes(0)) {
              toast("二进制文件暂不支持在线编辑", "warn");
              return { ok: false, reason: "二进制文件暂不支持在线编辑" };
            }
          }
          parts.push(chunk);
          done += chunk.length;
          setProgress({ done, total });
        }
        const merged = new Uint8Array(done);
        let cursor = 0;
        for (const part of parts) {
          merged.set(part, cursor);
          cursor += part.length;
        }
        return { ok: true, text: new TextDecoder("utf-8").decode(merged) };
      } catch (cause) {
        return { ok: false, reason: fail(cause) };
      } finally {
        setProgress(null);
      }
    },
    [fail, sessionId, toast],
  );

  /** 分块写全文：首块 truncate=true 覆盖原文件，后续按偏移续写。 */
  const writeText = useCallback(
    async (target: string, text: string) => {
      const bytes = new TextEncoder().encode(text);
      const total = bytes.length;
      let done = 0;
      setProgress({ done: 0, total });
      try {
        if (total === 0) {
          await sftpApi.write(sessionId, target, 0, new Uint8Array(0), true);
        }
        while (done < total) {
          const chunk = bytes.subarray(done, Math.min(done + TRANSFER_CHUNK_BYTES, total));
          await sftpApi.write(sessionId, target, done, chunk, done === 0);
          done += chunk.length;
          setProgress({ done, total });
        }
        toast("已保存到远端", "info");
        await refresh(path);
        return null;
      } catch (cause) {
        return fail(cause);
      } finally {
        setProgress(null);
      }
    },
    [fail, path, refresh, sessionId, toast],
  );

  return {
    path,
    homeDir,
    entries,
    loading,
    error,
    selectedPath,
    progress,
    init,
    refresh,
    enter,
    goUp,
    goHome,
    select,
    createDir,
    createFile,
    removeEntries,
    renameEntry,
    readText,
    writeText,
  };
}
