// MCP 服务页签：管理客户端连接的外部 MCP server。
//
// 数据只走 lib/mcpApi.ts 的四个 Tauri 命令（mcp_list_servers / mcp_add_server /
// mcp_remove_server / mcp_refresh）。本页只做客户端：连接外部 server，不对外
// 提供 MCP 服务。页面里没有 fetch / XHR / WebSocket。
//
// 列表回执不含 args / env，因此不提供「回填编辑」与启用开关：同名新增即覆盖，
// 想改参数就重新填一份同名 server。
import { useCallback, useEffect, useState } from "react";
import { Button } from "../../components/ui/button";
import { Input } from "../../components/ui/input";
import { Textarea } from "../../components/ui/textarea";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "../../components/ui/select";
import { useToast } from "../../components/ui/toast";
import {
  mcpAddServer,
  mcpListServers,
  mcpRefresh,
  mcpRemoveServer,
  type McpServerConfig,
  type McpServerStatus,
  type McpServerView,
  type McpTransport,
} from "../../lib/mcpApi";

import { Card } from "../../components/ui/card";
import { Badge, type BadgeTone } from "../../components/ui/badge";
/** 传输方式选项；顺序与常见程度一致。 */
const TRANSPORT_OPTIONS: { value: McpTransport; label: string }[] = [
  { value: "stdio", label: "stdio（本地子进程）" },
  { value: "http", label: "HTTP" },
  { value: "sse", label: "SSE" },
];

/** 状态徽标文案。 */
const STATUS_LABEL: Record<McpServerStatus, string> = {
  connected: "已连接",
  error: "错误",
  disabled: "已停用",
  unknown: "未知",
};

/** 错误对象 → 可读文案。 */
function errorText(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause);
}

/** 解析逐行 KEY=VALUE 环境变量；返回坏行供界面提示。 */
function parseEnv(text: string): { env: Record<string, string>; bad: string[] } {
  const env: Record<string, string> = {};
  const bad: string[] = [];
  for (const raw of text.split(/\r?\n/)) {
    const line = raw.trim();
    if (line === "") continue;
    const splitAt = line.indexOf("=");
    if (splitAt <= 0) {
      bad.push(line);
      continue;
    }
    const key = line.slice(0, splitAt).trim();
    if (key === "") {
      bad.push(line);
      continue;
    }
    env[key] = line.slice(splitAt + 1);
  }
  return { env, bad };
}

/** 逐行参数：去空白、丢空行。 */
function parseArgs(text: string): string[] {
  return text
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line !== "");
}

/** MCP 服务页签。 */
/** MCP 连接状态 → 徽章色调。 */
function mcpStatusTone(status: string): BadgeTone {
  switch (status) {
    case "connected":
      return "success";
    case "error":
      return "danger";
    case "unknown":
      return "warning";
    case "disabled":
      return "muted";
    default:
      return "neutral";
  }
}

