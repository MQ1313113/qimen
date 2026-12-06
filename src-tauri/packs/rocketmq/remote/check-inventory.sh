#!/usr/bin/env bash
# 在任意一台节点上执行（只读）：按引擎送来的节点清单和参数检查拓扑。和原来 mq.sh 的 validate（通用 + RocketMQ）同一套规则。
set -euo pipefail
die() { echo "$*" >&2; exit 1; }
errs=0
bad() { echo "$*" >&2; errs=1; }
warn() { echo "[WARN] $*" >&2; }
# ---- 节点清单（每行「内网IP SSH端口 角色 broker组名」，不适用写 -）----
N_HOST=(); N_ROLES=(); N_A1=(); NODE_COUNT=0
while read -r host _ roles a1 _; do
  [ -n "${host:-}" ] || continue
  N_HOST[NODE_COUNT]=$host; N_ROLES[NODE_COUNT]=$roles; N_A1[NODE_COUNT]=${a1:--}
  NODE_COUNT=$((NODE_COUNT + 1))
done <<EOF
${QIMEN_NODES:-}
EOF
has_role() { case ",${N_ROLES[$1]}," in *",$2,"*) return 0 ;; esac; return 1; }
my_role() { case ",${QIMEN_NODE_ROLES:-}," in *",$1,"*) return 0 ;; esac; return 1; }
idx_with_role() { local i out=""; for ((i = 0; i < NODE_COUNT; i++)); do if has_role "$i" "$1"; then out="$out $i"; fi; done; echo "$out"; }
count_role() { local a; a=$(idx_with_role "$1"); set -- $a; echo $#; }
hosts_with_role() { local role=$1 port=$2 sep=${3:-,} i out=""; for i in $(idx_with_role "$role"); do out="$out${out:+$sep}${N_HOST[$i]}:$port"; done; echo "$out"; }
is_uint() { case "$1" in ''|*[!0-9]*) return 1 ;; esac; return 0; }
is_yes() { case "${1:-}" in yes|y|true|1) return 0 ;; esac; return 1; }
SELF=""
for ((i = 0; i < NODE_COUNT; i++)); do if [ "${N_HOST[$i]}" = "${QIMEN_NODE_HOST:-}" ]; then SELF=$i; break; fi; done
my_group() { if [ -n "$SELF" ]; then echo "${N_A1[$SELF]}"; fi; }
broker_groups() { local i; for i in $(idx_with_role broker); do echo "${N_A1[$i]}"; done | sort -u; }
group_size() { local i n=0; for i in $(idx_with_role broker); do if [ "${N_A1[$i]}" = "$1" ]; then n=$((n + 1)); fi; done; echo "$n"; }
[ "$NODE_COUNT" -gt 0 ] || die "节点清单为空"

# TLS：证书和私钥要一起选；接入方式认得两种
case "${TLS_MODE:-permissive}" in permissive | enforcing) ;; *) bad "TLS 接入方式只能是 permissive 或 enforcing";; esac
if [ -n "${TLS_CERT:-}" ] && [ -z "${TLS_KEY:-}" ]; then bad "选了 TLS 证书却没有选私钥：两样要一起选"; fi
if [ -z "${TLS_CERT:-}" ] && { [ -n "${TLS_KEY:-}" ] || [ -n "${TLS_CA:-}" ]; }; then bad "选了私钥或 CA 证书，却没有选 TLS 证书"; fi
for ((i = 0; i < NODE_COUNT; i++)); do
  h=${N_HOST[$i]}
  for r in ${N_ROLES[$i]//,/ }; do
    case $r in namesrv|broker|grpc|dashboard) ;; *) bad "${h}：未知角色 $r" ;; esac
  done
  if has_role "$i" broker; then
    g=${N_A1[$i]}
    if [ "$g" = - ]; then bad "${h} 是 broker，必须填 broker 组名（如 broker-a）"; fi
    case "$g" in *[!A-Za-z0-9_-]*) bad "broker 组名 ${g} 只能包含字母、数字、_ 和 -" ;; esac
  fi
  if has_role "$i" grpc && has_role "$i" dashboard && [ "${PROXY_REMOTING_PORT:-}" = "${DASHBOARD_PORT:-}" ]; then
    bad "${h} 同时是 grpc 和 dashboard，「Proxy Remoting 端口」和「管理界面端口」不能相同"
  fi
done
nc=$(count_role namesrv); bc=$(count_role broker)
[ "$nc" -ge 1 ] || bad "至少需要 1 个 namesrv（高可用需 3 个）"
[ $((nc % 2)) -eq 1 ] || bad "namesrv（内嵌 Controller）数量必须为奇数（当前 ${nc}）"
[ "$nc" -ge 3 ] || warn "只有 ${nc} 个 namesrv，Controller 无容错，任意一台宕机后 broker 无法自动切主"
[ "$bc" -ge 1 ] || bad "至少需要 1 个 broker"
mis=${MIN_INSYNC_REPLICAS:-1}
if ! is_uint "$mis" || [ "$mis" -lt 1 ]; then bad "「最少同步副本数」需为 ≥1 的整数"; mis=1; fi
summary=""
for g in $(broker_groups); do
  [ "$g" != - ] || continue
  n=$(group_size "$g")
  summary="$summary ${g}×${n}"
  [ "$n" -ge 2 ] || warn "broker 组 ${g} 只有 ${n} 台，该组无副本，宕机期间该组队列不可写"
  [ "$n" -ge "$mis" ] || warn "broker 组 ${g} 只有 ${n} 台，少于「最少同步副本数」${mis}，这个组会一直写不进去"
done
case "${AUTO_CREATE_TOPIC:-false}" in true|false) ;; *) bad "「自动建 topic」只能是 true / false" ;; esac
[ "${ADMIN_USER:-}" != "${APP_USER:-}" ] || bad "管理员账号和业务账号不能相同"
for name in ADMIN_PASSWORD APP_PASSWORD UI_PASSWORD; do
  val=${!name:-}
  printf '%s' "$val" | grep -Eq '^[A-Za-z0-9_@+.:-]{8,}$' || bad "${name} 至少 8 位，只能包含字母、数字和 _ @ + . : -"
done
[ $errs -eq 0 ] || die "节点清单或参数校验没有通过，请按上面的提示修改"
echo "校验通过：namesrv ${nc} 台，broker ${bc} 台（组：${summary# }），grpc $(count_role grpc) 台，dashboard $(count_role dashboard) 台"
