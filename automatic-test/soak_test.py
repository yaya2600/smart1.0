#!/usr/bin/env python3
"""soak_test.py — SmartLink 30 分钟屏幕长跑衰老压测入口。

职责边界：
- 解析并校验长跑参数（默认 30 分钟、每 1 分钟采样）；
- 把参数写入 ``SMARTLINK_SOAK_*`` 环境变量，交给 ``test.py --scenario 40`` 执行
  既有 harness 的配置 / 启动 / 清理流程（不在本脚本重复拉起 SmartLink）；
- ``--dry-run`` 只打印解析后的参数、阈值与将执行的命令。

用法示例：
    python automatic-test/soak_test.py
    python automatic-test/soak_test.py --duration-minutes 1 --sample-interval-minutes 0.25 \
        --disconnect-minutes 0.5 --view-toggle-minutes 0.5 --out automatic-test/runs/soak-smoke

退出码：0 = PASS；1 = FAIL；2 = 参数错误。
"""

from __future__ import annotations

import argparse
import os
import shlex
import subprocess
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
if str(_HERE) not in sys.path:
    sys.path.insert(0, str(_HERE))

from lib.soak_monitor import (  # noqa: E402
    DEFAULT_DISCONNECT_MINUTES,
    DEFAULT_DISCONNECT_SECONDS,
    DEFAULT_MIN_FPS,
    DEFAULT_SAMPLE_INTERVAL_MINUTES,
    DEFAULT_SOAK_DURATION_MINUTES,
    DEFAULT_VIEW_CLOSED_SECONDS,
    DEFAULT_VIEW_TOGGLE_MINUTES,
    SoakSettings,
    settings_dict,
    settings_to_env,
    validate_soak_settings,
)
from lib.soak_report import SoakThresholds  # noqa: E402

TEST_PY = _HERE / "test.py"


def build_arg_parser() -> argparse.ArgumentParser:
    """构造命令行解析器；默认值即 30 分钟长跑口径。"""
    parser = argparse.ArgumentParser(
        description="SmartLink 屏幕长跑衰老压测（30 分钟长推流 + 周期断链/开关视图）",
        epilog="退出码：0=PASS，1=FAIL，2=参数错误",
    )
    parser.add_argument(
        "--duration-minutes",
        type=float,
        default=DEFAULT_SOAK_DURATION_MINUTES,
        help="长跑总时长（分钟），默认 30",
    )
    parser.add_argument(
        "--sample-interval-minutes",
        type=float,
        default=DEFAULT_SAMPLE_INTERVAL_MINUTES,
        help="采样间隔（分钟），默认 1",
    )
    parser.add_argument(
        "--disconnect-minutes",
        type=float,
        default=DEFAULT_DISCONNECT_MINUTES,
        help="每隔多少分钟做一次断链恢复，0 关闭，默认 5",
    )
    parser.add_argument(
        "--disconnect-seconds",
        type=float,
        default=DEFAULT_DISCONNECT_SECONDS,
        help="每次断链暂停中继的秒数，默认 10（须小于 25）",
    )
    parser.add_argument(
        "--view-toggle-minutes",
        type=float,
        default=DEFAULT_VIEW_TOGGLE_MINUTES,
        help="每隔多少分钟关闭并重开屏幕视图，0 关闭，默认 5",
    )
    parser.add_argument(
        "--view-closed-seconds",
        type=float,
        default=DEFAULT_VIEW_CLOSED_SECONDS,
        help="视图关闭后等待重开的秒数，默认 8（须小于 25）",
    )
    parser.add_argument(
        "--min-fps",
        type=float,
        default=DEFAULT_MIN_FPS,
        help="平均帧率下限，默认 5 fps",
    )
    parser.add_argument("--out", default=None, help="报告输出目录，默认 automatic-test/runs/soak-<时间戳>")
    parser.add_argument("--app-path", type=Path, default=None, help="SmartLink.exe 路径")
    parser.add_argument("--app-profile", type=Path, default=None, help="profile 路径")
    parser.add_argument(
        "--config-dir", type=Path, default=None, help="配置目录（默认 automatic-test/config）"
    )
    parser.add_argument("--dry-run", action="store_true", help="只校验参数并打印计划，不启动进程")
    return parser


def settings_from_args(args: argparse.Namespace) -> SoakSettings:
    """把 argparse 结果转成 ``SoakSettings`` 并校验。"""
    settings = SoakSettings(
        duration_minutes=args.duration_minutes,
        sample_interval_minutes=args.sample_interval_minutes,
        disconnect_minutes=args.disconnect_minutes,
        disconnect_seconds=args.disconnect_seconds,
        view_toggle_minutes=args.view_toggle_minutes,
        view_closed_seconds=args.view_closed_seconds,
        min_fps=args.min_fps,
        out_dir=args.out,
    )
    validate_soak_settings(settings)
    return settings


def build_test_py_argv(args: argparse.Namespace) -> list[str]:
    """构造真正执行场景 40 的 test.py 子进程参数。"""
    argv = [sys.executable, str(TEST_PY), "--scenario", "40", "--skip-unit"]
    if args.app_path is not None:
        argv += ["--app-path", str(args.app_path)]
    if args.app_profile is not None:
        argv += ["--app-profile", str(args.app_profile)]
    if args.config_dir is not None:
        argv += ["--config-dir", str(args.config_dir)]
    return argv


def build_child_env(settings: SoakSettings, command_line: str) -> dict[str, str]:
    """把参数写进环境变量并记录可读的执行命令（报告「执行命令」行）。"""
    env = dict(os.environ)
    env.update(settings_to_env(settings))
    env["SMARTLINK_SOAK_COMMAND"] = command_line
    return env


def format_command_line(argv: list[str]) -> str:
    """把 argv 格式化成一行的可读命令（Windows 风格由 list2cmdline 处理）。"""
    if os.name == "nt":
        return subprocess.list2cmdline(argv)
    return shlex.join(argv)


def main(argv: list[str] | None = None) -> int:
    """CLI 入口：校验参数后转交 test.py 场景 40。"""
    parser = build_arg_parser()
    args = parser.parse_args(argv)
    try:
        settings = settings_from_args(args)
    except ValueError as exc:
        print(f"[ERROR] {exc}", file=sys.stderr)
        return 2
    child_argv = build_test_py_argv(args)
    command_line = "python " + format_command_line(
        [str(_HERE / "soak_test.py")] + list(sys.argv[1:] if argv is None else argv)
    )
    if args.dry_run:
        print("长跑参数校验通过：")
        for key, value in settings_dict(settings).items():
            print(f"  {key} = {value}")
        thresholds = SoakThresholds(min_fps=settings.min_fps)
        print(
            "判定阈值："
            f" RSS≤{thresholds.rss_max_growth_mb}MB 句柄≤{thresholds.handles_max_growth} "
            f"GDI≤{thresholds.gdi_max_growth} USER≤{thresholds.user_max_growth} "
            f"SQLite≤{thresholds.sqlite_max_growth_mb}MB 平均fps≥{thresholds.min_fps}"
        )
        print("将执行：" + " ".join(child_argv))
        return 0
    env = build_child_env(settings, command_line)
    print(f"[soak] 启动长跑：{command_line}")
    print(f"[soak] 子进程：{' '.join(child_argv)}")
    try:
        completed = subprocess.run(child_argv, env=env)
    except OSError as exc:
        print(f"[ERROR] 无法启动 test.py: {exc}", file=sys.stderr)
        return 2
    return completed.returncode


if __name__ == "__main__":
    sys.exit(main())
