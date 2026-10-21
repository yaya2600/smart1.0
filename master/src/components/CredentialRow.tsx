// 凭证表格单行：字段全部来自 teamserver `/api/v1/credentials`。
// 与首页会话行共用 .session-row 的 44px 行高、悬停与窄屏卡片规则。
import {
  credentialCapturedAgo,
  credentialCapturedAt,
  credentialOperator,
  credentialPattern,
  credentialSecretKind,
  credentialSourceDetail,
  credentialSourceLabel,
} from "../lib/credentialFormat";
import type { ApiCredentialSummary } from "../lib/credentialTypes";

/** 单行入参。 */
export interface CredentialRowProps {
  /** teamserver 返回的凭证记录 */
  credential: ApiCredentialSummary;
  /** 打开详情弹窗 */
  onOpen: (credential: ApiCredentialSummary) => void;
}

/** 凭证表格单行。 */
export function CredentialRow({ credential, onOpen }: CredentialRowProps) {
  return (
    <tr
      className="session-row credential-row"
      tabIndex={0}
      onClick={() => onOpen(credential)}
      onKeyDown={(event) => {
        // 键盘用户按 Enter / 空格打开详情，与鼠标点击等价。
        if (event.key === "Enter" || event.key === " ") {
          event.preventDefault();
          onOpen(credential);
        }
      }}
    >
      <td className="col-name" data-label="凭证主体">
        <div className="cell-primary" title={credential.name}>
          {credential.name}
        </div>
        <div className="cell-secondary">
          {credentialSecretKind(credential)} · {credential.command_line ? "命令捕获" : "外部导入"}
        </div>
      </td>
      <td className="col-source" data-label="来源">
        <div className="cell-primary">{credentialSourceLabel(credential.agent_id)}</div>
        <div className="cell-secondary" title={credentialSourceDetail(credential)}>
          {credentialSourceDetail(credential)}
        </div>
      </td>
      <td className="col-captured" data-label="捕获时间">
        <div className="cell-primary">{credentialCapturedAt(credential)}</div>
        <div className="cell-secondary">{credentialCapturedAgo(credential)}</div>
      </td>
      <td className="col-operator" data-label="操作员">
        <div className="cell-primary" title={credentialOperator(credential)}>
          {credentialOperator(credential)}
        </div>
        <div className="cell-secondary">捕获者</div>
      </td>
      <td className="col-pattern" data-label="命中规则">
        <span className="rule-pill">{credentialPattern(credential)}</span>
      </td>
      <td className="col-actions" data-label="操作">
        <div className="row-actions">
          <button
            type="button"
            className="row-action is-primary"
            onClick={(event) => {
              // 阻止冒泡，避免行点击与按钮点击各触发一次。
              event.stopPropagation();
              onOpen(credential);
            }}
          >
            查看
          </button>
        </div>
      </td>
    </tr>
  );
}