export function McpTab() {
  const toast = useToast();

  // 服务器列表
  const [servers, setServers] = useState<McpServerView[]>([]);
  // 列表读取 / 全部刷新 / 单行操作状态
  const [loading, setLoading] = useState(false);
  const [refreshingAll, setRefreshingAll] = useState(false);
  const [busyName, setBusyName] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  // 常驻错误条
  const [error, setError] = useState<string | null>(null);

  // 新增表单
  const [name, setName] = useState("");
  const [transport, setTransport] = useState<McpTransport>("stdio");
  const [command, setCommand] = useState("");
  const [argsText, setArgsText] = useState("");
  const [envText, setEnvText] = useState("");
  const [url, setUrl] = useState("");

  /** 重新拉列表。 */
  const reload = useCallback(async () => {
    setLoading(true);
    try {
      const items = await mcpListServers();
      setServers(items);
      setError(null);
    } catch (cause: unknown) {
      const message = `MCP 列表读取失败：${errorText(cause)}`;
      setError(message);
      toast(message, "error");
    } finally {
      setLoading(false);
    }
  }, [toast]);

  // 挂载即拉列表
  useEffect(() => {
    void reload();
  }, [reload]);

  /** 新增或同名覆盖一个 server。 */
  const handleAdd = useCallback(async () => {
    const trimmedName = name.trim();
    if (trimmedName === "") {
      toast("先给 MCP 服务器起个名字", "warn");
      return;
    }

    let config: McpServerConfig;
    if (transport === "stdio") {
      if (command.trim() === "") {
        toast("stdio 传输必须填启动命令", "warn");
        return;
      }
      const { env, bad } = parseEnv(envText);
      if (bad.length > 0) {
        toast(`环境变量格式不对：${bad[0]}（应为 KEY=VALUE）`, "warn");
        return;
      }
      config = {
        name: trimmedName,
        transport,
        command: command.trim(),
        args: parseArgs(argsText),
        env,
        enabled: true,
      };
    } else {
      if (url.trim() === "") {
        toast("HTTP / SSE 传输必须填地址", "warn");
        return;
      }
      config = { name: trimmedName, transport, url: url.trim(), enabled: true };
    }

    setCreating(true);
    try {
      const next = await mcpAddServer(config);
      setServers(next);
      setError(null);
      setName("");
      setCommand("");
      setArgsText("");
      setEnvText("");
      setUrl("");
      toast(`已保存 MCP 服务器 ${trimmedName}`, "info");
    } catch (cause: unknown) {
      const message = `MCP 保存失败：${errorText(cause)}`;
      setError(message);
      toast(message, "error");
    } finally {
      setCreating(false);
    }
  }, [name, transport, command, argsText, envText, url, toast]);

  /** 删除一个 server。 */
  const handleRemove = useCallback(
    async (target: string) => {
      if (busyName !== null) return;
      setBusyName(target);
      try {
        const next = await mcpRemoveServer(target);
        setServers(next);
        toast(`已删除 MCP 服务器 ${target}`, "info");
      } catch (cause: unknown) {
        const message = `MCP 删除失败：${errorText(cause)}`;
        setError(message);
        toast(message, "error");
      } finally {
        setBusyName(null);
      }
    },
    [busyName, toast],
  );

  /** 重连单个 server 并刷新工具清单。 */
  const handleRefreshOne = useCallback(
    async (target: string) => {
      if (busyName !== null) return;
      setBusyName(target);
      try {
        const next = await mcpRefresh(target);
        setServers(next);
        toast(`已刷新 MCP 服务器 ${target}`, "info");
      } catch (cause: unknown) {
        const message = `MCP 刷新失败：${errorText(cause)}`;
        setError(message);
        toast(message, "error");
      } finally {
        setBusyName(null);
      }
    },
    [busyName, toast],
  );

  /** 刷新全部。 */
  const handleRefreshAll = useCallback(async () => {
    if (refreshingAll) return;
    setRefreshingAll(true);
    try {
      const next = await mcpRefresh();
      setServers(next);
      toast("已刷新全部 MCP 服务器", "info");
    } catch (cause: unknown) {
      const message = `MCP 刷新失败：${errorText(cause)}`;
      setError(message);
      toast(message, "error");
    } finally {
      setRefreshingAll(false);
    }
  }, [refreshingAll, toast]);

  return (
    <>
      {/* 页签头：刷新全部 / 重新读取 */}
      <div className="settings-pane-head">
        <h2 className="settings-pane-title">MCP 服务</h2>
        <div className="panel-actions">
          <Button
            variant="soft"
            type="button"
            onClick={() => void handleRefreshAll()}
            disabled={refreshingAll || loading || servers.length === 0}
          >
            {refreshingAll ? "刷新中…" : "全部刷新"}
          </Button>
          <Button variant="soft" type="button" onClick={() => void reload()} disabled={loading}>
            {loading ? "读取中…" : "重新读取"}
          </Button>
        </div>
      </div>

      {error !== null ? (
        <div className="settings-error" role="alert">
          {error}
        </div>
      ) : null}

      <div className="settings-pane-body">
        {/* 新增表单 */}
        <section className="system-group mcp-form" aria-label="新增 MCP 服务器">
          <h3 className="system-heading">新增服务器</h3>
          <div className="mcp-form-grid">
            <label className="field">
              <span className="field-label">名称</span>
              <Input
                value={name}
                placeholder="例如 filesystem"
                onChange={(event) => setName(event.target.value)}
              />
            </label>
            <label className="field">
              <span className="field-label">传输方式</span>
              <Select value={transport} onValueChange={(value) => setTransport(value as McpTransport)}>
                <SelectTrigger>
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {TRANSPORT_OPTIONS.map((option) => (
                    <SelectItem key={option.value} value={option.value}>
                      {option.label}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </label>
          </div>

          {transport === "stdio" ? (
            <>
              <label className="field">
                <span className="field-label">启动命令</span>
                <Input
                  value={command}
                  placeholder="例如 npx"
                  onChange={(event) => setCommand(event.target.value)}
                />
              </label>
              <div className="mcp-form-grid">
                <label className="field">
                  <span className="field-label">参数（每行一个）</span>
                  <Textarea
                    className="mcp-textarea mono"
                    value={argsText}
                    placeholder={"-y\n@modelcontextprotocol/server-filesystem\nD:\\data"}
                    spellCheck={false}
                    onChange={(event) => setArgsText(event.target.value)}
                  />
                </label>
                <label className="field">
                  <span className="field-label">环境变量（每行 KEY=VALUE）</span>
                  <Textarea
                    className="mcp-textarea mono"
                    value={envText}
                    placeholder={"TOKEN=xxx"}
                    spellCheck={false}
                    onChange={(event) => setEnvText(event.target.value)}
                  />
                </label>
              </div>
            </>
          ) : (
            <label className="field">
              <span className="field-label">地址</span>
              <Input
                value={url}
                placeholder="http://127.0.0.1:8080/mcp"
                onChange={(event) => setUrl(event.target.value)}
              />
            </label>
          )}

          <div className="panel-actions">
            <Button variant="default" type="button" onClick={() => void handleAdd()} disabled={creating}>
              {creating ? "保存中…" : "保存服务器"}
            </Button>
          </div>
          <p className="form-hint">
            同名保存会覆盖旧配置。列表回执不含参数与环境变量，所以这里只做新增与删除，不做回填编辑。
          </p>
        </section>

        {/* 服务器列表 */}
        <section className="system-group" aria-label="MCP 服务器列表">
          <h3 className="system-heading">已配置服务器</h3>
          {servers.length === 0 && !loading ? (
            <p className="form-note">还没有 MCP 服务器。填好上面的表单保存一个。</p>
          ) : null}
          <div className="mcp-list">
            {servers.map((server) => (
              <Card key={server.name} as="article" className="mcp-row">
                <div className="mcp-row-main">
                  <div className="mcp-row-title">
                    <span className="mcp-name mono">{server.name}</span>
                    <Badge tone="neutral">{server.transport}</Badge>
                    <Badge tone={mcpStatusTone(server.status)} data-status={server.status}>
                      {STATUS_LABEL[server.status]}
                    </Badge>
                    <span className="mcp-toolcount">工具 {server.toolCount}</span>
                  </div>
                  <p className="mcp-row-detail mono">
                    {server.transport === "stdio"
                      ? (server.command ?? "（未配置命令）")
                      : (server.url ?? "（未配置地址）")}
                  </p>
                  {server.lastError !== null ? (
                    <p className="mcp-row-error">最近错误：{server.lastError}</p>
                  ) : null}
                </div>
                <div className="panel-actions">
                  <Button
                    variant="soft"
                    size="sm"
                    type="button"
                    onClick={() => void handleRefreshOne(server.name)}
                    disabled={busyName !== null || refreshingAll}
                  >
                    {busyName === server.name ? "刷新中…" : "刷新"}
                  </Button>
                  <Button
                    variant="danger-soft"
                    size="sm"
                    type="button"
                    onClick={() => void handleRemove(server.name)}
                    disabled={busyName !== null || refreshingAll}
                  >
                    {busyName === server.name ? "处理中…" : "删除"}
                  </Button>
                </div>
              </Card>
            ))}
          </div>
        </section>
      </div>

      <footer className="panel-foot">
        <span>只连接用户配置的外部 MCP server · 工具名前缀 mcp__&lt;名称&gt;__</span>
      </footer>
    </>
  );
}
