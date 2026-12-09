#!/usr/bin/env bash
# 跨包的静态检查：任何包都不许往 /etc/security/limits.d/ 里写「对所有登录用户生效」的上限。
# 2026-12-09 用户真机：包里的 prepare 往 limits.d 写了 nofile 655350 / memlock unlimited，sshd 抬不动这个
# 硬上限，pam_limits 拒绝开会话——SSH 登录成功之后立刻断开（退出码 254，日志 pam_open_session(): Permission denied），
# 连部署命令也一起失败。容器需要的上限在 compose 的 ulimits 里，MySQL 在 systemd unit 里。
# 不连任何主机。
set -uo pipefail
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
PACKS="$ROOT/src-tauri/packs"
pass=0 failn=0
ok() { echo "  [ OK ] $*"; pass=$((pass + 1)); }
bad() { echo "  [FAIL] $*" >&2; failn=$((failn + 1)); }

# 1. 没有哪个脚本还往 limits.d 里写（重定向、tee 都算）
writes=$(grep -rnE '>+[[:space:]]*/etc/security/limits\.d/|tee[^|]*/etc/security/limits\.d/' "$PACKS" --include='*.sh' || true)
[ -z "$writes" ] && ok "没有脚本再往 limits.d 里写" || { bad "还有脚本往 limits.d 里写："; printf '%s\n' "$writes" | sed 's/^/        /'; }

# 2. 写过 limits.d 的那几个包都要「顺手删掉」以前写的文件（老服务器上装了旧版本的要能自愈）
check_rm() { # check_rm <包> <文件名>
  local f="$PACKS/$1/remote/node-prepare.sh"
  [ -f "$f" ] || f="$PACKS/$1/remote/agent.sh"
  grep -q "rm -f /etc/security/limits.d/$2" "$f" && ok "$1：会删掉以前写的 $2" || bad "$1：没有删掉以前写的 $2"
}
check_rm rabbitmq 99-mq.conf
check_rm kafka 99-mq.conf
check_rm rocketmq 99-mq.conf
check_rm minio 99-mq.conf
check_rm clickhouse 99-clickhouse.conf
check_rm emqx 99-emqx.conf
check_rm mysql 99-mysql-cluster.conf

# 3. 删文件时要说一声（不是悄悄改）
grep -q "它会让 SSH 登录失败" "$PACKS/minio/remote/node-prepare.sh" && ok "删旧文件时会把原因说出来" || bad "删旧文件时没有说明原因"

# 4. 「服务器准备」的资源上限有护栏
grep -q '不要超过 1048576' "$PACKS/server/remote/agent.sh" && grep -q 'pam_limits: Operation not permitted' "$PACKS/server/remote/agent.sh" && ok "「服务器准备」的资源上限：超过 1048576 直接拒绝，提示里说清后果" || bad "「服务器准备」的资源上限没有护栏"

# 5. MySQL 的节点库和 agent.sh 里那份还是一字不差（改一边忘了另一边会在这里挂）
TMPLIB=$(mktemp -d "${TMPDIR:-/tmp}/qimen-limits-check.XXXXXX")
trap 'rm -rf "$TMPLIB"' EXIT
extract() { awk '/^# ======== 以下原样取自 cluster\/mysql-cluster\/lib\/os_tune.sh/{on=1; next} on && /^# ======== os_tune.sh 结束/{exit} on' "$1"; }
for lib in os_tune.sh common.sh install.sh router.sh keepalived.sh; do
  src="$ROOT/cluster/mysql-cluster/lib/$lib"
  [ -f "$src" ] || continue
  extract "$PACKS/mysql/remote/agent.sh" >"$TMPLIB/agent-emb" 2>/dev/null || true
  # agent.sh 里每个库各有一段：按库名逐个取
  awk -v lib="$lib" '$0 == "# ======== 以下原样取自 cluster/mysql-cluster/lib/" lib " ========" {on=1; next} on && index($0, "# ======== ") == 1 && /结束/ {exit} on' "$PACKS/mysql/remote/agent.sh" >"$TMPLIB/a"
  cat "$src" >"$TMPLIB/b"
  if cmp -s "$TMPLIB/a" "$TMPLIB/b"; then ok "MySQL 的 $lib 和 agent.sh 里那份一致"; else bad "MySQL 的 $lib 两份不一样了"; fi
done

echo
if [ "$failn" -gt 0 ]; then echo "有 ${failn} 项没通过（通过 ${pass} 项）"; exit 1; fi
echo "全部通过：${pass} 项"
