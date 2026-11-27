// 概览页浮层集合：批量结束 / 批量卸载 / 远程目标新建·编辑·删除。
// 从 index.tsx 抽出来只为控制单文件行数；入参全部由页面透传，指令与文案仍归各弹窗组件。
import type { SessionRecord } from "../../../lib/sessionTypes";
import type { BatchDeleteMode } from "../../../lib/batchAgentActions";
import { BatchSessionDialog } from "../../../components/BatchSessionDialog";
import { BatchUninstallDialog } from "../../../components/BatchUninstallDialog";
import { OverviewRemoteDialogs } from "./OverviewRemoteDialogs";
import type { useBatchRuns } from "./useBatchRuns";
import type { RemoteTargetActions } from "./useRemoteTargetActions";

export interface OverviewDialogsProps {
  /** 两条批量流程的状态机 */
  batch: ReturnType<typeof useBatchRuns>;
  /** 当前选中的 Agent 行 */
  pickedRows: SessionRecord[];
  /** 选中行里在线 / 休眠的数量，只影响文案与默认模式 */
  pickedActive: number;
  pickedSleep: number;
  /** 批量结束的默认模式 */
  defaultMode: BatchDeleteMode;
  /** 可卸载行及其跳过数 */
  pickedUninstallable: SessionRecord[];
  pickedUninstallSkipped: number;
  /** 远程目标的表单 / 删除状态机 */
  remoteActions: RemoteTargetActions;
}

export function OverviewDialogs({
  batch,
  pickedRows,
  pickedActive,
  pickedSleep,
  defaultMode,
  pickedUninstallable,
  pickedUninstallSkipped,
  remoteActions,
}: OverviewDialogsProps) {
  return (
    <>
      {/* 批量结束：只在打开时挂载，模式默认值随选区在线情况变化 */}
      {batch.batchOpen ? (
        <BatchSessionDialog
          selectedCount={pickedRows.length}
          activeCount={pickedActive}
          sleepCount={pickedSleep}
          defaultMode={defaultMode}
          running={batch.batchRunning}
          progress={batch.batchProgress}
          onClose={() => batch.setBatchOpen(false)}
          onConfirm={(mode) => void batch.runBatch(mode)}
        />
      ) : null}

      {/* 批量卸载：按家族分派，休眠项在弹窗内标为跳过 */}
      {batch.batchUninstallOpen ? (
        <BatchUninstallDialog
          selectedCount={pickedRows.length}
          readyCount={pickedUninstallable.length}
          skippedCount={pickedUninstallSkipped}
          families={Array.from(new Set(pickedUninstallable.map((row) => row.agent)))}
          running={batch.batchUninstallRunning}
          progress={batch.batchUninstallProgress}
          onClose={() => batch.setBatchUninstallOpen(false)}
          onConfirm={(mode) => void batch.runBatchUninstall(mode)}
        />
      ) : null}

      {/* 远程目标的新建 / 编辑 / 删除 */}
      <OverviewRemoteDialogs
        form={remoteActions.form}
        deleteTarget={remoteActions.deleteTarget}
        deleting={remoteActions.deleting}
        defaultProtocol={remoteActions.form?.mode === "create" ? remoteActions.form.protocol : "ssh"}
        onCloseForm={() => remoteActions.setForm(null)}
        onSubmit={remoteActions.handleSubmit}
        onCancelDelete={remoteActions.cancelDelete}
        onConfirmDelete={() => void remoteActions.handleConfirmDelete()}
      />
    </>
  );
}
