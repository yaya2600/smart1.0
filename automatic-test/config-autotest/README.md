# automatic-test/config-autotest/

自动化回归用的 harness 配置。配合 `profiles/autotest.yaotl`（teamserver 端口
`40156`，默认 listener 端口 `19200`）使用；与 `automatic-test/config/`
（`profiles/test.yaotl`，端口 `40056`）分开，避免自动回归和人工验证互相抢端口。

## 首次准备

```bash
cd automatic-test/config-autotest

# 1. 复制 env.toml 模板，把 callback_host 填成本机对目标机可见的地址
cp env.toml.example env.toml
$EDITOR env.toml          # 取消注释并填写 [server].callback_host

# 2. 目标机清单与主 harness 共用，直接软链
ln -s ../config/targets.toml targets.toml
```

`env.toml` 与 `targets.toml` 和 `automatic-test/config/` 下的同名文件一样被 gitignore。

## 跑一轮

```bash
cd automatic-test
python test.py --config-dir config-autotest --scenario all
```

前置条件：autotest teamserver 已在 `:40156` 运行。手动起：

```bash
./target/release/red-cell --profile profiles/autotest.yaotl
```

`python test.py --scenario all`（不带 `--config-dir`）仍走 `automatic-test/config/`
对 `profiles/test.yaotl` 的 `:40056`。

## 看结果

- 运行产物与日志在 `automatic-test/runs/`、`automatic-test/test-results/`（均不入库）。
- 人工复核看 master UI 的会话列表与命令输出，或直接读 teamserver 的 `logs/`。
- 每次跑完按 `docs/test-plan.md` 的条目对结果打 PASS / FAIL。