// 统一列表里远程目标的写操作：连接、新建 / 编辑保存、删除。
// 从 index.tsx 抽出来，一是页面只做编排，二是三类写操作共用同一套 Toast 与错误分色口径。
// 只调 remoteApi / useRemoteTargets 暴露的方法，不出现 fetch / XHR / WebSocket。
import { useRef, useState } from "react";
import type { RemoteTarget } from "../../../lib/remoteApi";
import { remoteApi } from "../../../lib/remoteApi";
import type { TargetFormSubmit } from "../../remote/TargetForm";
import { remoteErrorText, type RemoteTargetsApi } from "../../remote/useRemoteTargets";
import type { RemoteFormState } from "./OverviewRemoteDialogs";

/** 后端 RDP 错误码统一前缀（如 RDP_CONNECT_FAILED）；命中时按「告警」而不是「故障」上色。 */
const RDP_ERROR_PREFIX = "RDP_";

/** Toast 输出口：只暴露页面传入的 toast 函数，色值语义由调用方决定。 */
export type ShowToast = (message: string, tone: "success" | "warn" | "error") => void;

export interface RemoteTargetActions {
  /** 当前表单状态：新建 / 编辑 / 关闭 */
  form: RemoteFormState;
  setForm: (next: RemoteFormState) => void;
  /** 待删除目标 */
  deleteTarget: RemoteTarget | null;
  setDeleteTarget: (next: RemoteTarget | null) => void;
  /** 删除请求进行中 */
  deleting: boolean;
  /** 正在发起连接的目标 id；行内按钮用它禁用连点 */
  connectingId: number | null;
  /** 就地连接：成功后把新会话 id 交给回调挂进会话坞 */
  handleConnect: (target: RemoteTarget, onOpened: (sessionId: number) => void) => Promise<void>;
  /** 新建 + 编辑共用保存入口 */
  handleSubmit: (submit: TargetFormSubmit) => Promise<void>;
  /** 二次确认后的删除 */
  handleConfirmDelete: () => Promise<void>;
  /** 取消删除（删除进行中无效） */
  cancelDelete: () => void;
}

/**
 * 远程目标写操作集合。
 * @param api useRemoteTargets 的返回值（目标列表 + 写方法）
 * @param showToast 全局 Toast 出口
 * @param onEdit 连接前发现缺凭据时，把目标交给编辑弹窗；不传则只提示
 */
export function useRemoteTargetActions(
  api: RemoteTargetsApi,
  showToast: ShowToast,
  onEdit?: (target: RemoteTarget) => void,
): RemoteTargetActions {
  const [form, setForm] = useState<RemoteFormState>(null);
  const [deleteTarget, setDeleteTarget] = useState<RemoteTarget | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [connectingId, setConnectingId] = useState<number | null>(null);
  // 连接锁：setState 异步，仅靠 disabled 拦不住第二次点击，用同步 ref 做真锁
  const connectingRef = useRef(false);

  /** 就地连接：拿到会话 id 后交给调用方挂进会话坞，不跳路由。 */
  const handleConnect = async (target: RemoteTarget, onOpened: (sessionId: number) => void) => {
    if (connectingRef.current) return;
    // 先校验再发请求：没有落库凭据时后端只会回 INVALID_ARGS，用户看不懂；
    // 这里挡在入口，直接告诉他去编辑里补口令，并顺手打开编辑弹窗。
    if (target.credentialRef === null) {
      showToast("该会话还没有保存凭据，请先在编辑里填写口令", "warn");
      onEdit?.(target);
      return;
    }
    connectingRef.current = true;
    setConnectingId(target.id);
    try {
      const sessionId = await remoteApi.open(target.id);
      onOpened(sessionId);
      showToast("已发起连接", "success");
    } catch (cause) {
      // 后端错误原文直接交给用户；RDP_* 多为远端协商问题，用黄色告警区分
      const message = remoteErrorText(cause);
      showToast(message, message.includes(RDP_ERROR_PREFIX) ? "warn" : "error");
    } finally {
      connectingRef.current = false;
      setConnectingId(null);
    }
  };

  /** 新建 + 编辑共用的保存入口；错误在这里统一弹 Toast，并继续抛给表单保留弹窗。 */
  const handleSubmit = async ({ draft, secret }: TargetFormSubmit) => {
    if (form === null) return;
    const editingId = form.mode === "edit" ? form.target.id : null;
    try {
      const id = editingId ?? (await api.createTarget(draft, secret ?? undefined));
      if (editingId !== null) await api.updateTarget(id, draft);
      if (editingId === null) {
        showToast("已新建会话", "success");
      } else if (secret === null) {
        showToast("已保存修改", "success");
      } else {
        // 资料已落库：凭据失败只提示一次，不回滚资料，也允许关闭表单
        let credentialOk = true;
        await api.saveCredential(id, secret).catch((cause) => {
          credentialOk = false;
          showToast(`资料已保存，但凭据更新失败：${remoteErrorText(cause)}`, "error");
        });
        if (credentialOk) showToast("已保存修改并更新凭据", "success");
      }
      setForm(null);
    } catch (cause) {
      showToast(`保存失败：${remoteErrorText(cause)}`, "error");
      throw cause;
    }
  };

  /** 二次确认后删除；成功后关掉确认框。 */
  const handleConfirmDelete = async () => {
    if (deleteTarget === null) return;
    setDeleting(true);
    try {
      await api.removeTarget(deleteTarget.id);
      setDeleteTarget(null);
      showToast("已删除远程目标", "success");
    } catch (cause) {
      showToast(`删除失败：${remoteErrorText(cause)}`, "error");
    } finally {
      setDeleting(false);
    }
  };

  const cancelDelete = () => {
    // 删除请求在途时不允许关框，避免用户误以为已取消
    if (!deleting) setDeleteTarget(null);
  };

  return {
    form,
    setForm,
    deleteTarget,
    setDeleteTarget,
    deleting,
    connectingId,
    handleConnect,
    handleSubmit,
    handleConfirmDelete,
    cancelDelete,
  };
}
