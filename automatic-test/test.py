#!/usr/bin/env python3
"""
test.py — Red Cell C2 automated end-to-end test harness.

Uses red-cell-cli to drive the full teamserver → agent flow against real
target machines (Linux and/or Windows).

Usage:
    python3 test.py --scenario all
    python3 test.py --scenario 01 02 04
    python3 test.py --scenario all --target linux
    python3 test.py --dry-run

Config:
    config/env.toml      — teamserver URL + credentials
    config/targets.toml  — test machine SSH details (gitignored)
"""

from __future__ import annotations

import argparse
import atexit
import importlib
import importlib.util
import json
import os
import re
import shutil
import subprocess
import sys
import threading
import time
import unittest
from concurrent.futures import ThreadPoolExecutor
from urllib.parse import urlparse
from dataclasses import dataclass, replace
from pathlib import Path

# Ensure lib/ is importable
sys.path.insert(0, str(Path(__file__).parent))

from lib import ScenarioSkipped
from lib.cli import CliConfig, CliError, status as cli_status
from lib.config import (
    ConfigError,
    load_env,
    load_targets,
    make_cli_config_from_parsed,
    parse_env_config,
    TimeoutsConfig,
    timeouts_to_env_dict,
)
from lib.deploy import TargetConfig, WFP_RESTART_THRESHOLD, cleanup_windows_harness_work_dir, configure_deploy_timeouts, disable_wer, disable_windows_firewall, drain_werfault, reboot_windows_vm, sweep_leftover_agent_processes, wfp_preflight_cleanup
from lib.teamserver_monitor import configure_teamserver_ssh_connect_timeout
from lib.wait import configure_wait_defaults
from lib.openssl_probe import find_openssl, run_openssl
from lib.failure_diagnostics import (
    build_failure_diagnostic_report,
    create_run_dir,
    write_run_summary,
    write_scenario_diag_bundle,
    write_scenario_failure_file,
)


# ── Config loading ───────────────────────────────────────────────────────────
# ``load_env`` / ``load_targets`` live in ``lib.config`` (schema validation).


def make_target(cfg: dict) -> TargetConfig:
    return TargetConfig(
        host=cfg["host"],
        port=cfg.get("port", 22),
        user=cfg["user"],
        work_dir=cfg["work_dir"],
        key=cfg.get("key", ""),
        display=cfg.get("display", ""),
        platform=cfg.get("platform", "linux"),
        np_pool_threshold_bytes=cfg.get("np_pool_threshold_bytes"),
    )


def _windows_harness_cleanup_targets(
    windows: TargetConfig | None,
    windows2: TargetConfig | None,
) -> list[tuple[str, TargetConfig]]:
    """Return configured Windows targets that use a Windows-style ``work_dir`` path."""

    out: list[tuple[str, TargetConfig]] = []
    for label, t in (("windows", windows), ("windows2", windows2)):
        if t is None:
            continue
        if t.platform == "windows":
            out.append((label, t))
    return out


# ── Toolchain pre-flight ─────────────────────────────────────────────────────

_TOOLCHAIN_TOOLS = [
    ("x86_64-w64-mingw32-gcc", ["x86_64-w64-mingw32-gcc", "--version"]),
    ("nasm",                   ["nasm", "--version"]),
    # 注意：openssl 不放在这里。它只服务 scenario 13 的 AES-256-CTR 与证书
    # 指纹推导，缺了应让该场景跳过，而不是阻断 payload 构建场景。
    # 相关探测见 check_openssl_preflight()，由 check_toolchain 一并调用。
]


def _payload_scenario_ids(scenarios_dir: Path) -> frozenset[str]:
    """Return IDs of every scenario file that calls payload_build_and_fetch.

    Scans scenario source text so the set stays accurate automatically as new
    payload-building scenarios are added without requiring manual updates here.
    """
    ids: set[str] = set()
    for p in sorted(scenarios_dir.glob("[0-9][0-9]_*.py")):
        if "payload_build_and_fetch" in p.read_text(encoding="utf-8"):
            ids.add(p.stem[:2])
    return frozenset(ids)


#: 判断 teamserver 是否运行在本机的主机名白名单（用于选择工具链探测位置）。
_LOCAL_TEAMSERVER_HOSTS = frozenset({"127.0.0.1", "::1", "localhost"})


def _remote_toolchain_probe(env) -> dict[str, tuple[bool, str]] | None:
    """在远端 teamserver 上探测 payload 构建工具链。

    payload build 由 teamserver 执行，编译器必须装在 teamserver 机器上；
    当 teamserver 不在本机时，本地 ``shutil.which`` 的结论与构建能力无关。
    返回 ``{工具名: (是否存在, 版本/错误)}``；未配置远端 SSH 时返回 ``None``，
    由调用方回退到本地探测。
    """
    ts = getattr(env, "teamserver", None) if env is not None else None
    if ts is None or not (ts.host and ts.ssh_user and ts.ssh_key):
        return None
    server_host = ""
    try:
        server_host = urlparse(env.server.url).hostname or ""
    except ValueError:
        server_host = ""
    # URL 主机与 SSH 主机一致且是本机时，本地探测才是准确的。
    if ts.host in _LOCAL_TEAMSERVER_HOSTS or server_host in _LOCAL_TEAMSERVER_HOSTS:
        return None

    remote_cmd = (
        "for t in x86_64-w64-mingw32-gcc nasm; do "
        'if command -v "$t" >/dev/null 2>&1; then '
        'echo "OK $t $($t --version 2>&1 | head -n1)"; '
        'else echo "MISSING $t"; fi; done'
    )
    cmd = [
        "ssh",
        "-p", str(ts.ssh_port or 22),
        "-o", "StrictHostKeyChecking=no",
        "-o", "BatchMode=yes",
        "-o", "ConnectTimeout=10",
        "-i", ts.ssh_key,
        f"{ts.ssh_user}@{ts.host}",
        remote_cmd,
    ]
    try:
        result = subprocess.run(cmd, capture_output=True, timeout=30)
    except (OSError, subprocess.TimeoutExpired) as exc:
        print(
            f"  ! 远端工具链探测失败（{ts.host}）：{exc}\n"
            "    跳过本地探测：payload 构建在 teamserver 上执行。"
        )
        return None
    if result.returncode != 0:
        detail = result.stderr.decode(errors="replace").strip()
        print(f"  ! 远端工具链探测失败（{ts.host}，退出码 {result.returncode}）：{detail}")
        return None
    status: dict[str, tuple[bool, str]] = {}
    for line in result.stdout.decode(errors="replace").splitlines():
        if line.startswith("OK "):
            _, name, *rest = line.split(" ", 2)
            status[name] = (True, rest[0] if rest else "present")
        elif line.startswith("MISSING "):
            status[line.split(" ", 1)[1]] = (False, "")
    return status or None


def check_toolchain(selected_ids: set[str], scenarios_dir: Path | None = None,
                    env=None) -> bool:
    """Return True if all required toolchain tools are present.

    Only checks when at least one payload-building scenario is selected.
    Prints a clear, actionable error for each missing tool so the operator
    knows exactly what to install before retrying.

    *scenarios_dir* defaults to the ``scenarios/`` directory next to this
    file; pass an explicit path in tests to point at a temporary directory.

    *env* 为 ``EnvConfig`` 时可识别远端 teamserver：payload 由 teamserver
    构建，此时工具链必须在 teamserver 主机上，而不是运行 test.py 的机器。
    """
    if scenarios_dir is None:
        scenarios_dir = Path(__file__).parent / "scenarios"

    payload_scenarios = _payload_scenario_ids(scenarios_dir)
    if not (selected_ids & payload_scenarios):
        return True  # no payload scenarios selected — nothing to check

    print(f"\n{'─' * 60}")
    print("  Toolchain pre-flight")
    print(f"{'─' * 60}")

    remote = _remote_toolchain_probe(env)
    if remote is not None:
        ts = env.teamserver
        print(f"  在远端 teamserver 上探测：{ts.ssh_user}@{ts.host}")
        all_ok = True
        for name, _cmd in _TOOLCHAIN_TOOLS:
            present, detail = remote.get(name, (False, ""))
            if present:
                print(f"  ✓ {name}: present ({detail})")
            else:
                install = {"x86_64-w64-mingw32-gcc": "mingw-w64", "nasm": "nasm"}.get(name, name)
                print(
                    f"  ✗ {name}: not found\n"
                    f"    在 teamserver 上安装：apt install {install}\n"
                    f"    Payload builds will fail without this tool."
                )
                all_ok = False
        check_openssl_preflight()
        return all_ok

    all_ok = True
    for name, cmd in _TOOLCHAIN_TOOLS:
        if shutil.which(cmd[0]) is None:
            _install = {"x86_64-w64-mingw32-gcc": "mingw-w64", "nasm": "nasm"}.get(name, name)
            print(
                f"  ✗ {name}: not found\n"
                f"    Install it with: apt install {_install}\n"
                f"    Payload builds will fail without this tool."
            )
            all_ok = False
            continue
        try:
            subprocess.run(cmd, check=True, capture_output=True)
            print(f"  ✓ {name}: present")
        except subprocess.CalledProcessError as exc:
            print(
                f"  ✗ {name}: returned exit code {exc.returncode}\n"
                f"    {exc.stderr.decode(errors='replace').strip()}"
            )
            all_ok = False

    # openssl 单独探测：只服务 scenario 13，缺失时警告而不阻断。
    check_openssl_preflight()

    return all_ok


