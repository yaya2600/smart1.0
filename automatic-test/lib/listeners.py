"""
lib/listeners.py — helpers for constructing HTTP listener configurations.

Centralises the ``[server].callback_host`` plumbing that scenarios deploying
agents to remote VMs require. Without ``callback_host`` the teamserver bakes
``127.0.0.1`` into the Demon/Archon CONFIG_BYTES, and the agent then calls its
own loopback on the target VM and never reaches the teamserver.
"""

from __future__ import annotations

from typing import Any


def normalize_callback_host_for_listener(value: str) -> str:
    """Return the routable host part of *value*; listener port is ``port_bind`` only.

    ``pack_http_listener`` (teamserver) treats ``hosts[]`` entries that contain
    ``host:port`` as authoritative for **both** host and port. If env.toml has
    ``[server].callback_host = "10.0.0.1:19081"`` but the scenario uses a
    different listener port (e.g. 19082), the baked CONFIG_BYTES would call the
    wrong port and the agent would never reach this listener. Stripping a
    trailing ``:port`` for common ``IPv4`` / ``name:port`` forms keeps
    ``port_bind`` from the listener create call as the single port source, matching
    :func:`lib.resilience.http_listener_inner_config` (``host:scenario_port`` there).

    Bracketed IPv6 (``[addr]:port``) is supported; unbracketed IPv6 is passed through.
    """
    s = str(value).strip()
    if not s:
        return s
    if s.startswith("["):
        # "[addr]:port" or "[addr]"
        p = s.find("]:")
        if p != -1:
            return s[: p + 1]
        return s
    # Single colon: IPv4 "a.b.c.d:port" or "hostname:port"
    if s.count(":") == 1:
        host, maybe_port = s.split(":", 1)
        if maybe_port.isdigit() and 0 < int(maybe_port) < 65536:
            return host
    return s


def http_listener_kwargs(
    port: int,
    env: dict,
    *,
    agent_type: str | None = None,
) -> dict[str, Any]:
    """Build kwargs for ``listener_create(cli, name, "http", **kwargs)``.

    Reads ``[server].callback_host`` from *env*. If set, adds it as ``hosts`` so
    the teamserver bakes the routable address into agent CONFIG_BYTES. If
    absent, returns just ``port`` and the teamserver falls back to its default
    bind address (``127.0.0.1``) — only suitable when the agent runs on the
    same machine as the teamserver.

    The host string is normalised with :func:`normalize_callback_host_for_listener` so
    a mistaken ``:port`` suffix in env.toml does not override the *listener*'s
    ``--port`` / ``port_bind`` used for this scenario.

    When *agent_type* is ``"demon"`` the listener is created in legacy mode
    (``--legacy-mode``) because the frozen Demon agent sends the Demon header
    format (``size | 0xDEADBEEF | agent_id``), not the Archon format.
    """
    kw: dict[str, Any] = {"port": port}
    callback_host = env.get("server", {}).get("callback_host")
    if callback_host:
        kw["hosts"] = normalize_callback_host_for_listener(str(callback_host))
    if agent_type and agent_type.lower() == "demon":
        kw["legacy_mode"] = True
    return kw


# ── 跨场景共用 listener ────────────────────────────────────────────────────
# teamserver 的载荷磁盘缓存按「agent 名 + 目标三元组 + 构建环境变量」寻址，
# 环境变量里包含回调地址与 listener 的 X25519 公钥。公钥在 ts_listener_keypairs
# 表中按 listener 名持久化（删除 listener 不会删密钥），所以固定名字 + 固定端口
# 就能让 05/06/07/08/17 复用同一份编译产物，省掉重复的 cargo build
# （Specter 单次约 100 秒）。
#
# 约束：使用这些名字的场景必须串行执行，并行会争抢同一端口。
AUTOTEST_WINDOWS_DEMON_LISTENER = "autotest-win-demon"
AUTOTEST_WINDOWS_ARCHON_LISTENER = "autotest-win-archon"
AUTOTEST_LINUX_PHANTOM_LISTENER = "autotest-linux-phantom"

# 下列场景直接复用 05/06/07 的同名 listener（端口分别是
# windows_demon_port=50012 与 linux_port=50010），因此它们的载荷缓存键与
# 05/06/07 完全一致：04（Linux Phantom）、09（Kerberos Demon）、
# 10（Pivot 父 Demon）、11（loot/audit，按平台二选一）、14（压测）、
# 19（跨 agent 互操作）。前提同样是串行执行、端口唯一。


def ensure_http_listener(
    cli,
    name: str,
    port: int,
    env: dict,
    *,
    agent_type: str | None = None,
    log_prefix: str = "  [listener]",
) -> None:
    """创建并启动 HTTP listener；先清掉同名残留，保证可重复执行。

    固定 listener 名会跨场景复用，前一次异常退出可能留下同名条目；这里先
    stop/delete 兜底，再创建，失败时让调用方拿到真实的 API 错误。
    """
    from lib.cli import listener_create, listener_delete, listener_start, listener_stop

    for cleanup in (listener_stop, listener_delete):
        try:
            cleanup(cli, name)
        except Exception:
            pass
    print(f"{log_prefix} creating HTTP listener {name!r} on port {port}")
    listener_create(
        cli, name, "http", **http_listener_kwargs(port, env, agent_type=agent_type)
    )
    listener_start(cli, name)


def resolve_listener_row_status(lsnr: dict) -> str:
    """Return lowercased lifecycle status for a row from :func:`lib.cli.listener_list`.

    The teamserver API nests status under ``state.status``; ``red-cell-cli
    listener list`` normally flattens to top-level ``status``. Autotest
    cleanup accepts both so we never skip ``listener_stop`` when a row is
    missing the flat field.
    """
    st = lsnr.get("status")
    if st is not None and st != "":
        return str(st).lower()
    state = lsnr.get("state")
    if isinstance(state, dict) and state.get("status") is not None:
        return str(state["status"]).lower()
    return ""


def collect_env_listener_bind_ports(env: dict) -> frozenset[int]:
    """Return TCP ports declared under ``[listeners]`` in env.toml (autotest range).

    Used for pre-flight logging and optional matching; integer fields only
    (``smb_pipe`` and similar strings are ignored).
    """
    raw = env.get("listeners")
    if not isinstance(raw, dict):
        return frozenset()
    out: set[int] = set()
    for v in raw.values():
        if isinstance(v, int) and 0 < v < 65536:
            out.add(v)
    return frozenset(out)
