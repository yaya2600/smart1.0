"""场景 31：Specter agent 回连与 checkin。

场景 30 只证明单 exe 自己能起来；这一条把真实 agent 接上去：启动临时
profile 的 listener → 拉起 Specter → 等 listener 上出现 ESTABLISHED →
再等 SQLite 的 ts_agents 落下第一条 agent 记录。

判定：
- 非 Windows、未解析到应用、运行目录缺失、50199 被占用、找不到 Specter
  产物、agents.available 没登记 specter → 跳过；
- 应用提前退出 / listener 或日志超时 / 90 秒内没有 ESTABLISHED /
  ts_agents 一直没有新增行 / Specter 提前退出 → 失败，并附两侧日志尾部
  与退出码；
- ESTABLISHED 出现 **且** ts_agents 行数 ≥ 1 → 通过；
- 配了 [app] 资源上限时，CPU / RSS 峰值超限 → 失败（未配上限，或主机
  不是回环又没给 SSH 凭据时只记录不判定）。

为什么两个都要：ESTABLISHED 只证明 TCP 三握完成，listener 仍可能因为头
布局或密钥不对，解包失败后回一个 fake 404，连接照样是 ESTABLISHED；只有
ts_agents 落库才说明 DEMON_INIT 真的被解析并建档。

为什么临时 profile 要注入 LegacyMode：Specter 走 Demon 兼容路径，信封头
是 size|magic|agent_id；不打开 LegacyMode 时 master 按 Archon 的
size|agent_id|magic 解析，会把 magic 当成 agent_id，checkin 必然 404。
注意 v2 已不消费 profile 的 Listeners 段，LegacyMode 的真实生效点是下面
seed 进数据库那一行的 legacy_mode 字段；profile 注入只为兼容 v1 路径。

启动同样分两段：先 bootstrap 建库（零 listener 只告警），再 seed 一条
created listener，正式启动才会打开 19200 并接受回连。
"""

from __future__ import annotations

import os
import subprocess
import sys
import time
from dataclasses import replace
from pathlib import Path

from lib import ScenarioSkipped
from lib.agent_checkin import (
    build_callback_url,
    build_specter_command,
    count_agents_in_sqlite,
    resolve_specter_exe,
    tail_text,
    wait_for_agent_row,
    wait_for_established,
)
from lib.app_boot import (
    SINGLE_INSTANCE_PORT,
    count_established,
    database_path_for,
    find_new_log_files,
    inject_listener_legacy_mode,
    inject_logging_block,
    parse_profile_listener_port,
    port_in_use,
    seed_listener_row,
    start_app,
    stop_process,
    wait_for_database,
    wait_for_log_line,
    wait_for_port_or_exit,
)
from lib.app_resource_monitor import (
    AppResourceMonitor,
    assert_resource_limits,
    format_samples_for_output,
    load_app_monitor_settings,
)
from lib.kcp_download import read_public_key_from_db, read_public_key_from_logs
from lib.wait import ScenarioFailed

DESCRIPTION = "Specter agent 回连与 checkin"
WINDOWS_REQUIRED = True

#: 启动等待的下限（秒）。与场景 30 一致，给 Tauri 壳冷启动留余量。
_MIN_BOOT_TIMEOUT_SECS = 60.0

#: 端口就绪之后再等 listener 日志的额外预算（秒）。
_LOG_GRACE_SECS = 30.0

#: ESTABLISHED 命中后，留给 ts_agents 落库的最短预算（秒）。
#: checkin 落库通常远快于这个值，下限只是防止 ESTABLISHED 用满预算后
#: 剩余时间为 0，把“已经在写库”误判成超时。
_MIN_AGENT_ROW_TIMEOUT_SECS = 5.0

#: 临时 profile 文件名与日志目录 / 前缀。
_TEMP_PROFILE_NAME = "profile.yaotl"
_LOG_DIR_NAME = "logs"
_LOG_PREFIX = "master-checkin"
#: bootstrap 段（只为建库）的日志前缀，与正式段区分，避免筛错文件。
_BOOTSTRAP_LOG_PREFIX = "checkin-bootstrap"

