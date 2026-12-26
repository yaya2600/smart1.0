// 界面设置页签：只放真正落到 localStorage、下次启动会生效的项。
//
// 数据只走 lib/panel.ts 与 lib/theme.ts 的常量与 load/save：面板宽度、活动条高度、
// 全屏态与外观主题。这里不提供日志级别、屏幕流端口一类“看起来能调、实际要改
// 配置文件才生效”的开关，避免设置页变成第二个配置文件。
import { useState } from "react";
import { Button } from "../../components/ui/button";
import { Checkbox } from "../../components/ui/checkbox";
import { Input } from "../../components/ui/input";
import { RadioGroup, RadioGroupItem } from "../../components/ui/radio-group";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "../../components/ui/select";
import { useToast } from "../../components/ui/toast";
import {
  AI_PANEL_ACTIVITY_HEIGHT_COLLAPSED,
  AI_PANEL_ACTIVITY_HEIGHT_EXPANDED,
  AI_PANEL_DEFAULT_STATE,
  AI_PANEL_MAX_WIDTH,
  AI_PANEL_MIN_WIDTH,
  loadAiPanelState,
  saveAiPanelState,
  type AiPanelState,
} from "../../lib/panel";
import {
  applyTheme,
  isThemePreference,
  loadTheme,
  saveTheme,
  type ThemePreference,
} from "../../lib/theme";
import { cn } from "../../lib/utils";

/** 外观主题三档选项：值与 lib/theme 的三档偏好一一对应。 */
const THEME_OPTIONS: readonly { value: ThemePreference; label: string; hint: string }[] = [
  { value: "light", label: "浅色", hint: "明亮背景，适合日间使用" },
  { value: "dark", label: "深色", hint: "深色背景，适合暗光环境" },
  { value: "system", label: "跟随系统", hint: "随系统深浅色自动切换" },
];

/** 活动条两档高度的展示文案。 */
function activityHeightLabel(height: number): string {
  return height === AI_PANEL_ACTIVITY_HEIGHT_EXPANDED
    ? `展开（${AI_PANEL_ACTIVITY_HEIGHT_EXPANDED} px）`
    : `收起（${AI_PANEL_ACTIVITY_HEIGHT_COLLAPSED} px）`;
}