def check_openssl_preflight() -> bool:
    """探测 openssl 并在缺失时打印可操作的安装提示。

    openssl 提供 scenario 13 的 AES-256-CTR 加解密与证书指纹推导，缺了应让
    该场景明确跳过，而不是抛 FileNotFoundError 记成 ERROR，也不该阻断其他
    场景 —— 因此返回 False 不代表 run 必须中止，仅作信息提示。
    """
    exe = find_openssl()
    if exe is None:
        print(
            "  ! openssl: not found (probed PATH and common Windows install dirs)\n"
            "    Linux: apt install openssl\n"
            "    Windows: openssl ships with Git for Windows at\n"
            "      C:\\Program Files\\Git\\usr\\bin\\openssl.exe\n"
            "    Scenario 13 (protocol compliance) will be skipped."
        )
        return False
    print(f"  ✓ openssl: present ({exe})")
    return True


# ── SSH target pre-flight ────────────────────────────────────────────────────

def _ssh_deploy_scenario_ids(scenarios_dir: Path) -> frozenset[str]:
    """Return IDs of every scenario that deploys payloads via SSH.

    Scans scenario source text for ``from lib.deploy import`` so the set stays
    accurate automatically as new deploy scenarios are added.
    """
    ids: set[str] = set()
    for p in sorted(scenarios_dir.glob("[0-9][0-9]_*.py")):
        if "from lib.deploy import" in p.read_text(encoding="utf-8"):
            ids.add(p.stem[:2])
    return frozenset(ids)


def check_ssh_targets(
    targets: list,
    selected_ids: set,
    scenarios_dir: Path | None = None,
) -> None:
    """Run SSH pre-flight connectivity checks for all configured targets.

    Only checks when at least one SSH-deploy scenario is selected.
    Prints a pass/fail line per target but does NOT abort for connectivity
    failures (:class:`lib.deploy.DeployError`) — those are recorded and
    individual scenarios raise :class:`lib.ScenarioSkipped` when they find the
    target unreachable.  Unexpected harness errors (non-DeployError exceptions)
    re-raise immediately and halt the entire run.

    Any target that fails the pre-flight is registered with
    :func:`lib.deploy.mark_host_unreachable` so that per-scenario
    ``preflight_ssh()`` calls short-circuit to ``ScenarioSkipped`` without
    making additional SSH attempts (avoids 3 × ConnectTimeout-second retry
    loops when the VM is TCP-firewalled / packet-dropping).

    *targets* is a list of ``(label, TargetConfig | None)`` pairs.
    *scenarios_dir* defaults to the ``scenarios/`` directory next to this
    file; pass an explicit path in tests to point at a temporary directory.
    """
    if scenarios_dir is None:
        scenarios_dir = Path(__file__).parent / "scenarios"

    deploy_scenarios = _ssh_deploy_scenario_ids(scenarios_dir)
    if not (selected_ids & deploy_scenarios):
        return

    from lib.deploy import DeployError, mark_host_unreachable, preflight_ssh

    print(f"\n{'─' * 60}")
    print("  SSH target pre-flight")
    print(f"{'─' * 60}")

    for label, target in targets:
        if target is None:
            print(f"  - {label}: not configured")
            continue
        try:
            preflight_ssh(target)
            print(f"  ✓ {label} ({target.host}): reachable")
        except DeployError as exc:
            print(f"  ✗ {label} ({target.host}): {exc}")
            mark_host_unreachable(target.host)
        except Exception as exc:
            # Not a connectivity failure — re-raise so QA sees the real defect
            # instead of silently skipping all scenarios for this host.
            raise RuntimeError(
                f"Unexpected harness error during preflight for {label} ({target.host})"
            ) from exc


# ── Unit tests ───────────────────────────────────────────────────────────────

TESTS_DIR = Path(__file__).parent / "tests"
REPO_ROOT = Path(__file__).resolve().parent.parent
REPO_TESTS_DIR = REPO_ROOT / "tests"
REPO_TEST_PATTERN = "test_*.py"


class _ModuleImportFailure(unittest.TestCase):
    """Proxy test case that records a module import error as a test failure.

    This mirrors how ``unittest.TestLoader`` handles import failures during
    discovery, ensuring that a broken repo-root test file surfaces as a failed
    test rather than an unhandled exception that aborts the harness.
    """

    def __init__(self, module_name: str, exc: BaseException) -> None:
        super().__init__("runTest")
        self._module_name = module_name
        self._exc = exc

    def runTest(self) -> None:  # noqa: N802
        raise self._exc

    def __str__(self) -> str:
        return f"LoadTestsFromModule ({self._module_name})"


def _load_repo_root_test_suite(loader: unittest.TestLoader) -> unittest.TestSuite:
    """Load repo-root ``tests/test_*.py`` modules into a single test suite.

    Import failures are caught and converted into failing ``TestCase`` entries
    so that the unit-test preflight returns a normal failed result instead of
    raising out of ``run_unit_tests()``.
    """
    suite = unittest.TestSuite()

    for path in sorted(REPO_TESTS_DIR.glob(REPO_TEST_PATTERN)):
        try:
            spec = importlib.util.spec_from_file_location(path.stem, path)
            if spec is None or spec.loader is None:
                raise ImportError(f"could not load test module from {path}")
            module = importlib.util.module_from_spec(spec)
            sys.modules[path.stem] = module
            spec.loader.exec_module(module)
            suite.addTests(loader.loadTestsFromModule(module))
        except Exception as exc:
            sys.modules.pop(path.stem, None)
            suite.addTest(_ModuleImportFailure(path.stem, exc))

    return suite


def run_unit_tests() -> bool:
    """Discover and run unit tests under autotest and repo-root ``tests/``.

    Returns ``True`` if all tests passed, ``False`` otherwise.
    """
    loader = unittest.TestLoader()
    suite = unittest.TestSuite()
    suite.addTests(loader.discover(start_dir=str(TESTS_DIR), pattern="test_*.py"))
    suite.addTests(_load_repo_root_test_suite(loader))

    print(f"\n{'─' * 60}")
    print("  Unit tests (automatic-test/tests + repo-root tests/)")
    print(f"{'─' * 60}")

    runner = unittest.TextTestRunner(verbosity=2, stream=sys.stdout)
    result = runner.run(suite)

    if result.wasSuccessful():
        print(f"  ✓ {result.testsRun} unit test(s) passed")
    else:
        failures = len(result.failures) + len(result.errors)
        print(f"  ✗ {failures} unit test(s) failed (ran {result.testsRun})")

    return result.wasSuccessful()


# ── Scenario discovery ───────────────────────────────────────────────────────

SCENARIOS_DIR = Path(__file__).parent / "scenarios"

def discover_scenarios() -> dict[str, Path]:
    """Return ordered dict of scenario_id → module path."""
    scenarios = {}
    for p in sorted(SCENARIOS_DIR.glob("[0-9][0-9]_*.py")):
        sid = p.stem[:2]
        scenarios[sid] = p
    return scenarios


def _scenario_windows_required(path: Path) -> bool:
    """Return the scenario's ``WINDOWS_REQUIRED`` attribute (default ``False``).

    Loads only the module-level attributes — does not call ``run()``.
    """
    spec = importlib.util.spec_from_file_location(path.stem, path)
    mod = importlib.util.module_from_spec(spec)
    try:
        spec.loader.exec_module(mod)
    except Exception:
        return False
    return bool(getattr(mod, "WINDOWS_REQUIRED", False))


# ── Runner ───────────────────────────────────────────────────────────────────

# ── 场景并行调度 ─────────────────────────────────────────────────────────────

