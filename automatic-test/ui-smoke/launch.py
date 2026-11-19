"""UI 冒烟启动器（Windows）。

作用：用固定参数拉起 target 里的 SmartLink.exe，让 Tauri WebView 打开 CDP 调试端口，
供同目录 ui-smoke-cdp.mjs 通过 127.0.0.1 连接后模拟点击。本脚本只负责"起进程 + 收日志"，
断言全部在 .mjs 里做。

路径规则：
- 仓库根 = 本文件上两级（automatic-test/ui-smoke/launch.py），因此可在任意工作目录运行；
- 运行产物（stdout.log / pid.txt）落在 gitignored 的 automatic-test/runs/ui-smoke/，
  不往源码目录写东西。

可覆盖的环境变量：
- UI_SMOKE_CDP_PORT       CDP 端口，默认 9333，必须与 ui-smoke-cdp.mjs 一致；
- SMARTLINK_EXE           指定 exe 路径，默认自动挑 target/debug 再退 target/release；
- UI_SMOKE_PROFILE        profile 路径，默认 profiles/autotest.yaotl；
- UI_SMOKE_TIMEOUT        最长运行秒数，默认 0 表示一直等到进程退出（Ctrl+C 会先关子进程）。

用法（建议在单独终端或后台窗口跑，跑完冒烟后关掉）：
    python automatic-test/ui-smoke/launch.py
    python automatic-test/ui-smoke/launch.py --timeout 900
"""

import argparse
import os
import subprocess
import sys
from pathlib import Path

# 仓库根：automatic-test/ui-smoke/launch.py 上两级
REPO_ROOT = Path(__file__).resolve().parents[2]
# 运行产物目录（已 gitignore，可随时整目录删除）
RUN_DIR = REPO_ROOT / "automatic-test" / "runs" / "ui-smoke"
# 冒烟默认用自动回归 profile（库里有 55 条离线会话，抽屉用例依赖它）
DEFAULT_PROFILE = REPO_ROOT / "profiles" / "autotest.yaotl"


def pick_exe() -> Path:
    """挑可执行文件：显式指定优先，否则 debug 优先、release 兜底。"""
    override = os.environ.get("SMARTLINK_EXE")
    if override:
        return Path(override).resolve()
    for rel in ("target/debug/SmartLink.exe", "target/release/SmartLink.exe"):
        candidate = REPO_ROOT / rel
        if candidate.is_file():
            return candidate
    # 两个都没有也先返回 debug 路径，让下面的存在性检查给出明确报错
    return REPO_ROOT / "target/debug/SmartLink.exe"


def main() -> int:
    parser = argparse.ArgumentParser(description="拉起带 CDP 端口的 SmartLink.exe 供 UI 冒烟使用")
    parser.add_argument("--timeout", type=int, default=int(os.environ.get("UI_SMOKE_TIMEOUT", "0")),
                        help="最长运行秒数，0 表示一直等到进程退出")
    args = parser.parse_args()

    exe = pick_exe()
    profile = Path(os.environ.get("UI_SMOKE_PROFILE", str(DEFAULT_PROFILE))).resolve()
    if not exe.is_file():
        print(f"找不到 SmartLink.exe: {exe}", file=sys.stderr)
        return 1
    if not profile.is_file():
        print(f"找不到 profile: {profile}", file=sys.stderr)
        return 1

    RUN_DIR.mkdir(parents=True, exist_ok=True)
    log_path = RUN_DIR / "stdout.log"
    pid_path = RUN_DIR / "pid.txt"

    # 复制当前环境后剔除会干扰启动的变量：RUST_LOG 会把日志级别打乱，
    # SMARTLINK_PROFILE 与 --profile 参数语义重复，保留容易造成"读的不是同一个库"。
    env = os.environ.copy()
    env.pop("RUST_LOG", None)
    env.pop("SMARTLINK_PROFILE", None)
    # 关掉 WebView 自带的下载/PDF/SmartScreen 浮层，并开 CDP 调试端口
    port = os.environ.get("UI_SMOKE_CDP_PORT", "9333")
    env["SMARTLINK_WEBVIEW_EXTRA_ARGS"] = (
        "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection"
        f" --remote-debugging-port={port}"
    )

    # cwd 指到运行产物目录，进程产生的相对路径文件也落在已忽略目录里
    log_file = open(log_path, "w", encoding="utf-8")
    proc = subprocess.Popen(
        [str(exe), "--profile", str(profile)],
        cwd=str(RUN_DIR),
        env=env,
        stdout=log_file,
        stderr=subprocess.STDOUT,
    )
    pid_path.write_text(str(proc.pid), encoding="utf-8")
    print(proc.pid, flush=True)
    print(f"CDP: http://127.0.0.1:{port}/json", flush=True)
    print(f"日志: {log_path}", flush=True)

    # 关键：这里等子进程结束，而不是 sleep 一段时间就退出。
    # 旧写法睡满 900 秒后 python 退出，SmartLink 却还活着，收尾时就成了占文件的孤儿进程。
    try:
        code = proc.wait(timeout=args.timeout or None)
    except subprocess.TimeoutExpired:
        print(f"达到 {args.timeout}s 上限，关闭 SmartLink", flush=True)
        proc.terminate()
        code = proc.wait(timeout=10)
    except KeyboardInterrupt:
        print("收到 Ctrl+C，关闭 SmartLink", flush=True)
        proc.terminate()
        code = proc.wait(timeout=10)
    finally:
        log_file.close()
        # pid.txt 只用于外部脚本做托底清理，正常退出就删掉，避免下次误读旧 pid
        try:
            pid_path.unlink()
        except FileNotFoundError:
            pass
    return code


if __name__ == "__main__":
    sys.exit(main())