// 远程目标列表的数据 hook：页面只从这里拿列表与写操作，不直接碰 invoke。
// 所有请求最终都走 lib/remoteApi.ts 暴露的 remoteApi；本文件不出现 fetch / XHR / WebSocket。

import { useCallback, useEffect, useRef, useState } from "react";
import {
  remoteApi,
  type RemoteTarget,
  type RemoteTargetDraft,
} from "../../lib/remoteApi";

/**
 * 把 Tauri invoke 的拒绝值转成可读文案。
 *
 * Tauri 命令失败时通常直接 reject 一个字符串；如果后端返回结构对象，
 * 这里只做「原样转文本」，不吞字段、不改写内容，方便页面把真实原因交给用户。
 */
export function remoteErrorText(error: unknown): string {
  if (typeof error === "string") return error;
  if (error instanceof Error) return error.message;
  try {
    return JSON.stringify(error);
  } catch {
    return "未知错误";
  }
}

/** 页面可用的数据与操作集合。 */
export interface RemoteTargetsApi {
  /** 当前库里的全部远程目标；协议过滤在页面层做。 */
  targets: RemoteTarget[];
  /** 首次加载或手动刷新进行中。 */
  loading: boolean;
  /** 最近一次读取失败的原因；成功后清空。 */
  error: string | null;
  /** 重新读库；失败会抛出原始错误并写入 error。 */
  reload: () => Promise<void>;
  /** 新建目标，返回新 ID。 */
  createTarget: (draft: RemoteTargetDraft, secret?: string) => Promise<number>;
  /** 更新目标元信息（不含凭据）。 */
  updateTarget: (id: number, draft: RemoteTargetDraft) => Promise<void>;
  /** 删除目标。 */
  removeTarget: (id: number) => Promise<void>;
  /** 写入 / 覆盖目标凭据。 */
  saveCredential: (id: number, secret: string) => Promise<void>;
}

/**
 * 远程目标取数与写操作。
 *
 * 写操作成功后统一重新读库而不是本地拼接：凭据状态、更新时间和最近使用时间
 * 都以后端为准，避免前端自己猜字段导致列表与库不一致。
 */
export function useRemoteTargets(): RemoteTargetsApi {
  const [targets, setTargets] = useState<RemoteTarget[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  // 请求序号：慢请求回来时如果已经有更新的请求，旧结果直接丢弃
  const requestSeq = useRef(0);

  const reload = useCallback(async () => {
    const seq = requestSeq.current + 1;
    requestSeq.current = seq;
    setLoading(true);
    try {
      const rows = await remoteApi.list();
      if (seq !== requestSeq.current) return;
      setTargets(rows);
      setError(null);
    } catch (cause) {
      if (seq !== requestSeq.current) return;
      setError(remoteErrorText(cause));
      throw cause;
    } finally {
      if (seq === requestSeq.current) setLoading(false);
    }
  }, []);

  // 首次挂载读一次；失败原因保留在 error 里由页面展示，不重复抛到控制台
  useEffect(() => {
    void reload().catch(() => undefined);
  }, [reload]);

  const createTarget = useCallback(
    async (draft: RemoteTargetDraft, secret?: string) => {
      const id = await remoteApi.create(draft, secret);
      // 刷新失败不否定「创建已成功」：只让 error 横幅提示列表暂未同步
      await reload().catch(() => undefined);
      return id;
    },
    [reload],
  );

  const updateTarget = useCallback(
    async (id: number, draft: RemoteTargetDraft) => {
      await remoteApi.update(id, draft);
      await reload().catch(() => undefined);
    },
    [reload],
  );

  const removeTarget = useCallback(
    async (id: number) => {
      await remoteApi.remove(id);
      await reload().catch(() => undefined);
    },
    [reload],
  );

  const saveCredential = useCallback(
    async (id: number, secret: string) => {
      await remoteApi.saveCredential(id, secret);
      await reload().catch(() => undefined);
    },
    [reload],
  );

  return { targets, loading, error, reload, createTarget, updateTarget, removeTarget, saveCredential };
}