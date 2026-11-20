#!/bin/bash
# install.sh — SmartLink 一键安装（单进程、单用户）
#
# 在 Ubuntu/Debian 上安装运行 SmartLink（原 teamserver + master 已合并为单进程）
# 所需的系统依赖，以及 Demon / Archon / Phantom / Specter 的构建工具链。
#
# 必须以 root 或 sudo 运行。
#
# 用法：
#   sudo ./install.sh                  # 全装运行环境 + agent 工具链（Python 默认不装）
#   sudo ./install.sh --teamserver     # 只装运行环境与 payload 构建链
#   sudo ./install.sh --agents         # 只装 Rust 交叉编译 target
#   sudo ./install.sh --python         # 只装测试环境（Python 3 + ssh / openssl；默认不装）

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

RED='\033[0;31m'; YELLOW='\033[1;33m'; GREEN='\033[0;32m'; BOLD='\033[1m'; NC='\033[0m'
ok()   { echo -e "${GREEN}[ok]${NC}    $*"; }
warn() { echo -e "${YELLOW}[warn]${NC}  $*"; }
fail() { echo -e "${RED}[fail]${NC}  $*"; }
info() { echo -e "${BOLD}[--]${NC}    $*"; }

# ── 参数解析 ──────────────────────────────────────────────────────────────────

INSTALL_RUNTIME=0
INSTALL_AGENTS=0
# 可选的 Python 测试环境：默认不装。最小化 Debian 自带没有 python3，
# 且 install.sh 自身不依赖 Python，只有显式 --python 时才拉取。
INSTALL_PYTHON=0

for arg in "$@"; do
    case "$arg" in
        --teamserver) INSTALL_RUNTIME=1 ;;
        --agents)     INSTALL_AGENTS=1 ;;
        --python)     INSTALL_PYTHON=1 ;;
        --help|-h)
            echo "用法: sudo $0 [--teamserver] [--agents] [--python]"
            echo "  （不带参数 = 全装运行环境 + agent 工具链；Python 需显式指定）"
            echo "  --teamserver  运行环境 + payload 构建链（nasm / MinGW / SQLite）"
            echo "  --agents      Rust 交叉编译 target（Phantom / Specter）"
            echo "  --python      Python 3.11+ 与 ssh / openssl（automatic-test 跑测用）"
            exit 0
            ;;
        *)
            fail "未知参数: $arg"
            echo "用法: sudo $0 [--teamserver] [--agents] [--python]"
            exit 1
            ;;
    esac
done

# 无参数时全装运行环境 + agent 工具链。
# Python 不参与这个默认值：它是可选的测试依赖，只在 --python 显式指定时安装。
if [[ "$INSTALL_RUNTIME" -eq 0 && "$INSTALL_AGENTS" -eq 0 && "$INSTALL_PYTHON" -eq 0 ]]; then
    INSTALL_RUNTIME=1
    INSTALL_AGENTS=1
fi

# ── root / 发行版检查 ─────────────────────────────────────────────────────────

if [[ "$EUID" -ne 0 ]]; then
    fail "必须以 root 或 sudo 运行。"
    echo "  执行: sudo $0 $*"
    exit 1
fi

if ! command -v apt-get &>/dev/null; then
    fail "未找到 apt-get。本安装脚本只支持 Ubuntu / Debian。"
    exit 1
fi

# ── 标题 ──────────────────────────────────────────────────────────────────────

echo ""
echo -e "${BOLD}=== SmartLink 安装器（单进程单用户） ===${NC}"
WHAT_INSTALLING=()
if [[ "$INSTALL_RUNTIME" -eq 1 ]]; then WHAT_INSTALLING+=("runtime"); fi
if [[ "$INSTALL_AGENTS"  -eq 1 ]]; then WHAT_INSTALLING+=("agent toolchains"); fi
if [[ "$INSTALL_PYTHON"  -eq 1 ]]; then WHAT_INSTALLING+=("python"); fi
info "安装内容: $(IFS='+'; echo "${WHAT_INSTALLING[*]}")"
echo ""

# ── 1. 系统包 ─────────────────────────────────────────────────────────────────

echo "--- 系统包 ---"

# 通用依赖：
#   ca-certificates / curl / wget —— 拉取构建产物与证书链
COMMON_PKGS=(
    ca-certificates
    curl
    wget
)