# 每个场景占用的共享资源。两条轨道只有“资源集合完全不相交”才允许同时运行；
# 未登记的场景一律当作独占（宁可不并行，也不能让两个场景抢同一个靶机或端口）。
SCENARIO_RESOURCES: dict[str, frozenset[str]] = {
    # 01 只创建/删除临时 operator，不建 listener、不碰靶机。
    "01": frozenset({"rbac:operators"}),
    # 02/13 抢占 protocol_probe_port，双跑会报 Address already in use。
    "02": frozenset({"listener:protocol_probe", "listener:dns"}),
    "13": frozenset({"listener:protocol_probe"}),
    # 03/12 都要走载荷构建器，12 另有独立 listener 与 operator。
    "03": frozenset({"listener:payload_build", "build:payload"}),
    "12": frozenset({"listener:rbac", "build:payload", "rbac:operators"}),
    # 04/06/07/08/11/14/15/19/21/22/23/24 都会碰 Linux 靶机。
    "04": frozenset({"target:linux", "listener:linux", "build:payload"}),
    "06": frozenset({"target:linux", "target:windows", "build:payload"}),
    "07": frozenset({"target:linux", "target:windows", "build:payload"}),
    "08": frozenset({"target:linux", "target:windows", "listener:linux", "build:payload"}),
    "11": frozenset(
        {"target:linux", "target:windows", "listener:linux", "listener:windows", "build:payload"}
    ),
    "14": frozenset({"target:linux", "listener:stress", "build:payload"}),
    "15": frozenset({"target:linux", "listener:dns", "build:payload"}),
    "19": frozenset(
        {"target:linux", "target:windows", "listener:linux", "listener:windows", "build:payload"}
    ),
    "21": frozenset({"target:linux", "listener:linux", "build:payload"}),
    "22": frozenset({"target:linux", "listener:linux", "build:payload"}),
    "23": frozenset({"target:linux", "listener:linux", "build:payload"}),
    "24": frozenset({"target:linux", "listener:linux", "build:payload"}),
    # 05/09/10/17/20 会碰 Windows 靶机。
    "05": frozenset({"target:windows", "listener:windows", "build:payload"}),
    "09": frozenset({"target:windows", "listener:windows", "build:payload"}),
    "10": frozenset({"target:windows", "listener:windows", "build:payload"}),
    "17": frozenset({"target:windows", "listener:windows", "build:payload"}),
    "20": frozenset({"target:windows", "listener:dns", "build:payload"}),
    # 18 只复用已有 agent 走 session 管道，但会被 14/19/21-24 的 pkill 打断。
    "18": frozenset({"target:linux"}),
}

# 允许放到后台轨道的候选场景：只读 teamserver 状态、不部署 agent、不碰载荷缓存。
# 即便登记在这里，也必须先通过“与其它所有场景资源不相交”的检查。
PARALLEL_BACKGROUND_CANDIDATES: frozenset[str] = frozenset({"01", "13"})


def plan_background_track(
    selected: list[tuple[str, Path]], jobs: int,
) -> list[tuple[str, Path]]:
    """选出可以放到后台轨道的场景（最多 ``jobs - 1`` 个）。

    判定标准：场景在 :data:`PARALLEL_BACKGROUND_CANDIDATES` 中，且它的资源集合
    与本次运行中其它所有场景的资源集合都不相交。任何信息缺失都退回串行。
    """
    if jobs < 2 or len(selected) < 2:
        return []
    if any(sid not in SCENARIO_RESOURCES for sid, _ in selected):
        return []

    resources = {sid: SCENARIO_RESOURCES[sid] for sid, _ in selected}
    background: list[tuple[str, Path]] = []
    for sid, path in selected:
        if sid not in PARALLEL_BACKGROUND_CANDIDATES:
            continue
        mine = resources[sid]
        others: set[str] = set()
        for other_sid, other_res in resources.items():
            if other_sid != sid:
                others |= other_res
        if mine & others:
            continue
        background.append((sid, path))
        if len(background) >= jobs - 1:
            break
    return background


@dataclass
class RunContext:
    cli: CliConfig
    linux: TargetConfig | None
    windows: TargetConfig | None
    windows2: TargetConfig | None
    env: dict
    timeouts: TimeoutsConfig
    dry_run: bool
    #: When false, payload matrix scenarios use serial ``--wait`` builds (``--no-parallel``).
    payload_parallel: bool = True
    #: Matrix scenarios set this during each agent pass (failure diagnostics only).
    #: Must not be mutated from ``ThreadPoolExecutor`` workers — set only on the main
    #: thread (e.g. immediately before ``future.result()`` with a known label).
    scenario_active_pass: str | None = None
    #: Root directory for wire-corpus capture (set by --capture-corpus).
    #: When None, corpus capture is disabled.
    corpus_dir: Path | None = None
    #: Active CorpusCapture for the currently-running scenario.
    #: Created by run_scenario; available to scenarios via ctx.corpus_capture.
    corpus_capture: object | None = None
    #: Set to True when WFP pool exhaustion survives mpssvc restart (VM reboot required).
    #: Mixed scenarios (no WINDOWS_REQUIRED) use this to skip Windows-agent passes only,
    #: preserving Linux-agent pass coverage.
    windows_degraded: bool = False


_RATE_LIMIT_EXIT_CODE = 6
_RATE_LIMIT_DEFAULT_WAIT_SECS = 60
_RATE_LIMIT_MAX_WAITS = 3


def _parse_retry_after(exc: CliError) -> int:
    """Extract Retry-After seconds from a rate-limit CliError message."""
    m = re.search(r"retry after Some\((\d+)\)", str(exc))
    if m:
        return int(m.group(1))
    return _RATE_LIMIT_DEFAULT_WAIT_SECS


def _wait_out_rate_limit(cli_cfg: CliConfig) -> None:
    """If the server is rate-limiting us, sleep until the window resets."""
    for attempt in range(_RATE_LIMIT_MAX_WAITS):
        try:
            cli_status(cli_cfg)
            return
        except CliError as exc:
            if exc.exit_code != _RATE_LIMIT_EXIT_CODE:
                return
            wait = _parse_retry_after(exc)
            print(
                f"  [RATE LIMIT] waiting {wait}s before next scenario "
                f"(attempt {attempt + 1}/{_RATE_LIMIT_MAX_WAITS})..."
            )
            time.sleep(wait)


class _TeeTextIO:
    """把写入转发给真实流，并按当前线程把文本记进对应的场景捕获器。

    全局只安装一次（多个并行轨道共享同一个 ``sys.stdout``/``sys.stderr``），
    所以这里不再持有回调，而是让捕获器按 ``threading.get_ident()`` 自行认领。
    """

    __slots__ = ("_channel", "_real")

    def __init__(self, real, channel: str) -> None:
        self._real = real
        self._channel = channel

    def write(self, s: str) -> int:
        if s:
            capture = _capture_for_current_thread()
            if capture is not None:
                capture.record(self._channel, str(s), self._real)
                # 启用行前缀的轨道已经自己写回真实流，这里不再重复输出。
                if capture.prefixed:
                    return len(s)
        return self._real.write(s)

    def flush(self) -> None:
        self._real.flush()

    def __getattr__(self, name: str):
        return getattr(self._real, name)


# 并行轨道共享同一对 sys.stdout/sys.stderr，靠下面这些全局结构区分归属。
_CAPTURE_LOCK = threading.RLock()
#: 当前激活的捕获器，按进入顺序排列（第 0 个通常是主轨道）。
_CAPTURE_ACTIVE: list["_ScenarioStreamCapture"] = []
#: 线程 id → 该线程自己的捕获器栈（支持同一线程内嵌套）。
_CAPTURE_OWNER: dict[int, list["_ScenarioStreamCapture"]] = {}
#: 安装 tee 之前的原始流，最后一个捕获器退出时还原。
_CAPTURE_ORIGINAL: dict[str, object] = {}
#: 多个轨道可能同时写真实流，整行输出需要串行化，避免半行交错。
_CAPTURE_EMIT_LOCK = threading.Lock()


def _capture_for_current_thread() -> "_ScenarioStreamCapture | None":
    """返回当前线程应该记入的捕获器；没有归属时回落到主轨道。"""
    tid = threading.get_ident()
    with _CAPTURE_LOCK:
        stack = _CAPTURE_OWNER.get(tid)
        if stack:
            return stack[-1]
        if not _CAPTURE_ACTIVE:
            return None
        if len(_CAPTURE_ACTIVE) == 1:
            return _CAPTURE_ACTIVE[0]
        # 并行时，场景内部派生的子线程（例如 CLI 读取线程）没有自己的捕获器，
        # 归到主轨道，避免把主轨道的输出错记到后台轨道。
        main_id = threading.main_thread().ident
        for capture in _CAPTURE_ACTIVE:
            if capture.owner_thread_id == main_id:
                return capture
        return _CAPTURE_ACTIVE[0]


