// AI 设置页：在界面里直接维护供应商、默认模型与 API 密钥。
//
// 数据只走两个 Tauri 命令（lib/aiSettingsApi.ts 负责回执容错与类型）：
// - `ai_settings_get` 读当前配置与密钥末四位；
// - `ai_settings_set` 整表覆盖保存。
// 页面里没有 fetch / XHR / WebSocket，也不读写 profile 文件。
//
// 安全口径（必须让用户看见）：密钥按用户明确要求**明文**写进本地 SQLite；
// 拿到那个 .sqlite 文件就能读走完整 key。界面只显示末四位，完整 key 永不回传。
//
// 生效时机：AI 运行时在进程启动阶段装配，保存后需要重启 SmartLink 才生效。
import { useCallback, useEffect, useState } from "react";
import { Button } from "../components/ui/button";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "../components/ui/select";
import { IconShield, IconWarning } from "../components/icons";
import { useToast } from "../components/ui/toast";
import {
  aiSettingsGet,
  aiSettingsSet,
  type AiSettingsSnapshot,
  type SecretStatus,
} from "../lib/aiSettingsApi";
import { newProviderDraft, toDrafts, toPayload, uniqueIds, validateDrafts } from "./settings/draft";
import type { ProviderDraft } from "./settings/draft";
import { ProviderEditor } from "./settings/ProviderEditor";

/** 错误对象 → 可读文案。 */
function errorText(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause);
}

