// SFTP 面板状态机：目录导航、选中、增删改与 256 KiB 分块读写。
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

/** 字节 → 标准 base64；分块避免 fromCharCode 参数过多爆栈。 */
function base64FromBytes(bytes: Uint8Array): string {
  let binary = "";
  for (let start = 0; start < bytes.length; start += 8192) {
    binary += String.fromCharCode(...bytes.subarray(start, start + 8192));
  }
  return btoa(binary);
}

/** 标准 base64 → 字节。 */
function bytesFromBase64(data: string): Uint8Array {
  const binary = atob(data);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i);
  return bytes;
}

/** 错误对象 → 一句中文；Tauri 抛出的通常是字符串。 */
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
  const [entries, setEntries] = useState<SftpEntry[]>([]);
  const [loading, setLoading] = useState(false);
  const [selectedPath, setSelectedPath] = useState<string | null>(null);
  const [progress, setProgress] = useState<TransferProgress | null>(null);
  /** 请求序号：旧目录的迟到响应不能覆盖新目录列表。 */
  const requestSeq = useRef(0);

  const fail = useCallback((cause: unknown) => toast(sftpErrorText(cause), "error"), [toast]);

  /** 列目录并替换当前视图；target 省略时刷新当前目录。 */
  const refresh = useCallback(
    async (target?: string) => {
      const dest = target ?? path;
      const seq = requestSeq.current + 1;
      requestSeq.current = seq;
      setLoading(true);
      try {
        const list = await sftpApi.list(sessionId, dest);
        if (seq !== requestSeq.current) return;
        // 目录优先，同类按名称排序：远端返回顺序不保证稳定。
        const sorted = [...list].sort((left, right) => {
          if (left.isDir !== right.isDir) return left.isDir ? -1 : 1;
          return left.name.localeCompare(right.name);
        });
        setPath(dest);
        setEntries(sorted);
        setSelectedPath(null);
      } catch (cause) {
        if (seq === requestSeq.current) fail(cause);
      } finally {
        if (seq === requestSeq.current) setLoading(false);
      }
    },
    [fail, path, sessionId],
  );

  /** 双击目录进入；双击文件只选中，不触发下载。 */
  const enter = useCallback(
    (entry: SftpEntry) => {
      if (entry.isDir) void refresh(joinPath(path, entry.name));
      else setSelectedPath(entry.path);
    },
    [path, refresh],
  );

  const goUp = useCallback(() => void refresh(parentPath(path)), [path, refresh]);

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
        fail(cause);
        return "新建失败，请查看右下角提示";
      }
    },
    [fail, path, refresh, sessionId, toast],
  );

  const removeEntry = useCallback(
    async (entry: SftpEntry) => {
      try {
        await sftpApi.remove(sessionId, entry.path, entry.isDir);
        toast(`已删除：${entry.name}`, "info");
        await refresh(path);
        return null;
      } catch (cause) {
        fail(cause);
        return "删除失败，请查看右下角提示";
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
        fail(cause);
        return "重命名失败，请查看右下角提示";
      }
    },
    [fail, path, refresh, sessionId, toast],
  );

  /** 分块读全文（最多 4 MiB）；二进制与超大文件直接拒绝，不做半截预览。 */
  const readText = useCallback(
    async (entry: SftpEntry): Promise<ReadResult> => {
      if (entry.size > MAX_EDIT_BYTES) {
        toast("文件超过 4 MiB，本轮不支持在线编辑", "warn");
        return { ok: false, reason: "文件超过 4 MiB，本轮不支持在线编辑" };
      }
      const total = entry.size;
      const parts: Uint8Array[] = [];
      let done = 0;
      setProgress({ done: 0, total });
      try {
        while (done < total) {
          const len = Math.min(TRANSFER_CHUNK_BYTES, total - done);
          const chunk = bytesFromBase64(await sftpApi.read(sessionId, entry.path, done, len));
          // 远端文件在读取途中被截断时服务端可能回空块：立即中止，避免 while 死循环。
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
        const merged = new Uint8Array(total);
        let cursor = 0;
        for (const part of parts) {
          merged.set(part, cursor);
          cursor += part.length;
        }
        return { ok: true, text: new TextDecoder("utf-8").decode(merged) };
      } catch (cause) {
        fail(cause);
        return { ok: false, reason: "读取失败，请查看右下角提示" };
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
        // 空文件也要发一次 truncate，否则远端旧内容会留在后面。
        if (total === 0) {
          await sftpApi.write(sessionId, target, 0, "", true);
        }
        while (done < total) {
          const chunk = bytes.subarray(done, Math.min(done + TRANSFER_CHUNK_BYTES, total));
          await sftpApi.write(sessionId, target, done, base64FromBytes(chunk), done === 0);
          done += chunk.length;
          setProgress({ done, total });
        }
        toast("已保存到远端", "info");
        await refresh(path);
        return null;
      } catch (cause) {
        fail(cause);
        return "保存失败，请查看右下角提示";
      } finally {
        setProgress(null);
      }
    },
    [fail, path, refresh, sessionId, toast],
  );

  return {
    path,
    entries,
    loading,
    selectedPath,
    progress,
    refresh,
    enter,
    goUp,
    select,
    createDir,
    removeEntry,
    renameEntry,
    readText,
    writeText,
  };
}
