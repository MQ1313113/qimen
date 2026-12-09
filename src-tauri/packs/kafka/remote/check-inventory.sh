#!/usr/bin/env bash
# 在任意一台节点上执行（只读）：按引擎送来的节点清单和参数检查拓扑。和原来 mq.sh 的 validate（通用 + Kafka）同一套规则。
set -euo pipefail
die() { echo "$*" >&2; exit 1; }
errs=0
bad() { echo "$*" >&2; errs=1; }
warn() { echo "[WARN] $*" >&2; }
# ---- 节点清单（每行「内网IP SSH端口 角色 node_id 机架」，不适用写 -）----
N_HOST=(); N_ROLES=(); N_A1=(); N_A2=(); NODE_COUNT=0
while read -r host _ roles a1 a2 _; do
  [ -n "${host:-}" ] || continue
  N_HOST[NODE_COUNT]=$host; N_ROLES[NODE_COUNT]=$roles; N_A1[NODE_COUNT]=${a1:--}; N_A2[NODE_COUNT]=${a2:--}
  NODE_COUNT=$((NODE_COUNT + 1))
done <<EOF
${QIMEN_NODES:-}
EOF
has_role() { case ",${N_ROLES[$1]}," in *",$2,"*) return 0 ;; esac; return 1; }
my_role() { case ",${QIMEN_NODE_ROLES:-}," in *",$1,"*) return 0 ;; esac; return 1; }
idx_with_role() { local i out=""; for ((i = 0; i < NODE_COUNT; i++)); do has_role "$i" "$1" && out="$out $i"; done; echo "$out"; }
count_role() { local a; a=$(idx_with_role "$1"); set -- $a; echo $#; }
hosts_with_role() { local role=$1 port=$2 sep=${3:-,} i out=""; for i in $(idx_with_role "$role"); do out="$out${out:+$sep}${N_HOST[$i]}:$port"; done; echo "$out"; }
is_on() { case "${1:-}" in yes | y | true | 1) return 0 ;; esac; return 1; }
is_uint() { case "$1" in ''|*[!0-9]*) return 1 ;; esac; return 0; }
is_yes() { case "${1:-}" in yes|y|true|1) return 0 ;; esac; return 1; }
clamp() { local v=$1 lo=$2 hi=$3; [ "$v" -lt "$lo" ] && v=$lo; [ "$v" -gt "$hi" ] && v=$hi; echo "$v"; }
max() { [ "$1" -gt "$2" ] && echo "$1" || echo "$2"; }
min() { [ "$1" -lt "$2" ] && echo "$1" || echo "$2"; }
# 本节点在清单里的下标和 node_id
SELF=""
for ((i = 0; i < NODE_COUNT; i++)); do [ "${N_HOST[$i]}" = "${QIMEN_NODE_HOST:-}" ] && { SELF=$i; break; }; done
my_nid() { [ -n "$SELF" ] && echo "${N_A1[$SELF]}"; }
[ "$NODE_COUNT" -gt 0 ] || die "节点清单为空"
# TLS：证书和私钥要一起选；关掉主机名校验时要有证书（不然没有意义）
if [ -n "${TLS_CERT:-}" ] && [ -z "${TLS_KEY:-}" ]; then bad "选了 TLS 证书却没有选私钥：两样要一起选"; fi
if [ -z "${TLS_CERT:-}" ] && { [ -n "${TLS_KEY:-}" ] || [ -n "${TLS_CA:-}" ]; }; then bad "选了私钥或 CA 证书，却没有选 TLS 证书"; fi
cc=0 bc=0 uc=0 combined=""
for ((i = 0; i < NODE_COUNT; i++)); do
  h=${N_HOST[$i]}
  for r in ${N_ROLES[$i]//,/ }; do
    case $r in controller|broker|ui) ;; *) bad "${h}：未知角色 $r" ;; esac
  done
  if has_role "$i" controller || has_role "$i" broker; then
    is_uint "${N_A1[$i]}" || bad "${h} 是 controller / broker，必须填 node_id（数字）"
  fi
  if has_role "$i" controller; then cc=$((cc + 1)); if has_role "$i" broker; then combined=$h; fi; fi
  if has_role "$i" broker; then bc=$((bc + 1)); fi
  if has_role "$i" ui; then uc=$((uc + 1)); fi
done
dup=$(for ((i = 0; i < NODE_COUNT; i++)); do if is_uint "${N_A1[$i]}"; then echo "${N_A1[$i]}"; fi; done | sort | uniq -d | tr '\n' ' ')
[ -z "${dup// /}" ] || bad "node_id 重复：${dup}（controller 和 broker 的 node_id 在整个集群里都不能重复）"
[ "$cc" -ge 1 ] || bad "至少需要 1 个 controller（高可用需 3 个）"
[ $((cc % 2)) -eq 1 ] || bad "controller 数量必须为奇数（当前 ${cc}）"
[ "$cc" -ge 3 ] || warn "只有 ${cc} 个 controller，元数据仲裁不具备高可用，生产建议 3 个"
[ "$bc" -ge 1 ] || bad "至少需要 1 个 broker"
rf=$(min "${REPLICATION_FACTOR:-3}" "$bc")
[ "$bc" -ge 3 ] || warn "只有 ${bc} 个 broker，副本数将降为 ${rf}，不满足 3 副本高可用"
[ -z "$combined" ] || warn "${combined} 等节点 controller 与 broker 混部（combined 模式），生产建议分开部署"
[ "${MIN_INSYNC_REPLICAS:-2}" -lt "${REPLICATION_FACTOR:-3}" ] || bad "「最少同步副本数」必须小于「副本数」，否则任意 1 台宕机即不可写"
[ "${ADMIN_USER:-}" != "${APP_USER:-}" ] || bad "管理员账号和业务账号不能相同"
[ "$uc" -le 1 ] || warn "多个 ui 节点各自独立运行，无需负载均衡"
for name in ADMIN_PASSWORD APP_PASSWORD UI_PASSWORD; do
  val=${!name:-}
  printf '%s' "$val" | grep -Eq '^[A-Za-z0-9_@+.:-]{6,}$' || bad "${name} 至少 6 位，只能包含字母、数字和 _ @ + . : -"
done
printf '%s' "${CLUSTER_ID:-}" | grep -Eq '^[A-Za-z0-9_-]{22}$' || bad "集群 ID 应该是 22 个字符（留空会自动生成；集群建好后不能改）"
[ $errs -eq 0 ] || die "节点清单或参数校验没有通过，请按上面的提示修改"
echo "校验通过：controller ${cc} 台，broker ${bc} 台，ui ${uc} 台；副本数 ${rf}"