# 运行环境依赖：
#   nasm          —— Demon / Archon payload 的汇编器
#   libsqlite3-0  —— SQLite 运行时（sqlx）
#   sqlite3       —— SQLite CLI，用于巡检 profiles/*.sqlite（WAL checkpoint、表结构排查）
RUNTIME_PKGS=(
    nasm
    libsqlite3-0
    sqlite3
)

PKGS=("${COMMON_PKGS[@]}")
if [[ "$INSTALL_RUNTIME" -eq 1 ]]; then
    PKGS+=("${RUNTIME_PKGS[@]}")
fi

info "刷新包索引..."
apt-get update -qq

info "安装: ${PKGS[*]}"
apt-get install -y --no-install-recommends "${PKGS[@]}"
ok "系统包安装完成"

# ── 2. Python 测试环境（可选） ────────────────────────────────────────────────
#
# automatic-test/ 只用 Python 标准库，但 tomllib 从 3.11 才进标准库，所以要卡版本。
# install.sh 自身不依赖 Python，这一段只在显式 --python 时执行。

if [[ "$INSTALL_PYTHON" -eq 1 ]]; then
    echo ""
    echo "--- Python 测试环境 ---"

    # python3          —— 测试台解释器（标准库即可，不装任何 pip 包）
    # python3-venv     —— 需要隔离环境时用，不影响系统 Python
    # openssh-client   —— 测试台用 ssh / scp 把 payload 部署到靶机
    # openssl          —— scenario 13 的 AES-256-CTR 与证书指纹计算
    TEST_ENV_PKGS=(
        python3
        python3-venv
        openssh-client
        openssl
    )

    info "安装: ${TEST_ENV_PKGS[*]}"
    apt-get install -y --no-install-recommends "${TEST_ENV_PKGS[@]}"
    ok "Python 安装完成"

    # automatic-test/requirements.txt 要求 >= 3.11（tomllib），低于该版本直接告警
    PY_VER="$(python3 -c 'import sys; print("%d.%d" % sys.version_info[:2])' 2>/dev/null || echo "0.0")"
    PY_MAJOR="${PY_VER%%.*}"
    PY_MINOR="${PY_VER##*.}"
    if [[ "$PY_MAJOR" -lt 3 || ( "$PY_MAJOR" -eq 3 && "$PY_MINOR" -lt 11 ) ]]; then
        warn "检测到 Python $PY_VER —— automatic-test 需要 3.11+（标准库 tomllib）"
        warn "Ubuntu 22.04 自带 3.10；请升级到 24.04，或用 deadsnakes PPA 单独装新版"
    else
        ok "Python $PY_VER（满足 >= 3.11）"
    fi
fi

# ── 3. payload 构建工具链 ─────────────────────────────────────────────────────

if [[ "$INSTALL_RUNTIME" -eq 1 ]]; then
    echo ""
    echo "--- payload 构建工具链 ---"
    # 通过 sudo 调用时用原用户身份执行，保证产物归属和执行 SmartLink 的用户一致
    TOOLCHAIN_SCRIPT="$SCRIPT_DIR/scripts/install-toolchains.sh"
    if [[ ! -f "$TOOLCHAIN_SCRIPT" ]]; then
        fail "未找到 install-toolchains.sh: $TOOLCHAIN_SCRIPT"
        exit 1
    fi
    if [[ -n "${SUDO_USER:-}" ]]; then
        sudo -u "$SUDO_USER" bash "$TOOLCHAIN_SCRIPT"
    else
        bash "$TOOLCHAIN_SCRIPT"
    fi
fi

# ── 4. 运行目录 ───────────────────────────────────────────────────────────────

echo ""
echo "--- 运行目录 ---"

# 尽可能把目录归属给实际使用 SmartLink 的用户
OWNER="${SUDO_USER:-root}"

create_dir() {
    local dir="$1"
    if [[ ! -d "$dir" ]]; then
        mkdir -p "$dir"
        chown "$OWNER":"$OWNER" "$dir"
        ok "已创建 $dir"
    else
        ok "$dir 已存在"
    fi
}

