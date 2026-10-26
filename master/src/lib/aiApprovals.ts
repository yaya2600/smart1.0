// AI 审批面板的 Tauri 命令封装与纯函数。
//
// 所有决策都走 Rust 侧 `ai_approvals_*` 命令，审批库继续执行过期、
// 操作员绑定、高危目标确认与拒绝原因校验。前端只负责把人的输入送过去，
// 不复制、也不放宽任何安全规则。
import { tauriInvoke } from "./apiClient.ts";
import type {
  ApprovalDecisionResult,
  ApprovalErrorInfo,
  ApprovalListResult,
  ApprovalShowResult,
} from "./aiApprovalTypes";

/** 面板一次拉取的最大条数：在审批库 500 条上限内，分页在本地完成。 */
export const APPROVAL_FETCH_LIMIT = 500;

/** 审批状态 → 中文文案。未知状态原样返回，便于排障。 */
export function approvalStatusLabel(status: string): string {
  switch (status) {
    case "pending":
      return "待批准";
    case "approved":
      return "已批准";
    case "denied":
      return "已拒绝";
    case "expired":
      return "已过期";
    case "used":
      return "已使用";
    case "unknown":
      return "结果未知";
    case "executing":
      return "执行中";
    default:
      return status || "未知";
  }
}

/** 风险级别 → 中文文案。 */
export function approvalRiskLabel(risk: string): string {
  switch (risk) {
    case "read":
      return "只读";
    case "confirm":
      return "需确认";
    case "danger":
      return "高危";
    default:
      return risk || "未知";
  }
}

/** 只有待批准记录允许人工决策；已批准/执行中/终态都不能再点。 */
export function isDecidable(status: string): boolean {
  return status === "pending";
}

/** 高危操作必须让操作员手动输入完整 target，UI 才允许提交批准。 */
export function requiresExactTarget(risk: string): boolean {
  return risk === "danger";
}

/**
 * 计算审批剩余时间文案。
 * @param expiresUnix 过期时间（Unix 秒）
 * @param nowUnix 当前时间（Unix 秒），测试可注入
 */
export function approvalRemaining(expiresUnix: number, nowUnix: number): string {
  const remaining = Math.floor(expiresUnix - nowUnix);
  if (remaining <= 0) return "已过期";
  const minutes = Math.floor(remaining / 60);
  const seconds = remaining % 60;
  return minutes > 0 ? `剩 ${minutes} 分 ${seconds} 秒` : `剩 ${seconds} 秒`;
}

/** 把任意 Tauri 拒绝值解析成 `{code,message}`；解析失败时保留原始文本。 */
export function approvalErrorInfo(error: unknown): ApprovalErrorInfo {
  const value = error instanceof Error ? error.message : error;
  if (typeof value === "string") {
    try {
      const parsed = JSON.parse(value) as { code?: unknown; message?: unknown };
      if (parsed && typeof parsed === "object") {
        const code = typeof parsed.code === "string" ? parsed.code : "UNKNOWN";
        const message =
          typeof parsed.message === "string" && parsed.message.trim()
            ? parsed.message
            : value;
        return { code, message };
      }
    } catch {
      // 非 JSON（例如 Tauri runtime 缺失）按普通错误展示
    }
    return { code: "UNKNOWN", message: value };
  }
  if (value && typeof value === "object") {
    const record = value as { code?: unknown; message?: unknown };
    const code = typeof record.code === "string" ? record.code : "UNKNOWN";
    const message = typeof record.message === "string" ? record.message : "审批操作失败";
    return { code, message };
  }
  return { code: "UNKNOWN", message: "审批操作失败" };
}

/** 列表：默认读取最近 500 条，交给页面按状态筛选和分页。 */
export async function listApprovals(
  store?: string,
  limit: number = APPROVAL_FETCH_LIMIT,
): Promise<ApprovalListResult> {
  return tauriInvoke<ApprovalListResult>("ai_approvals_list", { store, limit });
}

/** 详情：按审批主键读取单条记录。 */
export async function showApproval(approvalId: string, store?: string): Promise<ApprovalShowResult> {
  return tauriInvoke<ApprovalShowResult>("ai_approvals_show", { store, approvalId });
}

/** 批准参数。 */
export interface ApproveApprovalInput {
  /** 审批主键。 */
  approvalId: string;
  /** 可选审批库路径；省略则使用 RC_AI_APPROVAL_STORE/默认目录。 */
  store?: string;
  /** 操作员；省略则读取 RC_AI_OPERATOR 或系统用户名。 */
  operator?: string;
  /** 高危操作必须与 target 完全一致。 */
  confirm?: string;
  /** 批准后的有效期（秒），默认 120，上限 600。 */
  ttlSecs?: number;
  /** 可选备注。 */
  reason?: string;
}

/** 批准并取得一次性 token。 */
export async function approveApproval(
  input: ApproveApprovalInput,
): Promise<ApprovalDecisionResult> {
  return tauriInvoke<ApprovalDecisionResult>("ai_approvals_approve", {
    store: input.store,
    approvalId: input.approvalId,
    operator: input.operator,
    confirm: input.confirm,
    ttlSecs: input.ttlSecs,
    reason: input.reason,
  });
}

/** 拒绝参数。 */
export interface DenyApprovalInput {
  /** 审批主键。 */
  approvalId: string;
  /** 拒绝原因，必填。 */
  reason: string;
  /** 可选审批库路径。 */
  store?: string;
  /** 操作员；省略则读取环境变量。 */
  operator?: string;
}

/** 拒绝审批。 */
export async function denyApproval(input: DenyApprovalInput): Promise<ApprovalDecisionResult> {
  return tauriInvoke<ApprovalDecisionResult>("ai_approvals_deny", {
    store: input.store,
    approvalId: input.approvalId,
    operator: input.operator,
    reason: input.reason,
  });
}