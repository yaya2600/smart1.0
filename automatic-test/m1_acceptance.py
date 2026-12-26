#!/usr/bin/env python3
"""m1_acceptance.py — SmartLink M1 损伤链路 10 分钟自动验收入口。

与手工版 ``screen_udp_acceptance.py run`` 的区别：本入口会自动拉起 SmartLink
与 Specter，并用本机 UDP 中继注入双向 100ms±20ms（约 200ms RTT）+ 3% 丢包，
不需要管理员权限配置 clumsy / netem，也不需要操作员手工打开屏幕页。

职责边界：
- 解析并校验验收参数（默认 10 分钟、每分钟采样一次）；
- 参数通过 ``SMARTLINK_M1_*`` 环境变量交给 ``test.py --scenario 41`` 执行；
- 场景结束时归档 ``stats.md`` / ``stats.json`` / ``resources.csv`` 到输出目录。

用法示例：
    python automatic-test/m1_acceptance.py
    python automatic-test/m1_acceptance.py run --duration-minutes 10
    python automatic-test/m1_acceptance.py --dry-run
    python automatic-test/m1_acceptance.py --duration-minutes 0.2 \
        --sample-interval-minutes 0.05 --out automatic-test/runs/m1-smoke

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

from lib.m1_acceptance import (  # noqa: E402
    DEFAULT_IMPAIR_DELAY_MS,
    DEFAULT_IMPAIR_JITTER_MS,
    DEFAULT_IMPAIR_LOSS,
    DEFAULT_IMPAIR_SEED,
    DEFAULT_M1_DURATION_MINUTES,
    DEFAULT_M1_SAMPLE_INTERVAL_MINUTES,
    M1Settings,
    describe_impairment,
    settings_dict,
    settings_to_env,
    validate_m1_settings,
)

TEST_PY = _HERE / "test.py"


def build_arg_parser() -> argparse.ArgumentParser:
    """构造命令行解析器；默认值即 10 分钟 M1 验收口径。"""
    parser = argparse.ArgumentParser(
        description="SmartLink 屏幕 UDP M1 损伤链路自动验收（200ms RTT + 3% 丢包，10 分钟）",
        epilog="退出码：0=PASS，1=FAIL，2=参数错误",
    )
    parser.add_argument(
        "--duration-minutes",
        type=float,
        default=DEFAULT_M1_DURATION_MINUTES,
        help="验收时长（分钟），默认 10",
    )
    parser.add_argument(
        "--sample-interval-minutes",
        type=float,
        default=DEFAULT_M1_SAMPLE_INTERVAL_MINUTES,
        help="资源采样间隔（分钟），默认 1",
    )
    parser.add_argument(
        "--impair-delay-ms",
        type=float,
        default=DEFAULT_IMPAIR_DELAY_MS,
        help="单方向基础延迟（毫秒），默认 100（双向约 200ms RTT）",
    )
    parser.add_argument(
        "--impair-jitter-ms",
        type=float,
        default=DEFAULT_IMPAIR_JITTER_MS,
        help="单方向抖动（毫秒），默认 20",
    )
    parser.add_argument(
        "--impair-loss",
        type=float,
        default=DEFAULT_IMPAIR_LOSS,
        help="单方向丢包率（0~1），默认 0.03（3%%）",
    )
    parser.add_argument(
        "--impair-seed",
        type=int,
        default=DEFAULT_IMPAIR_SEED,
        help="损伤随机种子，默认 37（与场景 37 一致）",
    )
    parser.add_argument("--out", default=None, help="报告输出目录，默认 automatic-test/runs/m1-acceptance-<时间戳>")
    parser.add_argument("--app-path", type=Path, default=None, help="SmartLink.exe 路径")
    parser.add_argument("--app-profile", type=Path, default=None, help="profile 路径")
    parser.add_argument(
        "--config-dir", type=Path, default=None, help="配置目录（默认 automatic-test/config）"
    )
    parser.add_argument("--dry-run", action="store_true", help="只校验参数并打印计划，不启动进程")
    return parser


def settings_from_args(args: argparse.Namespace) -> M1Settings:
    """把 argparse 结果转成 ``M1Settings`` 并校验。"""
    settings = M1Settings(
        duration_minutes=args.duration_minutes,
        sample_interval_minutes=args.sample_interval_minutes,
        impair_delay_ms=args.impair_delay_ms,
        impair_jitter_ms=args.impair_jitter_ms,
        impair_loss=args.impair_loss,
        impair_seed=args.impair_seed,
        out_dir=args.out,
    )
    validate_m1_settings(settings)
    return settings


def build_test_py_argv(args: argparse.Namespace) -> list[str]:
    """构造真正执行场景 41 的 test.py 子进程参数。"""
    argv = [sys.executable, str(TEST_PY), "--scenario", "41", "--skip-unit"]
    if args.app_path is not None:
        argv += ["--app-path", str(args.app_path)]
    if args.app_profile is not None:
        argv += ["--app-profile", str(args.app_profile)]
    if args.config_dir is not None:
        argv += ["--config-dir", str(args.config_dir)]
    return argv


def build_child_env(settings: M1Settings, command_line: str) -> dict[str, str]:
    """写好环境变量并记录可读执行命令（报告「执行命令」行）。"""
    env = dict(os.environ)
    env.update(settings_to_env(settings))
    env["SMARTLINK_M1_COMMAND"] = command_line
    return env


def format_command_line(argv: list[str]) -> str:
    """把 argv 格式化成一行的可读命令。"""
    if os.name == "nt":
        return subprocess.list2cmdline(argv)
    return shlex.join(argv)


def normalize_argv(argv: list[str] | None) -> list[str]:
    """允许沿用 ``screen_udp_acceptance.py run`` 习惯在首位写 ``run``。"""
    raw = list(sys.argv[1:] if argv is None else argv)
    if raw and raw[0] == "run":
        return raw[1:]
    if raw and raw[0] == "parse":
        raise ValueError("m1_acceptance.py 会自动产出报告，不支持 parse 子命令；复用旧日志请用 screen_udp_acceptance.py parse")
    return raw


def main(argv: list[str] | None = None) -> int:
    """CLI 入口：校验参数后转交 test.py 场景 41。"""
    try:
        normalized = normalize_argv(argv)
    except ValueError as exc:
        print(f"[ERROR] {exc}", file=sys.stderr)
        return 2
    parser = build_arg_parser()
    args = parser.parse_args(normalized)
    try:
        settings = settings_from_args(args)
    except ValueError as exc:
        print(f"[ERROR] {exc}", file=sys.stderr)
        return 2
    child_argv = build_test_py_argv(args)
    command_line = "python " + format_command_line(
        [str(_HERE / "m1_acceptance.py")] + normalized
    )
    if args.dry_run:
        print("M1 验收参数校验通过：")
        for key, value in settings_dict(settings).items():
            print(f"  {key} = {value}")
        print("损伤链路：" + describe_impairment(settings))
        print("将执行：" + " ".join(child_argv))
        return 0
    env = build_child_env(settings, command_line)
    print(f"[m1] 启动验收：{command_line}")
    print(f"[m1] 子进程：{' '.join(child_argv)}")
    try:
        completed = subprocess.run(child_argv, env=env)
    except OSError as exc:
        print(f"[ERROR] 无法启动 test.py: {exc}", file=sys.stderr)
        return 2
    return completed.returncode


if __name__ == "__main__":
    sys.exit(main())