if [[ "$INSTALL_RUNTIME" -eq 1 ]]; then
    create_dir "$SCRIPT_DIR/data"   # SQLite 库、配置快照
    create_dir "$SCRIPT_DIR/logs"   # tracing 落盘日志（50MB 滚动，保留 20 份）
fi

# ── 5. Agent Rust 交叉编译 target ─────────────────────────────────────────────

if [[ "$INSTALL_AGENTS" -eq 1 ]]; then
    echo ""
    echo "--- agent Rust 交叉编译 target ---"

    if ! command -v rustup &>/dev/null; then
        fail "未找到 rustup —— 请先安装 Rust: https://rustup.rs"
        exit 1
    fi

    # 统一用原用户身份装 target，避免 root 与普通用户 toolchain 分裂
    add_target() {
        local target="$1"
        info "添加 Rust target: $target"
        if [[ -n "${SUDO_USER:-}" ]]; then
            sudo -u "$SUDO_USER" rustup target add "$target"
        else
            rustup target add "$target"
        fi
    }

    # Phantom：动态链接 glibc 的 Linux 二进制（截图 / 屏幕控制需要 dlopen，不能用 musl 静态）
    add_target x86_64-unknown-linux-gnu

    # 截图与屏幕控制的编译期依赖：X11 头文件
    apt-get install -y --no-install-recommends pkg-config libx11-dev libxext-dev

    # Specter：Windows PE（链接器来自 --teamserver 安装的 MinGW-w64）
    add_target x86_64-pc-windows-gnu

    ok "agent Rust target 安装完成"

    # cargo-nextest：更快的测试执行器，缺失时自动退回 cargo test
    if command -v cargo-nextest &>/dev/null; then
        ok "cargo-nextest 已存在"
    else
        info "安装 cargo-nextest..."
        NEXTEST_USER="${SUDO_USER:-root}"
        NEXTEST_CARGO_BIN="$(eval echo ~$NEXTEST_USER)/.cargo/bin"
        if curl -LsSf https://get.nexte.st/latest/linux | sudo -u "$NEXTEST_USER" tar zxf - -C "$NEXTEST_CARGO_BIN" 2>/dev/null; then
            ok "cargo-nextest 安装完成"
        else
            warn "cargo-nextest 安装失败 —— 测试时退回 cargo test"
        fi
    fi
fi

# ── 6. 产物检查 ───────────────────────────────────────────────────────────────

echo ""
echo "--- 产物 ---"

if [[ -x "$SCRIPT_DIR/target/release/SmartLink" ]]; then
    ok "SmartLink 主程序: $SCRIPT_DIR/target/release/SmartLink"
elif [[ -x "$SCRIPT_DIR/target/release/SmartLink.exe" ]]; then
    ok "SmartLink 主程序: $SCRIPT_DIR/target/release/SmartLink.exe"
else
    warn "未找到主程序（target/release/SmartLink 或 SmartLink.exe）"
    echo "       构建: cargo build --release"
    echo "       cargo bin 目标名即 SmartLink，无需事后改名"
fi

# ── 7. 摘要 ───────────────────────────────────────────────────────────────────

echo ""
echo -e "${BOLD}=== 安装完成 ===${NC}"
echo ""

if [[ "$INSTALL_RUNTIME" -eq 1 ]]; then
    echo "运行:"
    echo "  ./target/release/SmartLink --profile profiles/havoc.yaotl"
    echo "  （打包版直接双击 SmartLink.exe；单进程内含 UI / 核心 / AI）"
    echo ""
fi

if [[ "$INSTALL_AGENTS" -eq 1 ]]; then
    echo "Agent 构建:"
    echo "  Phantom:  cd agent/phantom && cargo build --release --target x86_64-unknown-linux-gnu"
    echo "  Specter:  pwsh -File agent/specter/build-msvc-static.ps1"
    echo "  Archon:   cd agent/archon && make   （需要 --teamserver 提供的 nasm + MinGW）"
    echo ""
fi

if [[ "$INSTALL_PYTHON" -eq 1 ]]; then
    echo "端到端测试（automatic-test）:"
    echo "  cp automatic-test/config/env.toml.example automatic-test/config/env.toml"
    echo "  python3 automatic-test/test.py --scenario all"
    echo "  （只用标准库，需要 Python 3.11+；被测程序为仓库根的 SmartLink.exe）"
    echo ""
fi
