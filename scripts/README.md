# scripts/ —— 机器准备脚本

这里放「把一台机器准备好」的一次性脚本，不是应用运行期逻辑。
仓库里其它 Python 代码（`automatic-test/`）属于测试台，不在这里。

## 清单

| 脚本 | 谁调用 | 什么时候跑 | 前置条件 |
|---|---|---|---|
| `install-toolchains.sh` | `install.sh`（第 161 行；`docs/setup.md` 也提到） | `sudo ./install.sh` 或 `--teamserver` 时自动跑 | Ubuntu / Debian、能联网；可用 `RED_CELL_DATA_DIR` 与 `RED_CELL_TOOLCHAIN_CACHE_DIR` 覆盖落地目录 |
| `setup-win11-test-vm.ps1` | 人工执行 | 新开 Windows 11 靶机后、跑 `automatic-test` 之前 | 管理员 PowerShell；传一个 SSH 公钥（字符串或 `.pub` 文件路径） |
| `verify-screen-stream.ps1` | 人工执行 | Specter 屏幕推流验收时（PLAN §D87 判据） | 已连上靶机，master 界面已点开「屏幕监控」；只读采样，不启停任何进程 |

## 为什么没有 Python

- `install.sh` 要在最小化 Debian 上跑，那里默认没有 `python3`。用 Python 写安装脚本会变成「装 Python 之前先要 Python」。
- 三个脚本各自贴着运行环境：Linux 裸机准备 → bash；Windows 本机配置 → PowerShell；跨机器编排与断言 → `automatic-test/` 的 Python 测试台。
- 需要 Python 时有专门开关：`sudo ./install.sh --python` 装测试环境（Python 3.11+ / ssh / openssl），脚本本身仍然是 bash / PowerShell。

## 新增脚本的判断

- 只改本机状态、只跑一次 → 放这里，不用 Python。
- 要跑很多次、要解析 JSON / TOML、要跨机器调度 → 放 `automatic-test/`。