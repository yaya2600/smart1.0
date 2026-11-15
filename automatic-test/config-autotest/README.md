# automatic-test/config-autotest/

自动化回归用的 harness 配置。它配对的是 `profiles/autotest.yaotl`
（SmartLink 实例端口 `40156`，默认 listener 端口 `19200`）。

`automatic-test/config/` 配对 `profiles/test.yaotl`（实例端口 `40056`，
listener 端口 `19100`）。两套配置各自拉起一个**相互隔离的 SmartLink 实例**，
避免自动回归和人工验证争抢端口、数据库与日志。

## 首次准备

```bash
cd automatic-test/config-autotest

# 1. 复制 env.toml 模板，把 callback_host 填成本机对目标机可见的地址
cp env.toml.example env.toml
$EDITOR env.toml          # 取消注释并填写 [server].callback_host

# 2. 目标机清单与主 harness 共用，软链过来
ln -s ../config/targets.toml targets.toml
```

PowerShell 等价写法：

```powershell
New-Item -ItemType SymbolicLink -Path targets.toml -Target ..\config\targets.toml
```

`env.toml` 与 `targets.toml` 和 `automatic-test/config/` 下的同名文件一样被 gitignore。

## 跑一轮

```bash
cd automatic-test
python test.py --config-dir config-autotest --scenario all
```

前置条件：autotest 那一份 SmartLink 已在 `:40156` 运行。手动起：

```bash
./target/release/SmartLink.exe --profile profiles/autotest.yaotl
```

`cargo build --release` 默认产物是 `target/release/SmartLink.exe`；若摆在别处，
用 `python test.py --app-path <路径> ...` 覆盖。

`python test.py --scenario all`（不带 `--config-dir`）仍走 `automatic-test/config/`，
对 `profiles/test.yaotl` 的 `:40056` 实例。

## 看结果

- 运行产物与日志在 `automatic-test/runs/`、`automatic-test/test-results/`（均不入库）。
- 人工复核看 `SmartLink.exe` 的 UI（会话列表与命令输出），或直接读 exe 同级
  `logs/` 下的 `SmartLink-*.log`。
- 每次跑完按 `docs/test-plan.md` 的条目对结果打 PASS / FAIL。