class _ScenarioStreamCapture:
    """捕获 stdout/stderr 尾部；支持多轨道并行和按行前缀。

    ``prefix`` 为 None 时行为与单轨道版本完全一致（原样透传真实流）；
    设置前缀后，只有完整行会带前缀写出，未换行的残留部分在退出时补写。
    """

    __slots__ = (
        "_err",
        "_lock",
        "_max_chars",
        "_out",
        "_owner_thread_id",
        "_pending",
        "_prefix",
        "_real_err",
        "_real_out",
    )

    def __init__(self, max_chars: int = 24_576, prefix: str | None = None) -> None:
        self._max_chars = max_chars
        self._out = ""
        self._err = ""
        self._pending = {"out": "", "err": ""}
        self._prefix = prefix
        self._owner_thread_id = 0
        self._real_out = None
        self._real_err = None
        self._lock = threading.Lock()

    @property
    def prefixed(self) -> bool:
        """是否启用行前缀（并行轨道使用）。"""
        return self._prefix is not None

    @property
    def owner_thread_id(self) -> int:
        """创建该捕获器的线程 id（用于子线程归属回落）。"""
        return self._owner_thread_id

    def __enter__(self) -> "_ScenarioStreamCapture":
        with _CAPTURE_LOCK:
            # 真实流要取 tee 内部的那一层：并行时 sys.stdout 已经是 tee。
            self._real_out = getattr(sys.stdout, "_real", sys.stdout)
            self._real_err = getattr(sys.stderr, "_real", sys.stderr)
            if not _CAPTURE_ACTIVE:
                _CAPTURE_ORIGINAL["out"] = sys.stdout
                _CAPTURE_ORIGINAL["err"] = sys.stderr
                sys.stdout = _TeeTextIO(sys.stdout, "out")
                sys.stderr = _TeeTextIO(sys.stderr, "err")
            self._out = ""
            self._err = ""
            self._pending = {"out": "", "err": ""}
            self._owner_thread_id = threading.get_ident()
            _CAPTURE_ACTIVE.append(self)
            _CAPTURE_OWNER.setdefault(self._owner_thread_id, []).append(self)
        return self

    def record(self, channel: str, chunk: str, real) -> None:
        """记录一段输出；启用前缀时同步把完整行写回真实流。"""
        rendered = ""
        with self._lock:
            if channel == "out":
                self._out = (self._out + chunk)[-self._max_chars :]
            else:
                self._err = (self._err + chunk)[-self._max_chars :]
            if self._prefix is None:
                return
            buffer = self._pending[channel] + chunk
            lines = buffer.split("\n")
            self._pending[channel] = lines.pop()
            rendered = "".join(f"{self._prefix}{line}\n" for line in lines)
        if rendered:
            with _CAPTURE_EMIT_LOCK:
                real.write(rendered)
                real.flush()

    def __exit__(self, exc_type, exc, tb) -> bool:
        with _CAPTURE_LOCK:
            tid = threading.get_ident()
            stack = _CAPTURE_OWNER.get(tid) or []
            if self in stack:
                stack.remove(self)
            if not stack:
                _CAPTURE_OWNER.pop(tid, None)
            if self in _CAPTURE_ACTIVE:
                _CAPTURE_ACTIVE.remove(self)
            if not _CAPTURE_ACTIVE:
                original_out = _CAPTURE_ORIGINAL.get("out")
                original_err = _CAPTURE_ORIGINAL.get("err")
                if original_out is not None:
                    sys.stdout = original_out
                if original_err is not None:
                    sys.stderr = original_err
                _CAPTURE_ORIGINAL.clear()
        if self._prefix is not None:
            with self._lock:
                tail_out = self._pending["out"]
                tail_err = self._pending["err"]
                self._pending["out"] = ""
                self._pending["err"] = ""
            with _CAPTURE_EMIT_LOCK:
                if tail_out and self._real_out is not None:
                    self._real_out.write(f"{self._prefix}{tail_out}\n")
                if tail_err and self._real_err is not None:
                    self._real_err.write(f"{self._prefix}{tail_err}\n")
        return False

    def tails(self) -> tuple[str, str]:
        with self._lock:
            return self._out, self._err


def _failure_diag_kwargs(ctx: RunContext, cap: _ScenarioStreamCapture | None) -> dict:
    """Keyword arguments for :func:`build_failure_diagnostic_report` from harness state."""
    out_tail: str | None = None
    err_tail: str | None = None
    if cap is not None:
        out, err = cap.tails()
        if out.strip():
            out_tail = out
        if err.strip():
            err_tail = err
    return {
        "scenario_active_pass": ctx.scenario_active_pass,
        "scenario_stdout_tail": out_tail,
        "scenario_stderr_tail": err_tail,
    }


def _write_diag_bundle(
    ctx: RunContext,
    run_dir: Path,
    scenario_id: str,
    cap: _ScenarioStreamCapture | None,
) -> Path | None:
    """Write the per-scenario diagnostic bundle; return its path or None on error."""
    out_tail: str | None = None
    err_tail: str | None = None
    if cap is not None:
        out, err = cap.tails()
        if out.strip():
            out_tail = out
        if err.strip():
            err_tail = err
    try:
        return write_scenario_diag_bundle(
            run_dir,
            scenario_id,
            ctx,
            harness_stdout=out_tail,
            harness_stderr=err_tail,
        )
    except Exception as exc:  # noqa: BLE001
        print(f"  [diag] bundle write failed (non-fatal): {exc}")
        return None


def _setup_corpus_capture(ctx: RunContext, scenario_id: str, mod: object) -> None:
    """Initialise ``ctx.corpus_capture`` for the current scenario when corpus capture is active.

    The agent type is read from the scenario module's ``CORPUS_AGENT_TYPE`` attribute when
    present; otherwise it defaults to ``"phantom"`` (the primary Linux scenario agent).
    Scenarios that use a different agent type should declare::

        CORPUS_AGENT_TYPE = "demon"   # at module level

    This function is a no-op when ``ctx.corpus_dir`` is None.
    """
    if ctx.corpus_dir is None:
        return
    from lib.capture import CorpusCapture
    agent_type: str = getattr(mod, "CORPUS_AGENT_TYPE", "phantom")
    ctx.corpus_capture = CorpusCapture(ctx.corpus_dir, agent_type, scenario_id)


def _flush_corpus_capture(ctx: RunContext) -> None:
    """Write ``session.keys.json`` stub and clear ``ctx.corpus_capture``.

    The key fields are all null until the teamserver HTTP capture middleware
    (``red-cell-c2-00hf1``) is merged.  Always called after a scenario finishes
    (pass, skip, or fail) when corpus capture is active.  Never raises — errors
    are printed and swallowed so the original scenario exception is not masked.
    """
    if ctx.corpus_capture is None:
        return
    try:
        keys_path = ctx.corpus_capture.write_session_keys()
        pkt_count = ctx.corpus_capture.packet_count()
        print(
            f"  [corpus] {pkt_count} packet(s) captured → {ctx.corpus_capture.output_dir}"
        )
        print(f"  [corpus] session keys stub → {keys_path}")
    except Exception as exc:  # noqa: BLE001
        print(f"  [corpus] flush error (non-fatal): {exc}")
    finally:
        ctx.corpus_capture = None


def run_scenario(
    scenario_id: str, path: Path, ctx: RunContext, run_dir: Path,
    tag: str = "",
) -> tuple[str, Path | None]:
    """Load and run a scenario module.

    Returns ``(status, report_path)`` where *status* is one of:

        ``"passed"``  — scenario ran and all assertions succeeded
        ``"skipped"`` — scenario raised :class:`lib.ScenarioSkipped` (not a failure)
        ``"failed"``  — scenario raised any other exception

    *report_path* is set when a failed run wrote a failure file inside *run_dir*.
    """
    # 轨道标签：后台轨道给自己的每一行加前缀，避免与主轨道输出交错难读。
    label = f"[{tag}] " if tag else ""
    module_name = f"scenarios.{path.stem}"
    spec = importlib.util.spec_from_file_location(module_name, path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)

    print(f"\n{label}{'─' * 60}")
    print(f"{label}  Scenario {scenario_id}: {getattr(mod, 'DESCRIPTION', path.stem)}")
    print(f"{label}{'─' * 60}")

    if ctx.dry_run:
        print(f"{label}  [DRY RUN] skipping execution")
        return "passed", None

    ctx.scenario_active_pass = None
    _setup_corpus_capture(ctx, scenario_id, mod)

    _wait_out_rate_limit(ctx.cli)

    from lib.capture import CorpusCapturePatch
    _corpus_patch = (
        CorpusCapturePatch(ctx.corpus_capture)
        if ctx.corpus_capture is not None
        else None
    )

    start = time.monotonic()
    capture = _ScenarioStreamCapture(prefix=label or None)
    try:
        try:
            with capture:
                if _corpus_patch is not None:
                    with _corpus_patch:
                        mod.run(ctx)
                else:
                    mod.run(ctx)
        finally:
            _flush_corpus_capture(ctx)
        elapsed = time.monotonic() - start
        print(f"{label}  ✓ PASSED ({elapsed:.1f}s)")
        return "passed", None
    except ScenarioSkipped as exc:
        elapsed = time.monotonic() - start
        print(f"{label}  ~ SKIPPED ({elapsed:.1f}s): {exc}")
        return "skipped", None
    except CliError as exc:
        if exc.exit_code != _RATE_LIMIT_EXIT_CODE:
            elapsed = time.monotonic() - start
            print(f"{label}  ✗ FAILED ({elapsed:.1f}s): {exc}")
            title = getattr(mod, "DESCRIPTION", path.stem)
            text = build_failure_diagnostic_report(
                ctx,
                scenario_id,
                title,
                exc,
                log_lines=100,
                **_failure_diag_kwargs(ctx, capture),
            )
            print(text, end="")
            report_path = write_scenario_failure_file(
                run_dir, scenario_id, text
            )
            print(f"  Diagnostic report written to: {report_path}")
            diag_path = _write_diag_bundle(ctx, run_dir, scenario_id, capture)
            if diag_path:
                print(f"  Diagnostic bundle written to: {diag_path}")
            return "failed", report_path
        wait = _parse_retry_after(exc)
        elapsed = time.monotonic() - start
        print(
            f"{label}  [RATE LIMIT] hit during scenario ({elapsed:.1f}s), "
            f"waiting {wait}s and retrying once..."
        )
        time.sleep(wait)
        _wait_out_rate_limit(ctx.cli)
        start = time.monotonic()
        capture_retry = _ScenarioStreamCapture(prefix=label or None)
        try:
            with capture_retry:
                mod.run(ctx)
            elapsed = time.monotonic() - start
            print(f"{label}  ✓ PASSED on retry ({elapsed:.1f}s)")
            return "passed", None
        except ScenarioSkipped as exc2:
            elapsed = time.monotonic() - start
            print(f"{label}  ~ SKIPPED on retry ({elapsed:.1f}s): {exc2}")
            return "skipped", None
        except Exception as exc2:
            elapsed = time.monotonic() - start
            print(f"{label}  ✗ FAILED on retry ({elapsed:.1f}s): {exc2}")
            title = getattr(mod, "DESCRIPTION", path.stem)
            text = build_failure_diagnostic_report(
                ctx,
                scenario_id,
                title,
                exc2,
                log_lines=100,
                **_failure_diag_kwargs(ctx, capture_retry),
            )
            print(text, end="")
            report_path = write_scenario_failure_file(
                run_dir, scenario_id, text
            )
            print(f"  Diagnostic report written to: {report_path}")
            diag_path = _write_diag_bundle(ctx, run_dir, scenario_id, capture_retry)
            if diag_path:
                print(f"  Diagnostic bundle written to: {diag_path}")
            return "failed", report_path
    except Exception as exc:
        elapsed = time.monotonic() - start
        print(f"{label}  ✗ FAILED ({elapsed:.1f}s): {exc}")
        title = getattr(mod, "DESCRIPTION", path.stem)
        text = build_failure_diagnostic_report(
            ctx,
            scenario_id,
            title,
            exc,
            log_lines=100,
            **_failure_diag_kwargs(ctx, capture),
        )
        print(text, end="")
        report_path = write_scenario_failure_file(
            run_dir, scenario_id, text
        )
        print(f"  Diagnostic report written to: {report_path}")
        diag_path = _write_diag_bundle(ctx, run_dir, scenario_id, capture)
        if diag_path:
            print(f"  Diagnostic bundle written to: {diag_path}")
        return "failed", report_path