export function Settings() {
  // 供应商草稿列表：首屏为空，读取成功后填充
  const [drafts, setDrafts] = useState<ProviderDraft[]>([]);
  // 默认供应商 ID；候选值永远来自草稿列表
  const [defaultProvider, setDefaultProvider] = useState<string>("");
  // 以供应商 ID 为键的密钥状态（只有 hasKey + 末四位）
  const [secretStatus, setSecretStatus] = useState<Record<string, SecretStatus>>({});
  // 本次删除掉的旧供应商 ID；保存时一并清理密钥
  const [removedIds, setRemovedIds] = useState<string[]>([]);
  // 读取进行中：禁用刷新，避免连点
  const [loading, setLoading] = useState(false);
  // 保存进行中：禁用保存按钮
  const [saving, setSaving] = useState(false);
  // 常驻错误条：读取失败或保存失败都显示在这里，直到下一次成功
  const [error, setError] = useState<string | null>(null);
  // 手动刷新计数：挂载后自动加载，点刷新时自增重发
  const [reload, setReload] = useState(0);
  const toast = useToast();

  /** 回执 → 页面状态；读取与保存后复用同一套复位逻辑。 */
  const applySnapshot = useCallback((snapshot: AiSettingsSnapshot) => {
    setDrafts(toDrafts(snapshot));
    setDefaultProvider(snapshot.defaultProvider);
    setSecretStatus(snapshot.secretStatus);
    setRemovedIds([]);
    setError(null);
  }, []);

  // 读取：挂载与刷新计数变化时重发；卸载后丢弃迟到回执
  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    aiSettingsGet()
      .then((snapshot) => {
        if (cancelled) return;
        applySnapshot(snapshot);
      })
      .catch((cause: unknown) => {
        if (cancelled) return;
        const message = errorText(cause);
        setError(`读取失败：${message}`);
        toast(`AI 设置读取失败：${message}`, "error");
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [reload, applySnapshot, toast]);

  /** 刷新：丢弃未保存的改动，重新拉取库里的配置。 */
  const handleRefresh = useCallback(() => {
    setReload((previous) => previous + 1);
  }, []);

  /** 单字段改动：按下标浅合并。 */
  const patchDraft = useCallback((index: number, patch: Partial<ProviderDraft>) => {
    setDrafts((previous) =>
      previous.map((draft, position) => (position === index ? { ...draft, ...patch } : draft)),
    );
  }, []);

  /** 删除一条供应商：记下原始 ID 以便保存时清密钥，并修正默认供应商。 */
  const removeDraft = useCallback(
    (index: number) => {
      setDrafts((previous) => {
        const target = previous[index];
        const remaining = previous.filter((_, position) => position !== index);
        if (target !== undefined && !target.isNew && target.originalId !== "") {
          setRemovedIds((ids) => uniqueIds([...ids, target.originalId]));
        }
        setDefaultProvider((current) =>
          remaining.some((draft) => draft.id.trim() === current) ? current : (remaining[0]?.id ?? ""),
        );
        return remaining;
      });
    },
    [],
  );

  /** 新增一条空白供应商；首次配置时顺手设为默认。 */
  const addDraft = useCallback(() => {
    setDrafts((previous) => {
      const draft = newProviderDraft(previous);
      setDefaultProvider((current) => (current === "" ? draft.id : current));
      return [...previous, draft];
    });
  }, []);

  /** 保存：先本地校验，再整表提交；成功后重新读库并清空密钥输入框。 */
  const handleSave = useCallback(async () => {
    const errors = validateDrafts(drafts);
    if (errors.length > 0) {
      const message = errors.join("；");
      setError(`无法保存：${message}`);
      toast("配置有未填项，已阻止保存", "warn");
      return;
    }
    setSaving(true);
    try {
      const result = await aiSettingsSet(toPayload(drafts, defaultProvider, removedIds));
      const fresh = await aiSettingsGet();
      applySnapshot(fresh);
      toast(
        result.restartRequired
          ? `已保存（默认 ${result.defaultProvider || "未设置"}）；重启 SmartLink 后生效`
          : "已保存",
        "success",
      );
    } catch (cause: unknown) {
      const message = errorText(cause);
      setError(`保存失败：${message}`);
      toast(`保存失败：${message}`, "error");
    } finally {
      setSaving(false);
    }
  }, [drafts, defaultProvider, removedIds, applySnapshot, toast]);

  // 默认供应商候选：只认非空 ID，显示名优先
  const defaultOptions = drafts
    .map((draft) => ({ id: draft.id.trim(), label: draft.label.trim() || draft.id.trim() }))
    .filter((option) => option.id !== "");

  return (
    <section className="panel" aria-label="AI 设置">
      {/* 面板头：标题 + 刷新 / 新增 / 保存 */}
      <div className="panel-head">
        <div className="panel-title-group">
          <span className="panel-title">
            <IconShield className="i-16" /> AI 设置
          </span>
        </div>
        <div className="panel-actions">
          <Button variant="soft" type="button" onClick={handleRefresh} disabled={loading || saving}>
            {loading ? "读取中…" : "刷新"}
          </Button>
          <Button variant="soft" type="button" onClick={addDraft} disabled={saving}>
            新增供应商
          </Button>
          <Button variant="default" type="button" onClick={() => void handleSave()} disabled={saving || loading}>
            {saving ? "保存中…" : "保存"}
          </Button>
        </div>
      </div>

      {/* 明文提示：这是用户明确选择的取舍，不藏在帮助文档里 */}
      <div className="events-alert" role="note">
        <IconWarning className="i-14" />
        <span>API 密钥以明文保存在本地 <code>.sqlite</code> 文件里，界面只显示末四位；拿到该文件即可读走完整密钥。</span>
      </div>

      {/* 错误条常驻到下一次成功，不自动消失 */}
      {error !== null ? (
        <div className="settings-error" role="alert">
          {error}
        </div>
      ) : null}

      {/* 可滚动主体：供应商较多时面板不被撑破 */}
      <div className="system-body min-h-0 flex-1 overflow-y-auto">
        {/* 默认供应商 */}
        <section className="system-group" aria-label="默认供应商">
          <h3 className="system-heading">默认供应商</h3>
          <div className="field" style={{ maxWidth: 360 }}>
            <Select
              value={defaultProvider}
              disabled={defaultOptions.length === 0}
              onValueChange={setDefaultProvider}
            >
              <SelectTrigger>
                <SelectValue placeholder="先添加一个供应商" />
              </SelectTrigger>
              <SelectContent>
                {defaultOptions.map((option) => (
                  <SelectItem key={option.id} value={option.id}>
                    {option.label}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
            <p className="form-hint">新会话默认用它；删除后自动回落到列表第一项。</p>
          </div>
        </section>

        {/* 供应商编辑块 */}
        {drafts.map((draft, index) => (
          <ProviderEditor
            key={`${draft.originalId || "new"}-${index}`}
            draft={draft}
            status={secretStatus[draft.id.trim()]}
            canRemove={drafts.length > 1}
            onChange={(patch) => patchDraft(index, patch)}
            onRemove={() => removeDraft(index)}
          />
        ))}

        {drafts.length === 0 && !loading ? (
          <p className="form-note">还没有供应商。点右上角「新增供应商」，填入接口地址、模型与密钥后保存。</p>
        ) : null}
      </div>

      <footer className="panel-foot">
        <span>读取与保存只走本机 Tauri 命令 · 修改后重启 SmartLink 生效</span>
      </footer>
    </section>
  );
}