/** 界面设置页签。 */
export function InterfaceTab() {
  const toast = useToast();

  // 当前面板状态；保存函数会做区间夹取，回写返回值保证界面与落盘一致。
  const [panel, setPanel] = useState<AiPanelState>(loadAiPanelState);
  // 宽度输入框的文本态：允许用户先删空再输入，失焦时回落到已保存的宽度。
  const [widthText, setWidthText] = useState(String(panel.width));
  // 外观主题偏好：默认跟随系统；手动切换立即落盘并应用。
  const [theme, setTheme] = useState<ThemePreference>(loadTheme);

  /** 切换外观主题：持久化并立刻写 dataset，系统跟随由 installThemeSync 负责。 */
  const handleTheme = (value: string) => {
    if (!isThemePreference(value)) return;
    const saved = saveTheme(value);
    applyTheme(saved);
    setTheme(saved);
  };

  /** 宽度提交：非整数或越界交给 panel.ts 夹取，这里只拦明显非法值。 */
  const commitWidth = (raw: string) => {
    const parsed = Number(raw);
    if (!Number.isFinite(parsed)) {
      setWidthText(String(panel.width));
      return;
    }
    const next = saveAiPanelState({ width: parsed });
    setPanel(next);
    setWidthText(String(next.width));
  };

  /** 活动条高度只认两档，由 panel.ts 归一。 */
  const handleActivityHeight = (value: string) => {
    const next = saveAiPanelState({ activityHeight: Number(value) });
    setPanel(next);
  };

  /** 全屏态落到状态里：下次启动右侧 AI 面板直接铺满。 */
  const handleFullscreen = (value: boolean | "indeterminate") => {
    const next = saveAiPanelState({ fullscreen: value === true });
    setPanel(next);
  };

  /** 重置布局：回到首次启动的默认面板状态。 */
  const handleReset = () => {
    const next = saveAiPanelState({ ...AI_PANEL_DEFAULT_STATE });
    setPanel(next);
    setWidthText(String(next.width));
    toast("已恢复默认面板布局", "info");
  };

  return (
    <>
      <div className="settings-pane-head">
        <h2 className="settings-pane-title">界面设置</h2>
        <div className="panel-actions">
          <Button variant="soft" type="button" onClick={handleReset}>
            重置布局
          </Button>
        </div>
      </div>

      <div className="settings-pane-body">
        <section className="system-group" aria-label="外观主题">
          <h3 className="system-heading">外观主题</h3>
          <div className="field" style={{ maxWidth: 360 }}>
            <span className="field-label">主题模式</span>
            <RadioGroup value={theme} onValueChange={handleTheme} aria-label="外观主题" className="grid gap-2">
              {THEME_OPTIONS.map((option) => {
                const active = option.value === theme;
                return (
                  <label
                    key={option.value}
                    className={cn(
                      "flex cursor-pointer items-start gap-2.5 rounded-sm border px-3 py-2 transition-colors",
                      active
                        ? "border-primary bg-accent-soft text-accent-strong"
                        : "border-line bg-surface-2 text-text-2 hover:bg-surface-3",
                    )}
                  >
                    <RadioGroupItem value={option.value} className="mt-0.5" />
                    <span className="flex min-w-0 flex-col gap-0.5">
                      <span className="text-[12px] font-semibold">{option.label}</span>
                      <span className="text-[11px] text-text-3">{option.hint}</span>
                    </span>
                  </label>
                );
              })}
            </RadioGroup>
            <p className="form-hint">切换立即生效并保存在本机；选「跟随系统」时，系统深浅色变化会自动同步。</p>
          </div>
        </section>

        <section className="system-group" aria-label="右侧 AI 面板">
          <h3 className="system-heading">右侧 AI 面板</h3>

          <div className="field" style={{ maxWidth: 240 }}>
            <label className="field-label" htmlFor="panel-width-input">
              面板默认宽度（{AI_PANEL_MIN_WIDTH}–{AI_PANEL_MAX_WIDTH} px）
            </label>
            <Input
              id="panel-width-input"
              type="number"
              min={AI_PANEL_MIN_WIDTH}
              max={AI_PANEL_MAX_WIDTH}
              step={10}
              value={widthText}
              onChange={(event) => {
                setWidthText(event.target.value);
                const parsed = Number(event.target.value);
                if (
                  Number.isInteger(parsed) &&
                  parsed >= AI_PANEL_MIN_WIDTH &&
                  parsed <= AI_PANEL_MAX_WIDTH
                ) {
                  setPanel(saveAiPanelState({ width: parsed }));
                }
              }}
              onBlur={(event) => commitWidth(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === "Enter") {
                  commitWidth(event.currentTarget.value);
                }
              }}
            />
            <p className="form-hint">拖动面板边缘改宽度后，这里会以最后保存值为准；超出范围自动夹取。</p>
          </div>

          <div className="field" style={{ maxWidth: 240 }}>
            <span className="field-label">活动条高度</span>
            <Select value={String(panel.activityHeight)} onValueChange={handleActivityHeight}>
              <SelectTrigger>
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value={String(AI_PANEL_ACTIVITY_HEIGHT_COLLAPSED)}>
                  {activityHeightLabel(AI_PANEL_ACTIVITY_HEIGHT_COLLAPSED)}
                </SelectItem>
                <SelectItem value={String(AI_PANEL_ACTIVITY_HEIGHT_EXPANDED)}>
                  {activityHeightLabel(AI_PANEL_ACTIVITY_HEIGHT_EXPANDED)}
                </SelectItem>
              </SelectContent>
            </Select>
            <p className="form-hint">收起只显示一行状态；展开能看到最近几条工具调用。</p>
          </div>

          <label className="field settings-check-line">
            <span className="settings-check-row">
              <Checkbox
                checked={panel.fullscreen}
                onCheckedChange={handleFullscreen}
                aria-label="启动时进入全屏"
              />
              <span className="field-label">启动时进入全屏</span>
            </span>
            <span className="form-hint">
              勾选后，下次启动 SmartLink 时右侧 AI 面板直接铺满工作区；不记住手动切换的全屏状态。
            </span>
          </label>
        </section>

        <section className="system-group" aria-label="不提供的设置">
          <h3 className="system-heading">不在这里提供</h3>
          <p className="system-note">
            日志级别、屏幕流端口、审计开关都需要改启动配置或重启进程才生效，
            因此不放设置页；本页只列真正落到本地、下次启动自动恢复的项。
          </p>
        </section>
      </div>

      <footer className="panel-foot">
        <span>面板布局与外观主题保存在本机 localStorage · 只影响当前用户的界面</span>
      </footer>
    </>
  );
}