# ── Cert fingerprint auto-derive ─────────────────────────────────────────────

def _auto_derive_cert_fingerprint(cli_cfg: CliConfig) -> CliConfig:
    """Return a copy of *cli_cfg* with cert_fingerprint set from the server.

    When cert_fingerprint is not in env.toml, derive it via openssl so
    self-signed teamserver certs work without hardcoding machine-specific
    values.  Silently returns the original config if derivation fails (e.g.
    server not running yet, no openssl reachable — lib.openssl_probe probes
    PATH first and then the usual Windows install dirs).
    """
    from dataclasses import replace
    from urllib.parse import urlparse

    server = cli_cfg.server
    parsed = urlparse(server)
    host = parsed.hostname or "127.0.0.1"
    port = parsed.port or (443 if parsed.scheme in ("https", "wss") else 80)

    try:
        result = run_openssl(
            ["s_client", "-connect", f"{host}:{port}"],
            input=b"",
            capture_output=True,
            timeout=5,
        )
        fp_result = run_openssl(
            ["x509", "-noout", "-fingerprint", "-sha256"],
            input=result.stdout,
            capture_output=True,
            timeout=5,
        )
        fp_line = fp_result.stdout.decode().strip()
        # Expected: "SHA256 Fingerprint=XX:XX:..."
        if "=" in fp_line:
            fp = fp_line.split("=", 1)[1].replace(":", "").lower()
            if len(fp) == 64:
                return replace(cli_cfg, cert_fingerprint=fp)
    except Exception:
        pass

    return cli_cfg


_RUN_LOCK_PATH = Path(__file__).parent / ".autotest.lock"


def _pid_is_alive(pid: int) -> bool:
    """Return True if *pid* is a live process.

    Windows 的 ``os.kill(pid, 0)`` 会抛 ``OSError: [WinError 87] 参数错误``，
    既不是 ``ProcessLookupError`` 也不是 ``PermissionError``，导致崩溃退出前
    残留的锁文件无法按“陈旧锁”自动清理。这里在 Windows 上改用
    ``OpenProcess`` + ``GetExitCodeProcess``，POSIX 仍用 ``os.kill(pid, 0)``。
    """
    if os.name == "nt":
        import ctypes

        process_query_limited_information = 0x1000  # 只查询退出码所需的最小权限
        still_active = 259  # GetExitCodeProcess 表示进程仍在运行的值
        kernel32 = ctypes.windll.kernel32
        handle = kernel32.OpenProcess(process_query_limited_information, False, pid)
        if not handle:
            # 5 = ERROR_ACCESS_DENIED：进程存在但当前用户无权查询，按存活处理
            return kernel32.GetLastError() == 5
        try:
            exit_code = ctypes.c_ulong()
            if kernel32.GetExitCodeProcess(handle, ctypes.byref(exit_code)):
                return exit_code.value == still_active
            return False
        finally:
            kernel32.CloseHandle(handle)
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True


def _acquire_run_lock() -> None:
    """Write a PID lock file and abort if another test.py run is already live.

    Stale locks (PID no longer exists) are silently removed so a prior crash
    does not permanently block new runs.  The lock is released via atexit so
    normal exits, sys.exit(), and uncaught exceptions all clean up correctly.
    SIGKILL cannot be caught; remove .autotest.lock manually in that case.

    Lock acquisition uses open(path, 'x') which maps to O_CREAT|O_EXCL — atomic
    on all POSIX filesystems, eliminating the TOCTOU race of exists()+write_text().
    """
    try:
        with open(_RUN_LOCK_PATH, "x") as fd:  # atomic O_CREAT|O_EXCL
            fd.write(str(os.getpid()))
    except FileExistsError:
        raw = ""
        try:
            raw = _RUN_LOCK_PATH.read_text().strip()
            running_pid = int(raw)
        except (ValueError, OSError):
            running_pid = None

        if running_pid is not None:
            alive = _pid_is_alive(running_pid)

            if alive:
                print(
                    f"[ERROR] Another test.py run is already in progress (PID {running_pid}).\n"
                    f"        Lock file: {_RUN_LOCK_PATH}\n"
                    f"        Wait for it to finish, or remove the lock file manually if it is stale."
                )
                sys.exit(1)

        # Stale lock — remove and retry with atomic create
        _RUN_LOCK_PATH.unlink(missing_ok=True)
        try:
            with open(_RUN_LOCK_PATH, "x") as fd:  # atomic O_CREAT|O_EXCL
                fd.write(str(os.getpid()))
        except FileExistsError:
            # Lost the race even after removing the stale lock — another process
            # just created it between our unlink and our retry.
            print(
                f"[ERROR] Another test.py run started concurrently.\n"
                f"        Lock file: {_RUN_LOCK_PATH}\n"
                f"        Wait for it to finish, or remove the lock file manually if it is stale."
            )
            sys.exit(1)

    atexit.register(lambda: _RUN_LOCK_PATH.unlink(missing_ok=True))


# ── Main ─────────────────────────────────────────────────────────────────────