#: 启动完成行（``app/src/core/boot/mod.rs``）；bootstrap 段只等这一行。
_BOOT_READY_LINE = "SmartLink 单进程核心已启动"

#: listener 就绪日志行（``edge/src/listeners/manager/lifecycle.rs``）。
_LISTENER_READY_LINE = "listener started"

#: 两侧 stdout 文件名；数据库路径统一由 database_path_for(run_dir) 推导。
_APP_STDOUT_NAME = "app-stdout.log"
_AGENT_STDOUT_NAME = "specter-stdout.log"
_BOOTSTRAP_STDOUT_NAME = "bootstrap-stdout.log"

#: seed 进数据库的 listener 名；名字只用于日志与状态表，唯一即可。
_SEEDED_LISTENER_NAME = "default"

#: Specter 进程映像名与 taskkill 超时（秒）。
_SPECTER_IMAGE = "specter.exe"
_KILL_TIMEOUT_SECS = 15.0


def _creation_flags() -> int:
    """Windows 下隐藏 Specter 的控制台窗口；其它平台返回 0。"""
    return getattr(subprocess, "CREATE_NO_WINDOW", 0)


def _specter_env() -> dict[str, str]:
    """给 Specter 一份干净环境。

    先删掉 harness 可能残留的 RUST_LOG（调试级别会产生大量无关输出），
    再固定成 INFO，保证失败时 stdout 里有启动与回连的关键行。
    """
    env = dict(os.environ)
    env.pop("RUST_LOG", None)
    env["RUST_LOG"] = "info"
    return env


