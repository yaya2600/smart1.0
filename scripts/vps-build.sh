#!/usr/bin/env bash
# 在 VPS 上重编译并部署 red-cell teamserver。
#
# 存在的理由：源码目录 /opt/red-cell/src 不是 git 仓库，靠 scp 从 Windows 同步。
# 历史上 scp 把 23 个迁移文件写成 CRLF，而 DB 里记录的校验和是 LF 版本，
# teamserver 启动时直接报 "migration ... has been modified" 起不来。
# 所以每次构建前无条件把 migrations/*.sql 的 CR 去掉（幂等）。
set -euo pipefail

SRC_DIR=/opt/red-cell/src
INSTALL_DIR=/opt/red-cell
SERVICE=red-cell
LOG=/tmp/build.log

export PATH=/opt/rust/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
export RUSTUP_HOME=/opt/rust/rustup
export CARGO_HOME=/opt/rust/cargo
export PYO3_PYTHON=/usr/bin/python3

echo "== 1/4 规范化迁移文件行尾 (CRLF -> LF) =="
cd "$SRC_DIR/teamserver/migrations"
before=$(grep -rlU $'\r' . 2>/dev/null | wc -l || true)
for f in *.sql; do sed -i 's/\r$//' "$f"; done
after=$(grep -rlU $'\r' . 2>/dev/null | wc -l || true)
echo "    CRLF 文件：$before -> $after"

echo "== 2/4 编译 release =="
cd "$SRC_DIR"
start=$(date +%s)
cargo build --release -p red-cell -j 2 > "$LOG" 2>&1 || { echo "编译失败，日志 $LOG"; tail -40 "$LOG"; exit 1; }
echo "    耗时 $(( $(date +%s) - start ))s"

echo "== 3/4 备份并安装 =="
stamp=$(date +%Y%m%d-%H%M%S)
if [ -f "$INSTALL_DIR/red-cell" ]; then
  cp -a "$INSTALL_DIR/red-cell" "$INSTALL_DIR/red-cell.bak-$stamp"
fi
install -m 0755 "$SRC_DIR/target/release/red-cell" "$INSTALL_DIR/red-cell"
sha256sum "$INSTALL_DIR/red-cell"

echo "== 4/4 重启并验证 =="
systemctl restart "$SERVICE"
sleep 6
systemctl is-active "$SERVICE"
curl -sk -o /dev/null -w 'agents_api=%{http_code}\n' \
  https://127.0.0.1:50000/api/v1/agents -H 'Authorization: Bearer rc-op-6ndl8WNerhvFa42'
echo "完成。备份：$INSTALL_DIR/red-cell.bak-$stamp"
