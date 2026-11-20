# New VM Setup

单进程版只需要一台机器、一套 Rust 工具链和一个前端构建环境。

## 1. 系统依赖与 payload 工具链

```bash
sudo ./install.sh
```

脚本会装系统包（`nasm`、`libsqlite3-0`、`sqlite3`、`ca-certificates` 等），并调用
`scripts/install-toolchains.sh` 准备 Demon / Archon 的 `mingw-w64` 交叉编译器。
只要 Rust agent 工具链时：

```bash
sudo ./install.sh --agents
```

这台机器如果还要直接跑端到端测试台（`automatic-test/`，只用 Python 标准库），加 `--python`：

```bash
sudo ./install.sh --python   # python3(>=3.11) + python3-venv + openssh-client + openssl
```

Python 默认不装：`install.sh` 自身不依赖它，最小化 Debian 也没有 python3。

## 2. 构建

```bash
git clone <repo> && cd smart1.0
cargo build
cd master && pnpm install && pnpm build
# 没有 pnpm 的环境（产物一致，node 直调本地依赖）：
# cd master && node node_modules/typescript/bin/tsc && node node_modules/vite/bin/vite.js build
```

首次构建约 5–10 分钟（400+ 依赖）；`target/` 会涨到数 GB，磁盘紧张时 `cargo clean`。

**Phantom（Linux agent）在非 Linux 主机上编译**：不需要 Linux 构建机，用 zig 做交叉链接器即可。

```bash
rustup target add x86_64-unknown-linux-gnu
pip install ziglang          # 或从 ziglang.org 下载后把 zig 加入 PATH
export ZIG=/path/to/zig      # Windows：setx ZIG "C:\...\zig.exe"
cargo zigbuild --release -p phantom --target x86_64-unknown-linux-gnu.2.17 -j 8
```

产物是动态链接的 ELF，最高只要求目标机 glibc ≥ 2.17。**必须用动态链接目标，不能用 musl 静态目标**：
Phantom 的截图（x11-dl）和屏幕控制（XTest）靠运行期 `dlopen` 打开 `libX11.so.6` / `libXtst.so.6`，
musl 静态 ELF 没有动态加载器，`dlopen` 会失败，表现为「抓不到截图 / 控制无反应」。
拼接产物路径时注意 `target/x86_64-unknown-linux-gnu/release/phantom`（不带 `.2.17` 后缀）。
SmartLink 的载荷生成器会自动识别 `ZIG` 环境变量或 PATH 里的 zig。

## 3. 配置

- profile 在 `profiles/*.yaotl`（v2 单进程，不再有独立 teamserver 进程），TLS 证书用户自备，放在 profile 指定路径。
- 运行目录：`data/`（SQLite / 下载缓存）、`logs/`（滚动日志），首次启动自动创建。
- 不提供默认账号：v2 没有登录，也没有 operator 概念。

## 4. 端到端测试（可选）

```bash
cp automatic-test/config/env.toml.example automatic-test/config/env.toml
cp automatic-test/config/targets.toml.example automatic-test/config/targets.toml
```

两个文件都是 host-specific，已 gitignore。把 `env.toml` 的 `[server].callback_host`
改成目标机看到的本机地址：

```bash
ip route get <target-ip> | grep -oP 'src \K[0-9.]+'
```

首次运行会自动补一份 `env.toml`，但 `callback_host` 未设置时会告警。

## 5. 验证

```bash
cargo test -p smartlink-core --lib -- --test-threads=1
python automatic-test/test.py --scenario all
```

能启动、能回连、能执行一条命令、日志 `INFO` 能复盘完整请求路径，即环境就绪。

## 6. 测试机 SSH 与 Xvfb（跑 automatic-test 时）

自动化测试通过 SSH 部署 payload、执行命令，两台目标机都要能被本机用密钥登录。

### 6.1 Ubuntu 目标机

```bash
sudo apt-get update
sudo apt-get install -y openssh-server xvfb x11-utils
sudo systemctl enable --now ssh
sudo ufw allow ssh          # 仅在 ufw 启用时需要

# 专用测试用户：仅密钥登录，NOPASSWD sudo
sudo useradd -m -s /bin/bash rctest
sudo usermod -aG sudo rctest
echo 'rctest ALL=(ALL) NOPASSWD:ALL' | sudo tee /etc/sudoers.d/rctest
sudo chmod 0440 /etc/sudoers.d/rctest

# 公钥（本机 ~/.ssh/red_cell_test.pub）
sudo -u rctest mkdir -p /home/rctest/.ssh /tmp/rc-test
echo "ssh-ed25519 AAAA... red-cell-test" | sudo -u rctest tee -a /home/rctest/.ssh/authorized_keys
sudo chmod 700 /home/rctest/.ssh
sudo chmod 600 /home/rctest/.ssh/authorized_keys
```

可选加固 `/etc/ssh/sshd_config`：`PubkeyAuthentication yes`、`PasswordAuthentication no`、`PermitRootLogin no`，然后 `sudo systemctl restart ssh`。

无头机跑截图场景（scenario 08）先起 Xvfb，并设成用户服务：

```bash
mkdir -p ~/.config/systemd/user
cat > ~/.config/systemd/user/xvfb-99.service << 'EOF'
[Unit]
Description=Xvfb virtual framebuffer :99
After=default.target

[Service]
ExecStart=/usr/bin/Xvfb :99 -screen 0 1920x1080x24
Restart=on-failure
RestartSec=3

[Install]
WantedBy=default.target
EOF
systemctl --user daemon-reload
systemctl --user enable --now xvfb-99.service
sudo loginctl enable-linger rctest
DISPLAY=:99 xdpyinfo | head -3     # 应打印 name of display: :99
```

临时跑一次：`Xvfb :99 -screen 0 1920x1080x24 &>/tmp/xvfb.log &`。

### 6.2 Windows 11 目标机

管理员 PowerShell 跑幂等脚本（装 OpenSSH、开防火墙、建测试用户、部署公钥、加 Defender 排除、暂停 Windows Update）：

```powershell
.\scripts\setup-win11-test-vm.ps1 "ssh-ed25519 AAAA... red-cell-test"
# 或传 .pub 文件路径
.\scripts\setup-win11-test-vm.ps1 C:\Users\admin\Desktop\red_cell_test.pub
```

手工回退要点：`Add-WindowsCapability -Online -Name OpenSSH.Server~~~~0.0.1.0`；`Set-Service sshd -StartupType Automatic`；建 `rctest` 并加入 Administrators；管理员账号公钥写 `C:\ProgramData\ssh\administrators_authorized_keys`，权限收紧：

```powershell
icacls C:\ProgramData\ssh\administrators_authorized_keys /inheritance:r /grant "SYSTEM:(F)" /grant "Administrators:(F)"
Add-MpPreference -ExclusionPath "C:\Temp\rc-test"
```

### 6.3 targets.toml 片段

```toml
[linux]
host     = "<ubuntu-ip>"
port     = 22
user     = "rctest"
key      = "~/.ssh/red_cell_test"
work_dir = "/tmp/rc-test"
display  = ":99"

[windows]
host     = "<windows-ip>"
port     = 22
user     = "rctest"
key      = "~/.ssh/red_cell_test"
work_dir = "C:\\Temp\\rc-test"
```

验证：`ssh -i ~/.ssh/red_cell_test rctest@<ip> "whoami"`。`Permission denied (publickey)` 先查 `authorized_keys` / `administrators_authorized_keys` 权限；`Connection refused` 查 sshd 服务。
