//! 首次配置引导：没有任何可用供应商时，用三步卡替代一条红色错误横幅。
//!
//! 只讲要做什么，不在这里放表单——具体填写留在设置页，
//! 避免对话页和设置页各有一套配置入口，改完还得对账。

import { IconCheck, IconKey, IconSliders } from "../../../components/icons";
import { Button } from "../../../components/ui/button";

/** 三步说明；序号负责顺序，图标负责扫读时区分步骤内容。 */
const STEPS = [
  { icon: IconSliders, title: "选供应商", hint: "OpenAI / Anthropic / 兼容接口任选" },
  { icon: IconKey, title: "填 API Key", hint: "密钥只存在本机设置里" },
  { icon: IconCheck, title: "连通测试", hint: "点「测试」确认能拿到回复" },
] as const;

/** 引导卡入参。 */
export interface SetupGuideProps {
  /** 状态读取是否在途，决定「重试」按钮文案。 */
  statusLoading: boolean;
  /** 重新读取 AI 状态。 */
  onRefresh: () => void;
}

/** 打开设置页的模型页签。 */
// 走与顶栏齿轮相同的事件：App 负责跳路由，设置页负责选中页签。
export function openModelSettings() {
  window.dispatchEvent(new CustomEvent("smartlink:settings:open", { detail: { tab: "model" } }));
}

/** 三步引导卡。 */
export function SetupGuide(props: SetupGuideProps) {
  const { statusLoading, onRefresh } = props;

  return (
    // role=status 而非 alert：这是待办清单，不是运行失败。
    <div className="rounded-md border border-line bg-surface-2 px-3 py-2.5" role="status">
      <div className="flex flex-wrap items-center gap-2">
        <span className="shrink-0 rounded-full bg-accent-soft px-2 py-0.5 text-[10px] font-semibold leading-none text-primary">
          首次配置
        </span>
        <span className="min-w-0 flex-1 text-[12px] font-semibold text-text">还差三步就能开始对话</span>
        {/* 两个按钮都保持 soft + sm，提示区不出现第二个视觉主按钮。 */}
        <Button variant="soft" size="sm" type="button" onClick={onRefresh} disabled={statusLoading}>
          {statusLoading ? "重试中…" : "重试"}
        </Button>
        <Button variant="soft" size="sm" type="button" onClick={openModelSettings}>
          去设置
        </Button>
      </div>

      {/* 宽屏三列并排，窄屏自动落成三行；每步只给一句提示，长文案留给设置页。 */}
      <ol className="mt-2 grid gap-1.5 sm:grid-cols-3">
        {STEPS.map((step, index) => {
          const Icon = step.icon;
          return (
            <li
              className="flex items-start gap-2 rounded-sm border border-line bg-surface px-2 py-1.5"
              key={step.title}
            >
              <span className="mt-px flex size-4 shrink-0 items-center justify-center rounded-full bg-accent-soft text-[9.5px] font-semibold text-primary">
                {index + 1}
              </span>
              <span className="min-w-0">
                <span className="flex items-center gap-1 text-[11px] font-semibold text-text-2">
                  <Icon className="i-12 text-text-3" />
                  {step.title}
                </span>
                <span className="block text-[10.5px] leading-snug text-text-3">{step.hint}</span>
              </span>
            </li>
          );
        })}
      </ol>
    </div>
  );
}