def main():
    parser = argparse.ArgumentParser(description="Red Cell C2 automated test harness")
    parser.add_argument(
        "--scenario", nargs="+", default=["all"],
        help="Scenario IDs to run (e.g. 01 04) or 'all'",
    )
    parser.add_argument(
        "--target", choices=["linux", "windows", "both"], default="both",
        help="Which target(s) to use for deploy scenarios",
    )
    parser.add_argument(
        "--dry-run", action="store_true",
        help="Validate config and discover scenarios without running them",
    )
    parser.add_argument(
        "--unit", action="store_true",
        help="Run only the unit tests in tests/ and exit",
    )
    parser.add_argument(
        "--skip-unit", action="store_true",
        help="Skip the unit-test pre-flight and go straight to scenarios",
    )
    parser.add_argument(
        "--no-parallel",
        action="store_true",
        help="Build payload matrix serially (payload build --wait) instead of "
        "detach+build-wait in parallel (for debugging hot spots)",
    )
    parser.add_argument(
        "--scenario-jobs",
        type=int,
        default=2,
        metavar="N",
        help="并行场景轨道数（1=完全串行）。只有资源集合不冲突的场景才会并行运行。",
    )
    parser.add_argument(
        "--config-dir", type=Path, default=Path(__file__).parent / "config",
        help="Path to config directory",
    )
    parser.add_argument(
        "--capture-corpus", type=Path, default=None, metavar="DIR",
        help="Record wire-corpus packets to DIR/<agent_type>/<scenario_id>/ "
             "(see lib/capture.py).  Requires red-cell-c2-00hf1 for full key export.",
    )
    parser.add_argument(
        "--allow-vm-reboot",
        action="store_true",
        help="Allow the harness to reboot the Windows target when the WFP pool "
             "is exhausted (default: report and skip Windows scenarios instead)",
    )
    args = parser.parse_args()

    # --unit: run only unit tests then exit (no scenarios, no config required)
    if args.unit:
        ok = run_unit_tests()
        sys.exit(0 if ok else 1)

    # Acquire a run-lock so concurrent test.py invocations cannot interfere
    # with each other's preflight listener cleanup or shared listener state.
    # Unit tests above are exempt — they do not touch infrastructure.
    _acquire_run_lock()

    config_dir = args.config_dir
    try:
        env = load_env(config_dir / "env.toml")
        targets_raw = load_targets(config_dir / "targets.toml")
    except ConfigError as exc:
        print(f"[ERROR] {exc}")
        sys.exit(1)

    env_cfg = parse_env_config(env)
    tmo = env_cfg.timeouts
    configure_deploy_timeouts(
        ssh_connect_secs=tmo.ssh_connect,
        scp_transfer_secs=tmo.scp_transfer,
        default_remote_cmd_secs=tmo.command_output,
    )
    configure_wait_defaults(
        poll_interval_secs=tmo.poll_interval,
        default_agent_checkin_secs=tmo.agent_checkin,
    )
    configure_teamserver_ssh_connect_timeout(tmo.ssh_connect)

    base_timeouts = env.get("timeouts")
    if not isinstance(base_timeouts, dict):
        base_timeouts = {}
    env = {**env, "timeouts": {**base_timeouts, **timeouts_to_env_dict(tmo)}}

    cli_cfg = make_cli_config_from_parsed(env_cfg, env)

    # Auto-discover CLI binary in target/release/ when not already on PATH.
    if not shutil.which(cli_cfg.binary):
        repo_root = Path(__file__).resolve().parent.parent
        candidate = repo_root / "target" / "release" / cli_cfg.binary
        # Windows 的 cargo 产物带 .exe，Path.is_file() 不会自动补扩展名，
        # 否则会误报 BINARY_NOT_FOUND 并把场景判为失败。
        if not candidate.is_file() and os.name == "nt":
            candidate = candidate.with_name(candidate.name + ".exe")
        if candidate.is_file():
            cli_cfg.binary = str(candidate)

    # When no cert_fingerprint is configured, auto-derive it from the server's
    # TLS certificate so self-signed certs work without hardcoding machine-
    # specific values in env.toml.
    if cli_cfg.cert_fingerprint is None:
        cli_cfg = _auto_derive_cert_fingerprint(cli_cfg)

    # Apply --target filter before constructing TargetConfig objects so that
    # an intentionally-incomplete stanza for the disabled target does not
    # trigger the key-validation ValueError before filtering takes effect.
    use_linux = args.target in ("linux", "both")
    use_windows = args.target in ("windows", "both")

    linux_target = make_target(targets_raw["linux"]) if (use_linux and "linux" in targets_raw) else None
    windows_target = make_target(targets_raw["windows"]) if (use_windows and "windows" in targets_raw) else None
    windows2_target = make_target(targets_raw["windows2"]) if (use_windows and "windows2" in targets_raw) else None

    corpus_dir: Path | None = None
    if args.capture_corpus is not None:
        corpus_dir = args.capture_corpus.resolve()
        corpus_dir.mkdir(parents=True, exist_ok=True)
        print(f"Corpus:   {corpus_dir}  (--capture-corpus active)")

    ctx = RunContext(
        cli=cli_cfg,
        linux=linux_target,
        windows=windows_target,
        windows2=windows2_target,
        env=env,
        timeouts=tmo,
        dry_run=args.dry_run,
        payload_parallel=not args.no_parallel,
        corpus_dir=corpus_dir,
    )

    all_scenarios = discover_scenarios()
    if not all_scenarios:
        print(f"[ERROR] No scenario files found in {SCENARIOS_DIR}")
        sys.exit(1)

    if "all" in args.scenario:
        selected = list(all_scenarios.items())
    else:
        selected = []
        for sid in args.scenario:
            sid = sid.zfill(2)
            if sid not in all_scenarios:
                print(f"[ERROR] Unknown scenario: {sid}")
                print(f"Available: {', '.join(all_scenarios.keys())}")
                sys.exit(1)
            selected.append((sid, all_scenarios[sid]))

    print(f"\nRed Cell C2 — automated test harness")
    print(f"Server:   {env['server']['url']}")
    print(f"Linux:    {linux_target.host if linux_target else 'disabled'}")
    print(f"Windows:  {windows_target.host if windows_target else 'disabled'}")
    print(f"Windows2: {windows2_target.host if windows2_target else 'disabled'}")
    print(f"Dry run:  {ctx.dry_run}")
    print(f"Scenarios: {', '.join(sid for sid, _ in selected)}")

    # Pre-flight: run unit tests before touching any infrastructure.
    # Skip when --skip-unit is given or when this is a dry run.
    if not ctx.dry_run and not args.skip_unit:
        if not run_unit_tests():
            print("\n[ERROR] Unit tests failed — aborting scenario run.")
            sys.exit(1)

    # Pre-flight: verify payload-build toolchain tools are present when any
    # payload scenario is selected.  A missing compiler or assembler produces
    # a cryptic build error deep inside scenario 03; catching it here gives
    # the operator a clear, actionable message before anything runs.
    if not ctx.dry_run:
        selected_ids = {sid for sid, _ in selected}
        if not check_toolchain(selected_ids, env=env_cfg):
            print(
                "\n[ERROR] Toolchain pre-flight failed — install the missing "
                "tools listed above and retry."
            )
            sys.exit(1)

    # Pre-flight: check SSH connectivity for all configured targets upfront so
    # unreachable hosts are reported before any scenario begins.  Does not abort
    # for connectivity failures (DeployError) — those are recorded and scenarios
    # raise ScenarioSkipped individually when a target they need is unreachable.
    # Unexpected harness errors (non-DeployError) re-raise and halt the run.
    if not ctx.dry_run:
        selected_ids = {sid for sid, _ in selected}
        check_ssh_targets(
            [
                ("linux", linux_target),
                ("windows", windows_target),
                ("windows2", windows2_target),
            ],
            selected_ids,
        )

    # Pre-flight: disable Windows Firewall (all profiles) and Defender NP, then sweep
    # leftover WFP firewall rules from prior test runs.
    #
    # Root cause of WFP pool exhaustion: Windows Firewall (FWPM_PROVIDER_MPSSVC_WF)
    # creates FWPM_GENERAL_CONTEXT objects that survive rule removal as zombie objects
    # in non-paged pool.  Disabling the firewall stops mpssvc from creating any of
    # these objects.  Set-MpPreference -EnableNetworkProtection Disabled is included
    # as belt-and-suspenders to suppress the NP callout driver WFP filters.
    # Both settings persist across reboots; calling them each run is idempotent.
    _wfp_preflight_degraded = False
    if not ctx.dry_run:
        _wfp_targets = _windows_harness_cleanup_targets(windows_target, windows2_target)
        if _wfp_targets:
            print(f"\n{'─' * 60}")
            print("  WFP preflight (disable Windows Firewall + NP + sweep leftover rules)")
            print(f"{'─' * 60}")
            _wfp_timeout = max(120, int(tmo.command_output))
            for _wlabel, _wtgt in _wfp_targets:
                print(f"  Target {_wlabel!r} ({_wtgt.host})")
                try:
                    disable_windows_firewall(_wtgt)
                    print(f"  [wfp-preflight] Windows Firewall disabled on {_wtgt.host}")
                except Exception as _fw_exc:
                    print(f"  [wfp-preflight] Firewall disable failed (non-fatal): {_fw_exc}")
                try:
                    disable_wer(_wtgt)
                    print(f"  [wfp-preflight] WER disabled on {_wtgt.host}")
                except Exception as _wer_exc:
                    print(f"  [wfp-preflight] WER disable failed (non-fatal): {_wer_exc}")
                _wfp_pre_result = wfp_preflight_cleanup(
                    _wtgt,
                    log_prefix="  [wfp-preflight]",
                    timeout=_wfp_timeout,
                    restart_threshold=WFP_RESTART_THRESHOLD,
                )
                if _wfp_pre_result is None:
                    _wfp_preflight_degraded = True
                    print(
                        f"\n  *** WFP preflight could not measure pool state"
                        f" for {_wlabel!r} ({_wtgt.host}) after retries — this is"
                        " NOT evidence of WFP exhaustion; Windows scenarios that"
                        " need this target are skipped."
                    )
                elif _wfp_pre_result.get("wfp_critical"):
                    print(
                        f"\n  *** WFP pool exhausted on {_wlabel!r} ({_wtgt.host}) —"
                        " mpssvc restart did not recover it."
                        " VM reboot required to drain WFP objects.\n"
                    )
                    if not args.allow_vm_reboot:
                        # 默认禁止自动重启：Windows 靶机常常就是开发者本机，
                        # 静默重启会打断用户工作，必须有显式开关才允许。
                        _wfp_preflight_degraded = True
                        print(
                            "  [wfp-reboot] auto-reboot disabled (pass"
                            " --allow-vm-reboot to permit rebooting the Windows"
                            " target) — skipping all Windows scenarios."
                        )
                        continue
                    _rebooted = reboot_windows_vm(
                        _wtgt,
                        log_prefix="  [wfp-reboot]",
                        reboot_timeout=180,
                    )
                    if _rebooted:
                        # Re-disable firewall and WER (persist across reboots, but run
                        # again as belt-and-suspenders) and re-run the WFP sweep.
                        try:
                            disable_windows_firewall(_wtgt)
                            print(
                                f"  [wfp-reboot] Windows Firewall re-disabled on {_wtgt.host}"
                            )
                        except Exception as _fw2_exc:
                            print(
                                f"  [wfp-reboot] Firewall disable (post-reboot) failed"
                                f" (non-fatal): {_fw2_exc}"
                            )
                        try:
                            disable_wer(_wtgt)
                        except Exception:
                            pass
                        _wfp_post_reboot = wfp_preflight_cleanup(
                            _wtgt,
                            log_prefix="  [wfp-post-reboot]",
                            timeout=_wfp_timeout,
                            restart_threshold=WFP_RESTART_THRESHOLD,
                        )
                        if _wfp_post_reboot is None:
                            _wfp_preflight_degraded = True
                            print(
                                f"\n  *** WFP post-reboot sweep could not measure"
                                f" pool state for {_wlabel!r} ({_wtgt.host}) after"
                                " retries — Windows scenarios that need this target"
                                " are skipped."
                            )
                        elif _wfp_post_reboot.get("wfp_critical"):
                            _wfp_preflight_degraded = True
                            print(
                                f"\n  *** WFP pool still exhausted on {_wlabel!r}"
                                f" ({_wtgt.host}) after VM reboot — skipping all Windows"
                                " scenarios."
                            )
                        else:
                            _npb = _wfp_post_reboot.get("npb_after", -1)
                            print(
                                f"  [wfp-reboot] Pool recovered after reboot on"
                                f" {_wtgt.host}"
                                + (
                                    f" (npb={_npb // (1024*1024)} MB)"
                                    if _npb >= 0
                                    else ""
                                )
                            )
                    else:
                        _wfp_preflight_degraded = True
                        print(
                            f"\n  *** VM reboot failed or timed out for {_wlabel!r}"
                            f" ({_wtgt.host}) — skipping all Windows scenarios."
                        )
                elif _wfp_pre_result.get("wfp_verify_failed") or _wfp_pre_result.get(
                    "wfp_verify_partial"
                ):
                    print(
                        f"  [wfp-preflight] pool state unverified on {_wlabel!r}"
                        f" ({_wtgt.host}): mpssvc restart could not be confirmed by"
                        " repeated measurements — continuing (not treated as critical)."
                    )

    # Pre-flight: clean up leftover listeners from prior runs.  Listeners
    # persisted in the teamserver's SQLite DB may still be bound to ports
    # that new scenarios need, causing cascading "Address already in use"
    # failures.  Stop and delete everything except the profile's default
    # listener.
    if not ctx.dry_run:
        from lib.cli import CliError, listener_delete, listener_list, listener_stop
        from lib.listeners import collect_env_listener_bind_ports, resolve_listener_row_status

        print(f"\n{'─' * 60}")
        print("  Listener cleanup (leftover from prior runs)")
        print(f"{'─' * 60}")
        autotest_bind_ports = collect_env_listener_bind_ports(env)
        if autotest_bind_ports:
            ports_txt = ", ".join(str(p) for p in sorted(autotest_bind_ports))
            print(f"  (env.toml [listeners] ports: {ports_txt})")
        try:
            for round_idx in range(1, 4):
                try:
                    existing = listener_list(cli_cfg)
                except CliError as exc:
                    print(f"  ✗ listener list failed: {exc}")
                    break
                if not isinstance(existing, list):
                    print(
                        f"  ✗ listener list returned {type(existing).__name__!r}, expected a list"
                    )
                    break
                to_clean = [lsnr for lsnr in existing if lsnr.get("name") != "default"]
                if not to_clean:
                    if round_idx == 1:
                        print("  (no non-default listeners — OK)")
                    break
                print(
                    f"  Pass {round_idx}/3: removing {len(to_clean)} non-default "
                    "listener(s) (SQLite may restore Running listeners from prior runs)"
                )
                for lsnr in to_clean:
                    name = lsnr.get("name", "")
                    if not name:
                        continue
                    st = resolve_listener_row_status(lsnr)
                    # Always stop before delete: stop is idempotent, and a missing/flat
                    # `status` field would otherwise skip stop while the OS socket stays bound.
                    try:
                        listener_stop(cli_cfg, name)
                    except CliError as exc:
                        print(f"  ✗ listener_stop({name!r}) failed: {exc}")
                    try:
                        listener_delete(cli_cfg, name)
                        detail = f" (list status={st!r})" if st else " (list status missing — still deleted)"
                        print(f"  ✓ cleaned up: {name}{detail}")
                    except CliError as exc:
                        print(f"  ✗ listener_delete({name!r}) failed: {exc}")
            # Final check so cascading port-in-use is visible in the log
            try:
                final = listener_list(cli_cfg)
            except CliError as exc:
                print(f"  ✗ final listener list failed: {exc}")
            else:
                if isinstance(final, list):
                    leftover = [r for r in final if r.get("name") != "default"]
                    if leftover:
                        names = ", ".join(repr(x.get("name", "?")) for x in leftover)
                        hint = ""
                        if autotest_bind_ports:
                            hint = (
                                " If bind errors persist, stop the teamserver, remove its SQLite "
                                "file for this profile, or clear listeners via the operator UI."
                            )
                        print(
                            f"  ✗ non-default listener(s) still present after cleanup: {names}.{hint}"
                        )
        except Exception as exc:
            print(f"  ✗ unexpected error during cleanup: {exc}")

    # Pre-flight: prune stale agents from prior aborted runs.  Without this,
    # sc12 and sc18 accumulated 400+ dead agents (red-cell-c2-r3csv), causing
    # agent-list pagination noise and skewing scenario pass/fail detection.
    if not ctx.dry_run:
        from lib.cli import CliError, agent_prune

        print(f"\n{'─' * 60}")
        print("  Agent prune (stale/dead agents from prior runs)")
        print(f"{'─' * 60}")
        try:
            result = agent_prune(cli_cfg, dead=True)
            pruned = result.get("pruned", 0)
            total_matched = result.get("total_matched", 0)
            failed = result.get("failed", 0)
            if total_matched == 0:
                print("  (no dead agents — OK)")
            else:
                status = f"  ✓ pruned {pruned}/{total_matched} dead agent(s)"
                if failed:
                    status += f" ({failed} failed to deregister)"
                print(status)
        except CliError as exc:
            print(f"  ✗ agent prune failed (non-fatal): {exc}")
        except Exception as exc:
            print(f"  ✗ unexpected error during agent prune (non-fatal): {exc}")

    if not ctx.dry_run:
        print(f"\n{'─' * 60}")
        print("  Windows work-dir cleanup (stale harness payloads)")
        print(f"{'─' * 60}")
        w_cleanup_targets = _windows_harness_cleanup_targets(windows_target, windows2_target)
        if not w_cleanup_targets:
            print("  (no Windows work_dir targets — skipped)")
        else:
            win_cleanup_timeout = max(90, int(tmo.command_output))
            for wlabel, wtgt in w_cleanup_targets:
                print(f"  Target {wlabel!r} ({wtgt.host}) {wtgt.work_dir!r}")
                cleanup_windows_harness_work_dir(
                    wtgt,
                    log_prefix="  [win-workdir]",
                    timeout=win_cleanup_timeout,
                )

    if not ctx.dry_run:
        # 遗留 agent 进程会持续重试过期会话，把出口 IP 的 ECDH 注册预算打满，
        # 导致本轮新 agent 无法注册。必须在任何场景启动前清空。
        print(f"\n{'─' * 60}")
        print("  Leftover payload process sweep (stale agents exhaust ECDH budget)")
        print(f"{'─' * 60}")
        sweep_targets: list[tuple[str, TargetConfig | None]] = [("linux", linux_target)]
        sweep_targets.extend(_windows_harness_cleanup_targets(windows_target, windows2_target))
        for slabel, stgt in sweep_targets:
            if stgt is None:
                continue
            print(f"  Target {slabel!r} ({stgt.host})")
            sweep_leftover_agent_processes(stgt, log_prefix="  [sweep]")

    automatic_test_root = Path(__file__).resolve().parent
    run_dir = create_run_dir(automatic_test_root)
    print(f"Run dir:  {run_dir}")

    # 载荷缓存必须在本轮第一次构建之前 flush：场景内的 flush 点位于 Rust agent
    # 构建前，若同场景先 Phantom 后 Specter，就会把 Phantom 刚编译好的产物删掉，
    # 下一场景只能重新冷编译（实测每轮多花约 100 秒）。
    if not ctx.dry_run:
        from lib.cli import flush_payload_cache_once

        flush_payload_cache_once(cli_cfg)

    _windows_required = {path: _scenario_windows_required(path) for _, path in selected}

    # 场景并行：只把“资源集合与本次其它所有场景都不相交”的候选挪到后台轨道，
    # 其余场景保持原有顺序串行执行（WFP 清扫、靶机重启、场景间 drain 只在主轨道做）。
    _background_selected = plan_background_track(selected, args.scenario_jobs)
    _background_ids = {sid for sid, _ in _background_selected}
    _serial_selected = [(sid, p) for sid, p in selected if sid not in _background_ids]
    if _background_selected:
        print(
            f"\nParallel: {', '.join(sid for sid, _ in _background_selected)}"
            f" → 后台轨道（与主轨道并行，日志行带 [bg] 前缀）"
        )
    elif args.scenario_jobs > 1:
        print("\nParallel: 本次选择没有资源不冲突的场景，全部串行执行")

    passed = failed = skipped = 0
    failure_reports: list[Path] = []
    # 每条场景的结果记录，收尾时写入 run_summary.json。历史问题：全部场景通过时
    # run 目录里一个文件都没有，看日志无法确认“这轮到底跑了什么”（run_120510）。
    outcome_records: list[dict[str, object]] = []

    # 后台轨道只有一列：场景之间仍按顺序执行，只与主轨道并行。
    _bg_pool = (
        ThreadPoolExecutor(max_workers=1, thread_name_prefix="scenario-bg")
        if _background_selected
        else None
    )
    _bg_futures: dict[object, str] = {}

    def _harvest_background(block: bool = False) -> None:
        """把后台场景结果计入总分；只在主线程调用，计数器无需加锁。"""
        nonlocal passed, failed, skipped
        for future in list(_bg_futures):
            if not block and not future.done():
                continue
            sid_bg = _bg_futures.pop(future)
            try:
                outcome_bg, report_bg = future.result()
            except BaseException as exc:  # noqa: BLE001
                print(f"  [parallel] 后台场景 {sid_bg} 异常退出: {exc}")
                outcome_bg, report_bg = "failed", None
            if outcome_bg == "passed":
                passed += 1
            elif outcome_bg == "skipped":
                skipped += 1
            else:
                failed += 1
            if report_bg is not None:
                failure_reports.append(report_bg)
            outcome_records.append(
                {
                    "scenario": sid_bg,
                    "track": "background",
                    "outcome": outcome_bg,
                    "report": str(report_bg) if report_bg is not None else None,
                }
            )

    if _bg_pool is not None:
        for _bg_sid, _bg_path in _background_selected:
            # 每轨一份 ctx 副本：corpus_capture / scenario_active_pass 都是可变字段，
            # 共用一份会让两轨互相覆盖失败诊断信息。
            _bg_ctx = replace(
                ctx,
                scenario_active_pass=None,
                corpus_capture=None,
                windows_degraded=_wfp_preflight_degraded,
            )
            _bg_futures[
                _bg_pool.submit(run_scenario, _bg_sid, _bg_path, _bg_ctx, run_dir, "bg")
            ] = _bg_sid
    # Set to True when WFP pool exhaustion survives mpssvc restart — requires VM reboot.
    # Seeded from pre-run preflight so exhaustion detected before the first scenario fires.
    _win_wfp_exhausted = _wfp_preflight_degraded
    for sid, path in _serial_selected:
        if _win_wfp_exhausted and _windows_required[path]:
            print(f"\n{'─' * 60}")
            print(f"  Scenario {sid}: [SKIPPED — WFP pool exhausted, Windows VM reboot required]")
            print(f"{'─' * 60}")
            skipped += 1
            continue

        # Propagate exhaustion state into ctx so mixed scenarios (no WINDOWS_REQUIRED)
        # can skip their Windows-agent passes while keeping Linux-agent passes running.
        ctx.windows_degraded = _win_wfp_exhausted

        outcome, report_path = run_scenario(sid, path, ctx, run_dir)
        outcome_records.append(
            {
                "scenario": sid,
                "track": "serial",
                "outcome": outcome,
                "report": str(report_path) if report_path is not None else None,
            }
        )
        if outcome == "passed":
            passed += 1
        elif outcome == "skipped":
            skipped += 1
        else:
            failed += 1
            if report_path is not None:
                failure_reports.append(report_path)

        _harvest_background()

        if not ctx.dry_run and sid != _serial_selected[-1][0]:
            # Brief inter-scenario drain to let the Linux VM recover from stress workloads
            # (e.g. sc14 concurrent agents) before the next scenario launches its payload.
            # Configurable via [timeouts] inter_scenario_drain_secs in env.toml (default 5).
            _drain = int(ctx.timeouts.inter_scenario_drain_secs)
            if _drain > 0:
                time.sleep(_drain)

            win_cleanup_timeout = max(90, int(tmo.command_output))
            for _, wtgt in _windows_harness_cleanup_targets(windows_target, windows2_target):
                cleanup_windows_harness_work_dir(
                    wtgt,
                    log_prefix="  [between-scenarios]",
                    timeout=win_cleanup_timeout,
                )
                # Per-scenario WFP sweep: removes agent-* rules (Windows-auto-created)
                # that cleanup_windows_harness_work_dir does not cover.
                _wfp_bs = wfp_preflight_cleanup(
                    wtgt,
                    log_prefix="  [between-scenarios][wfp]",
                    timeout=win_cleanup_timeout,
                    restart_threshold=WFP_RESTART_THRESHOLD,
                )
                drain_werfault(wtgt, log_prefix="  [between-scenarios][werfault-drain]")
                if _wfp_bs is None:
                    _win_wfp_exhausted = True
                    print(
                        "  [between-scenarios][wfp] WFP sweep could not measure pool"
                        f" state for {wtgt.host} after retries — this is NOT evidence"
                        " of exhaustion; remaining Windows scenarios will be skipped."
                    )
                elif _wfp_bs.get("wfp_critical"):
                    # mpssvc restart didn't help — attempt VM reboot mid-run to
                    # clear accumulated WFP/kernel objects before continuing.
                    print(
                        "  [between-scenarios][wfp] WFP pool critically exhausted"
                        f" on {wtgt.host} — VM reboot required to recover."
                    )
                    if not args.allow_vm_reboot:
                        # 同上：场景之间也不允许擅自重启靶机。
                        _win_wfp_exhausted = True
                        print(
                            "  [between-scenarios][reboot] auto-reboot disabled"
                            " (pass --allow-vm-reboot to permit rebooting the"
                            " Windows target) — remaining Windows scenarios will"
                            " be skipped."
                        )
                        continue
                    _bs_rebooted = reboot_windows_vm(
                        wtgt,
                        log_prefix="  [between-scenarios][reboot]",
                        reboot_timeout=180,
                    )
                    if _bs_rebooted:
                        try:
                            disable_windows_firewall(wtgt)
                        except Exception:
                            pass
                        try:
                            disable_wer(wtgt)
                        except Exception:
                            pass
                        _wfp_post_bs = wfp_preflight_cleanup(
                            wtgt,
                            log_prefix="  [between-scenarios][post-reboot][wfp]",
                            timeout=win_cleanup_timeout,
                            restart_threshold=WFP_RESTART_THRESHOLD,
                        )
                        if _wfp_post_bs is None:
                            print(
                                "  [between-scenarios][reboot] Post-reboot WFP sweep"
                                f" returned no result for {wtgt.host} — treating as"
                                " unrecovered, remaining Windows scenarios will be skipped."
                            )
                            _win_wfp_exhausted = True
                        elif _wfp_post_bs.get("wfp_critical"):
                            print(
                                "  [between-scenarios][reboot] Pool still exhausted"
                                f" after reboot on {wtgt.host} — remaining Windows"
                                " scenarios will be skipped."
                            )
                            _win_wfp_exhausted = True
                        else:
                            print(
                                "  [between-scenarios][reboot] Pool recovered"
                                f" after reboot on {wtgt.host} — continuing."
                            )
                    else:
                        print(
                            "  [between-scenarios][reboot] VM reboot failed"
                            f" or timed out for {wtgt.host} — remaining Windows"
                            " scenarios will be skipped."
                        )
                        _win_wfp_exhausted = True
                elif _wfp_bs.get("wfp_verify_failed") or _wfp_bs.get(
                    "wfp_verify_partial"
                ):
                    print(
                        "  [between-scenarios][wfp] pool state unverified on"
                        f" {wtgt.host}: mpssvc restart could not be confirmed by"
                        " repeated measurements — continuing (not treated as critical)."
                    )

    if _bg_pool is not None:
        _harvest_background(block=True)
        _bg_pool.shutdown(wait=True)

    total = passed + failed + skipped
    print(f"\n{'═' * 60}")
    skip_note = f", {skipped} skipped" if skipped else ""
    print(f"  Results: {passed} passed, {failed} failed{skip_note} out of {total} scenarios")
    if failure_reports:
        print("  Failure diagnostic reports:")
        for fp in failure_reports:
            print(f"    {fp}")
    print(f"{'═' * 60}\n")

    # run 目录摘要：让“通过但目录为空”的 run 也能自证跑过哪些场景。
    # 抽成 write_run_summary：写盘失败或结构损坏会抛 AssertionError，
    # 不再静默吞错，避免空目录被误判通过（run_120510 的根因）。
    try:
        write_run_summary(
            run_dir,
            finished_at=time.strftime("%Y-%m-%dT%H:%M:%S%z"),
            passed=passed,
            failed=failed,
            skipped=skipped,
            total=total,
            windows_wfp_degraded=bool(_wfp_preflight_degraded),
            scenarios=outcome_records,
        )
    except AssertionError as exc:
        print(f"  (run summary assertion failed: {exc})")
        sys.exit(1)
    except OSError as exc:
        print(f"  (run summary not written: {exc})")
        sys.exit(1)

    sys.exit(0 if failed == 0 else 1)


if __name__ == "__main__":
    main()
