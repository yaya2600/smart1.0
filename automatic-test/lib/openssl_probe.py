"""openssl 可执行文件探测：让 autotest 在没有 openssl 的机器上也能明确跳过。

背景
----
autotest 有两处依赖外部 ``openssl`` 二进制：

1. ``scenarios/13_protocol_compliance.py`` 用 ``openssl enc -aes-256-ctr``
   做 AES-256-CTR 加解密，构造 Demon 协议报文；
2. ``test.py`` 用 ``openssl s_client`` / ``openssl x509`` 从 teamserver
   自签证书推导 cert_fingerprint。

原实现直接写死 ``"openssl"`` 字样调用 ``subprocess.run``。在 Windows 开发机上
openssl 通常只随 Git for Windows 附带（``C:/Program Files/Git/usr/bin``），
默认 PATH 里并没有它，于是 scenario 13 的两个单元测试直接抛
``FileNotFoundError`` 报 ERROR，掩盖了真正的原因（缺工具，不是代码 bug）。

本模块把"openssl 在哪"收敛成单一探测入口：先查 PATH，再依次尝试几个
Windows 常见安装位置。找不到时返回 ``None``，由调用方决定是跳过还是降级，
而不是让 ``FileNotFoundError`` 冒泡成莫名的测试失败。

仍然坚持 autotest 的零第三方依赖原则：只用标准库，不引入 cryptography /
pycryptodome 等 pip 包。
"""

from __future__ import annotations

import os
import shutil
import subprocess
from pathlib import Path


# openssl 可执行文件名。Windows 上带 .exe 后缀，POSIX 上不带。
_OPENSSL_EXE_NAME = "openssl.exe" if os.name == "nt" else "openssl"

# Windows 上 openssl 的常见安装位置，按命中概率从高到低排列。
# Git for Windows 自带一套 openssl，是最普遍的来源，放在首位。
_KNOWN_WINDOWS_OPENSSL_DIRS = (
    "C:/Program Files/Git/usr/bin",
    "C:/Program Files/OpenSSL-Win64/bin",
    "C:/Program Files (x86)/OpenSSL-Win32/bin",
    "C:/ProgramData/chocolatey/bin",
)


class OpenSslMissing(RuntimeError):
    """探测不到可用的 openssl 二进制时抛出。

    继承 RuntimeError 是为了兼容旧调用方（原先 openssl 失败也是 RuntimeError）；
    新增的调用方应改用 :func:`find_openssl` 的 ``None`` 返回值做跳过判断。
    """


def find_openssl() -> str | None:
    """返回 openssl 可执行文件的绝对路径；找不到返回 ``None``。

    查找顺序：

    1. ``shutil.which("openssl")`` —— PATH 里有就用，这是 Linux/CI 的常态；
    2. 已知 Windows 安装位置逐个拼路径探测（仅 ``os.name == "nt"`` 时生效）。

    返回的路径可以直接作为 ``subprocess.run`` 的第一个参数。
    """
    found = shutil.which(_OPENSSL_EXE_NAME)
    if found:
        return found

    if os.name == "nt":
        for directory in _KNOWN_WINDOWS_OPENSSL_DIRS:
            candidate = Path(directory) / _OPENSSL_EXE_NAME
            if candidate.is_file():
                return str(candidate)

    return None


def openssl_cmd(args: list[str]) -> list[str]:
    """把 ``openssl <args>`` 拼成可执行命令列表。

    Raises:
        OpenSslMissing: 探测不到 openssl。调用方应捕获它并转为跳过。
    """
    exe = find_openssl()
    if exe is None:
        raise OpenSslMissing(
            "openssl 可执行文件未找到（PATH 与常见 Windows 安装位置均无）。"
            "Linux 上可执行 apt install openssl；"
            "Windows 上 openssl 通常随 Git for Windows 提供，"
            "位于 C:/Program Files/Git/usr/bin。"
        )
    return [exe, *args]


def run_openssl(args: list[str], **kwargs) -> subprocess.CompletedProcess:
    """执行 ``openssl <args>`` 并返回 CompletedProcess。

    找不到 openssl 时抛 :class:`OpenSslMissing`（而不是
    ``FileNotFoundError``），让调用方能区分"缺工具"与"工具执行失败"。
    """
    cmd = openssl_cmd(args)
    # 显式关闭 shell：openssl 路径含空格（如 Program Files），交给 subprocess
    # 的参数列表处理，避免引号转义问题。
    return subprocess.run(cmd, shell=False, **kwargs)