def _kill_stale_specter() -> None:
    """best-effort 清掉上一轮残留的 Specter。

    Specter 用进程级互斥量做单例：残留实例会让新进程立刻以退出码 0 消失，
    场景随后只能看到“端口一直没有 ESTABLISHED”，很难定位。taskkill 找不到
    进程时返回非 0，这是正常情况，静默忽略。
    """
    try:
        subprocess.run(
            ["taskkill", "/F", "/IM", _SPECTER_IMAGE],
            capture_output=True,
            text=True,
            timeout=_KILL_TIMEOUT_SECS,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        print(f"  [warn] 清理残留 Specter 失败（忽略）: {exc}")


def _describe_failure(
    exc: Exception,
    *,
    agent_stdout: Path,
    log_dir: Path,
    since: float,
    app_proc,
    agent_proc,
) -> str:
    """把异常与两侧现场拼成一条可复制的失败信息。"""
    app_exit = app_proc.poll() if app_proc is not None else "未启动"
    agent_exit = agent_proc.poll() if agent_proc is not None else "未启动"
    lines = [
        str(exc),
        f"应用退出码: {app_exit}",
        f"Specter 退出码: {agent_exit}",
    ]
    agent_tail = tail_text(agent_stdout)
    if agent_tail:
        lines.append("--- Specter stdout 尾部 ---")
        lines.append(agent_tail)
    try:
        app_logs = find_new_log_files(log_dir, _LOG_PREFIX, since)
    except OSError:
        app_logs = []
    if app_logs:
        app_tail = tail_text(app_logs[-1])
        if app_tail:
            lines.append(f"--- {app_logs[-1].name} 尾部 ---")
            lines.append(app_tail)
    return "\n".join(lines)


def run(ctx) -> None:
    """两段式拉起单 exe 与 Specter，验证 listener 上出现 ESTABLISHED 连接。"""
    if sys.platform != "win32":
        raise ScenarioSkipped("Specter 是 Windows 可执行文件，非 Windows 主机跳过回连场景")
    if ctx.app is None:
        raise ScenarioSkipped("未解析到 SmartLink 可执行文件或 profile，跳过回连场景")
    if ctx.run_dir is None:
        raise ScenarioSkipped("运行目录未初始化，跳过回连场景")
    if port_in_use(SINGLE_INSTANCE_PORT):
        raise ScenarioSkipped(
            f"端口 {SINGLE_INSTANCE_PORT} 已被占用，可能已有 SmartLink 实例在运行"
        )
    available = (ctx.env.get("agents") or {}).get("available") or []
    if "specter" not in available:
        raise ScenarioSkipped("env.toml 的 [agents].available 未登记 specter，跳过回连场景")

    repo_root = Path(__file__).resolve().parent.parent.parent
    specter_exe = resolve_specter_exe(repo_root)
    if specter_exe is None:
        raise ScenarioSkipped("未找到 Specter 可执行文件（target 下的 release / debug 产物）")

    run_dir = Path(ctx.run_dir)
    source_text = Path(ctx.app.profile_path).read_text(encoding="utf-8")
    listener_port = parse_profile_listener_port(source_text)
    log_dir = run_dir / _LOG_DIR_NAME
    log_dir.mkdir(parents=True, exist_ok=True)
    temp_profile = run_dir / _TEMP_PROFILE_NAME
    # 先注入日志块，再打开 Demon 头兼容；两步都只改临时副本，不动仓库 profile。
    # v2 不读这两段，真实生效点分别是 SMARTLINK_LOG_* 环境变量与 DB seed。
    injected_text = inject_logging_block(source_text, str(log_dir), _LOG_PREFIX)
    injected_text = inject_listener_legacy_mode(injected_text)
    temp_profile.write_text(injected_text, encoding="utf-8", newline="\n")

    boot_timeout = max(float(ctx.timeouts.listener_startup), _MIN_BOOT_TIMEOUT_SECS)
    database_timeout = boot_timeout + _LOG_GRACE_SECS
    app_stdout = run_dir / _APP_STDOUT_NAME
    agent_stdout = run_dir / _AGENT_STDOUT_NAME
    bootstrap_stdout = run_dir / _BOOTSTRAP_STDOUT_NAME
    # 场景拉起的是本机 exe；配置里的 [app] / [teamserver] host 可能指向远端，
    # 这里强制回环口径，保证监控线程按 PID 直接采本机进程。
    settings = replace(load_app_monitor_settings(ctx.env), host="127.0.0.1")
    app_proc = None
    agent_proc = None
    monitor = None
    since = time.time()
    try:
        _kill_stale_specter()
        # ---- 第一段：bootstrap，只为让迁移把数据库建出来 ----
        # 库里没有 listener，preflight 只告警；不等 19200，等启动完成行与库就绪。
        bootstrap_since = time.time()
        with bootstrap_stdout.open("w", encoding="utf-8", newline="\n") as stdout_file:
            app_proc = start_app(
                ctx.app.exe_path,
                temp_profile,
                cwd=run_dir,
                stdout=stdout_file,
                extra_env={
                    "SMARTLINK_LOG_DIR": str(log_dir),
                    "SMARTLINK_LOG_PREFIX": _BOOTSTRAP_LOG_PREFIX,
                },
            )
            wait_for_log_line(
                log_dir,
                _BOOTSTRAP_LOG_PREFIX,
                _BOOT_READY_LINE,
                since=bootstrap_since,
                timeout=database_timeout,
            )
            wait_for_database(run_dir, timeout=database_timeout)
        stop_process(app_proc, ports=(listener_port, SINGLE_INSTANCE_PORT))
        app_proc = None

        # ---- 第二段：seed created listener，正式启动并接 Specter ----
        seed_listener_row(
            database_path_for(run_dir),
            name=_SEEDED_LISTENER_NAME,
            bind_port=listener_port,
            callback_host="127.0.0.1",
        )

        since = time.time()
        with app_stdout.open("w", encoding="utf-8", newline="\n") as stdout_file:
            app_proc = start_app(
                ctx.app.exe_path,
                temp_profile,
                cwd=run_dir,
                stdout=stdout_file,
                extra_env={
                    "SMARTLINK_LOG_DIR": str(log_dir),
                    "SMARTLINK_LOG_PREFIX": _LOG_PREFIX,
                },
            )
            # 采样线程只挂正式段 pid：bootstrap 的冷启动峰值不代表回连负载。
            monitor = AppResourceMonitor(settings, pid=app_proc.pid)
            monitor.configure()
            monitor.start()
            wait_for_port_or_exit(
                app_proc, "127.0.0.1", listener_port, timeout=boot_timeout
            )
        wait_for_log_line(
            log_dir,
            _LOG_PREFIX,
            _LISTENER_READY_LINE,
            since=since,
            timeout=boot_timeout + _LOG_GRACE_SECS,
        )
        monitor.take_edge_sample("checkin_start")

        callback_url = build_callback_url("127.0.0.1", listener_port)
        public_key = read_public_key_from_logs(
            log_dir, _LOG_PREFIX, since, timeout=10.0
        ) or read_public_key_from_db(database_path_for(run_dir), _SEEDED_LISTENER_NAME)
        if not public_key:
            raise ScenarioFailed("日志与 ts_listener_keypairs 都没有取到 listener 公钥")
        command = build_specter_command(
            specter_exe,
            callback_url,
            listener_pub_key=public_key,
        )
        with agent_stdout.open("w", encoding="utf-8", newline="\n") as agent_out:
            agent_proc = subprocess.Popen(
                command,
                cwd=str(run_dir),
                env=_specter_env(),
                stdout=agent_out,
                stderr=subprocess.STDOUT,
                creationflags=_creation_flags(),
            )

        def _count(port: int) -> int:
            """每次采样前先看 agent 是否已经退出，避免空等满预算。"""
            exit_code = agent_proc.poll()
            if exit_code is not None:
                raise ScenarioFailed(f"Specter 提前退出，退出码 {exit_code}")
            return count_established(port)

        checkin_budget = float(ctx.timeouts.agent_checkin)
        deadline = time.monotonic() + checkin_budget
        established = wait_for_established(
            listener_port,
            timeout=checkin_budget,
            counter=_count,
        )

        def _count_rows(db_path) -> int | None:
            """落库轮询期间同样先看 agent 是否已经退出。"""
            exit_code = agent_proc.poll()
            if exit_code is not None:
                raise ScenarioFailed(f"Specter 提前退出，退出码 {exit_code}")
            return count_agents_in_sqlite(db_path)

        agent_rows = wait_for_agent_row(
            database_path_for(run_dir),
            timeout=max(deadline - time.monotonic(), _MIN_AGENT_ROW_TIMEOUT_SECS),
            counter=_count_rows,
        )
        monitor.take_edge_sample("checkin_end")
        if monitor.mode == "disabled":
            resource_note = f"资源监控已关闭（{monitor.disable_reason}）"
        else:
            resource_note = f"资源 {format_samples_for_output(monitor.samples)}"
            limit_errors = assert_resource_limits(
                settings,
                monitor.max_cpu,
                monitor.max_rss_kb,
                bool(monitor.samples),
            )
            if limit_errors:
                raise ScenarioFailed("；".join(limit_errors))
        print(
            f"  listener {listener_port} 上 ESTABLISHED={established}，"
            f"ts_agents 行数={agent_rows}，{resource_note}"
        )
    except Exception as exc:
        raise ScenarioFailed(
            _describe_failure(
                exc,
                agent_stdout=agent_stdout,
                log_dir=log_dir,
                since=since,
                app_proc=app_proc,
                agent_proc=agent_proc,
            )
        ) from exc
    finally:
        if monitor is not None:
            monitor.stop()
        if agent_proc is not None:
            stop_process(agent_proc)
        if app_proc is not None:
            stop_process(app_proc, ports=(listener_port, SINGLE_INSTANCE_PORT))
