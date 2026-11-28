// 技能工具页签：列出 skills/ 下的技能，直接编辑 SKILL.md 全文。
//
// 数据只走 lib/skillsApi.ts 的四个 Tauri 命令（skill_list / skill_read /
// skill_write / skill_delete）。保存与软删之后都重新拉列表，避免本地状态与磁盘
// 不一致。页面里没有 fetch / XHR / WebSocket。
//
// 不做重命名：改目录名等于换一个技能，历史版本链也会断，界面只提供新建 + 软删。
import { useCallback, useEffect, useState } from "react";
import { Button } from "../../components/ui/button";
import { Input } from "../../components/ui/input";
import { Textarea } from "../../components/ui/textarea";
import { useToast } from "../../components/ui/toast";
import { formatBytes } from "../../lib/payloadFormat";
import {
  skillDelete,
  skillList,
  skillRead,
  skillWrite,
  type SkillDetail,
  type SkillView,
} from "../../lib/skillsApi";

/** 技能目录名的合法形态：与 Rust 侧落盘目录一致。 */
const SKILL_NAME_PATTERN = /^[a-z0-9-]+$/;

/** 新建技能的初始模板；description 先给占位，避免空字段被解析器拒绝。 */
function initialSkillTemplate(name: string): string {
  return `---\nname: ${name}\ndescription: 待补充\n---\n\n# ${name}\n\n`;
}

/** 更新时间展示：精确到分钟；未知时返回 null，由调用方整行不渲染。 */
function formatUpdated(iso: string | null): string | null {
  if (iso === null) return null;
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return null;
  return date.toLocaleString("zh-CN", {
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    hour12: false,
  });
}

/** 风险等级 → 中文标签。
 *  Rust 侧 SkillRisk 序列化为 read / confirm / danger 三个小写值，
 *  直接显示会在卡片上露出英文枚举；未知值原样返回，便于发现后端新增等级。 */
function riskLabel(risk: string | null): string {
  switch (risk) {
    case "read":
      return "只读";
    case "confirm":
      return "需确认";
    case "danger":
      return "高危";
    default:
      return risk ?? "—";
  }
}

/** 错误对象 → 可读文案。 */
function errorText(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause);
}

