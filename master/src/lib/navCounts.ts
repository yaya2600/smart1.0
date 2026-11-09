// 侧栏导航徽章的纯数据合并逻辑。
//
// 单独成文件的原因：合并规则是确定性的纯函数，单测可以直接在 node 里运行，
// 不需要引入 React 或浏览器环境；hook 只负责把网络与本机数据喂进来。

/** 侧栏徽章消费的计数快照。 */
export interface NavCounts {
  /** 已构建载荷数；null 表示尚未成功获取 */
  payload: number | null;
  /** 凭据总数；null 表示尚未成功获取 */
  credential: number | null;
  /** 审计记录总数；null 表示尚未成功获取 */
  audit: number | null;
  /** 会话图谱徽章：teamserver 记录的 agent 总数 */
  graph: number;
  /** 本机脚本仓库条数 */
  scripts: number;
  /** AI 待审批 run 数；null 表示尚未成功获取，0 表示当前没有待审批 */
  aiPending: number | null;
}

/** 纯函数入参：便于在 node 里单测合并规则。 */
export interface NavCountSeed {
  /** 载荷条数；null 表示该接口未成功 */
  payloads: number | null;
  /** 凭据总数；null 表示该接口未成功 */
  credentials: number | null;
  /** 审计总数；null 表示该接口未成功 */
  audit: number | null;
  /** 健康检查返回的 agent 总数 */
  agentsTotal: number;
  /** 本机脚本条数 */
  scripts: number;
  /** AI 待审批 run 数；null 表示该接口未成功 */
  aiPending: number | null;
}

/**
 * 把各数据源合并成侧栏徽章快照。
 *
 * 显式保留 null：界面据此决定「不显示徽章」，
 * 而不是把「没拿到」伪装成真实的 0。
 *
 * @param seed 各数据源的当前值
 * @returns 侧栏消费的计数快照
 */
export function buildNavCounts(seed: NavCountSeed): NavCounts {
  return {
    payload: seed.payloads,
    credential: seed.credentials,
    audit: seed.audit,
    graph: seed.agentsTotal,
    scripts: seed.scripts,
    aiPending: seed.aiPending,
  };
}
