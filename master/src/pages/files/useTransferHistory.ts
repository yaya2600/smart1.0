//! 传输历史的读写与分页：localStorage 落盘、客户端分页、清空提示。
//!
//! 为什么从编排 hook 里拆出：历史是纯本地数据，与远端 socket 无关；
//! 单独成 hook 后，编排层只负责「什么时候追加一条」，不必关心存储细节。

import { useCallback, useEffect, useState } from "react";

import type { TransferRecord } from "../../lib/fileTransfer.ts";
import { useClientPager } from "../../lib/useClientPager.ts";
import { useToast } from "../../components/ui/toast.tsx";
import {
  appendTransferRecord,
  clearTransferHistory,
  loadTransferHistory,
  saveTransferHistory,
} from "./transferHistory.ts";

/** 传输历史区块对外暴露的状态与动作。 */
export interface FileTransferHistoryState {
  /** 历史记录，新记录在最前。 */
  records: TransferRecord[];
  /** 是否仍在读取本地历史。 */
  loading: boolean;
  /** 客户端分页状态。 */
  pager: ReturnType<typeof useClientPager<TransferRecord>>;
  /** 清空历史并提示条数。 */
  clear: () => void;
}

/** 历史 hook 的返回值：状态给视图，追加动作给编排层。 */
export interface TransferHistoryHandle {
  /** 视图渲染用的只读状态。 */
  state: FileTransferHistoryState;
  /** 追加一条历史并同步写回 localStorage。 */
  pushRecord: (record: TransferRecord) => void;
}

/** 传输历史 hook：挂载时读入一次，之后由编排层追加。 */
export function useTransferHistory(): TransferHistoryHandle {
  const toast = useToast();
  const [records, setRecords] = useState<TransferRecord[]>([]);
  const [loading, setLoading] = useState(true);

  // 历史是本地数据，挂载时一次读入；损坏由解析层吞掉。
  useEffect(() => {
    setRecords(loadTransferHistory());
    setLoading(false);
  }, []);

  /** 追加一条历史并写回 localStorage。 */
  const pushRecord = useCallback((record: TransferRecord) => {
    setRecords((current) => {
      const next = appendTransferRecord(current, record);
      saveTransferHistory(next);
      return next;
    });
  }, []);

  const pager = useClientPager(records);

  /** 清空历史；条数在清空前取，用于提示。 */
  const clear = useCallback(() => {
    const removed = records.length;
    clearTransferHistory();
    setRecords([]);
    toast(`已清空 ${removed} 条传输历史`, "success");
  }, [records.length, toast]);

  return {
    state: { records, loading, pager, clear },
    pushRecord,
  };
}