/** 技能工具页签。 */
export function SkillsTab() {
  const toast = useToast();

  // 技能摘要列表
  const [skills, setSkills] = useState<SkillView[]>([]);
  // 当前选中的技能名；null 表示没有可选技能
  const [selected, setSelected] = useState<string | null>(null);
  // 选中技能的完整详情（含 path 与磁盘上的全文）
  const [detail, setDetail] = useState<SkillDetail | null>(null);
  // 编辑框内容；与 detail.content 分离，允许未保存改动
  const [content, setContent] = useState("");
  // 列表 / 详情 / 保存 / 删除的进行态
  const [listLoading, setListLoading] = useState(false);
  const [detailLoading, setDetailLoading] = useState(false);
  const [saving, setSaving] = useState(false);
  const [deleting, setDeleting] = useState(false);
  // 新建输入
  const [newName, setNewName] = useState("");
  const [creating, setCreating] = useState(false);
  // 常驻错误条
  const [error, setError] = useState<string | null>(null);
  /** 重新拉列表；选中项被删掉时自动落到第一项。 */
  const refreshList = useCallback(async () => {
    setListLoading(true);
    try {
      const items = await skillList();
      setSkills(items);
      setSelected((current) => {
        if (current !== null && items.some((item) => item.name === current)) return current;
        return items[0]?.name ?? null;
      });
      setError(null);
    } catch (cause: unknown) {
      const message = `技能列表读取失败：${errorText(cause)}`;
      setError(message);
      toast(message, "error");
    } finally {
      setListLoading(false);
    }
  }, [toast]);

  // 挂载即拉列表
  useEffect(() => {
    void refreshList();
  }, [refreshList]);

  // 选中项变化：读全文；迟到回包丢弃
  useEffect(() => {
    if (selected === null) {
      setDetail(null);
      setContent("");
      return;
    }
    let cancelled = false;
    setDetailLoading(true);
    skillRead(selected)
      .then((next) => {
        if (cancelled) return;
        setDetail(next);
        setContent(next.content);
        setError(null);
      })
      .catch((cause: unknown) => {
        if (cancelled) return;
        const message = `技能读取失败：${errorText(cause)}`;
        setError(message);
        toast(message, "error");
      })
      .finally(() => {
        if (!cancelled) setDetailLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [selected, toast]);

  /** 保存当前编辑内容。 */
  const handleSave = useCallback(async () => {
    if (selected === null || saving) return;
    setSaving(true);
    try {
      const next = await skillWrite(selected, content);
      setDetail(next);
      setContent(next.content);
      await refreshList();
      toast(`已保存技能 ${selected}`, "info");
    } catch (cause: unknown) {
      const message = `技能保存失败：${errorText(cause)}`;
      setError(message);
      toast(message, "error");
    } finally {
      setSaving(false);
    }
  }, [selected, saving, content, refreshList, toast]);

  /** 软删当前技能；Rust 侧保留历史版本。 */
  const handleDelete = useCallback(async () => {
    if (selected === null || deleting) return;
    setDeleting(true);
    try {
      const removed = await skillDelete(selected);
      toast(removed ? `已软删技能 ${selected}` : "技能已经不存在，正在刷新列表", removed ? "info" : "warn");
      setSelected(null);
      setDetail(null);
      setContent("");
      await refreshList();
    } catch (cause: unknown) {
      const message = `技能删除失败：${errorText(cause)}`;
      setError(message);
      toast(message, "error");
    } finally {
      setDeleting(false);
    }
  }, [selected, deleting, refreshList, toast]);

  /** 新建技能：先校验目录名，再写入最小模板。 */
  const handleCreate = useCallback(async () => {
    const name = newName.trim();
    if (!SKILL_NAME_PATTERN.test(name)) {
      toast("技能名只能用小写字母、数字与连字符（-）", "warn");
      return;
    }
    if (skills.some((item) => item.name === name)) {
      toast(`技能 ${name} 已存在，请换一个名字`, "warn");
      return;
    }
    setCreating(true);
    try {
      const next = await skillWrite(name, initialSkillTemplate(name));
      setNewName("");
      setDetail(next);
      setContent(next.content);
      setSelected(name);
      await refreshList();
      toast(`已新建技能 ${name}`, "info");
    } catch (cause: unknown) {
      const message = `技能新建失败：${errorText(cause)}`;
      setError(message);
      toast(message, "error");
    } finally {
      setCreating(false);
    }
  }, [newName, skills, refreshList, toast]);

  // 详情读取期间选中项已换人时，编辑区可能暂时显示旧内容；用 detailLoading 盖住。
  const editorReady = selected !== null && detail !== null && detail.name === selected;

  return (
    <>
      {/* 页签头：新建 / 刷新 */}
      <div className="settings-pane-head">
        <h2 className="settings-pane-title">技能工具</h2>
        <div className="panel-actions">
          <Input
            value={newName}
            placeholder="新技能名：小写字母 / 数字 / -"
            aria-label="新技能目录名"
            className="settings-inline-input"
            onChange={(event) => setNewName(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter") void handleCreate();
            }}
          />
          <Button
            variant="soft"
            type="button"
            onClick={() => void handleCreate()}
            disabled={creating || newName.trim() === ""}
          >
            {creating ? "新建中…" : "新建"}
          </Button>
          <Button variant="soft" type="button" onClick={() => void refreshList()} disabled={listLoading}>
            {listLoading ? "刷新中…" : "刷新"}
          </Button>
        </div>
      </div>

      {error !== null ? (
        <div className="settings-error" role="alert">
          {error}
        </div>
      ) : null}

      <div className="settings-pane-body skills-layout">
        {/* 左栏：技能列表 */}
        <aside className="skills-list" aria-label="技能列表">
          {skills.length === 0 && !listLoading ? (
            <p className="form-note">skills/ 目录里还没有技能；先在上面新建一个。</p>
          ) : null}
          {skills.map((item) => {
            const active = item.name === selected;
            const updatedText = formatUpdated(item.updatedAt);
            return (
              <Button
                key={item.name}
                variant="ghost"
                type="button"
                className={active ? "skills-item is-active" : "skills-item"}
                aria-current={active ? "true" : undefined}
                onClick={() => setSelected(item.name)}
              >
                <span className="skills-item-name mono">{item.name}</span>
                <span className="skills-item-meta">
                  风险 {riskLabel(item.risk)} · {formatBytes(item.sizeBytes)}
                </span>
                {updatedText !== null ? <span className="skills-item-time">{updatedText}</span> : null}
              </Button>
            );
          })}
        </aside>

        {/* 右栏：全文编辑 */}
        <section className="skills-editor" aria-label="技能编辑器">
          {selected === null ? (
            <p className="form-note">左侧选择一个技能后在这里编辑 SKILL.md。</p>
          ) : (
            <>
              <div className="skills-editor-head">
                <div className="skills-editor-title">
                  <h3 className="system-heading mono">{selected}</h3>
                  <p className="form-hint">
                    {detailLoading || !editorReady ? "读取中…" : (detail?.path ?? "—")}
                  </p>
                </div>
                <div className="panel-actions">
                  <Button
                    variant="default"
                    type="button"
                    onClick={() => void handleSave()}
                    disabled={saving || detailLoading || !editorReady}
                  >
                    {saving ? "保存中…" : "保存"}
                  </Button>
                  <Button
                    variant="danger-soft"
                    type="button"
                    onClick={() => void handleDelete()}
                    disabled={deleting || saving}
                  >
                    {deleting ? "删除中…" : "软删"}
                  </Button>
                </div>
              </div>
              <Textarea
                className="skills-textarea mono"
                value={content}
                spellCheck={false}
                aria-label={`${selected} 的 SKILL.md 全文`}
                onChange={(event) => setContent(event.target.value)}
              />
            </>
          )}
        </section>
      </div>

      <footer className="panel-foot">
        <span>技能目录通过 skill_list / skill_read / skill_write / skill_delete 读写 · 软删保留历史版本</span>
      </footer>
    </>
  );
}
