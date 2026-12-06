#!/usr/bin/env bash
# 在任意一台节点上执行（不需要 root）：按引擎送来的节点清单和参数检查拓扑。
# 和原来 cluster.conf 的 validate_inventory 同一套规则，只是不再依赖控制机上的 bash。
set -euo pipefail

die() { echo "$*" >&2; exit 1; }
errs=0
bad() { echo "$*" >&2; errs=1; }
warn() { echo "[WARN] $*" >&2; }
is_uint() { case "$1" in ''|*[!0-9]*) return 1 ;; esac; return 0; }

N_HOST=(); N_ROLES=(); N_SHARD=(); N_REPLICA=(); N_KID=()
NODE_COUNT=0
while IFS= read -r line; do
  line=${line%%#*}
  # shellcheck disable=SC2086
  set -- $line
  [ $# -eq 0 ] && continue
  [ $# -eq 6 ] || die "节点清单格式错误（需 6 列）：$line"
  N_HOST[NODE_COUNT]=$1; N_ROLES[NODE_COUNT]=$3; N_SHARD[NODE_COUNT]=$4
  N_REPLICA[NODE_COUNT]=$5; N_KID[NODE_COUNT]=$6
  NODE_COUNT=$((NODE_COUNT + 1))
done <<EOF
${QIMEN_NODES:-}
EOF
[ "$NODE_COUNT" -gt 0 ] || die "节点清单为空"

row_has() { case ",${N_ROLES[$1]}," in *",$2,"*) return 0 ;; esac; return 1; }
idx_with_role() { local i out=""; for ((i = 0; i < NODE_COUNT; i++)); do row_has "$i" "$1" && out="$out $i"; done; echo "$out"; }
count_role() { local a; a=$(idx_with_role "$1"); set -- $a; echo $#; }

# ---------- 每台节点 ----------
for ((i = 0; i < NODE_COUNT; i++)); do
  for r in ${N_ROLES[$i]//,/ }; do
    case $r in ch|keeper|proxy) ;; *) bad "${N_HOST[$i]}：未知角色 $r" ;; esac
  done
  if row_has "$i" ch; then
    is_uint "${N_SHARD[$i]}" && is_uint "${N_REPLICA[$i]}" || bad "${N_HOST[$i]}：是 ch 节点，分片号 / 副本号必须是数字"
  fi
  if row_has "$i" keeper; then
    is_uint "${N_KID[$i]}" || bad "${N_HOST[$i]}：是 keeper 节点，编号必须是数字"
  fi
done

# ---------- keeper：数量奇数、编号唯一 ----------
kcount=$(count_role keeper)
[ "$kcount" -ge 1 ] || bad "至少需要 1 个 keeper 节点（高可用需 3 个）"
[ $((kcount % 2)) -eq 1 ] || bad "keeper 节点数必须为奇数（当前 ${kcount}）"
[ "$kcount" -ge 3 ] || warn "只有 $kcount 个 keeper，协调服务不具备高可用，生产建议 3 个"
dup=$(for i in $(idx_with_role keeper); do echo "${N_KID[$i]}"; done | sort | uniq -d)
[ -z "$dup" ] || bad "keeper 编号重复：$dup"

# ---------- ch：分片从 1 连续、每片副本号唯一且数量一致 ----------
[ "$(count_role ch)" -ge 1 ] || bad "至少需要 1 个 ch 节点"
expect=1 first_rc=""
for s in $(for i in $(idx_with_role ch); do echo "${N_SHARD[$i]}"; done | sort -n | uniq); do
  [ "$s" = "$expect" ] || bad "分片号需从 1 开始连续编号（缺少分片 ${expect}）"
  expect=$((expect + 1))
  reps=$(for i in $(idx_with_role ch); do [ "${N_SHARD[$i]}" = "$s" ] && echo "${N_REPLICA[$i]}"; done)
  dup=$(echo "$reps" | sort | uniq -d)
  [ -z "$dup" ] || bad "分片 $s 副本号重复：$dup"
  rc=$(echo "$reps" | wc -l | tr -d ' ')
  if [ -z "$first_rc" ]; then first_rc=$rc; elif [ "$rc" != "$first_rc" ]; then bad "各分片副本数不一致（分片 $s 有 $rc 个，分片 1 有 $first_rc 个）"; fi
done
[ "${first_rc:-0}" -ge 2 ] || warn "每个分片只有 1 个副本，数据节点不具备高可用"

# ---------- proxy / VIP ----------
pcount=$(count_role proxy)
[ "$pcount" -ge 1 ] || warn "没有 proxy 节点，客户端需自行连接各 ClickHouse 节点"
[ "$pcount" -eq 1 ] && warn "只有 1 个 proxy，入口存在单点，建议 2 台 + VIP"
if [ -n "${VIP:-}" ]; then
  [ "$pcount" -eq 2 ] || bad "启用 VIP 时需要恰好 2 个 proxy 节点（当前 ${pcount}）"
  [ -n "${VIP_IFACE:-}" ] || bad "启用 VIP 时必须填写 VIP_IFACE（VIP 绑定的网卡名）"
  case "${VRRP_PASS:-}" in *[!A-Za-z0-9_]*) bad "VRRP_PASS 只能包含字母、数字和下划线" ;; esac
  [ "${#VRRP_PASS}" -le 8 ] || bad "VRRP_PASS 最多 8 位（keepalived 只取前 8 位）"
fi

# ---------- 密码 ----------
for name in DEFAULT_PASSWORD APP_PASSWORD RO_PASSWORD INTERSERVER_PASSWORD CLUSTER_SECRET HAPROXY_STATS_PASSWORD; do
  val=${!name:-}
  [ -n "$val" ] || { bad "$name 不能为空"; continue; }
  case "$val" in *[[:space:]\<\>\&\"\']*) bad "$name 不能包含空白或 < > & \" ' 字符" ;; esac
done

[ $errs -eq 0 ] || die "节点清单或参数校验没有通过，请按上面的提示修改"
echo "校验通过：${NODE_COUNT} 台节点；分片 $(for i in $(idx_with_role ch); do echo "${N_SHARD[$i]}"; done | sort -n | uniq | tr '\n' ' ')；keeper ${kcount} 台；proxy ${pcount} 台${VIP:+；VIP ${VIP}}"
